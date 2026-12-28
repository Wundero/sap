//! Command-line command execution.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::fetch::fetch_corpus;
use crate::live::{LiveBenchmark, run_live_benchmark, validate_audio_path};
use crate::manifest::{Corpus, ItemFilter, Split};
use crate::report::report_split;
use crate::runner::{RunRecord, RunnerConfig, rescore_with_config, run_corpus};

const USAGE: &str = "\
Usage:
  sap-asr-eval validate --corpus <manifest.json>
  sap-asr-eval fetch    --corpus <manifest.json> --data-dir <directory>
  sap-asr-eval run      --corpus <manifest.json> --data-dir <directory> \
--models <models.json> --output <run.json> [filters]
  sap-asr-eval report   --corpus <manifest.json> --run <run.json> \
[--data-dir <directory>] [--baseline <run.json>] [--models <models.json>] \
[--split test|dev|all] [--tolerance <fraction>] [--json] [filters]
  sap-asr-eval rescore  --run <run.json> --models <models.json> --output <run.json>
  sap-asr-eval live-bench --audio <file.wav> --url <ws://model/stream> \
[--language <code>] [--chunk-ms <ms>] [--token <token>] [--realtime] \
[--output <report.json>] [--json]
Filters:
  --language <tag> --length <label> --speaker-count <n> --noise <label>
  --format <label> --subset <name> --quick";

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
        "report" => report_command(rest),
        "rescore" => rescore_command(rest),
        "live-bench" => live_bench_command(rest).await,
        "help" | "--help" | "-h" => Ok(USAGE.into()),
        other => Err(format!("unknown command {other:?}\n{USAGE}")),
    }
}

#[derive(Debug, Default)]
struct Parsed {
    values: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

impl Parsed {
    fn required(&self, name: &str) -> Result<&str, String> {
        self.values
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("missing required option {name}"))
    }

    fn optional(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }
}

fn parse(args: &[String], value_options: &[&str], flag_options: &[&str]) -> Result<Parsed, String> {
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
            parsed.values.insert(argument.clone(), value.clone());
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

const FILTER_VALUE_OPTIONS: &[&str] = &[
    "--language",
    "--length",
    "--speaker-count",
    "--noise",
    "--format",
    "--subset",
];

fn parse_filter(parsed: &Parsed) -> Result<ItemFilter, String> {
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

async fn run_command(args: &[String]) -> Result<String, String> {
    let mut value_options = vec!["--corpus", "--data-dir", "--models", "--output"];
    value_options.extend_from_slice(FILTER_VALUE_OPTIONS);
    let parsed = parse(args, &value_options, &["--quick"])?;
    let corpus = Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    let corpus = corpus
        .filtered(&parse_filter(&parsed)?)
        .map_err(|error| error.to_string())?;
    let config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    let record = run_corpus(&corpus, parsed.required("--data-dir")?, &config)
        .await
        .map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
    write_atomic(Path::new(parsed.required("--output")?), &bytes)?;
    Ok(format!(
        "wrote {} item(s) for {} system(s) to {}\n",
        corpus.items.len(),
        record.systems.len(),
        parsed.required("--output")?
    ))
}

fn rescore_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(args, &["--run", "--models", "--output"], &[])?;
    let run: RunRecord = read_json(parsed.required("--run")?)?;
    let config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    let rescored = rescore_with_config(&run, &config).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&rescored).map_err(|error| error.to_string())?;
    let output = parsed.required("--output")?;
    write_atomic(Path::new(output), &bytes)?;
    Ok(format!(
        "rescored {} item(s) with {} model(s) to {output}\n",
        rescored
            .systems
            .get("consensus")
            .map_or(0, |items| items.len()),
        rescored.models.len()
    ))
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
    let parsed = parse(args, &value_options, &["--json", "--quick"])?;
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
        run = rescore_with_config(&run, &config).map_err(|error| error.to_string())?;
    }
    let baseline = parsed.optional("--baseline").map(read_json).transpose()?;
    let tolerance = parsed
        .optional("--tolerance")
        .map(str::parse::<f64>)
        .transpose()
        .map_err(|error| format!("invalid --tolerance: {error}"))?
        .unwrap_or(0.0);
    let split = match parsed.optional("--split").unwrap_or("test") {
        "dev" => Some(Split::Dev),
        "test" => Some(Split::Test),
        "all" => None,
        other => {
            return Err(format!(
                "invalid --split {other:?}; expected test, dev, or all"
            ));
        }
    };
    let report = report_split(&corpus, &run, baseline.as_ref(), tolerance, split)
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

fn read_json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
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
    use crate::capture::{CapturedTranscript, SystemResult};
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split, Tags,
    };
    use crate::runner::{ModelConfig, ModelKind, ModelSpec};

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            sources: BTreeMap::new(),
            items: vec![Item {
                id: "one".into(),
                domain: "meetings".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                source_id: None,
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
            }],
            coverage: None,
            subsets: BTreeMap::new(),
        }
    }

    fn run_record() -> RunRecord {
        RunRecord {
            corpus_version: "v1".into(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            models: vec![ModelSpec {
                name: "one".into(),
                kind: ModelKind::Secondary,
                version: "1".into(),
                url: "http://example.test".into(),
                weight: 1.0,
            }],
            systems: BTreeMap::from([(
                "consensus".into(),
                BTreeMap::from([(
                    "one".into(),
                    SystemResult {
                        transcript: Some("hello world".into()),
                        error: None,
                        chunks: Vec::new(),
                    },
                )]),
            )]),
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
        }
    }

    fn weights_config(first: f32, second: f32) -> RunnerConfig {
        RunnerConfig {
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            models: vec![
                ModelConfig {
                    name: "one".into(),
                    kind: ModelKind::Secondary,
                    version: "1".into(),
                    url: "http://example.test".into(),
                    weight: first,
                },
                ModelConfig {
                    name: "two".into(),
                    kind: ModelKind::Secondary,
                    version: "1".into(),
                    url: "http://example.test".into(),
                    weight: second,
                },
            ],
        }
    }

    fn two_model_run() -> RunRecord {
        let mut corpus = corpus();
        corpus.items[0].reference.segments[0].text = "hello".into();
        let result = |text: &str| {
            BTreeMap::from([(
                "one".into(),
                SystemResult {
                    transcript: Some(text.into()),
                    error: None,
                    chunks: vec![chunk(text)],
                },
            )])
        };
        RunRecord {
            corpus_version: corpus.version.clone(),
            window_ms: 30_000,
            settings: serde_json::Value::Null,
            models: weights_config(1.0, 1.0)
                .models
                .iter()
                .map(|model| ModelSpec {
                    name: model.name.clone(),
                    kind: model.kind,
                    version: model.version.clone(),
                    url: model.url.clone(),
                    weight: model.weight,
                })
                .collect(),
            systems: BTreeMap::from([
                ("one".into(), result("hello")),
                ("two".into(), result("world")),
                ("consensus".into(), result("hello")),
            ]),
        }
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
}
