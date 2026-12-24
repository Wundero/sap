//! Command-line command execution.

use std::collections::{BTreeMap, BTreeSet};

use crate::fetch::fetch_corpus;
use crate::manifest::{Corpus, Split};
use crate::report::report_split;
use crate::runner::{RunRecord, RunnerConfig, run_corpus};

const USAGE: &str = "\
Usage:
  sap-asr-eval validate --corpus <manifest.json>
  sap-asr-eval fetch    --corpus <manifest.json> --data-dir <directory>
  sap-asr-eval run      --corpus <manifest.json> --data-dir <directory> \
--models <models.json> --output <run.json>
  sap-asr-eval report   --corpus <manifest.json> --run <run.json> \
[--baseline <run.json>] [--split test|dev|all] [--tolerance <fraction>] [--json]";

/// Runs one CLI command and returns text to print on success.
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

async fn run_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(
        args,
        &["--corpus", "--data-dir", "--models", "--output"],
        &[],
    )?;
    let corpus = Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    let config =
        RunnerConfig::load(parsed.required("--models")?).map_err(|error| error.to_string())?;
    let record = run_corpus(&corpus, parsed.required("--data-dir")?, &config)
        .await
        .map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
    std::fs::write(parsed.required("--output")?, bytes).map_err(|error| error.to_string())?;
    Ok(format!(
        "wrote {} item(s) for {} system(s) to {}\n",
        corpus.items.len(),
        record.systems.len(),
        parsed.required("--output")?
    ))
}

fn report_command(args: &[String]) -> Result<String, String> {
    let parsed = parse(
        args,
        &["--corpus", "--run", "--baseline", "--split", "--tolerance"],
        &["--json"],
    )?;
    let corpus = Corpus::load(parsed.required("--corpus")?).map_err(|error| error.to_string())?;
    let run: RunRecord = read_json(parsed.required("--run")?)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::SystemResult;
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split,
    };
    use crate::runner::{ModelKind, ModelSpec};

    fn corpus() -> Corpus {
        Corpus {
            schema: 1,
            version: "v1".into(),
            items: vec![Item {
                id: "one".into(),
                domain: "meetings".into(),
                session: "s1".into(),
                split: Split::Test,
                access: Access::Restricted,
                origin: Origin::Natural,
                audio: AudioSource {
                    path: "audio/one.wav".into(),
                    url: None,
                    sha256: "a".repeat(64),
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
                    }],
                },
            }],
            coverage: None,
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
                    },
                )]),
            )]),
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
}
