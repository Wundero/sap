//! `sap gpu-bench`: throughput benchmark for the recording pipeline on one machine.
//!
//! Runs the same supervised GPU child, segment batching, and diarization client as the
//! worker role, but reads local files and needs no Postgres or object store. That keeps a
//! rented GPU busy with inference instead of platform setup.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use sap_gpu_worker::GpuBackendFactory;
use sap_processing::diarization::{BackendDiarizer, HttpDiarizationBackend};
use sap_processing::{
    AudioInput, BackendFactory, BackendOptions, BatchConfig, ChunkedTranscriber, Diarizer,
    HttpDiarizer, ModelBinding, ModelManifest, ProcessingPipeline, TranscribePolicy, Transcriber,
    decode_pcm16k, pcm16k_to_wav,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::GpuWorkerConfig;

/// Command-line help for `sap gpu-bench`.
pub const USAGE: &str = "\
usage: sap gpu-bench --manifest <model.toml> --weights <model.gguf> --audio <file> [--audio <file> ...]
  --stages <list>             comma-separated asr, diarization, pipeline
                              (default: asr, plus the others with --diarization-url)
  --diarization-url <url>     diarization service to time and to use in the pipeline
  --repeat <n>                timed runs per stage (default 3)
  --concurrency <n>           recordings processed at once (default 4)
  --batch-size <n>            clips per GPU batch (default 4)
  --parallel-segments <n>     segments in flight per recording (default 8)
  --window-ms <n>             longest segment sent to the model (default 30000)
  --language <code>           language hint (default: detect)
  --backend <name>            transcribe-cpp backend: cuda, cpu, auto, ... (default cuda)
  --price-per-hour <usd>      adds the machine cost per audio hour
  --hardware <text>           hardware description saved with the results
  --output <file>             write the JSON report here as well as a summary to stdout
";

type BenchError = Box<dyn std::error::Error + Send + Sync>;

/// Part of the recording pipeline to time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BenchStage {
    /// Speech recognition alone.
    Asr,
    /// Diarization alone.
    Diarization,
    /// Recognition followed by diarization, as the worker runs them.
    Pipeline,
}

impl BenchStage {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "asr" => Ok(Self::Asr),
            "diarization" => Ok(Self::Diarization),
            "pipeline" => Ok(Self::Pipeline),
            other => Err(format!(
                "unknown stage '{other}'; expected asr, diarization, or pipeline"
            )),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::Diarization => "diarization",
            Self::Pipeline => "pipeline",
        }
    }
}

/// Parsed `sap gpu-bench` options.
#[derive(Debug, Clone)]
pub struct BenchOptions {
    /// Model manifest describing and pinning the weights.
    pub manifest: PathBuf,
    /// Local GGUF file matching the manifest checksum.
    pub weights: PathBuf,
    /// Recordings to process in every run.
    pub audio: Vec<PathBuf>,
    /// Stages to time, in order.
    pub stages: Vec<BenchStage>,
    /// Diarization service URL.
    pub diarization_url: Option<String>,
    /// Timed runs per stage.
    pub repeat: usize,
    /// Recordings processed at once.
    pub concurrency: usize,
    /// Segment batching settings.
    pub batch: BatchConfig,
    /// Longest segment sent to the model.
    pub window_ms: u64,
    /// Language hint.
    pub language: Option<String>,
    /// `transcribe-cpp` backend name.
    pub backend: String,
    /// Machine price in USD per hour.
    pub price_per_hour: Option<f64>,
    /// Hardware description saved with the results.
    pub hardware: Option<String>,
    /// JSON report destination.
    pub output: Option<PathBuf>,
}

impl BenchOptions {
    /// Parses command-line arguments that follow `sap gpu-bench`.
    ///
    /// # Errors
    ///
    /// Returns a message when a required option is missing or a value is invalid.
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let parsed = sap_asr_eval::cli::parse(
            args,
            &[
                "--manifest",
                "--weights",
                "--audio",
                "--stages",
                "--diarization-url",
                "--repeat",
                "--concurrency",
                "--batch-size",
                "--parallel-segments",
                "--window-ms",
                "--language",
                "--backend",
                "--price-per-hour",
                "--hardware",
                "--output",
            ],
            &[],
        )?;
        let count = |name: &str, default: usize| -> Result<usize, String> {
            match parsed.optional(name) {
                None => Ok(default),
                Some(value) => value
                    .parse()
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or_else(|| format!("{name} must be a whole number of at least 1")),
            }
        };
        let audio: Vec<PathBuf> = parsed.all("--audio").iter().map(PathBuf::from).collect();
        if audio.is_empty() {
            return Err("--audio is required".into());
        }
        let diarization_url = parsed.optional("--diarization-url").map(str::to_owned);
        let stages = match parsed.optional("--stages") {
            Some(list) => list
                .split(',')
                .map(BenchStage::parse)
                .collect::<Result<Vec<_>, _>>()?,
            None if diarization_url.is_some() => vec![
                BenchStage::Asr,
                BenchStage::Diarization,
                BenchStage::Pipeline,
            ],
            None => vec![BenchStage::Asr],
        };
        if diarization_url.is_none() && stages.iter().any(|stage| *stage != BenchStage::Asr) {
            return Err("the diarization and pipeline stages need --diarization-url".into());
        }
        let price_per_hour = parsed
            .optional("--price-per-hour")
            .map(|value| {
                value
                    .parse::<f64>()
                    .ok()
                    .filter(|price| price.is_finite() && *price >= 0.0)
                    .ok_or_else(|| "--price-per-hour must be a non-negative number".to_owned())
            })
            .transpose()?;
        let defaults = BatchConfig::default();
        Ok(Self {
            manifest: parsed.required("--manifest")?.into(),
            weights: parsed.required("--weights")?.into(),
            audio,
            stages,
            diarization_url,
            repeat: count("--repeat", 3)?,
            concurrency: count("--concurrency", 4)?,
            batch: BatchConfig {
                batch_size: count("--batch-size", defaults.batch_size)?,
                max_parallel_segments: count(
                    "--parallel-segments",
                    defaults.max_parallel_segments,
                )?,
                ..defaults
            },
            window_ms: u64::try_from(count("--window-ms", 30_000)?).unwrap_or(30_000),
            language: parsed.optional("--language").map(str::to_owned),
            backend: parsed.optional("--backend").unwrap_or("cuda").to_owned(),
            price_per_hour,
            hardware: parsed.optional("--hardware").map(str::to_owned),
            output: parsed.optional("--output").map(PathBuf::from),
        })
    }
}

/// One recording, decoded once so that runs time inference and not file decoding.
#[derive(Debug, Clone)]
pub struct Recording {
    name: String,
    wav: Arc<Vec<u8>>,
    seconds: f64,
}

impl Recording {
    /// Creates a recording from 16 kHz mono samples.
    ///
    /// # Errors
    ///
    /// Returns an error when the samples cannot be encoded as WAV.
    #[allow(clippy::cast_precision_loss)]
    pub fn from_pcm(name: impl Into<String>, pcm: &[i16]) -> Result<Self, BenchError> {
        Ok(Self {
            name: name.into(),
            wav: Arc::new(pcm16k_to_wav(pcm)?),
            seconds: pcm.len() as f64 / 16_000.0,
        })
    }

    async fn load(path: &Path) -> Result<Self, BenchError> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let pcm = decode_pcm16k(&bytes, "application/octet-stream")
            .await
            .map_err(|error| format!("cannot decode {}: {error}", path.display()))?;
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        Self::from_pcm(name, &pcm)
    }
}

/// Result of processing one recording once.
#[derive(Debug, Clone, Serialize)]
pub struct RecordingResult {
    /// Recording file name.
    pub name: String,
    /// Recording length in seconds.
    pub audio_seconds: f64,
    /// Time from start of processing to result.
    pub seconds: f64,
    /// Words transcribed, or zero for diarization alone.
    pub words: usize,
    /// Distinct speakers found.
    pub speakers: usize,
    /// Warnings reported by the pipeline.
    pub warnings: Vec<String>,
}

/// One timed pass over every recording.
#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    /// Wall-clock time for the whole pass.
    pub wall_seconds: f64,
    /// Audio seconds processed per wall-clock second.
    pub rtfx: f64,
    /// Per-recording results.
    pub recordings: Vec<RecordingResult>,
}

/// Every timed pass for one stage.
#[derive(Debug, Clone, Serialize)]
pub struct StageReport {
    /// Stage that was timed.
    pub stage: BenchStage,
    /// Median speed over the runs, as a multiple of real time.
    pub median_rtfx: f64,
    /// Slowest run.
    pub min_rtfx: f64,
    /// Fastest run.
    pub max_rtfx: f64,
    /// Machine cost per hour of audio with the machine fully busy.
    pub usd_per_audio_hour: Option<f64>,
    /// Individual runs.
    pub runs: Vec<RunResult>,
}

/// Complete benchmark report.
#[derive(Debug, Clone, Serialize)]
pub struct BenchReport {
    /// Report format version.
    pub schema: u32,
    /// Model id, version, precision, and checksum.
    pub model: serde_json::Value,
    /// Hardware description supplied by the caller.
    pub hardware: Option<String>,
    /// Settings that affect speed.
    pub settings: serde_json::Value,
    /// Total audio per run.
    pub audio_seconds: f64,
    /// Time to start the child and load the model.
    pub load_seconds: f64,
    /// Time of the untimed first pass, which includes one-off GPU setup.
    pub warmup_seconds: f64,
    /// Results per stage.
    pub stages: Vec<StageReport>,
    /// GPU child counters after the last run.
    pub gpu_worker: serde_json::Value,
}

impl BenchReport {
    /// Renders a short text summary.
    #[must_use]
    pub fn summary(&self) -> String {
        use std::fmt::Write as _;
        let mut text = format!(
            "audio per run: {:.1} min, model load: {:.1} s\n{:<12} {:>12} {:>20} {:>14}\n",
            self.audio_seconds / 60.0,
            self.load_seconds,
            "stage",
            "median",
            "range",
            "USD/audio hour",
        );
        for stage in &self.stages {
            let cost = stage
                .usd_per_audio_hour
                .map_or_else(|| "-".to_owned(), |cost| format!("{cost:.4}"));
            let _ = writeln!(
                text,
                "{:<12} {:>11.1}x {:>20} {:>14}",
                stage.stage.label(),
                stage.median_rtfx,
                format!("{:.1}x-{:.1}x", stage.min_rtfx, stage.max_rtfx),
                cost,
            );
        }
        text
    }
}

enum Workload {
    Transcribe(Arc<dyn Transcriber>),
    Diarize(Arc<dyn Diarizer>),
}

impl Workload {
    async fn run(
        &self,
        recording: &Recording,
        policy: &TranscribePolicy,
    ) -> Result<RecordingResult, BenchError> {
        let audio = AudioInput {
            bytes: &recording.wav,
            media_type: "audio/wav",
        };
        let started = Instant::now();
        let failed = |error| format!("{} failed: {error}", recording.name);
        let (words, mut speakers, warnings) = match self {
            Self::Transcribe(transcriber) => {
                let transcript = transcriber
                    .transcribe(audio, policy)
                    .await
                    .map_err(failed)?;
                let words = transcript
                    .utterances
                    .iter()
                    .map(|utterance| utterance.text.split_whitespace().count())
                    .sum();
                // A model that loads but returns nothing would otherwise look very fast.
                if words == 0 {
                    return Err(format!("{} produced no text", recording.name).into());
                }
                let speakers: Vec<String> = transcript
                    .utterances
                    .iter()
                    .map(|utterance| format!("{:?}", utterance.speaker))
                    .collect();
                (words, speakers, transcript.warnings)
            }
            Self::Diarize(diarizer) => {
                let turns = diarizer.diarize(audio, policy).await.map_err(failed)?;
                if turns.is_empty() {
                    return Err(format!("{} produced no speaker turns", recording.name).into());
                }
                let speakers = turns.into_iter().map(|turn| turn.speaker).collect();
                (0, speakers, Vec::new())
            }
        };
        let seconds = started.elapsed().as_secs_f64();
        speakers.sort_unstable();
        speakers.dedup();
        Ok(RecordingResult {
            name: recording.name.clone(),
            audio_seconds: recording.seconds,
            seconds,
            words,
            speakers: speakers.len(),
            warnings,
        })
    }
}

async fn run_once(
    workload: &Workload,
    recordings: &[Recording],
    policy: &TranscribePolicy,
    concurrency: usize,
) -> Result<RunResult, BenchError> {
    use futures_util::{StreamExt, TryStreamExt};
    let audio_seconds: f64 = recordings.iter().map(|recording| recording.seconds).sum();
    let started = Instant::now();
    let results = futures_util::stream::iter(recordings)
        .map(|recording| workload.run(recording, policy))
        .buffered(concurrency)
        .try_collect::<Vec<_>>()
        .await?;
    let wall_seconds = started.elapsed().as_secs_f64();
    Ok(RunResult {
        wall_seconds,
        rtfx: audio_seconds / wall_seconds.max(f64::EPSILON),
        recordings: results,
    })
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    match values.len() {
        0 => 0.0,
        len if len % 2 == 1 => values[middle],
        _ => f64::midpoint(values[middle - 1], values[middle]),
    }
}

fn stage_report(
    stage: BenchStage,
    runs: Vec<RunResult>,
    price_per_hour: Option<f64>,
) -> StageReport {
    let mut speeds: Vec<f64> = runs.iter().map(|run| run.rtfx).collect();
    let median_rtfx = median(&mut speeds);
    StageReport {
        stage,
        median_rtfx,
        min_rtfx: speeds.first().copied().unwrap_or(0.0),
        max_rtfx: speeds.last().copied().unwrap_or(0.0),
        usd_per_audio_hour: price_per_hour.map(|price| price / median_rtfx.max(f64::EPSILON)),
        runs,
    }
}

/// Checks that a weight file matches the size and SHA-256 pinned by its manifest.
fn verify_weights(path: &Path, binding: &ModelBinding) -> Result<(), BenchError> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open weights {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if !actual.eq_ignore_ascii_case(&binding.weights.sha256) {
        return Err(format!(
            "{} has SHA-256 {actual}, but the manifest pins {}",
            path.display(),
            binding.weights.sha256
        )
        .into());
    }
    Ok(())
}

/// Runs the benchmark with the GPU child built into this binary.
///
/// # Errors
///
/// Returns an error when inputs are invalid, the model cannot load, or any recording fails.
pub async fn run(options: &BenchOptions) -> Result<BenchReport, BenchError> {
    let factory = crate::backends::gpu_factory(&GpuWorkerConfig {
        backend: options.backend.clone(),
        ..GpuWorkerConfig::default()
    });
    run_with_factory(options, &factory).await
}

/// Runs the benchmark with a prebuilt GPU factory (test seam).
///
/// # Errors
///
/// Returns an error when inputs are invalid, the model cannot load, or any recording fails.
pub async fn run_with_factory(
    options: &BenchOptions,
    factory: &GpuBackendFactory,
) -> Result<BenchReport, BenchError> {
    let manifest = std::fs::read_to_string(&options.manifest)
        .map_err(|error| format!("cannot read {}: {error}", options.manifest.display()))?;
    let binding = ModelManifest::parse(&manifest)?.binding();
    let weights = options.weights.clone();
    let checked = binding.clone();
    tokio::task::spawn_blocking(move || verify_weights(&weights, &checked)).await??;

    let mut recordings = Vec::with_capacity(options.audio.len());
    for path in &options.audio {
        recordings.push(Recording::load(path).await?);
    }
    let audio_seconds = recordings.iter().map(|recording| recording.seconds).sum();
    let policy = TranscribePolicy {
        language: options.language.clone(),
        ..TranscribePolicy::default()
    };

    let load_started = Instant::now();
    let model = factory
        .build_asr(
            binding.clone(),
            &BackendOptions {
                weights_path: Some(options.weights.clone()),
                ..BackendOptions::default()
            },
        )
        .await?;
    let load_seconds = load_started.elapsed().as_secs_f64();
    let asr = Arc::new(ChunkedTranscriber::with_batching(
        model,
        options.window_ms,
        options.batch.clone(),
    ));
    let diarizer = || -> Result<BackendDiarizer, BenchError> {
        let url = options
            .diarization_url
            .as_deref()
            .ok_or("--diarization-url is required for this stage")?;
        let mut client = HttpDiarizer::new(url);
        if let Ok(token) = std::env::var("SAP_INTERNAL_TOKEN")
            && !token.is_empty()
        {
            client = client.with_token(token);
        }
        Ok(BackendDiarizer::new(Arc::new(HttpDiarizationBackend::new(
            client,
        ))))
    };

    let mut warmup_seconds = 0.0;
    let mut stages = Vec::with_capacity(options.stages.len());
    for stage in &options.stages {
        let workload = match stage {
            BenchStage::Asr => Workload::Transcribe(asr.clone()),
            BenchStage::Diarization => Workload::Diarize(Arc::new(diarizer()?)),
            BenchStage::Pipeline => Workload::Transcribe(Arc::new(ProcessingPipeline::new(
                Box::new(SharedAsr(asr.clone())),
                Some(Box::new(diarizer()?)),
            ))),
        };
        // The shortest recording is enough to trigger one-off GPU and model setup.
        if let Some(shortest) = recordings
            .iter()
            .min_by(|left, right| left.seconds.total_cmp(&right.seconds))
        {
            let started = Instant::now();
            workload.run(shortest, &policy).await?;
            warmup_seconds += started.elapsed().as_secs_f64();
        }
        let mut runs = Vec::with_capacity(options.repeat);
        for index in 0..options.repeat {
            let run = run_once(&workload, &recordings, &policy, options.concurrency).await?;
            eprintln!(
                "{} run {}/{}: {:.1} s, {:.1}x real time",
                stage.label(),
                index + 1,
                options.repeat,
                run.wall_seconds,
                run.rtfx
            );
            runs.push(run);
        }
        stages.push(stage_report(*stage, runs, options.price_per_hour));
    }

    let health = factory.supervisor().health_snapshot();
    let batches = asr.batch_metrics();
    factory.supervisor().shutdown().await;
    Ok(BenchReport {
        schema: 1,
        model: serde_json::json!({
            "id": binding.id,
            "version": binding.version,
            "precision": binding.precision,
            "sha256": binding.weights.sha256,
        }),
        hardware: options.hardware.clone(),
        settings: serde_json::json!({
            "backend": options.backend,
            "concurrency": options.concurrency,
            "batch_size": options.batch.batch_size,
            "parallel_segments": options.batch.max_parallel_segments,
            "window_ms": options.window_ms,
            "language": options.language,
            "diarization_url": options.diarization_url,
            "price_per_hour": options.price_per_hour,
        }),
        audio_seconds,
        load_seconds,
        warmup_seconds,
        stages,
        gpu_worker: serde_json::json!({
            "crashes": health.crashes_total,
            "restarts": health.restarts_total,
            "failures": health.failures_total,
            "batches": batches.batches_total,
            "clips": batches.clips_total,
            "largest_batch": batches.max_observed_batch_size,
            "out_of_memory_retries": batches.oom_retries_total,
        }),
    })
}

/// Lets the pipeline stage reuse the loaded recognizer and its batch queue.
struct SharedAsr(Arc<ChunkedTranscriber>);

#[async_trait::async_trait]
impl Transcriber for SharedAsr {
    async fn transcribe(
        &self,
        audio: AudioInput<'_>,
        policy: &TranscribePolicy,
    ) -> Result<sap_domain::Transcript, sap_processing::TranscribeError> {
        self.0.transcribe(audio, policy).await
    }

    fn models(&self) -> Vec<sap_processing::ModelInfo> {
        self.0.models()
    }

    fn supported_languages(&self) -> Option<&'static [&'static str]> {
        self.0.supported_languages()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    const REQUIRED: [&str; 6] = [
        "--manifest",
        "model.toml",
        "--weights",
        "model.gguf",
        "--audio",
        "a.wav",
    ];

    #[test]
    fn stages_follow_the_diarization_url() {
        let asr = BenchOptions::parse(&args(&REQUIRED)).unwrap();
        assert_eq!(asr.stages, vec![BenchStage::Asr]);
        assert_eq!((asr.repeat, asr.concurrency), (3, 4));

        let mut all = REQUIRED.to_vec();
        all.extend(["--diarization-url", "http://127.0.0.1:8082"]);
        assert_eq!(BenchOptions::parse(&args(&all)).unwrap().stages.len(), 3);

        let mut missing = REQUIRED.to_vec();
        missing.extend(["--stages", "asr,pipeline"]);
        let error = BenchOptions::parse(&args(&missing)).unwrap_err();
        assert!(error.contains("--diarization-url"), "{error}");
    }

    #[test]
    fn rejects_bad_numbers_and_missing_audio() {
        for (name, value) in [
            ("--repeat", "0"),
            ("--concurrency", "x"),
            ("--price-per-hour", "-1"),
        ] {
            let mut values = REQUIRED.to_vec();
            values.extend([name, value]);
            let error = BenchOptions::parse(&args(&values)).unwrap_err();
            assert!(error.contains(name), "{error}");
        }
        let error = BenchOptions::parse(&args(&REQUIRED[..4])).unwrap_err();
        assert!(error.contains("--audio"), "{error}");
    }

    #[test]
    fn stage_report_uses_the_median_and_prices_audio_hours() {
        let runs = [20.0, 50.0, 40.0]
            .into_iter()
            .map(|rtfx| RunResult {
                wall_seconds: 1.0,
                rtfx,
                recordings: Vec::new(),
            })
            .collect();
        let report = stage_report(BenchStage::Asr, runs, Some(0.8));
        assert!((report.median_rtfx - 40.0).abs() < 1e-9);
        assert!((report.min_rtfx - 20.0).abs() < 1e-9);
        assert!((report.max_rtfx - 50.0).abs() < 1e-9);
        assert!((report.usd_per_audio_hour.unwrap() - 0.02).abs() < 1e-9);
        assert!((median(&mut [1.0, 3.0]) - 2.0).abs() < 1e-9);
    }

    #[cfg(unix)]
    mod with_fake_child {
        use super::*;
        use sap_gpu_worker::{ChildCommand, GpuFactoryConfig, SupervisorConfig};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const CHILD: &str = r#"printf '{"type":"ready","protocol":1}\n'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"request_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"load"'*)
      printf '{"type":"loaded","request_id":%s,"models":[{"id":"bench","version":"1","precision":"q8_0","backend":"fake"}]}\n' "$id" ;;
    *'"type":"shutdown"'*) exit 0 ;;
    *) exit 3 ;;
  esac
done
"#;

        struct Fixture {
            directory: PathBuf,
            options: BenchOptions,
            factory: GpuBackendFactory,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }

        fn fixture(pinned: &str, diarization_url: &str) -> Fixture {
            let directory =
                std::env::temp_dir().join(format!("sap-gpu-bench-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&directory).unwrap();
            let file = |name: &str| directory.join(name).display().to_string();
            std::fs::write(file("model.gguf"), b"weights").unwrap();
            std::fs::write(file("child.sh"), CHILD).unwrap();
            std::fs::write(
                file("model.toml"),
                format!(
                    r#"
schema = 1
id = "bench"
version = "1"
precision = "q8_0"
gpu_memory_mb = 1024
backend = "transcribe_cpp"
[capabilities]
stages = ["asr"]
[license]
spdx = "Apache-2.0"
commercial_use = "allowed"
[weights]
uri = "s3://models/model.gguf"
sha256 = "{pinned}"
"#
                ),
            )
            .unwrap();
            std::fs::write(file("a.wav"), pcm16k_to_wav(&vec![0; 32_000]).unwrap()).unwrap();
            let options = BenchOptions::parse(&args(&[
                "--manifest",
                &file("model.toml"),
                "--weights",
                &file("model.gguf"),
                "--audio",
                &file("a.wav"),
                "--audio",
                &file("a.wav"),
                "--stages",
                "diarization",
                "--diarization-url",
                diarization_url,
                "--repeat",
                "2",
            ]))
            .unwrap();
            let supervisor =
                SupervisorConfig::new(ChildCommand::new("/bin/sh", vec![file("child.sh")]));
            let factory = GpuBackendFactory::new(GpuFactoryConfig {
                supervisor,
                backend: "fake".into(),
                device: None,
            });
            Fixture {
                directory,
                options,
                factory,
            }
        }

        fn checksum() -> String {
            Sha256::digest(b"weights")
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }

        #[tokio::test]
        async fn times_every_run_and_reports_total_audio() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/diarize"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "turns": [
                        {"start": 0.0, "end": 1.0, "speaker": "speaker_00"},
                        {"start": 1.0, "end": 2.0, "speaker": "speaker_01"}
                    ]
                })))
                // One warm-up request, then two recordings in each of two runs.
                .expect(5)
                .mount(&server)
                .await;
            let fixture = fixture(&checksum(), &server.uri());
            let report = run_with_factory(&fixture.options, &fixture.factory)
                .await
                .unwrap();
            assert!((report.audio_seconds - 4.0).abs() < 1e-6);
            let stage = &report.stages[0];
            assert_eq!(stage.runs.len(), 2);
            assert_eq!(stage.runs[0].recordings[0].speakers, 2);
            assert!(report.summary().contains("diarization"));
        }

        #[tokio::test]
        async fn refuses_weights_that_do_not_match_the_manifest() {
            let fixture = fixture(&"a".repeat(64), "http://127.0.0.1:9");
            let error = run_with_factory(&fixture.options, &fixture.factory)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("the manifest pins"), "{error}");
        }

        #[tokio::test]
        async fn silent_audio_is_an_error_and_not_a_fast_result() {
            let mut fixture = fixture(&checksum(), "http://127.0.0.1:9");
            fixture.options.stages = vec![BenchStage::Asr];
            let error = run_with_factory(&fixture.options, &fixture.factory)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("produced no text"), "{error}");
        }
    }
}
