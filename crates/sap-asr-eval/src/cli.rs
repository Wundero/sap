//! Command-line command execution.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::e2e::{E2eConfig, E2eMargins, run_e2e};
use crate::fetch::fetch_corpus;
use crate::live::{LiveBenchmark, run_live_benchmark, validate_audio_path};
use crate::manifest::{AllowedUse, Corpus, ExcludedItems, ItemFilter, Split};
use crate::merge_ceiling::merge_ceiling_split_strict;
use crate::report::{compare_runs_strict, report_split_strict};
use crate::runner::{
    EvaluationMode, HttpModelProvider, LanguageMode, ModelStage, RunHooks, RunRecord, RunnerConfig,
    default_gpu_memory_probe, rescore_with_config_strict, run_corpus_resumable,
};

const USAGE: &str = "\
Usage:
  sap-asr-eval validate --corpus <manifest.json>
  sap-asr-eval fetch    --corpus <manifest.json> --data-dir <directory>
  sap-asr-eval run      --corpus <manifest.json> --data-dir <directory> \
--models <models.json> --output <run.json> [--model <name>] \
[--mode consensus|single] [--task asr|diarization] [--language-mode given|auto] \
[--hardware <description>] [--accept-alternate-spellings] \
[--keyterm-long-list-size <n>] [--overwrite] [--strict] [filters]
  sap-asr-eval e2e      --corpus <manifest.json> --data-dir <directory> \
--models <models.json> --output <run.json> --server-url <url> --database-url <url> \
[--api-key <token>] [--report-output <e2e-report.json>] \
[--model <name>] [--mode consensus|single] [--task asr|diarization] \
[--language-mode given|auto] [--hardware <description>] \
[--diarization-url <url>] [--embedding-url <url>] \
[--max-wer <fraction>] [--speaker-count-margin <n>] [--timing-margin-ms <ms>] \
[--turn-overlap <fraction>] [--speaker-threshold <fraction>] \
[--poll-interval-ms <ms>] [--timeout-seconds <s>] [--chunk-bytes <n>] \
[--accept-alternate-spellings] [--keyterm-long-list-size <n>] \
[--no-live] [--no-webm] [--no-speaker-match] [--json] [--overwrite] [--strict] [filters]
  sap-asr-eval report   --corpus <manifest.json> --run <run.json> \
[--data-dir <directory>] [--baseline <run.json>] [--models <models.json>] \
[--split test|dev|all] [--tolerance <fraction>] [--json] [--strict] [filters]
  sap-asr-eval compare  --corpus <manifest.json> --run <run.json> --run <run.json> ... \
[--data-dir <directory>] [--system <name>] [--split test|dev|all] [--json] [--strict] [filters]
  sap-asr-eval merge-ceiling --corpus <manifest.json> --run <run.json> \
[--data-dir <directory>] [--split test|dev|all] [--json] [--strict] [filters]
  sap-asr-eval rescore  --run <run.json> --models <models.json> --output <run.json> [--strict]
  sap-asr-eval review-report --corpus <manifest.json> --run <run.json> \
[--data-dir <directory>] [--split dev|test|all] [--thresholds <values>] [--json] [--strict]
  sap-asr-eval live-bench --audio <file.wav> --url <ws://model/stream> \
[--language <code>] [--chunk-ms <ms>] [--token <token>] [--realtime] \
[--output <report.json>] [--json]
Filters:
  --language <tag> --length <label> --speaker-count <n> --noise <label>
  --format <label> --subset <name> --quick";

fn filtered_line(excluded: &ExcludedItems) -> String {
    format!("Filtered data: {}\n", excluded.message())
}

/// Runs one CLI command and returns text to print on success.
#[tracing::instrument(level = "debug", skip_all, fields(command = args.first().map(String::as_str)))]
pub async fn execute(args: &[String]) -> Result<String, String> {
    let Some(command) = args.first() else {
        return Err(format!("missing command\n{USAGE}"));
    };
    let rest = &args[1..];
    match command.as_str() {
        "validate" => validate_command(rest).await,
        "fetch" => fetch_command(rest).await,
        "run" => run_command(rest).await,
        "e2e" => e2e_command(rest).await,
        "report" => report_command(rest),
        "compare" => compare_command(rest),
        "merge-ceiling" => merge_ceiling_command(rest),
        "rescore" => rescore_command(rest),
        "review-report" => review_report_command(rest),
        "live-bench" => live_bench_command(rest).await,
        "help" | "--help" | "-h" => Ok(USAGE.into()),
        other => Err(format!("unknown command {other:?}\n{USAGE}")),
    }
}

/// Parsed command-line options, shared by all evaluation commands.
#[derive(Debug, Default)]
pub struct Parsed {
    values: BTreeMap<String, Vec<String>>,
    flags: BTreeSet<String>,
}

impl Parsed {
    /// Returns the first value of a required option.
    pub fn required(&self, name: &str) -> Result<&str, String> {
        self.values
            .get(name)
            .and_then(|values| values.first())
            .map(String::as_str)
            .ok_or_else(|| format!("missing required option {name}"))
    }

    /// Returns the first value of an optional option.
    #[must_use]
    pub fn optional(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.first())
            .map(String::as_str)
    }

    /// Returns every value supplied for a repeatable option.
    #[must_use]
    pub fn all(&self, name: &str) -> &[String] {
        self.values.get(name).map_or(&[], Vec::as_slice)
    }

    /// Returns whether a flag was supplied.
    #[must_use]
    pub fn has_flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

/// Parses command options, rejecting unknown options and missing values.
pub fn parse(
    args: &[String],
    value_options: &[&str],
    flag_options: &[&str],
) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if flag_options.contains(&argument.as_str()) {
            parsed.flags.insert(argument.clone());
            index += 1;
        } else if value_options.contains(&argument.as_str()) {
            let value = args
                .get(index + 1)
                .ok_or_else(|| format!("option {argument} needs a value"))?;
            parsed
                .values
                .entry(argument.clone())
                .or_default()
                .push(value.clone());
            index += 2;
        } else {
            return Err(format!("unknown option {argument:?}\n{USAGE}"));
        }
    }
    Ok(parsed)
}

async fn validate_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(args, &["--corpus"], &[])?;
    let corpus = Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    Ok(format!(
        "corpus {}: {} item(s), schema {} valid\n",
        corpus.version,
        corpus.items.len(),
        corpus.schema
    ))
}

async fn fetch_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(args, &["--corpus", "--data-dir"], &[])?;
    let corpus = Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    let summary = fetch_corpus(&corpus, parsed.required("--data-dir")?)
        .await
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "downloaded {}, verified {}, missing restricted {}\n",
        summary.downloaded, summary.verified, summary.missing_restricted
    ))
}

/// Option names shared by run, report, and compare corpus filters.
pub const FILTER_VALUE_OPTIONS: &[&str] = &[
    "--language",
    "--length",
    "--speaker-count",
    "--noise",
    "--format",
    "--subset",
];

/// Builds a corpus item filter from parsed command options.
pub fn parse_filter(parsed: &Parsed) -> Result<ItemFilter, String> {
    let subset = match (
        parsed.optional("--subset"),
        parsed.flags.contains("--quick"),
    ) {
        (Some(_), true) => return Err("--quick and --subset cannot be combined".into()),
        (Some(name), false) => Some(name.to_owned()),
        (None, true) => Some("quick".into()),
        (None, false) => None,
    };
    Ok(ItemFilter {
        language: parsed.optional("--language").map(str::to_owned),
        length: parsed.optional("--length").map(str::to_owned),
        speaker_count: parsed
            .optional("--speaker-count")
            .map(|value| {
                value
                    .parse::<u32>()
                    .map_err(|error| format!("invalid --speaker-count {value:?}: {error}"))
            })
            .transpose()?,
        noise: parsed.optional("--noise").map(str::to_owned),
        format: parsed.optional("--format").map(str::to_owned),
        subset,
        extra: BTreeMap::new(),
    })
}

/// Parses `--mode` for reusable CLI commands.
pub fn parse_mode(value: &str) -> Result<EvaluationMode, String> {
    match value {
        "consensus" => Ok(EvaluationMode::Consensus),
        "single" => Ok(EvaluationMode::Single),
        other => Err(format!(
            "invalid --mode {other:?}; expected consensus or single"
        )),
    }
}

/// Parses `--task` for reusable CLI commands.
pub fn parse_stage(value: &str) -> Result<ModelStage, String> {
    match value {
        "asr" => Ok(ModelStage::Asr),
        "diarization" => Ok(ModelStage::Diarization),
        other => Err(format!(
            "invalid --task {other:?}; expected asr or diarization"
        )),
    }
}

/// Parses `--language-mode` for reusable CLI commands.
pub fn parse_language_mode(value: &str) -> Result<LanguageMode, String> {
    match value {
        "given" => Ok(LanguageMode::Given),
        "auto" => Ok(LanguageMode::Auto),
        other => Err(format!(
            "invalid --language-mode {other:?}; expected given or auto"
        )),
    }
}

/// Parses `--split` for report and compare commands.
pub fn parse_split(value: &str) -> Result<Option<Split>, String> {
    match value {
        "dev" => Ok(Some(Split::Dev)),
        "test" => Ok(Some(Split::Test)),
        "all" => Ok(None),
        other => Err(format!(
            "invalid --split {other:?}; expected test, dev, or all"
        )),
    }
}

async fn run_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec![
        "--corpus",
        "--data-dir",
        "--models",
        "--output",
        "--model",
        "--mode",
        "--task",
        "--language-mode",
        "--hardware",
        "--keyterm-long-list-size",
    ];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(
        args,
        &value_options,
        &[
            "--quick",
            "--accept-alternate-spellings",
            "--overwrite",
            "--strict",
        ],
    )?;
    let (corpus, corpus_commit) = Corpus::load_with_commit(parsed.required("--corpus")?)
        .map_err(|error| error.to_string())?;
    let corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let (corpus, excluded) = corpus
        .filter_allowed(AllowedUse::Evaluation, parsed.has_flag("--strict"))
        .map_err(|error| error.to_string())?;
    let mut config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    if let Some(mode) = parsed.optional("--mode") {
        config.mode = parse_mode(mode)?;
    }
    if let Some(task) = parsed.optional("--task") {
        config.stage = parse_stage(task)?;
    }
    if let Some(language_mode) = parsed.optional("--language-mode") {
        config.language_mode = parse_language_mode(language_mode)?;
    }
    apply_keyterm_cli(&mut config, &parsed)?;
    if let Some(model) = parsed.optional("--model") {
        let selected = config
            .models
            .iter()
            .find(|candidate| candidate.name == model)
            .cloned()
            .ok_or_else(|| format!("model {model:?} is not in the models file"))?;
        config.models = vec![selected];
        config.mode = EvaluationMode::Single;
    }
    config.validate().map_err(|error| error.to_string())?;
    let output = parsed.required("--output")?;
    let output_path = Path::new(output);
    let existing = if parsed.has_flag("--overwrite") || !output_path.exists() {
        None
    } else {
        let bytes = std::fs::read(output_path).map_err(|error| {
            format!("cannot read existing run {output:?} (pass --overwrite to replace it): {error}")
        })?;
        let run: RunRecord = serde_json::from_slice(&bytes).map_err(|error| {
            format!(
                "cannot resume from existing run {output:?} (pass --overwrite to replace it): {error}"
            )
        })?;
        validate_resume_commit(output, &run, &corpus_commit)?;
        Some(run)
    };
    let progress_output = output.to_owned();
    let mut on_progress = move |record: &RunRecord| -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
        write_atomic(Path::new(&progress_output), &bytes)
    };
    let hooks = RunHooks {
        memory_probe: Some(default_gpu_memory_probe()),
        on_progress: Some(&mut on_progress),
        corpus_commit: Some(corpus_commit),
    };
    let mut record = run_corpus_resumable(
        &corpus,
        parsed.required("--data-dir")?,
        &config,
        &HttpModelProvider,
        existing,
        hooks,
    )
    .await
    .map_err(|error| error.to_string())?;
    record
        .excluded_by_allowed_uses
        .retain(|entry| entry.purpose != AllowedUse::Evaluation);
    if let Some(excluded) = &excluded {
        record.excluded_by_allowed_uses.push(excluded.clone());
    }
    if let Some(hardware) = parsed.optional("--hardware") {
        record.hardware = Some(hardware.to_owned());
    }
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
    write_atomic(output_path, &bytes)?;
    let systems = record.systems.len() + record.diarization.len();
    let filtered = excluded.as_ref().map_or_else(String::new, filtered_line);
    Ok(format!(
        "{filtered}wrote {} item(s) for {} system(s) to {}\n",
        corpus.items.len(),
        systems,
        output
    ))
}

fn validate_resume_commit(
    output: &str,
    run: &RunRecord,
    corpus_commit: &str,
) -> Result<(), String> {
    match run.corpus_commit.as_deref() {
        Some(commit) if commit == corpus_commit => Ok(()),
        Some(commit) => Err(format!(
            "existing run {output:?} was recorded against golden-set commit {commit}, but the corpus manifest is now {corpus_commit} (pass --overwrite to replace it)"
        )),
        None => Err(format!(
            "existing run {output:?} has no recorded corpus commit, so it cannot be resumed safely against the current corpus manifest (pass --overwrite to replace it)"
        )),
    }
}

fn apply_keyterm_cli(config: &mut RunnerConfig, parsed: &Parsed) -> Result<(), String> {
    if parsed.has_flag("--accept-alternate-spellings") {
        config.keyterms.accept_alternate_spellings = true;
    }
    if let Some(size) = parse_number::<usize>(parsed, "--keyterm-long-list-size")? {
        config.keyterms.long_list_size = size;
    }
    Ok(())
}

fn parse_number<T: std::str::FromStr>(parsed: &Parsed, name: &str) -> Result<Option<T>, String> {
    parsed
        .optional(name)
        .map(|value| {
            value
                .parse::<T>()
                .map_err(|_| format!("invalid {name} value {value:?}"))
        })
        .transpose()
}

#[allow(clippy::too_many_lines)]
async fn e2e_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec![
        "--corpus",
        "--data-dir",
        "--models",
        "--output",
        "--model",
        "--mode",
        "--task",
        "--language-mode",
        "--hardware",
        "--server-url",
        "--database-url",
        "--api-key",
        "--diarization-url",
        "--embedding-url",
        "--report-output",
        "--max-wer",
        "--speaker-count-margin",
        "--timing-margin-ms",
        "--turn-overlap",
        "--speaker-threshold",
        "--poll-interval-ms",
        "--timeout-seconds",
        "--chunk-bytes",
        "--keyterm-long-list-size",
    ];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(
        args,
        &value_options,
        &[
            "--quick",
            "--accept-alternate-spellings",
            "--overwrite",
            "--json",
            "--strict",
            "--no-live",
            "--no-webm",
            "--no-speaker-match",
        ],
    )?;
    let (corpus, corpus_commit) = Corpus::load_with_commit(parsed.required("--corpus")?)
        .map_err(|error| error.to_string())?;
    let corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let mut config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    if let Some(mode) = parsed.optional("--mode") {
        config.mode = parse_mode(mode)?;
    }
    if let Some(task) = parsed.optional("--task") {
        config.stage = parse_stage(task)?;
    }
    if let Some(language_mode) = parsed.optional("--language-mode") {
        config.language_mode = parse_language_mode(language_mode)?;
    }
    apply_keyterm_cli(&mut config, &parsed)?;
    if let Some(model) = parsed.optional("--model") {
        let selected = config
            .models
            .iter()
            .find(|candidate| candidate.name == model)
            .cloned()
            .ok_or_else(|| format!("model {model:?} is not in the models file"))?;
        config.models = vec![selected];
        config.mode = EvaluationMode::Single;
    }
    config.validate().map_err(|error| error.to_string())?;
    let server_url = parsed
        .optional("--server-url")
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_E2E_SERVER_URL").ok())
        .unwrap_or_else(|| "http://127.0.0.1:8080".into());
    let database_url = parsed
        .optional("--database-url")
        .map(str::to_owned)
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .unwrap_or_default();
    let api_key = parsed
        .optional("--api-key")
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_API_KEY").ok());
    let diarization_url = parsed
        .optional("--diarization-url")
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_DIARIZATION_URL").ok());
    let embedding_url = parsed
        .optional("--embedding-url")
        .map(str::to_owned)
        .or_else(|| std::env::var("SAP_EMBEDDING_URL").ok());
    let defaults = E2eMargins::default();
    let margins = E2eMargins {
        max_wer: parse_number::<f64>(&parsed, "--max-wer")?.unwrap_or(defaults.max_wer),
        speaker_count_margin: parse_number::<u32>(&parsed, "--speaker-count-margin")?
            .unwrap_or(defaults.speaker_count_margin),
        timing_margin_ms: parse_number::<u64>(&parsed, "--timing-margin-ms")?
            .unwrap_or(defaults.timing_margin_ms),
        turn_overlap: parse_number::<f64>(&parsed, "--turn-overlap")?
            .unwrap_or(defaults.turn_overlap),
    };
    let e2e_config = E2eConfig {
        server_url,
        database_url,
        api_key,
        diarization_url,
        embedding_url,
        margins,
        poll_interval: std::time::Duration::from_millis(
            parse_number::<u64>(&parsed, "--poll-interval-ms")?
                .unwrap_or(crate::e2e::DEFAULT_POLL_INTERVAL_MS),
        ),
        timeout: std::time::Duration::from_secs(
            parse_number::<u64>(&parsed, "--timeout-seconds")?
                .unwrap_or(crate::e2e::DEFAULT_TIMEOUT_SECONDS),
        ),
        chunk_bytes: parse_number::<usize>(&parsed, "--chunk-bytes")?
            .unwrap_or(crate::e2e::DEFAULT_CHUNK_BYTES),
        live_sessions: !parsed.has_flag("--no-live"),
        webm_opus: !parsed.has_flag("--no-webm"),
        speaker_matching: !parsed.has_flag("--no-speaker-match"),
        speaker_match_threshold: parse_number::<f32>(&parsed, "--speaker-threshold")?,
        strict_allowed_uses: parsed.has_flag("--strict"),
    };
    let output = parsed.required("--output")?;
    let output_path = Path::new(output);
    let existing = if parsed.has_flag("--overwrite") || !output_path.exists() {
        None
    } else {
        let bytes = std::fs::read(output_path).map_err(|error| {
            format!("cannot read existing run {output:?} (pass --overwrite to replace it): {error}")
        })?;
        let run: RunRecord = serde_json::from_slice(&bytes).map_err(|error| {
            format!(
                "cannot resume from existing run {output:?} (pass --overwrite to replace it): {error}"
            )
        })?;
        validate_resume_commit(output, &run, &corpus_commit)?;
        Some(run)
    };
    let progress_output = output.to_owned();
    let progress_commit = corpus_commit.clone();
    let mut on_progress = move |record: &RunRecord| -> Result<(), String> {
        let mut record = record.clone();
        record.corpus_commit = Some(progress_commit.clone());
        let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
        write_atomic(Path::new(&progress_output), &bytes)
    };
    let mut outcome = run_e2e(
        &corpus,
        parsed.required("--data-dir")?,
        &config,
        &e2e_config,
        existing,
        &mut on_progress,
    )
    .await?;
    outcome.run.corpus_commit = Some(corpus_commit);
    if let Some(hardware) = parsed.optional("--hardware") {
        outcome.run.hardware = Some(hardware.to_owned());
    }
    let bytes = serde_json::to_vec_pretty(&outcome.run).map_err(|error| error.to_string())?;
    write_atomic(output_path, &bytes)?;
    if let Some(report_output) = parsed.optional("--report-output") {
        let bytes =
            serde_json::to_vec_pretty(&outcome.report).map_err(|error| error.to_string())?;
        write_atomic(Path::new(report_output), &bytes)?;
    }
    let rendered = if parsed.has_flag("--json") {
        serde_json::to_string_pretty(&outcome.report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| error.to_string())?
    } else {
        outcome.report.render_text()
    };
    if outcome.report.failures().is_empty() {
        Ok(rendered)
    } else {
        Err(rendered)
    }
}

fn rescore_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(args, &["--run", "--models", "--output"], &["--strict"])?;
    let run: RunRecord = read_json(parsed.required("--run")?)?;
    let config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    let (rescored, excluded) =
        rescore_with_config_strict(&run, &config, parsed.has_flag("--strict"))
            .map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&rescored).map_err(|error| error.to_string())?;
    let output = parsed.required("--output")?;
    write_atomic(Path::new(output), &bytes)?;
    let filtered = excluded.as_ref().map_or_else(String::new, filtered_line);
    Ok(format!(
        "{filtered}rescored {} item(s) with {} model(s) to {output}\n",
        rescored
            .systems
            .get("consensus")
            .map_or(0, |items| items.len()),
        rescored.models.len()
    ))
}

fn review_report_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(
        args,
        &["--corpus", "--run", "--data-dir", "--split", "--thresholds"],
        &["--json", "--strict"],
    )?;
    let mut corpus =
        Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    if let Some(data_dir) = parsed.optional("--data-dir") {
        corpus = corpus
            .resolve_references(data_dir)
            .map_err(|error| error.to_string())?;
    }
    let run: RunRecord = read_json(parsed.required("--run")?)?;
    let split = parse_split(parsed.optional("--split").unwrap_or("dev"))?;
    let thresholds = parsed
        .optional("--thresholds")
        .map(|value| {
            value
                .split(',')
                .filter(|entry| !entry.trim().is_empty())
                .map(|entry| {
                    entry
                        .trim()
                        .parse::<f64>()
                        .map_err(|error| format!("invalid threshold {entry:?}: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    if let Some(values) = &thresholds
        && (values.is_empty() || values.iter().any(|value| !(0.0..=1.0).contains(value)))
    {
        return Err("thresholds must be numbers in [0, 1]".into());
    }
    let report = crate::review::build_review_report(
        &corpus,
        &run,
        split,
        thresholds.as_deref(),
        parsed.has_flag("--strict"),
    )
    .map_err(|error| error.to_string())?;
    if parsed.flags.contains("--json") {
        serde_json::to_string_pretty(&report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| error.to_string())
    } else {
        Ok(report.render_text())
    }
}

async fn live_bench_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(
        args,
        &[
            "--audio",
            "--url",
            "--language",
            "--chunk-ms",
            "--token",
            "--output",
        ],
        &["--realtime", "--json"],
    )?;
    let audio = Path::new(parsed.required("--audio")?).to_path_buf();
    validate_audio_path(&audio)?;
    let chunk_ms = parsed
        .optional("--chunk-ms")
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|error| format!("invalid --chunk-ms: {error}"))?
        .unwrap_or(100);
    if chunk_ms < 20 {
        return Err("--chunk-ms must be at least 20".into());
    }
    let benchmark = LiveBenchmark {
        audio,
        url: parsed.required("--url")?.to_owned(),
        language: parsed.optional("--language").map(str::to_owned),
        chunk_ms,
        realtime: parsed.flags.contains("--realtime"),
        token: parsed
            .optional("--token")
            .map(str::to_owned)
            .or_else(|| std::env::var("SAP_INTERNAL_TOKEN").ok()),
    };
    let report = run_live_benchmark(&benchmark).await?;
    let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
    if let Some(output) = parsed.optional("--output") {
        write_atomic(Path::new(output), format!("{json}\n").as_bytes())?;
    }
    if !report.meets_ceiling || !report.meets_target {
        return Err(format!(
            "live latency targets not met (target {} ms, ceiling {} ms): {json}",
            report.target_ms, report.ceiling_ms
        ));
    }
    if parsed.flags.contains("--json") {
        Ok(format!("{json}\n"))
    } else {
        Ok(format!(
            "live latency: p50 {} ms, p95 {} ms, max {} ms over {} chunk(s), {} text event(s) (target {} ms, ceiling {} ms)\n",
            report.p50_ms,
            report.p95_ms,
            report.max_ms,
            report.chunks,
            report.text_events,
            report.target_ms,
            report.ceiling_ms
        ))
    }
}

fn report_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec![
        "--corpus",
        "--data-dir",
        "--run",
        "--baseline",
        "--models",
        "--split",
        "--tolerance",
    ];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(args, &value_options, &["--json", "--quick", "--strict"])?;
    let mut corpus =
        Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    if let Some(data_dir) = parsed.optional("--data-dir") {
        corpus = corpus
            .resolve_references(data_dir)
            .map_err(|error| error.to_string())?;
    }
    if let Some(item) = corpus
        .items
        .iter()
        .find(|item| item.reference.file.is_some() && !item.reference.has_inline_text())
    {
        return Err(format!(
            "item {:?} has an external reference file; pass --data-dir to load it",
            item.id
        ));
    }
    corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let mut run: RunRecord = read_json(parsed.required("--run")?)?;
    if let Some(models) = parsed.optional("--models") {
        let config = RunnerConfig::load(models).map_err(|error| error.to_string())?;
        let (rescored, _) = rescore_with_config_strict(&run, &config, parsed.has_flag("--strict"))
            .map_err(|error| error.to_string())?;
        run = rescored;
    }
    let baseline: Option<RunRecord> = parsed.optional("--baseline").map(read_json).transpose()?;
    let tolerance = parsed
        .optional("--tolerance")
        .map(str::parse::<f64>)
        .transpose()
        .map_err(|error| format!("invalid --tolerance: {error}"))?
        .unwrap_or(0.0);
    let split = parse_split(parsed.optional("--split").unwrap_or("test"))?;
    let report = report_split_strict(
        &corpus,
        &run,
        baseline.as_ref(),
        tolerance,
        split,
        parsed.has_flag("--strict"),
    )
    .map_err(|error| error.to_string())?;
    if parsed.flags.contains("--json") {
        serde_json::to_string_pretty(&report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| error.to_string())
    } else {
        Ok(report.render_text())
    }
}

fn compare_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec!["--corpus", "--data-dir", "--run", "--system", "--split"];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(args, &value_options, &["--json", "--quick", "--strict"])?;
    let run_paths = parsed.all("--run");
    if run_paths.len() < 2 {
        return Err("compare requires at least two --run files".into());
    }
    let mut corpus =
        Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    if let Some(data_dir) = parsed.optional("--data-dir") {
        corpus = corpus
            .resolve_references(data_dir)
            .map_err(|error| error.to_string())?;
    }
    corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let split = parse_split(parsed.optional("--split").unwrap_or("test"))?;
    let mut seen = BTreeMap::<String, usize>::new();
    let mut runs = Vec::new();
    for path in run_paths {
        let run: RunRecord = read_json(path)?;
        let base = Path::new(path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or(path.as_str())
            .to_owned();
        let count = seen.entry(base.clone()).or_default();
        *count += 1;
        let label = if *count == 1 {
            base
        } else {
            format!("{base}-{count}")
        };
        runs.push((label, run));
    }
    let references: Vec<(String, &RunRecord)> = runs
        .iter()
        .map(|(label, run)| (label.clone(), run))
        .collect();
    let report = compare_runs_strict(
        &corpus,
        &references,
        parsed.optional("--system"),
        0.0,
        split,
        parsed.has_flag("--strict"),
    )
    .map_err(|error| error.to_string())?;
    if parsed.has_flag("--json") {
        serde_json::to_string_pretty(&report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| error.to_string())
    } else {
        Ok(report.render_text())
    }
}

fn merge_ceiling_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec!["--corpus", "--data-dir", "--run", "--split"];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(args, &value_options, &["--json", "--quick", "--strict"])?;
    let mut corpus =
        Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    if let Some(data_dir) = parsed.optional("--data-dir") {
        corpus = corpus
            .resolve_references(data_dir)
            .map_err(|error| error.to_string())?;
    }
    if let Some(item) = corpus
        .items
        .iter()
        .find(|item| item.reference.file.is_some() && !item.reference.has_inline_text())
    {
        return Err(format!(
            "item {:?} has an external reference file; pass --data-dir to load it",
            item.id
        ));
    }
    corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let run: RunRecord = read_json(parsed.required("--run")?)?;
    let split = parse_split(parsed.optional("--split").unwrap_or("test"))?;
    let report = merge_ceiling_split_strict(&corpus, &run, split, parsed.has_flag("--strict"))
        .map_err(|error| error.to_string())?;
    if parsed.has_flag("--json") {
        serde_json::to_string_pretty(&report)
            .map(|mut text| {
                text.push('\n');
                text
            })
            .map_err(|error| error.to_string())
    } else {
        Ok(report.render_text())
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("invalid output path {path:?}"))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(file_name);
    temporary_name.push(format!(".{}.tmp", std::process::id()));
    let temporary = path.with_file_name(temporary_name);
    std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CapturedTranscript, CapturedUtterance, SystemResult};
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, RecordedUses, Reference, ReferenceFile,
        ReferenceKind, Segment, Source, Split, Tags,
    };
    use crate::runner::{ModelConfig, ModelKind, ModelSpec};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ALL_USES: [AllowedUse; 4] = [
        AllowedUse::Evaluation,
        AllowedUse::Tuning,
        AllowedUse::Training,
        AllowedUse::SpeakerIdentification,
    ];

    fn corpus() -> Corpus {
        Corpus {
            schema: 2,
            version: "v1".into(),
            sources: BTreeMap::from([(
                "test".into(),
                Source {
                    allowed_uses: ALL_USES.to_vec(),
                },
            )]),
            items: vec![Item {
                id: "one".into(),
                domain: "meetings".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                source_id: Some("test".into()),
                allowed_uses: None,
                speaker_count: None,
                tags: Tags::default(),
                audio: AudioSource {
                    path: "audio/one.wav".into(),
                    url: None,
                    sha256: "a".repeat(64),
                    variants: BTreeMap::new(),
                },
                source: None,
                license: License {
                    spdx: "LicenseRef-test".into(),
                    url: String::new(),
                    attribution: String::new(),
                },
                reference: Reference {
                    kind: ReferenceKind::HumanVerified,
                    segments: vec![Segment {
                        language: "en".into(),
                        text: "hello world".into(),
                        speaker: None,
                        start_ms: None,
                        end_ms: None,
                        words: None,
                    }],
                    file: None,
                },

                keyterms: None,
            }],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn run_record() -> RunRecord {
        RunRecord {
            corpus_version: "v1".into(),
            corpus_commit: None,
            item_ids: vec!["one".into()],
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: vec![ModelSpec {
                name: "one".into(),
                kind: ModelKind::Secondary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
                languages: None,
                manifest: None,
            }],
            allowed_uses: BTreeMap::from([(
                "one".into(),
                RecordedUses {
                    source_id: Some("test".into()),
                    allowed_uses: ALL_USES.to_vec(),
                },
            )]),
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([(
                "consensus".into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some("hello world".into()),
                        error: None,
                        chunks: Vec::new(),
                        latency_ms: None,
                        audio_ms: None,
                    },
                )]),
            )]),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),

            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        }
    }

    fn chunk(text: &str) -> CapturedTranscript {
        let words = text
            .split_whitespace()
            .enumerate()
            .map(|(index, word)| sap_domain::Word {
                id: uuid::Uuid::new_v4(),
                start_ms: index as u64 * 100,
                end_ms: (index + 1) as u64 * 100,
                text: format!(" {word}"),
                confidence: Some(1.0),
                estimated: false,
            })
            .collect();
        CapturedTranscript {
            index: 0,
            language: Some("en".into()),
            text: text.into(),
            words,
            qa_utterances: Vec::new(),
        }
    }

    fn weights_config(first: f32, second: f32) -> RunnerConfig {
        RunnerConfig {
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            models: vec![
                ModelConfig {
                    name: "one".into(),
                    kind: ModelKind::Secondary,
                    version: "1".into(),
                    url: "http://example.test".into(),
                    weight: first,
                    languages: None,
                    manifest: None,
                },
                ModelConfig {
                    name: "two".into(),
                    kind: ModelKind::Secondary,
                    version: "1".into(),
                    url: "http://example.test".into(),
                    weight: second,
                    languages: None,
                    manifest: None,
                },
            ],

            keyterms: crate::keyterms::KeytermEvaluationPolicy::default(),
        }
    }

    fn two_model_run() -> RunRecord {
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "hello".into();
        let allowed_uses = corpus.recorded_uses();
        let result = |text: &str| {
            BTreeMap::from([(
                "one".into(),
                SystemResult {
                    transcript: Some(text.into()),
                    error: None,
                    chunks: vec![chunk(text)],
                    latency_ms: None,
                    audio_ms: None,
                },
            )])
        };
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: None,
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Consensus,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: weights_config(1.0, 1.0)
                .models
                .iter()
                .map(|model| ModelSpec {
                    name: model.name.clone(),
                    kind: model.kind.clone(),
                    version: model.version.clone(),
                    url: model.url.clone(),
                    weight: model.weight,
                    languages: model.languages.clone(),
                    manifest: model.manifest.clone(),
                })
                .collect(),
            allowed_uses,
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([
                ("one".into(), result("hello")),
                ("two".into(), result("world")),
                ("consensus".into(), result("hello")),
            ]),
            e2e_failed_items: BTreeSet::new(),
            diarization: BTreeMap::new(),

            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),

            e2e_failed_conditions: BTreeMap::new(),
        }
    }

    fn tuning_corpus_with_eval_only_item() -> Corpus {
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "hello".into();
        corpus.sources.insert(
            "eval_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Evaluation],
            },
        );
        let mut second = corpus.items[0].clone();
        second.id = "two".into();
        second.session = "s2".into();
        second.audio.path = "audio/two.wav".into();
        second.source_id = Some("eval_only".into());
        corpus.items.push(second);
        corpus
    }

    fn two_item_run() -> RunRecord {
        let mut run = two_model_run();
        run.allowed_uses.insert(
            "two".into(),
            RecordedUses {
                source_id: Some("eval_only".into()),
                allowed_uses: vec![AllowedUse::Evaluation],
            },
        );
        for items in run.systems.values_mut() {
            let result = items["one"].clone();
            items.insert("two".into(), result);
        }
        run
    }

    fn review_run(corpus: &Corpus) -> RunRecord {
        let allowed_uses = corpus.recorded_uses();
        let systems = corpus
            .items
            .iter()
            .map(|item| {
                (
                    item.id.clone(),
                    SystemResult {
                        transcript: Some("hello world".into()),
                        error: None,
                        chunks: vec![CapturedTranscript {
                            index: 0,
                            language: Some("en".into()),
                            text: "hello world".into(),
                            words: Vec::new(),
                            qa_utterances: vec![CapturedUtterance {
                                text: "hello world".into(),
                                agreement_score: None,
                                confidence_score: Some(0.9),
                                flagged_for_review: false,
                                flag_reasons: Vec::new(),
                                language: Some("en".into()),
                            }],
                        }],
                        latency_ms: None,
                        audio_ms: None,
                    },
                )
            })
            .collect();
        RunRecord {
            corpus_version: corpus.version.clone(),
            corpus_commit: None,
            item_ids: corpus.items.iter().map(|item| item.id.clone()).collect(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            stage: ModelStage::Asr,
            mode: EvaluationMode::Single,
            language_mode: LanguageMode::Given,
            hardware: None,
            peak_gpu_memory_mb: None,
            models: Vec::new(),
            allowed_uses,
            excluded_by_allowed_uses: Vec::new(),
            systems: BTreeMap::from([("qwen3".into(), systems)]),
            e2e_failed_items: BTreeSet::new(),
            e2e_failed_conditions: BTreeMap::new(),
            diarization: BTreeMap::new(),
            keyterm_policy: crate::keyterms::KeytermEvaluationPolicy::default(),
            keyterm_results: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn review_report_cli_rejects_unresolved_external_reference() {
        let directory = tempfile::tempdir().unwrap();
        let mut corpus = corpus();
        corpus.items[0].split = Split::Dev;
        corpus.items[0].reference.segments.clear();
        corpus.items[0].reference.file = Some(ReferenceFile {
            path: "references/one.json".into(),
            url: None,
            sha256: "b".repeat(64),
        });
        let run = review_run(&corpus);
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&run).unwrap()).unwrap();
        let error = execute(&[
            "review-report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--split".into(),
            "dev".into(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("--data-dir"), "{error}");
    }

    #[tokio::test]
    async fn review_report_cli_enforces_strict_and_reports_exclusions() {
        let directory = tempfile::tempdir().unwrap();
        let mut corpus = tuning_corpus_with_eval_only_item();
        for item in &mut corpus.items {
            item.split = Split::Dev;
        }
        let run = review_run(&corpus);
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&run).unwrap()).unwrap();

        let base = [
            "review-report".to_owned(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--split".into(),
            "dev".into(),
            "--thresholds".into(),
            "0.5,0.7".into(),
        ];
        let mut strict = base.to_vec();
        strict.push("--strict".into());
        let error = execute(&strict).await.unwrap_err();
        assert!(error.contains("strict allowed-use check failed"), "{error}");

        let rendered = execute(&base).await.unwrap();
        assert!(rendered.contains("Filtered data:"), "{rendered}");
        assert!(rendered.contains("threshold"), "{rendered}");
    }

    #[tokio::test]
    async fn run_command_filters_evaluation_uses_and_supports_strict() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let models_path = directory.path().join("models.json");
        let output_path = directory.path().join("run.json");
        std::fs::create_dir_all(directory.path().join("audio")).unwrap();
        write_audio(&directory.path().join("audio/one.wav"));
        let mut corpus = corpus();
        corpus.sources.insert(
            "tuning_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Tuning],
            },
        );
        let mut second = corpus.items[0].clone();
        second.id = "two".into();
        second.session = "s2".into();
        second.audio.path = "audio/two.wav".into();
        second.source_id = Some("tuning_only".into());
        corpus.items.push(second);
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world",
                "tokens": [],
                "language": "en"
            })))
            .expect(1)
            .mount(&server)
            .await;
        std::fs::write(
            &models_path,
            serde_json::to_vec(&models_file(&server.uri(), "onnx_asr")).unwrap(),
        )
        .unwrap();
        let args = vec![
            "run".to_owned(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--data-dir".into(),
            directory.path().display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
            "--model".into(),
            "only".into(),
            "--hardware".into(),
            "test-fixture-hardware".into(),
        ];
        let message = execute(&args).await.unwrap();
        assert!(message.contains("Filtered data:"));
        assert!(message.contains("evaluation"));
        assert!(message.contains("tuning_only=1"));
        let record: RunRecord =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(
            record.systems["only"].keys().collect::<Vec<_>>(),
            vec!["one"]
        );
        assert_eq!(record.hardware.as_deref(), Some("test-fixture-hardware"));
        assert!(record.allowed_uses.contains_key("one"));
        assert!(!record.allowed_uses.contains_key("two"));
        assert_eq!(
            record.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Evaluation,
                items: 1,
                sources: BTreeMap::from([("tuning_only".into(), 1)]),
            }]
        );

        let mut strict_args = args.clone();
        strict_args.push("--strict".into());
        let error = execute(&strict_args).await.unwrap_err();
        assert!(error.contains("strict"));
        assert!(error.contains("tuning_only"));

        let mut only_disallowed = corpus;
        only_disallowed.items.retain(|item| item.id == "two");
        std::fs::write(&corpus_path, serde_json::to_vec(&only_disallowed).unwrap()).unwrap();
        let error = execute(&args).await.unwrap_err();
        assert!(error.contains("no items remain allowed for evaluation"));
        assert!(error.contains("tuning_only"));
    }

    #[tokio::test]
    async fn rescore_and_report_models_filter_tuning_uses() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        let models_path = directory.path().join("models.json");
        let output_path = directory.path().join("runs/rescored.json");
        let corpus = tuning_corpus_with_eval_only_item();
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&two_item_run()).unwrap()).unwrap();
        std::fs::write(
            &models_path,
            serde_json::to_vec(&weights_config(1.0, 2.0)).unwrap(),
        )
        .unwrap();

        let message = execute(&[
            "rescore".into(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(message.contains("Filtered data:"));
        assert!(message.contains("tuning"));
        assert!(message.contains("eval_only=1"));
        let rescored: RunRecord =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(
            rescored.systems["consensus"].keys().collect::<Vec<_>>(),
            vec!["one"]
        );
        assert!(rescored.allowed_uses.contains_key("one"));
        assert!(!rescored.allowed_uses.contains_key("two"));
        assert_eq!(
            rescored.excluded_by_allowed_uses,
            vec![ExcludedItems {
                purpose: AllowedUse::Tuning,
                items: 1,
                sources: BTreeMap::from([("eval_only".into(), 1)]),
            }]
        );

        let error = execute(&[
            "rescore".into(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
            "--strict".into(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("strict"));
        assert!(error.contains("eval_only"));

        let mut missing_uses = two_item_run();
        missing_uses.allowed_uses.clear();
        std::fs::write(&run_path, serde_json::to_vec(&missing_uses).unwrap()).unwrap();
        let error = execute(&[
            "rescore".into(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("no items remain allowed for tuning"));

        std::fs::write(&run_path, serde_json::to_vec(&two_item_run()).unwrap()).unwrap();
        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("Filtered data:"));
        assert!(rendered.contains("tuning"));
        assert!(rendered.contains("eval_only=1"));
        let json = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--json".into(),
        ])
        .await
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["excluded_by_allowed_uses"][0]["purpose"], "tuning");
        assert_eq!(value["excluded_by_allowed_uses"][0]["items"], 1);
        assert_eq!(
            value["excluded_by_allowed_uses"][0]["sources"]["eval_only"],
            1
        );
        assert_eq!(value["systems"][1]["groups"][0]["sessions"], 1);
        assert_eq!(value["systems"][1]["missing_items"], 0);

        let error = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--strict".into(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("strict"));
        assert!(error.contains("eval_only"));

        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            output_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("Filtered data:"));
        assert!(rendered.contains("eval_only=1"));

        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            output_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("Filtered data:"));
        assert!(rendered.contains("tuning"));
        assert!(rendered.contains("eval_only=1"));
        let json = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            output_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--json".into(),
        ])
        .await
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["excluded_by_allowed_uses"][0]["purpose"], "tuning");
        assert_eq!(value["excluded_by_allowed_uses"][0]["items"], 1);
        assert!(
            value["systems"]
                .as_array()
                .unwrap()
                .iter()
                .all(|system| system["missing_items"] == 0)
        );
    }

    #[tokio::test]
    async fn validate_and_report_commands_work_end_to_end() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus()).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&run_record()).unwrap()).unwrap();

        let validated = execute(&[
            "validate".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(validated.contains("1 item(s)"));

        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("meetings/en: 0.00%"));
    }

    #[tokio::test]
    async fn unknown_options_are_rejected() {
        assert!(
            execute(&["validate".into(), "--nope".into()])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn filters_and_quick_subset_select_corpus_items() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        let mut corpus = corpus();
        corpus.subsets.insert("quick".into(), vec!["one".into()]);
        corpus.items[0].speaker_count = Some(1);
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&run_record()).unwrap()).unwrap();

        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--quick".into(),
            "--language".into(),
            "en".into(),
            "--speaker-count".into(),
            "1".into(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("meetings/en: 0.00%"));

        assert!(
            execute(&[
                "report".into(),
                "--corpus".into(),
                corpus_path.display().to_string(),
                "--run".into(),
                run_path.display().to_string(),
                "--subset".into(),
                "missing".into(),
            ])
            .await
            .is_err()
        );
        assert!(
            execute(&[
                "validate".into(),
                "--corpus".into(),
                corpus_path.display().to_string(),
                "--quick".into(),
            ])
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn report_rejects_external_references_without_data_dir() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        let mut external = corpus();
        external.items[0].reference.segments.clear();
        external.items[0].reference.file = Some(crate::manifest::ReferenceFile {
            path: "references/one.json".into(),
            url: None,
            sha256: "a".repeat(64),
        });
        std::fs::write(&corpus_path, serde_json::to_vec(&external).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&run_record()).unwrap()).unwrap();

        let error = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("--data-dir"), "{error}");
    }

    #[tokio::test]
    async fn rescore_and_report_apply_changed_weights_from_saved_run() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        let models_path = directory.path().join("models.json");
        let output_path = directory.path().join("runs/nested/rescored.json");
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "hello".into();
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        std::fs::write(&run_path, serde_json::to_vec(&two_model_run()).unwrap()).unwrap();
        std::fs::write(
            &models_path,
            serde_json::to_vec(&weights_config(1.0, 2.0)).unwrap(),
        )
        .unwrap();

        execute(&[
            "rescore".into(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
        ])
        .await
        .unwrap();
        let rescored: RunRecord =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(
            rescored.systems["consensus"]["one"].transcript.as_deref(),
            Some("world")
        );
        let qa = &rescored.systems["consensus"]["one"].chunks[0].qa_utterances;
        assert_eq!(qa.len(), 1);
        assert!(qa[0].agreement_score.is_some());

        let rendered = execute(&[
            "report".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("meetings/en: 100.00%"));
    }

    fn write_audio(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for index in 0..32_000 {
            let t = (index % 16_000) as f32 / 16_000.0;
            let envelope = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
            let tone = 0.7 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
            let sample = (tone * envelope * 0.6).clamp(-1.0, 1.0) * f32::from(i16::MAX);
            writer.write_sample(sample as i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn models_file(url: &str, kind: &str) -> serde_json::Value {
        serde_json::json!({
            "models": [
                {
                    "name": "only",
                    "kind": kind,
                    "version": "test-1",
                    "url": url,
                    "weight": 1.0
                },
                {
                    "name": "unused",
                    "kind": "onnx_asr",
                    "version": "test-1",
                    "url": "http://127.0.0.1:1",
                    "weight": 1.0
                }
            ]
        })
    }

    #[tokio::test]
    async fn run_command_selects_one_model_auto_detects_and_resumes() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let models_path = directory.path().join("models.json");
        let output_path = directory.path().join("run.json");
        std::fs::create_dir_all(directory.path().join("audio")).unwrap();
        write_audio(&directory.path().join("audio/one.wav"));
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus()).unwrap()).unwrap();

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/asr"))
            .and(header("X-Language", "auto"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "text": "hello world",
                "tokens": [],
                "language": "fr"
            })))
            .expect(1)
            .mount(&server)
            .await;
        std::fs::write(
            &models_path,
            serde_json::to_vec(&models_file(&server.uri(), "onnx_asr")).unwrap(),
        )
        .unwrap();

        let args = vec![
            "run".to_owned(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--data-dir".into(),
            directory.path().display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
            "--model".into(),
            "only".into(),
            "--language-mode".into(),
            "auto".into(),
        ];
        let message = execute(&args).await.unwrap();
        assert!(message.contains("1 system(s)"));
        let record: RunRecord =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(record.mode, EvaluationMode::Single);
        assert_eq!(record.language_mode, LanguageMode::Auto);
        assert_eq!(
            record.systems.keys().cloned().collect::<Vec<_>>(),
            vec!["only".to_string()]
        );
        assert!(record.corpus_commit.is_some());
        let result = &record.systems["only"]["one"];
        assert_eq!(result.transcript.as_deref(), Some("hello world"));
        assert_eq!(result.detected_language(), Some("fr"));
        assert!(result.latency_ms.is_some());
        assert_eq!(result.audio_ms, Some(2_000));

        execute(&args).await.unwrap();

        std::fs::write(&corpus_path, serde_json::to_vec_pretty(&corpus()).unwrap()).unwrap();
        let mismatch = execute(&args).await.unwrap_err();
        assert!(mismatch.contains("corpus manifest is now"), "{mismatch}");

        let mut legacy: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("corpus_commit");
        std::fs::write(&output_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let missing = execute(&args).await.unwrap_err();
        assert!(missing.contains("no recorded corpus commit"), "{missing}");
        server.verify().await;
    }

    #[tokio::test]
    async fn run_command_supports_diarization_alone() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let models_path = directory.path().join("models.json");
        let output_path = directory.path().join("run.json");
        std::fs::create_dir_all(directory.path().join("audio")).unwrap();
        write_audio(&directory.path().join("audio/one.wav"));
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus()).unwrap()).unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/diarize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "turns": [{"start": 0.0, "end": 1.0, "speaker": "speaker_00"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        std::fs::write(
            &models_path,
            serde_json::to_vec(&models_file(&server.uri(), "onnx_diarization")).unwrap(),
        )
        .unwrap();
        execute(&[
            "run".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--data-dir".into(),
            directory.path().display().to_string(),
            "--models".into(),
            models_path.display().to_string(),
            "--output".into(),
            output_path.display().to_string(),
            "--model".into(),
            "only".into(),
            "--task".into(),
            "diarization".into(),
        ])
        .await
        .unwrap();
        let record: RunRecord =
            serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
        assert_eq!(record.stage, ModelStage::Diarization);
        assert_eq!(record.diarization["only"]["one"].turns.len(), 1);
        server.verify().await;
    }

    #[tokio::test]
    async fn compare_command_filters_evaluation_uses_and_supports_strict() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let first_path = directory.path().join("first.json");
        let second_path = directory.path().join("second.json");
        let mut corpus = corpus();
        corpus.sources.insert(
            "tuning_only".into(),
            Source {
                allowed_uses: vec![AllowedUse::Tuning],
            },
        );
        let mut second = corpus.items[0].clone();
        second.id = "two".into();
        second.session = "s2".into();
        second.audio.path = "audio/two.wav".into();
        second.source_id = Some("tuning_only".into());
        corpus.items.push(second);
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        let run = run_record();
        std::fs::write(&first_path, serde_json::to_vec(&run).unwrap()).unwrap();
        std::fs::write(&second_path, serde_json::to_vec(&run).unwrap()).unwrap();

        let rendered = execute(&[
            "compare".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            first_path.display().to_string(),
            "--run".into(),
            second_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("Filtered data:"));
        assert!(rendered.contains("evaluation"));
        assert!(rendered.contains("tuning_only=1"));

        let error = execute(&[
            "compare".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            first_path.display().to_string(),
            "--run".into(),
            second_path.display().to_string(),
            "--strict".into(),
        ])
        .await
        .unwrap_err();
        assert!(error.contains("strict"));
        assert!(error.contains("tuning_only"));
    }

    #[tokio::test]
    async fn compare_command_prints_and_serializes_side_by_side_runs() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let first_path = directory.path().join("first.json");
        let second_path = directory.path().join("second.json");
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus()).unwrap()).unwrap();
        let first = run_record();
        let mut second = run_record();
        second
            .systems
            .get_mut("consensus")
            .unwrap()
            .get_mut("one")
            .unwrap()
            .transcript = Some("hello".into());
        std::fs::write(&first_path, serde_json::to_vec(&first).unwrap()).unwrap();
        std::fs::write(&second_path, serde_json::to_vec(&second).unwrap()).unwrap();

        let rendered = execute(&[
            "compare".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            first_path.display().to_string(),
            "--run".into(),
            second_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("first (consensus)"));
        assert!(rendered.contains("second (consensus)"));
        assert!(rendered.contains("meetings/en"));

        let json = execute(&[
            "compare".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            first_path.display().to_string(),
            "--run".into(),
            second_path.display().to_string(),
            "--json".into(),
        ])
        .await
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["groups"][0]["domain"], "meetings");
        assert_eq!(value["groups"][0]["runs"][0]["wer"], 0.0);
        assert_eq!(value["groups"][0]["runs"][1]["wer"], 0.5);

        assert!(
            execute(&[
                "compare".into(),
                "--corpus".into(),
                corpus_path.display().to_string(),
                "--run".into(),
                first_path.display().to_string(),
            ])
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn merge_ceiling_command_serializes_oracle_and_labels_test_diagnostic() {
        let directory = tempfile::tempdir().unwrap();
        let corpus_path = directory.path().join("corpus.json");
        let run_path = directory.path().join("run.json");
        let corpus = corpus();
        std::fs::write(&corpus_path, serde_json::to_vec(&corpus).unwrap()).unwrap();
        let mut run = run_record();
        run.models.push(ModelSpec {
            name: "two".into(),
            kind: ModelKind::Secondary,
            version: "1".into(),
            url: "http://example.test".into(),
            weight: 1.0,
            languages: None,
            manifest: None,
        });
        run.systems.clear();
        let item_results = |text: &str| {
            BTreeMap::from([(
                "one".into(),
                SystemResult {
                    transcript: Some(text.into()),
                    error: None,
                    chunks: Vec::new(),
                    latency_ms: None,
                    audio_ms: None,
                },
            )])
        };
        run.systems.insert("one".into(), item_results("hello word"));
        run.systems
            .insert("two".into(), item_results("yellow world"));
        std::fs::write(&run_path, serde_json::to_vec(&run).unwrap()).unwrap();

        let json = execute(&[
            "merge-ceiling".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
            "--json".into(),
        ])
        .await
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["tuning_eligible"], false);
        assert_eq!(value["languages"][0]["decision"], "diagnostic_only");
        assert_eq!(
            value["languages"][0]["systems"][2]["name"],
            "oracle:one+two"
        );
        assert_eq!(value["languages"][0]["systems"][2]["wer"], 0.0);

        let rendered = execute(&[
            "merge-ceiling".into(),
            "--corpus".into(),
            corpus_path.display().to_string(),
            "--run".into(),
            run_path.display().to_string(),
        ])
        .await
        .unwrap();
        assert!(rendered.contains("oracle:one+two"));
        assert!(rendered.contains("diagnostic_only"));
        assert!(rendered.contains("error reduction 100.00%"));
    }
}
