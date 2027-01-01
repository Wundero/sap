//! Test-only child executable implementing the GPU child protocol with controllable failures.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use sap_domain::{InventedTextRemovals, Transcript, TranscriptStatus, Utterance};
use sap_gpu_worker::child::{CancelHandle, Engine, run_child_loop};
use sap_gpu_worker::protocol::{Clip, LoadedModel, ModelSpec};

struct FakeEngine {
    log: PathBuf,
    load_delay: Duration,
    exit_on_load: bool,
    exit_on_load_once: bool,
    exit_on_load_id: Option<String>,
    exit_on_load_version: Option<String>,
    error_on_load_version: Option<String>,
    omit_model_id: Option<String>,
    fail_unload: bool,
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
        let prior_loads = self.count("load ");
        self.append(&format!(
            "load {} {} {}",
            spec.id, spec.version, spec.precision
        ));
        if self.exit_on_load
            || (self.exit_on_load_once && prior_loads == 1)
            || self.exit_on_load_id.as_deref() == Some(spec.id.as_str())
            || self.exit_on_load_version.as_deref() == Some(spec.version.as_str())
        {
            std::process::exit(19);
        }
        if self.error_on_load_version.as_deref() == Some(spec.version.as_str()) {
            return Err(format!("fake load error for version {}", spec.version));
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
        if self.fail_unload {
            return Err("fake unload failure".into());
        }
        if self.loaded.lock().unwrap().remove(model).is_some() {
            Ok(())
        } else {
            Err(format!("model '{model}' is not loaded"))
        }
    }

    fn transcribe(
        &self,
        model: &str,
        clip: &Clip,
        cancel: &CancelHandle,
    ) -> Result<Transcript, String> {
        if contains_marker(&clip.audio, b"ERROR") {
            self.append("action error");
            return Err("fake transcribe error".into());
        }
        if contains_marker(&clip.audio, b"CANCEL_ONCE") {
            let prior = self.count("action cancel-once-enter");
            self.append("action cancel-once-enter");
            if prior == 0 {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !cancel.is_cancelled() && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if cancel.is_cancelled() {
                    self.append("action cancel-once-aborted");
                    return Err("fake transcribe aborted by cancel".into());
                }
                return Err("fake transcribe timed out waiting for cancel".into());
            }
            self.append("action cancel-once-reuse");
            return Ok(transcript("ok", clip));
        }
        if contains_marker(&clip.audio, b"CANCEL") {
            self.append("action cancel-enter");
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !cancel.is_cancelled() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if cancel.is_cancelled() {
                self.append("action cancel-aborted");
                return Err("fake transcribe aborted by cancel".into());
            }
            return Err("fake transcribe timed out waiting for cancel".into());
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

    fn transcribe_batch(
        &self,
        model: &str,
        clips: &[Clip],
        cancel: &CancelHandle,
    ) -> Vec<Result<Transcript, String>> {
        self.append(&format!("batch {model} {}", clips.len()));
        clips
            .iter()
            .map(|clip| self.transcribe(model, clip, cancel))
            .collect()
    }
}

fn transcript(text: &str, clip: &Clip) -> Transcript {
    Transcript {
        language_evidence: None,
        status: TranscriptStatus::Final,
        language: clip.policy.language.clone(),
        languages: Vec::new(),
        utterances: vec![Utterance {
            id: uuid::Uuid::new_v4(),
            start_ms: 0,
            end_ms: 1_000,
            text: text.to_owned(),
            speaker: None,
            words: Vec::new(),
            agreement_score: None,
            confidence_score: None,
            flagged_for_review: false,
            flag_reasons: Vec::new(),
            contested_spans: Vec::new(),
            keyterms: Vec::new(),
            echo: None,
            language: clip.policy.language.clone(),
            language_confidence: None,
            language_source: None,
        }],
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings: Vec::new(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        invented_text_removed: InventedTextRemovals::default(),
    }
}

#[allow(clippy::struct_excessive_bools)]
struct ChildArgs {
    log: PathBuf,
    load_delay: Duration,
    exit_before_ready: bool,
    exit_on_load: bool,
    exit_on_load_once: bool,
    exit_on_load_id: Option<String>,
    exit_on_load_version: Option<String>,
    error_on_load_version: Option<String>,
    omit_model_id: Option<String>,
    fail_unload: bool,
    bad_load_response: bool,
}

fn parse_args() -> ChildArgs {
    let mut log = None;
    let mut load_delay_ms = 0_u64;
    let mut exit_before_ready = false;
    let mut exit_on_load = false;
    let mut exit_on_load_once = false;
    let mut exit_on_load_id = None;
    let mut exit_on_load_version = None;
    let mut error_on_load_version = None;
    let mut omit_model_id = None;
    let mut fail_unload = false;
    let mut bad_load_response = false;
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
            "--exit-on-load-once" => exit_on_load_once = true,
            "--exit-on-load-id" => exit_on_load_id = args.next(),
            "--exit-on-load-version" => exit_on_load_version = args.next(),
            "--error-on-load-version" => error_on_load_version = args.next(),
            "--omit-model-id" => omit_model_id = args.next(),
            "--fail-unload" => fail_unload = true,
            "--bad-load-response" => bad_load_response = true,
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
        exit_on_load_once,
        exit_on_load_id,
        exit_on_load_version,
        error_on_load_version,
        omit_model_id,
        fail_unload,
        bad_load_response,
    }
}

#[allow(unknown_lints, clippy::bufreader_stdin)]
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
        exit_on_load_once: args.exit_on_load_once,
        exit_on_load_id: args.exit_on_load_id,
        exit_on_load_version: args.exit_on_load_version,
        error_on_load_version: args.error_on_load_version,
        omit_model_id: args.omit_model_id,
        fail_unload: args.fail_unload,
        loaded: Mutex::new(BTreeMap::new()),
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = std::io::BufReader::new(stdin);
    let mut writer = stdout.lock();
    if args.bad_load_response {
        use sap_gpu_worker::protocol::{
            ChildRequest, ChildResponse, PROTOCOL_VERSION, read_frame, write_frame,
        };
        write_frame(
            &mut writer,
            &ChildResponse::Ready {
                protocol: PROTOCOL_VERSION,
            },
        )
        .unwrap();
        if let Ok(Some(ChildRequest::Load { request_id, .. })) =
            read_frame::<_, ChildRequest>(&mut reader)
        {
            let _ = write_frame(&mut writer, &ChildResponse::Pong { request_id });
        }
        return;
    }
    if let Err(error) = run_child_loop(&engine, &mut reader, &mut writer) {
        eprintln!("sap-gpu-test-child failed: {error}");
        std::process::exit(1);
    }
}
