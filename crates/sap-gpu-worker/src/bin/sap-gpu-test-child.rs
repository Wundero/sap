//! Test-only child executable implementing the GPU child protocol with controllable failures.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use sap_domain::{Transcript, TranscriptStatus, Utterance};
use sap_gpu_worker::child::{Engine, run_child_loop};
use sap_gpu_worker::protocol::{Clip, LoadedModel, ModelSpec};

struct FakeEngine {
    log: PathBuf,
    load_delay: Duration,
    exit_on_load: bool,
    omit_model_id: Option<String>,
    loaded: Mutex<BTreeMap<String, LoadedModel>>,
}

impl FakeEngine {
    fn append(&self, line: &str) {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.log) {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }

    fn count(&self, needle: &str) -> usize {
        std::fs::read_to_string(&self.log).map_or(0, |text| {
            text.lines().filter(|line| line.contains(needle)).count()
        })
    }
}

fn contains_marker(bytes: &[u8], marker: &[u8]) -> bool {
    bytes.windows(marker.len()).any(|window| window == marker)
}

impl Engine for FakeEngine {
    fn load(&self, spec: &ModelSpec) -> Result<LoadedModel, String> {
        self.append(&format!(
            "load {} {} {}",
            spec.id, spec.version, spec.precision
        ));
        if self.exit_on_load {
            std::process::exit(19);
        }
        if self.omit_model_id.as_deref() == Some(spec.id.as_str()) {
            let loaded = LoadedModel {
                id: format!("{}-missing", spec.id),
                version: spec.version.clone(),
                precision: spec.precision.clone(),
                backend: Some("fake".into()),
                device: Some("fake:0".into()),
            };
            return Ok(loaded);
        }
        if !self.load_delay.is_zero() {
            std::thread::sleep(self.load_delay);
        }
        let loaded = LoadedModel {
            id: spec.id.clone(),
            version: spec.version.clone(),
            precision: spec.precision.clone(),
            backend: Some("fake".into()),
            device: Some("fake:0".into()),
        };
        self.loaded
            .lock()
            .unwrap()
            .insert(spec.id.clone(), loaded.clone());
        Ok(loaded)
    }

    fn unload(&self, model: &str) -> Result<(), String> {
        self.append(&format!("unload {model}"));
        if self.loaded.lock().unwrap().remove(model).is_some() {
            Ok(())
        } else {
            Err(format!("model '{model}' is not loaded"))
        }
    }

    fn transcribe(&self, model: &str, clip: &Clip) -> Result<Transcript, String> {
        if contains_marker(&clip.audio, b"ERROR") {
            self.append("action error");
            return Err("fake transcribe error".into());
        }
        if contains_marker(&clip.audio, b"HANG_ONCE") {
            let prior = self.count("action hang-once");
            self.append("action hang-once");
            if prior == 0 {
                std::thread::sleep(Duration::from_secs(30));
            }
            return Ok(transcript("ok", clip));
        }
        if contains_marker(&clip.audio, b"ABORT_ONCE") {
            let prior = self.count("action abort-once");
            self.append("action abort-once");
            if prior == 0 {
                std::process::abort();
            }
            return Ok(transcript("ok", clip));
        }
        if contains_marker(&clip.audio, b"KILL_ONCE") {
            let prior = self.count("action kill-once");
            self.append("action kill-once");
            if prior == 0 {
                std::process::exit(17);
            }
            return Ok(transcript("ok", clip));
        }
        if contains_marker(&clip.audio, b"TWICE") {
            self.append("action twice");
            std::process::exit(18);
        }
        if contains_marker(&clip.audio, b"ABORT") {
            self.append("action abort");
            std::process::abort();
        }
        if contains_marker(&clip.audio, b"KILL") {
            self.append("action kill");
            std::process::exit(17);
        }
        if contains_marker(&clip.audio, b"HANG") {
            self.append("action hang");
            std::thread::sleep(Duration::from_secs(30));
        }
        if !self.loaded.lock().unwrap().contains_key(model) {
            return Err(format!("model '{model}' is not loaded"));
        }
        let text = String::from_utf8_lossy(&clip.audio)
            .trim_matches('\0')
            .to_string();
        self.append(&format!("transcribe {model} {text}"));
        Ok(transcript(&text, clip))
    }
}

fn transcript(text: &str, clip: &Clip) -> Transcript {
    Transcript {
        status: TranscriptStatus::Final,
        language: clip.policy.language.clone(),
        utterances: vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            text: text.to_owned(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            flagged_for_review: false,
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
        }],
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
    }
}

struct ChildArgs {
    log: PathBuf,
    load_delay: Duration,
    exit_before_ready: bool,
    exit_on_load: bool,
    omit_model_id: Option<String>,
}

fn parse_args() -> ChildArgs {
    let mut log = None;
    let mut load_delay_ms = 0_u64;
    let mut exit_before_ready = false;
    let mut exit_on_load = false;
    let mut omit_model_id = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--log" => log = args.next().map(PathBuf::from),
            "--load-delay-ms" => {
                load_delay_ms = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
            }
            "--exit-before-ready" => exit_before_ready = true,
            "--exit-on-load" => exit_on_load = true,
            "--omit-model-id" => omit_model_id = args.next(),
            other => {
                eprintln!("unknown sap-gpu-test-child argument: {other}");
                std::process::exit(2);
            }
        }
    }
    let Some(log) = log else {
        eprintln!("--log is required");
        std::process::exit(2);
    };
    ChildArgs {
        log,
        load_delay: Duration::from_millis(load_delay_ms),
        exit_before_ready,
        exit_on_load,
        omit_model_id,
    }
}

fn main() {
    let args = parse_args();
    if let Some(parent) = Path::new(&args.log).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&args.log) {
        let _ = writeln!(file, "start pid={}", std::process::id());
        let _ = file.flush();
    }
    if args.exit_before_ready {
        std::process::exit(20);
    }
    let engine = FakeEngine {
        log: args.log,
        load_delay: args.load_delay,
        exit_on_load: args.exit_on_load,
        omit_model_id: args.omit_model_id,
        loaded: Mutex::new(BTreeMap::new()),
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    if let Err(error) = run_child_loop(&engine, &mut reader, &mut writer) {
        eprintln!("sap-gpu-test-child failed: {error}");
        std::process::exit(1);
    }
}
