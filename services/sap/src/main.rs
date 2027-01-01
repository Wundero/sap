use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use sap_processing::diarization::{
    BackendDiarizer, BackendEmbedder, DiarizationBackend, HttpDiarizationBackend,
    SpeakrsDiarizationBackend, SpeakrsOptions,
};
use sap_processing::{
    ChunkedTranscriber, Embedder, FilteredTranscriber, HttpDiarizer, HttpEmbedder, ModelCompliance,
    MultiModelTranscriber, PrimaryHttpTranscriber, ProcessingPipeline, ReviewFlagTranscriber,
    SecondaryHttpTranscriber, TertiaryHttpTranscriber, Transcriber,
};
use sap_server::agent::AgentService;
use sap_server::api;
use sap_server::auth::AuthService;
use sap_server::config::{Config, DiarizationBackendConfig};
use sap_server::retention;
use sap_server::shutdown::{Shutdown, wait_for_drain};
use sap_server::tts::TtsService;
use sap_server::{audit, health, webhooks as webhook, worker};
use sap_store::{AuditQuery, Store};

fn init_tracing(filter: Option<&str>, format: Option<&str>) {
    let filter = filter
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_LOG_FILTER").ok())
        .or_else(|| std::env::var("RUST_LOG").ok())
        .unwrap_or_else(|| "info".to_owned());
    let filter = tracing_subscriber::EnvFilter::try_new(filter).unwrap_or_else(|error| {
        eprintln!("invalid log filter: {error}");
        tracing_subscriber::EnvFilter::new("info")
    });
    let format = format
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_LOG_FORMAT").ok())
        .unwrap_or_else(|| "text".to_owned());
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .json()
            .with_env_filter(filter)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

fn build_embedder(
    embedding_url: Option<String>,
    embedding_model: Option<String>,
    diarization_backend: Option<&Arc<dyn DiarizationBackend>>,
    internal_token: Option<&str>,
) -> Option<Arc<dyn Embedder>> {
    if let Some(url) = embedding_url {
        let mut client = HttpEmbedder::new(url);
        if let Some(model) = embedding_model {
            client = client.with_model_id(model);
        }
        if let Some(token) = internal_token {
            client = client.with_token(token);
        }
        Some(Arc::new(client) as Arc<dyn Embedder>)
    } else {
        diarization_backend
            .filter(|backend| backend.supports_embeddings())
            .map(|backend| Arc::new(BackendEmbedder::new(Arc::clone(backend))) as Arc<dyn Embedder>)
    }
}

async fn run_audit_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let store = Store::connect(&database_url).await?;
    match args.first().map(String::as_str) {
        Some("verify") => {
            let verification = store.verify_model_audit_chain().await?;
            if let Some(broken) = verification.broken {
                eprintln!(
                    "audit chain broken at seq {} (record {}): {} (expected {}, actual {})",
                    broken.seq,
                    broken
                        .record_id
                        .map_or_else(|| "unknown".to_owned(), |id| id.to_string()),
                    broken.reason,
                    broken.expected.as_deref().unwrap_or("none"),
                    broken.actual.as_deref().unwrap_or("none"),
                );
                return Err("audit chain verification failed".into());
            }
            println!(
                "verified {} model audit records (head {})",
                verification.records,
                verification.head_hash.as_deref().unwrap_or("none")
            );
            Ok(())
        }
        Some("query") => {
            let mut query = AuditQuery {
                limit: 100,
                ..AuditQuery::default()
            };
            let mut index = 1;
            while index < args.len() {
                let flag = args[index].as_str();
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| format!("missing value for {flag}"))?;
                match flag {
                    "--session" => {
                        query.session_id = Some(sap_domain::SessionId(value.parse()?));
                    }
                    "--model" => query.model_id = Some(value.clone()),
                    "--checksum" => query.model_checksum = Some(value.clone()),
                    "--override" => {
                        query.compliance_overridden = Some(match value.as_str() {
                            "true" | "1" => true,
                            "false" | "0" => false,
                            _ => return Err(format!("invalid --override value: {value}").into()),
                        });
                    }
                    "--override-reason" => query.override_reason = Some(value.clone()),
                    "--purpose" => query.purpose = Some(value.clone()),
                    "--limit" => query.limit = value.parse()?,
                    other => return Err(format!("unknown audit query option: {other}").into()),
                }
                index += 2;
            }
            let records = store.search_model_audit(None, &query).await?;
            let output = serde_json::json!({
                "records": records.iter().map(sap_store::ModelAuditRecord::to_json).collect::<Vec<_>>()
            });
            println!("{}", serde_json::to_string_pretty(&output)?);
            Ok(())
        }
        _ => Err("usage: sap audit verify | sap audit query [--session UUID] [--model ID] [--checksum SHA256] [--override true|false] [--override-reason TEXT] [--purpose STAGE] [--limit N]".into()),
    }
}

async fn run_eval_command(args: &[String]) -> Result<String, Box<dyn std::error::Error>> {
    use sap_asr_eval::gate::{GateThresholds, GoldenSet, evaluate_gate};
    use sap_asr_eval::runner::RunRecord;
    let parsed = sap_asr_eval::cli::parse(
        args,
        &[
            "--golden",
            "--candidate",
            "--current",
            "--thresholds",
            "--data-dir",
            "--candidate-system",
            "--current-system",
            "--split",
            "--database-url",
            "--manifest",
        ],
        &["--json", "--record"],
    )
    .map_err(|message| -> Box<dyn std::error::Error> { message.into() })?;
    let golden = GoldenSet::load_with_data_dir(
        parsed.required("--golden")?,
        parsed.optional("--data-dir").map(std::path::Path::new),
    )?;
    let candidate: RunRecord =
        serde_json::from_slice(&std::fs::read(parsed.required("--candidate")?)?)?;
    let current: RunRecord =
        serde_json::from_slice(&std::fs::read(parsed.required("--current")?)?)?;
    let thresholds = GateThresholds::load(parsed.required("--thresholds")?)?;
    let split = sap_asr_eval::cli::parse_split(parsed.optional("--split").unwrap_or("test"))
        .map_err(|message| -> Box<dyn std::error::Error> { message.into() })?;
    let report = evaluate_gate(
        &golden,
        &candidate,
        &current,
        &thresholds,
        split,
        parsed.optional("--candidate-system"),
        parsed.optional("--current-system"),
    )?;
    let rendered = if parsed.has_flag("--json") {
        let mut text = serde_json::to_string_pretty(&report)?;
        text.push('\n');
        text
    } else {
        report.render_text()
    };
    if report.passed {
        if parsed.has_flag("--record") {
            let manifest_path = parsed.required("--manifest")?;
            let database_url = parsed
                .optional("--database-url")
                .map(str::to_owned)
                .or_else(|| std::env::var("DATABASE_URL").ok())
                .ok_or("--record requires --database-url or DATABASE_URL")?;
            let manifest =
                sap_processing::ModelManifest::load(std::path::Path::new(manifest_path))?;
            let store = Store::connect(&database_url).await?;
            let summary = serde_json::to_value(&report)?;
            store
                .record_model_evaluation_gate(
                    &manifest.id,
                    &manifest.version,
                    &manifest.binding().checksum,
                    &report.golden_commit,
                    true,
                    &summary,
                )
                .await?;
        }
        Ok(rendered)
    } else {
        Err(rendered.into())
    }
}

async fn run_gpu_bench_command(
    args: &[String],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use sap_server::gpu_bench::{BenchOptions, USAGE, run};
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{USAGE}");
        return Ok(());
    }
    let options = BenchOptions::parse(args).map_err(|error| format!("{error}\n\n{USAGE}"))?;
    let report = run(&options).await?;
    if let Some(output) = &options.output {
        std::fs::write(output, serde_json::to_string_pretty(&report)?)
            .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    }
    print!("{}", report.summary());
    Ok(())
}

async fn run_models_command(args: &[String]) -> Result<String, Box<dyn std::error::Error>> {
    let command = args
        .first()
        .map(String::as_str)
        .ok_or("usage: sap models promote --manifest <path> --manifest-dir <dir> | rollback --model <id> --manifest-dir <dir> | list [--model <id>]")?;
    let rest = &args[1..];
    let parsed = sap_asr_eval::cli::parse(
        rest,
        &["--manifest", "--manifest-dir", "--model", "--database-url"],
        &["--json"],
    )
    .map_err(|message| -> Box<dyn std::error::Error> { message.into() })?;
    let database_url = parsed
        .optional("--database-url")
        .map(str::to_owned)
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .ok_or("DATABASE_URL is required")?;
    let store = Store::connect(&database_url).await?;
    let output = match command {
        "promote" => {
            let manifest = parsed.required("--manifest")?;
            let manifest_dir = parsed.required("--manifest-dir")?;
            let outcome = sap_server::model_lifecycle::promote(
                &store,
                std::path::Path::new(manifest),
                std::path::Path::new(manifest_dir),
            )
            .await?;
            let retired = outcome
                .promotion
                .retired
                .as_ref()
                .map_or_else(|| "none".to_owned(), |version| version.version.clone());
            format!(
                "promoted {} {} (active); retired {}\nmanifest: {}\n",
                outcome.promotion.active.model_id,
                outcome.promotion.active.version,
                retired,
                outcome.manifest_path.display()
            )
        }
        "rollback" => {
            let model = parsed.required("--model")?;
            let manifest_dir = parsed.required("--manifest-dir")?;
            let outcome = sap_server::model_lifecycle::rollback(
                &store,
                model,
                std::path::Path::new(manifest_dir),
            )
            .await?;
            let retired = outcome
                .promotion
                .retired
                .as_ref()
                .map_or_else(|| "none".to_owned(), |version| version.version.clone());
            format!(
                "rolled back {} to {}; retired {}\nmanifest: {}\n",
                outcome.promotion.active.model_id,
                outcome.promotion.active.version,
                retired,
                outcome.manifest_path.display()
            )
        }
        "list" => {
            let versions = store
                .list_model_versions(parsed.optional("--model"))
                .await?;
            if parsed.has_flag("--json") {
                serde_json::to_string_pretty(&serde_json::json!({
                    "versions": versions.iter().map(|version| serde_json::json!({
                        "model_id": version.model_id,
                        "version": version.version,
                        "checksum": version.checksum,
                        "active": version.active,
                        "activated_at": version.activated_at,
                        "retired_at": version.retired_at,
                    })).collect::<Vec<_>>()
                }))?
            } else {
                versions
                    .iter()
                    .map(|version| {
                        format!(
                            "{} {} {} activated={}{}\n",
                            version.model_id,
                            version.version,
                            if version.active { "active" } else { "retired" },
                            version.activated_at,
                            version
                                .retired_at
                                .as_ref()
                                .map_or_else(String::new, |at| format!(" retired={at}"))
                        )
                    })
                    .collect::<String>()
            }
        }
        other => return Err(format!("unknown models command {other:?}").into()),
    };
    Ok(output)
}

async fn run_email_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.first().map(String::as_str) {
        Some("test") => run_email_test_command(args).await,
        Some("preview") => run_email_preview_command(&args[1..]),
        _ => Err(
            "usage: sap email test --to <address> [--tenant <uuid>] | sap email preview [--type <type>] [--format text|html|json] [--brand-name NAME] [--logo-url URL] [--panel-url URL]"
                .into(),
        ),
    }
}

fn run_email_preview_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use sap_store::EmailMessageKind;
    let mut kind: Option<EmailMessageKind> = None;
    let mut format = "text".to_owned();
    let mut config = sap_server::email::EmailMessagesConfig::default();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag {
            "--type" => {
                kind = Some(
                    EmailMessageKind::parse(value)
                        .ok_or_else(|| format!("unknown message type '{value}'"))?,
                );
            }
            "--format" => {
                if !matches!(value.as_str(), "text" | "html" | "json") {
                    return Err("--format must be text, html, or json".into());
                }
                format = value.clone();
            }
            "--brand-name" => config.branding.name = value.clone(),
            "--logo-url" => config.branding.logo_url = Some(value.clone()),
            "--primary-color" => config.branding.primary_color = value.clone(),
            "--background-color" => config.branding.background_color = value.clone(),
            "--text-color" => config.branding.text_color = value.clone(),
            "--panel-url" => config.panel_url = Some(value.clone()),
            "--admin-url" => config.admin_url = Some(value.clone()),
            "--support-url" => config.support_url = Some(value.clone()),
            other => return Err(format!("unknown email preview option: {other}").into()),
        }
        index += 2;
    }
    if let Some(url) = &config.panel_url {
        config.panel_url = Some(sap_server::email::catalog::normalize_base_url(url)?);
    }
    if let Some(url) = &config.admin_url {
        config.admin_url = Some(sap_server::email::catalog::normalize_base_url(url)?);
    }
    if let Some(url) = &config.support_url {
        config.support_url = Some(sap_server::email::catalog::normalize_base_url(url)?);
    }
    let kinds: Vec<EmailMessageKind> =
        kind.map_or_else(|| EmailMessageKind::ALL.to_vec(), |kind| vec![kind]);
    if kind.is_none() || format == "json" {
        let mut rendered = Vec::new();
        for kind in kinds {
            let email = sap_server::email::catalog::preview_email(kind, &config)?;
            rendered.push(serde_json::json!({
                "message_type": kind.as_str(),
                "subject": email.subject,
                "text": email.text_body,
                "html": email.html_body,
            }));
        }
        if kind.is_none() {
            println!("{}", serde_json::to_string_pretty(&rendered)?);
        } else {
            println!("{}", serde_json::to_string_pretty(&rendered[0])?);
        }
        return Ok(());
    }
    let kind = kind.expect("checked above");
    let email = sap_server::email::catalog::preview_email(kind, &config)?;
    match format.as_str() {
        "html" => println!("{}", email.html_body),
        _ => println!("Subject: {}\n\n{}", email.subject, email.text_body),
    }
    Ok(())
}

async fn run_email_test_command(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut to = None;
    let mut tenant = None;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag {
            "--to" => to = Some(value.clone()),
            "--tenant" => tenant = Some(value.parse::<uuid::Uuid>()?),
            other => return Err(format!("unknown email test option: {other}").into()),
        }
        index += 2;
    }
    let to = to.ok_or("--to <address> is required")?;
    let Some(email_config) = sap_server::config::email_config_from_environment()
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?
    else {
        return Err("email is not configured; set email.backend to ses or smtp".into());
    };
    let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let store = Store::connect(&database_url).await?;
    let runtime = sap_server::email::EmailRuntime::build(email_config).await?;
    let result =
        sap_server::email::send_test_email(&store, &runtime, &to, tenant.map(sap_domain::TenantId))
            .await
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
    println!(
        "sent test email id={} provider_message_id={}",
        result.id, result.provider_message_id
    );
    Ok(())
}

async fn shutdown_signal() -> std::io::Result<()> {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await?;
        Ok::<(), std::io::Error>(())
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
            .recv()
            .await;
        Ok::<(), std::io::Error>(())
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<std::io::Result<()>>();
    tokio::select! {
        result = ctrl_c => result,
        result = terminate => result,
    }
}

fn build_live_transcriber(
    live_models: &sap_processing::StreamingModelConfig,
    asr_url: Option<String>,
    asr_primary_url: Option<String>,
    asr_tertiary_url: Option<String>,
    internal_token: Option<String>,
    filter_invented_text: bool,
) -> Option<Arc<dyn Transcriber>> {
    if live_models.is_configured() {
        let router =
            sap_processing::LiveModelRouter::new(live_models.clone()).with_token(internal_token);
        return Some(Arc::new(router) as Arc<dyn Transcriber>);
    }
    asr_url
        .map(|url| {
            let client = SecondaryHttpTranscriber::new(url);
            let client = match &internal_token {
                Some(token) => client.with_token(token),
                None => client,
            };
            Arc::new(FilteredTranscriber::new(
                Box::new(client),
                filter_invented_text,
            )) as Arc<dyn Transcriber>
        })
        .or_else(|| {
            asr_primary_url.map(|url| {
                let client = PrimaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                Arc::new(FilteredTranscriber::new(
                    Box::new(client),
                    filter_invented_text,
                )) as Arc<dyn Transcriber>
            })
        })
        .or_else(|| {
            asr_tertiary_url.map(|url| {
                let client = TertiaryHttpTranscriber::new(url);
                let client = match &internal_token {
                    Some(token) => client.with_token(token),
                    None => client,
                };
                Arc::new(FilteredTranscriber::new(
                    Box::new(client),
                    filter_invented_text,
                )) as Arc<dyn Transcriber>
            })
        })
}

fn migrate_on_start() -> Result<bool, String> {
    match std::env::var("SAP_MIGRATE_ON_START").ok().as_deref() {
        None | Some("1") | Some("true") | Some("TRUE") | Some("yes") | Some("on") => Ok(true),
        Some("0") | Some("false") | Some("FALSE") | Some("no") | Some("off") => Ok(false),
        Some(other) => Err(format!("invalid SAP_MIGRATE_ON_START value: {other}")),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("gpu-child") {
        init_tracing(Some("warn"), None);
        #[cfg(feature = "gpu-transcribe")]
        {
            let engine = sap_gpu_worker::TranscribeCppEngine::new();
            // `run_child_loop` reads on its own thread to accept cancellations, and a
            // `StdinLock` can't move between threads.
            let mut reader = std::io::BufReader::new(std::io::stdin());
            let stdout = std::io::stdout();
            let mut writer = stdout.lock();
            sap_gpu_worker::run_child_loop(&engine, &mut reader, &mut writer)?;
            return Ok(());
        }
        #[cfg(not(feature = "gpu-transcribe"))]
        {
            return Err(
                "this sap binary was built without the gpu-transcribe feature required for GPU models"
                    .into(),
            );
        }
    }
    if std::env::args().nth(1).as_deref() == Some("gpu-bench") {
        init_tracing(Some("warn"), None);
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Err(error) = run_gpu_bench_command(&args).await {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("models") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        match run_models_command(&args).await {
            Ok(output) => print!("{output}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("eval") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        match run_eval_command(&args).await {
            Ok(output) => print!("{output}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        init_tracing(None, None);
        sap_cpu::log_startup();
        let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
        Store::connect(&database_url).await?;
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("bootstrap-sysadmin") {
        init_tracing(None, None);
        if std::env::var("SAP_BOOTSTRAP_CONFIRM").as_deref() != Ok("1") {
            return Err("set SAP_BOOTSTRAP_CONFIRM=1 to create a sysadmin key".into());
        }
        let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
        let store = Store::connect(&database_url).await?;
        let secret = sap_server::admin::bootstrap_sysadmin(&store).await?;
        println!("{secret}");
        return Ok(());
    }
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("bootstrap-tenant" | "bootstrap-setup" | "setup-tenant")
    ) {
        init_tracing(None, None);
        if std::env::var("SAP_BOOTSTRAP_CONFIRM").as_deref() != Ok("1") {
            return Err("set SAP_BOOTSTRAP_CONFIRM=1 to create the first tenant".into());
        }
        let database_url = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
        let store = Store::connect(&database_url).await?;
        let name = std::env::args()
            .nth(2)
            .filter(|name| !name.trim().is_empty())
            .or_else(|| std::env::var("SAP_TENANT_NAME").ok())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "default".into());
        let tenant = sap_server::admin::bootstrap_first_tenant(&store, &name).await?;
        println!("{}", tenant.id);
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("audit") {
        init_tracing(Some("warn"), None);
        let args: Vec<String> = std::env::args().skip(2).collect();
        run_audit_command(&args).await?;
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("email") {
        init_tracing(Some("warn"), None);
        let args: Vec<String> = std::env::args().skip(2).collect();
        if let Err(error) = run_email_command(&args).await {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let config = Config::load()?;
    init_tracing(config.log_filter.as_deref(), Some(&config.log_format));
    sap_cpu::log_startup();
    let telemetry_role = match (config.api, config.worker) {
        (true, true) => "api+worker",
        (true, false) => "api",
        (false, true) => "worker",
        (false, false) => "unknown",
    };
    let telemetry = sap_server::telemetry::init(telemetry_role);
    let shutdown = Shutdown::new();
    let scheduling = Arc::new(sap_server::scheduling::SchedulingState::new(
        config.roles,
        config.live_max_sessions,
        config.correction_max_pending,
        config.correction_max_age_ms,
    ));
    let internal_token = std::env::var("SAP_INTERNAL_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let store = if migrate_on_start()? {
        Store::connect(&config.database_url).await?
    } else {
        Store::connect_without_migrations(&config.database_url).await?
    };
    let email_runtime = sap_server::email::build_runtime(&config).await?;
    let audio_stores = config.audio_stores.clone().with_meter(Arc::new(
        sap_server::metering::StoreAudioMeter::from_registry(
            store.clone(),
            &config.audio_stores,
            config.network.clone(),
            Some(config.worker_id.clone()),
        ),
    ));
    config
        .speaker_sources
        .attach_network_meter(store.clone(), config.network.clone());
    if !config.tenant_default_limits.is_empty() {
        let defaults = config
            .tenant_default_limits
            .iter()
            .map(|(dimension, limit)| (dimension.clone(), *limit))
            .collect::<Vec<_>>();
        store.configure_tenant_default_limits(&defaults).await?;
    }
    sap_server::usage::install_ledger_sink(store.clone());
    sap_server::costs::install_price_book(config.costs.clone());
    let telemetry_persister = tokio::spawn(sap_server::telemetry::run_performance_persister(
        store.clone(),
        telemetry.clone(),
        shutdown.clone(),
    ));
    let machine_metrics_interval = std::env::var("SAP_MACHINE_HEARTBEAT_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(60);
    let machine_metrics = sap_telemetry::machine::spawn_machine_metrics_sampler(
        telemetry.clone(),
        std::time::Duration::from_secs(machine_metrics_interval),
    );
    let heartbeat_store = store.clone();
    let heartbeat_telemetry = telemetry.clone();
    let heartbeat_shutdown = shutdown.clone();
    let heartbeat_task = tokio::spawn(async move {
        sap_server::telemetry::run_machine_heartbeat(
            heartbeat_store,
            heartbeat_telemetry,
            heartbeat_shutdown,
            std::time::Duration::from_secs(machine_metrics_interval),
        )
        .await;
    });
    let telemetry_sampler = tokio::spawn(sap_server::telemetry::run_queue_sampler(
        store.clone(),
        telemetry.clone(),
        shutdown.clone(),
    ));
    if !config.audit.sinks.is_empty() {
        let outbox_store = store.clone();
        let sinks = config.audit.sinks.clone();
        tokio::spawn(async move {
            audit::run_audit_outbox_worker(outbox_store, sinks).await;
        });
    }
    let quota_store = store.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = quota_store.reap_expired_quotas().await {
                tracing::warn!(%error, "quota reconciliation failed");
            }
        }
    });
    let cleanup_store = store.clone();
    let email_retention = std::time::Duration::from_secs(
        config
            .email
            .as_ref()
            .map_or(30 * 24 * 60 * 60, |email| email.retention_seconds),
    );
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(error) = cleanup_store.prune_expired_idempotency().await {
                tracing::warn!(%error, "idempotency cleanup failed");
            }
            if let Err(error) = cleanup_store
                .prune_webhook_history(std::time::Duration::from_secs(7 * 24 * 60 * 60))
                .await
            {
                tracing::warn!(%error, "webhook history cleanup failed");
            }
            if let Err(error) = cleanup_store.prune_expired_oauth_state().await {
                tracing::warn!(%error, "oauth state cleanup failed");
            }
            if let Err(error) = cleanup_store.prune_email_outbox(email_retention).await {
                tracing::warn!(%error, "email outbox retention cleanup failed");
            }
        }
    });
    let auth = AuthService::new(store.clone(), config.auth_mode).with_oauth_config(
        sap_server::oauth::OAuthConfig {
            issuer: config.oauth_issuer.clone(),
            jwks_cache_ttl: std::time::Duration::from_secs(60),
            aws_sts_endpoint: config.oauth_aws_sts_endpoint.clone(),
            client_metadata_enabled: config.oauth_client_metadata_enabled,
            max_clients_per_app: config.oauth_max_clients_per_app,
            registrations_per_minute: config.oauth_registrations_per_minute,
            unused_client_ttl_seconds: config.oauth_unused_client_ttl_seconds,
        },
    );
    let auth = match config.oidc.clone() {
        Some(config) => auth.with_oidc(config),
        None => auth,
    };
    auth.ensure_local_owner().await?;
    if config.auth_mode == sap_server::auth::AuthMode::Disabled {
        store
            .allow_destination(sap_server::auth::LOCAL_APP_ID, audio_stores.default_name())
            .await?;
    }

    let diarization_backend: Option<Arc<dyn DiarizationBackend>> = match &config.diarization {
        Some(DiarizationBackendConfig::Http { url }) => {
            let client = HttpDiarizer::new(url.clone());
            let client = match &internal_token {
                Some(token) => client.with_token(token),
                None => client,
            };
            Some(Arc::new(HttpDiarizationBackend::new(client)) as Arc<dyn DiarizationBackend>)
        }
        Some(DiarizationBackendConfig::Speakrs {
            model_dir,
            execution_mode,
            max_chunk_seconds,
            overlap_seconds,
            ahc_threshold,
            cross_chunk_threshold,
        }) => {
            let options = SpeakrsOptions {
                execution_mode: execution_mode.parse()?,
                max_chunk_ms: max_chunk_seconds.saturating_mul(1000),
                overlap_ms: overlap_seconds.saturating_mul(1000),
                ahc_threshold: *ahc_threshold,
                cross_chunk_threshold: *cross_chunk_threshold,
            };
            let backend = SpeakrsDiarizationBackend::from_dir(model_dir.clone(), options)
                .map_err(|error| error.to_string())?;
            Some(Arc::new(backend) as Arc<dyn DiarizationBackend>)
        }
        None => None,
    };
    let embedder: Option<Arc<dyn Embedder>> = build_embedder(
        config.embedding_url.clone(),
        config.embedding_model.clone(),
        diarization_backend.as_ref(),
        internal_token.as_deref(),
    );
    if let Some(embedder) = embedder.clone() {
        let reembed_store = store.clone();
        let audio_stores = audio_stores.clone();
        tokio::spawn(async move {
            loop {
                match sap_server::reembedding::reembed_stale_samples(
                    &reembed_store,
                    &audio_stores,
                    embedder.as_ref(),
                )
                .await
                {
                    Ok(0) => {}
                    Ok(count) => tracing::info!(
                        samples = count,
                        model = embedder.model_id(),
                        "re-embedded stale speaker samples"
                    ),
                    Err(error) => {
                        tracing::warn!(%error, "speaker sample re-embedding scan failed");
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(6 * 60 * 60)).await;
            }
        });
    }
    let cluster_enabled = config.cluster.is_some();
    let model_runtime = if cluster_enabled {
        sap_server::model_pipeline::load_optional_managed_runtime(
            config.model_pipeline.clone(),
            config.api,
            config.worker,
            internal_token.clone(),
            config.compliance,
        )
        .await?
    } else {
        sap_server::model_pipeline::load_optional_runtime(
            config.model_pipeline.clone(),
            config.api,
            config.worker,
            internal_token.clone(),
            config.compliance,
        )
        .await?
    };
    let forward_state = sap_server::cluster::ForwardState::new();
    let cluster_handle = match config.cluster.as_ref() {
        Some(cluster_config) => {
            let pipeline = config
                .model_pipeline
                .as_ref()
                .map(|config| config.pipeline.clone());
            let loaded_models = match &model_runtime {
                Some(runtime) => runtime.loaded_models().await,
                None => Default::default(),
            };
            let model_host = model_runtime.as_ref().map(|runtime| {
                Arc::new(sap_server::cluster::RuntimeModelHost::new(runtime.clone()))
                    as Arc<dyn sap_cluster::ModelHost>
            });
            match sap_server::cluster::start_with_host_and_forward(
                cluster_config,
                pipeline.as_ref(),
                model_host,
                loaded_models,
                forward_state.clone(),
            )
            .await
            {
                Ok(handle) => {
                    tracing::info!(
                        node_id = %handle.node_id(),
                        "cluster runtime started"
                    );
                    Some(handle)
                }
                Err(error) => {
                    tracing::error!(
                        %error,
                        "cluster runtime failed to start; continuing without cluster coordination"
                    );
                    None
                }
            }
        }
        None => None,
    };
    if cluster_enabled
        && cluster_handle.is_none()
        && let Some(runtime) = &model_runtime
    {
        match runtime.load_all_models().await {
            Ok(()) => tracing::info!("cluster unavailable; loaded model pipeline locally"),
            Err(error) if config.api && !config.worker => tracing::error!(
                %error,
                "model pipeline failed to load; API-only role will stay up without it"
            ),
            Err(error) => return Err(format!("model pipeline: {error}").into()),
        }
    }
    let model_load = Arc::new(AtomicU32::new(0));
    let settings_runtime =
        sap_server::settings::SettingsRuntime::from_config(&config, model_runtime.clone());
    sap_server::settings::load_startup(&store, &settings_runtime).await;
    tokio::spawn(sap_server::settings::run_propagation(
        store.clone(),
        settings_runtime.clone(),
    ));
    {
        let retention_store = store.clone();
        let retention_seconds = config.audit.retention_seconds;
        let retention_settings = settings_runtime.clone();
        tokio::spawn(async move {
            audit::run_audit_retention(retention_store, retention_seconds, retention_settings)
                .await;
        });
    }
    if let Some(handle) = &cluster_handle {
        sap_server::cluster::spawn_load_reporter(handle.clone(), model_load.clone());
        if let Some(runtime) = &model_runtime {
            sap_server::cluster::spawn_gpu_health_reporter(handle.clone(), runtime.clone());
        }
    }
    if let Some(runtime) = model_runtime.clone() {
        let retention_seconds = config.audit.retention_seconds;
        let retention_settings = settings_runtime.clone();
        tokio::spawn(async move {
            sap_server::model_pipeline::run_weight_retention(
                runtime,
                retention_seconds,
                retention_settings,
            )
            .await;
        });
    }
    let live_transcriber: Option<Arc<dyn Transcriber>> = if model_runtime.is_some() {
        None
    } else {
        build_live_transcriber(
            &config.live_models,
            config.asr_url.clone(),
            config.asr_primary_url.clone(),
            config.asr_tertiary_url.clone(),
            internal_token.clone(),
            config.filter_invented_text,
        )
    };
    let live_transcriber: Option<Arc<dyn Transcriber>> = live_transcriber.map(|transcriber| {
        Arc::new(sap_server::cluster::LoadTrackingTranscriber::new(
            transcriber,
            model_load.clone(),
        )) as Arc<dyn Transcriber>
    });
    let correction_transcriber: Option<Arc<dyn Transcriber>> =
        if let Some(runtime) = model_runtime.clone() {
            let base: Arc<dyn Transcriber> =
                Arc::new(sap_server::model_pipeline::DynamicTranscriber::new(runtime));
            Some(Arc::new(sap_server::cluster::LoadTrackingTranscriber::new(
                base,
                model_load.clone(),
            )) as Arc<dyn Transcriber>)
        } else {
            config
                .asr_primary_url
                .clone()
                .map(|url| {
                    let client = PrimaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    Arc::new(sap_server::cluster::LoadTrackingTranscriber::new(
                        Arc::new(client) as Arc<dyn Transcriber>,
                        model_load.clone(),
                    )) as Arc<dyn Transcriber>
                })
                .or_else(|| live_transcriber.clone())
        };
    let tts = (config.tts_primary_url.is_some() || config.tts_fallback_url.is_some()).then(|| {
        Arc::new(
            TtsService::new(
                config.tts_primary_url.clone(),
                config.tts_fallback_url.clone(),
                config.tts_default_voice.clone(),
            )
            .with_internal_token(internal_token.clone()),
        )
    });

    let acoustic_wake: Option<Arc<dyn sap_wake::AcousticWakeBackend>> =
        match config.wake_backend.as_str() {
            "text" => None,
            "acoustic" => {
                #[cfg(feature = "acoustic-wake")]
                {
                    let path = config
                        .wake_model_path
                        .clone()
                        .ok_or("SAP_WAKE_MODEL_PATH is required for acoustic wake")?;
                    Some(Arc::new(sap_wake::SherpaWakeBackend::new(path)))
                }
                #[cfg(not(feature = "acoustic-wake"))]
                {
                    return Err("server was built without the acoustic-wake feature".into());
                }
            }
            other => return Err(format!("unknown wake backend: {other}").into()),
        };
    let agent = config.llm_url.clone().map(|url| {
        Arc::new(
            AgentService::new(
                url,
                config.llm_model.clone(),
                config.llm_api_key.clone(),
                config.llm_system_prompt.clone(),
            )
            .with_internal_token(internal_token.clone()),
        )
    });
    if let Some(sender) = tts.as_ref().map(|service| service.cancel_sender()) {
        let database_url = config.database_url.clone();
        tokio::spawn(async move {
            sap_server::tts::listen_cancellations(database_url, sender).await;
        });
    }
    let runtime_compliance = sap_server::compliance::RuntimeCompliance {
        settings: config.compliance,
        runtime: Some(settings_runtime.clone()),
        legacy_asr: live_transcriber
            .is_some()
            .then(ModelCompliance::unknown_remote),
        embedder: embedder.is_some().then(ModelCompliance::unknown_remote),
        rescorer: None,
        shadow_models: Vec::new(),
    };
    let mut drain_tasks = tokio::task::JoinSet::new();
    if !config.api && cluster_handle.is_some() {
        forward_state.install(api::AppState {
            store: store.clone(),
            auth: auth.clone(),
            audio_stores: audio_stores.clone(),
            speaker_sources: config.speaker_sources.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            pipeline: model_runtime.clone(),
            cluster: cluster_handle.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
            acoustic_wake: acoustic_wake.clone(),
            models: None,
            compliance: runtime_compliance.clone(),
            speech_second_check: config.speech_second_check,
            filter_invented_text: config.filter_invented_text,
            audit: config.audit.clone(),
            settings: settings_runtime.clone(),
            email: email_runtime.clone(),
            scheduling: scheduling.clone(),
            shutdown: shutdown.clone(),
        });
    }
    if let Some(health_bind) = config.health_bind {
        let health_shutdown = shutdown.clone();
        let health_pipeline = model_runtime.clone();
        let health_scheduling = scheduling.clone();
        let health_store = store.clone();
        drain_tasks.spawn(async move {
            let app = health::router_with_scheduling(
                health_pipeline,
                Some(health_scheduling),
                Some(health_store),
                health_shutdown.clone(),
            );
            let listener = tokio::net::TcpListener::bind(health_bind)
                .await
                .expect("bind health listener");
            tracing::info!(%health_bind, "health and metrics listener started");
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let mut receiver = health_shutdown.subscribe();
                    wait_for_drain(&mut receiver).await;
                })
                .await
                .expect("health server failed");
        });
    }
    if config.api {
        let models = sap_server::models::ModelStore::from_env().map(Arc::new);
        let state = api::AppState {
            filter_invented_text: config.filter_invented_text,
            store: store.clone(),
            auth: auth.clone(),
            audio_stores: audio_stores.clone(),
            speaker_sources: config.speaker_sources.clone(),
            embedder: embedder.clone(),
            live_transcriber: live_transcriber.clone(),
            pipeline: model_runtime.clone(),
            cluster: cluster_handle.clone(),
            tts: tts.clone(),
            agent: agent.clone(),
            acoustic_wake: acoustic_wake.clone(),
            models,
            compliance: runtime_compliance,
            speech_second_check: config.speech_second_check,
            audit: config.audit.clone(),
            settings: settings_runtime.clone(),
            email: email_runtime.clone(),
            scheduling: scheduling.clone(),
            shutdown: shutdown.clone(),
        };
        forward_state.install(state.clone());
        let bind = config.bind;
        let admin_bind = config.admin_bind;
        let app = if admin_bind.is_some() {
            api::router_without_admin(state.clone())
        } else {
            api::router(state.clone())
        };
        let mut api_drain = shutdown.subscribe();
        drain_tasks.spawn(async move {
            let listener = tokio::net::TcpListener::bind(bind)
                .await
                .expect("bind API listener");
            tracing::info!(%bind, "API listening");
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                wait_for_drain(&mut api_drain).await;
            })
            .await
            .expect("API server failed");
        });
        if let Some(admin_bind) = admin_bind {
            let admin_app = api::admin_router(state);
            let mut admin_drain = shutdown.subscribe();
            drain_tasks.spawn(async move {
                let listener = tokio::net::TcpListener::bind(admin_bind)
                    .await
                    .expect("bind admin listener");
                tracing::info!(%admin_bind, "admin API listening");
                axum::serve(
                    listener,
                    admin_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    wait_for_drain(&mut admin_drain).await;
                })
                .await
                .expect("admin API server failed");
            });
        }
    }

    if config.worker {
        let worker_key = std::env::var("SAP_WORKER_KEY")
            .map_err(|_| "SAP_WORKER_KEY is required for the worker role")?;
        if !store
            .verify_worker_key(&sap_server::auth::hash_credential(&worker_key))
            .await?
        {
            return Err("SAP_WORKER_KEY is not an active worker credential".into());
        }
        let webhook_store = store.clone();
        let webhook_classifier = config.network.clone();
        let webhook_shutdown = shutdown.clone();
        drain_tasks.spawn(async move {
            webhook::run_worker(webhook_store, webhook_classifier, webhook_shutdown).await;
        });
        if let Some(email_runtime) = email_runtime.clone() {
            let email_store = store.clone();
            let email_shutdown = shutdown.clone();
            drain_tasks.spawn(async move {
                sap_server::email::run_worker(email_store, email_runtime, email_shutdown).await;
            });
        }
        let worker_compliance_profile = if model_runtime.is_some() {
            None
        } else {
            live_transcriber
                .is_some()
                .then(ModelCompliance::unknown_remote)
        };
        let embedder_compliance = embedder.is_some().then(ModelCompliance::unknown_remote);
        let default_requirements = config.compliance.default_requirements();
        let audit_sinks = config.audit.sink_names();
        let model_runtime_for_worker = model_runtime.clone();
        let filter_invented_text = config.filter_invented_text;
        if config.recordings {
            let transcriber: Arc<dyn Transcriber> = if let Some(runtime) = model_runtime.clone() {
                let inner: Box<dyn Transcriber> =
                    Box::new(sap_server::model_pipeline::DynamicTranscriber::new(runtime));
                Arc::new(ReviewFlagTranscriber::new(inner, config.confidence.clone()))
            } else {
                let mut models: Vec<(Box<dyn Transcriber>, f32)> = Vec::new();
                if let Some(url) = config.asr_primary_url.clone() {
                    let client = PrimaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    models.push((
                        Box::new(FilteredTranscriber::new(
                            Box::new(client),
                            config.filter_invented_text,
                        )),
                        config.asr_primary_weight,
                    ));
                }
                if let Some(url) = config.asr_tertiary_url.clone() {
                    let client = TertiaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    models.push((
                        Box::new(FilteredTranscriber::new(
                            Box::new(client),
                            config.filter_invented_text,
                        )),
                        config.asr_tertiary_weight,
                    ));
                }
                if let Some(url) = config.asr_url.clone() {
                    let client = SecondaryHttpTranscriber::new(url);
                    let client = match &internal_token {
                        Some(token) => client.with_token(token),
                        None => client,
                    };
                    models.push((
                        Box::new(FilteredTranscriber::new(
                            Box::new(client),
                            config.filter_invented_text,
                        )),
                        config.asr_secondary_weight,
                    ));
                }
                let base: Box<dyn Transcriber> = if models.len() == 1 {
                    models.remove(0).0
                } else {
                    Box::new(
                        MultiModelTranscriber::new(models)
                            .with_confidence_config(config.confidence.clone()),
                    )
                };
                let chunked: Box<dyn Transcriber> = Box::new(
                    ChunkedTranscriber::with_batching(
                        base,
                        config.asr_window_ms,
                        config.asr_batch.clone(),
                    )
                    .with_second_check(config.speech_second_check)
                    .with_invented_text_filter(config.filter_invented_text),
                );
                let pipeline: Box<dyn Transcriber> = match &diarization_backend {
                    Some(backend) => Box::new(ProcessingPipeline::new(
                        chunked,
                        Some(Box::new(BackendDiarizer::new(backend.clone()))),
                    )),
                    None => chunked,
                };
                Arc::new(ReviewFlagTranscriber::new(
                    pipeline,
                    config.confidence.clone(),
                ))
            };
            let transcriber: Arc<dyn Transcriber> = Arc::new(
                sap_server::cluster::LoadTrackingTranscriber::new(transcriber, model_load.clone()),
            );
            let max_worker_slots = config.recordings_concurrency.max(64);
            for index in 0..max_worker_slots {
                let store = store.clone();
                let audio_stores = audio_stores.clone();
                let transcriber = transcriber.clone();
                let embedder = embedder.clone();
                let speaker_sources = config.speaker_sources.clone();
                let worker_id = format!("{}-recordings-{index}", config.worker_id);
                let queues = config.recordings_queues.clone();
                let worker_shutdown = shutdown.clone();
                let worker_scheduling = scheduling.clone();
                let echo_store = store.clone();
                let echo_destinations = audio_stores.clone();
                let assembly_store = store.clone();
                let assembly_destinations = audio_stores.clone();
                let worker_runtime = model_runtime_for_worker.clone();
                let worker_sinks = audit_sinks.clone();
                let worker_settings = settings_runtime.clone();
                let worker_fallback = config.recordings_concurrency;
                drain_tasks.spawn(async move {
                    worker::run_with_filter_controlled(
                        store,
                        audio_stores,
                        transcriber,
                        embedder,
                        speaker_sources,
                        queues,
                        worker_id,
                        worker_compliance_profile,
                        embedder_compliance,
                        default_requirements,
                        worker_runtime,
                        worker_sinks,
                        worker_scheduling,
                        worker_shutdown,
                        filter_invented_text,
                        Some(worker_settings),
                        index,
                        Some(worker_fallback),
                    )
                    .await;
                });
                let assembly_queues = config.recordings_queues.clone();
                let assembly_shutdown = shutdown.clone();
                let assembly_scheduling = scheduling.clone();
                let assembly_settings = settings_runtime.clone();
                let assembly_fallback = config.recordings_concurrency;
                drain_tasks.spawn(async move {
                    worker::run_session_assembly_controlled(
                        assembly_store,
                        assembly_destinations,
                        assembly_queues,
                        format!("assembly-{index}"),
                        assembly_scheduling,
                        assembly_shutdown,
                        Some(assembly_settings),
                        index,
                        Some(assembly_fallback),
                    )
                    .await;
                });
                let echo_queues = config.recordings_queues.clone();
                let echo_config = config.echo;
                let echo_shutdown = shutdown.clone();
                let echo_settings = settings_runtime.clone();
                let echo_fallback = config.recordings_concurrency;
                drain_tasks.spawn(async move {
                    worker::run_track_echo_controlled(
                        echo_store,
                        echo_destinations,
                        echo_queues,
                        format!("echo-{index}"),
                        echo_config,
                        echo_shutdown,
                        Some(echo_settings),
                        index,
                        Some(echo_fallback),
                    )
                    .await;
                });
            }
        }
        if config.correction {
            if let Some(correction_transcriber) = correction_transcriber {
                let max_worker_slots = config.correction_concurrency.max(64);
                for index in 0..max_worker_slots {
                    let store = store.clone();
                    let audio_stores = audio_stores.clone();
                    let transcriber = correction_transcriber.clone();
                    let worker_id = format!("{}-correction-{index}", config.worker_id);
                    let correction_scheduling = scheduling.clone();
                    let correction_shutdown = shutdown.clone();
                    let correction_settings = settings_runtime.clone();
                    let correction_fallback = config.correction_concurrency;
                    drain_tasks.spawn(async move {
                        sap_server::correction::run_controlled(
                            store,
                            audio_stores,
                            transcriber,
                            worker_id,
                            filter_invented_text,
                            Some(correction_settings),
                            index,
                            Some(correction_fallback),
                            correction_scheduling,
                            correction_shutdown,
                        )
                        .await;
                    });
                }
            } else {
                tracing::warn!(
                    "correction role enabled but no correction transcriber is configured"
                );
            }
        }
    }

    {
        let store = store.clone();
        let audio_stores = audio_stores.clone();
        let retention = retention::RetentionDefaults {
            recordings: config.retention_seconds,
            conversations: config.retention_conversations_seconds,
            speech_requests: config.retention_speech_requests_seconds,
            speaker_samples: config.retention_speaker_samples_seconds,
            usage_detail: config.usage.detail_retention_seconds,
            usage_rollup: config.usage.rollup_retention_seconds,
        };
        let retention_settings = settings_runtime.clone();
        tokio::spawn(async move {
            retention::run(store, audio_stores, retention, retention_settings).await;
        });
    }
    {
        let store = store.clone();
        let audio_stores = audio_stores.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            sap_server::privacy::run_privacy_worker(store, audio_stores, shutdown).await;
        });
    }
    {
        let store = store.clone();
        let audio_stores = audio_stores.clone();
        let model_cache_dir = config
            .model_pipeline
            .as_ref()
            .map(|pipeline| pipeline.cache_dir.clone());
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            sap_server::metering::run_storage_metering(
                store,
                audio_stores,
                model_cache_dir,
                shutdown,
            )
            .await;
        });
    }
    {
        let store = store.clone();
        let costs = config.costs.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            sap_server::costs::run_cost_generation(store, costs, shutdown).await;
        });
    }
    {
        let store = store.clone();
        let email = email_runtime.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            sap_server::budget_alerts::run(store, email, shutdown).await;
        });
    }

    shutdown_signal().await?;
    let grace = config.shutdown_timeout;
    let deadline = shutdown.begin(grace);
    tracing::info!(?grace, "shutdown signal received; draining");
    let hard_deadline = deadline + std::time::Duration::from_secs(5);
    drain_and_leave(cluster_handle.as_ref(), &mut drain_tasks, hard_deadline).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), telemetry_persister).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), telemetry_sampler).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), heartbeat_task).await;
    machine_metrics.abort();
    telemetry.flush_exporters().await;
    if let Some(runtime) = model_runtime {
        runtime.shutdown_gpu().await;
    }
    Ok(())
}

/// Advertises draining, waits for local work to finish or time out, then leaves the mesh.
async fn drain_and_leave(
    cluster: Option<&sap_cluster::ClusterHandle>,
    drain_tasks: &mut tokio::task::JoinSet<()>,
    hard_deadline: tokio::time::Instant,
) {
    if let Some(handle) = cluster
        && let Err(error) = handle
            .update_local(sap_cluster::LocalUpdate {
                draining: Some(true),
                ..sap_cluster::LocalUpdate::default()
            })
            .await
    {
        tracing::warn!(%error, "cluster drain advertisement failed");
    }
    while !drain_tasks.is_empty() {
        tokio::select! {
            result = drain_tasks.join_next() => {
                if let Some(Err(error)) = result
                    && !error.is_cancelled()
                {
                    tracing::error!(%error, "shutdown task failed");
                }
            }
            () = tokio::time::sleep_until(hard_deadline) => {
                tracing::warn!(
                    remaining = drain_tasks.len(),
                    "shutdown deadline reached; aborting remaining tasks"
                );
                drain_tasks.abort_all();
                break;
            }
        }
    }
    if let Some(handle) = cluster {
        leave_mesh(handle.shutdown(), hard_deadline).await;
    }
}

async fn leave_mesh<F>(shutdown: F, hard_deadline: tokio::time::Instant)
where
    F: std::future::Future<Output = Result<(), sap_cluster::ClusterError>>,
{
    match tokio::time::timeout_at(hard_deadline, shutdown).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "cluster shutdown failed"),
        Err(_) => tracing::warn!("cluster shutdown timed out; leaving mesh forcibly"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_diarization_without_embedding_url_does_not_expose_an_embedder() {
        let backend: Arc<dyn DiarizationBackend> = Arc::new(HttpDiarizationBackend::new(
            HttpDiarizer::new("http://127.0.0.1:8082"),
        ));
        assert!(
            build_embedder(None, None, Some(&backend), None).is_none(),
            "HTTP diarization without embedding_url must leave embedder unset"
        );
        assert!(
            build_embedder(
                Some("http://127.0.0.1:8082".into()),
                Some("3dspeaker".into()),
                Some(&backend),
                None,
            )
            .is_some()
        );
    }

    #[test]
    fn live_transcriber_prefers_streaming_models_and_keeps_legacy_fallback() {
        let streaming = sap_processing::StreamingModelConfig {
            fallback_url: Some("ws://live/stream".into()),
            fast_languages: Default::default(),
        };
        let live = build_live_transcriber(
            &streaming,
            Some("http://legacy".into()),
            None,
            None,
            None,
            true,
        )
        .expect("streaming transcriber");
        assert!(live.supports_streaming());

        let legacy = build_live_transcriber(
            &sap_processing::StreamingModelConfig::default(),
            None,
            Some("http://primary".into()),
            Some("http://tertiary".into()),
            None,
            true,
        )
        .expect("legacy transcriber");
        assert!(!legacy.supports_streaming());

        assert!(
            build_live_transcriber(
                &sap_processing::StreamingModelConfig::default(),
                None,
                None,
                None,
                None,
                true,
            )
            .is_none()
        );
    }

    fn cluster_options(
        seeds: Vec<String>,
        admission: sap_cluster::AdmissionPolicy,
    ) -> sap_cluster::ClusterOptions {
        let discovery: Arc<dyn sap_cluster::PeerDiscovery> =
            Arc::new(sap_cluster::StaticDiscovery::default());
        let mut options =
            sap_cluster::ClusterOptions::new("sap-shutdown-order-test", admission, discovery);
        options.seeds = seeds;
        options.heartbeat_interval = std::time::Duration::from_millis(50);
        options.discovery_interval = std::time::Duration::from_millis(100);
        options.peer_timeout = std::time::Duration::from_millis(600);
        options.relay_mode = sap_cluster::ClusterRelayMode::Disabled;
        options.bind_addr = Some("127.0.0.1:0".parse().unwrap());
        options
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_keeps_cluster_presence_until_drain_tasks_finish() {
        let admission =
            sap_cluster::AdmissionPolicy::new(Vec::new(), Some("secret".into())).unwrap();
        let node_one = sap_cluster::start_cluster(cluster_options(Vec::new(), admission.clone()))
            .await
            .unwrap();
        let seed = node_one.direct_seed().expect("bound local address");
        let node_two = sap_cluster::start_cluster(cluster_options(vec![seed], admission))
            .await
            .unwrap();
        let one_id = node_one.node_id();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while node_one.state().healthy_nodes(sap_cluster::unix_ms()).len() != 2
            || node_two.state().healthy_nodes(sap_cluster::unix_ms()).len() != 2
        {
            assert!(tokio::time::Instant::now() < deadline, "nodes did not join");
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let release = Arc::new(tokio::sync::Notify::new());
        let mut tasks = tokio::task::JoinSet::new();
        let task_release = release.clone();
        tasks.spawn(async move {
            task_release.notified().await;
        });
        let drainer = node_one.clone();
        let shutdown = tokio::spawn(async move {
            drain_and_leave(
                Some(&drainer),
                &mut tasks,
                tokio::time::Instant::now() + std::time::Duration::from_secs(5),
            )
            .await;
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let now = sap_cluster::unix_ms();
            if node_two
                .state()
                .advertisement(&one_id, now)
                .is_some_and(|advertisement| advertisement.draining)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "draining advertisement was not observed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(
            node_two
                .state()
                .advertisement(&one_id, sap_cluster::unix_ms())
                .is_some(),
            "node left the mesh while drain tasks were still running"
        );
        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), shutdown)
            .await
            .expect("shutdown did not finish")
            .unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while node_two
            .state()
            .advertisement(&one_id, sap_cluster::unix_ms())
            .is_some()
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "node did not leave after drain tasks finished"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        node_two.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stalled_cluster_shutdown_respects_deadline() {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(50);
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            leave_mesh(
                std::future::pending::<Result<(), sap_cluster::ClusterError>>(),
                deadline,
            ),
        )
        .await
        .expect("stalled cluster shutdown did not hit the deadline");
        let past = tokio::time::Instant::now() - std::time::Duration::from_millis(1);
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            leave_mesh(
                std::future::pending::<Result<(), sap_cluster::ClusterError>>(),
                past,
            ),
        )
        .await
        .expect("expired cluster shutdown deadline was not applied");
    }
}
