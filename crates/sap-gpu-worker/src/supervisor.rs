//! Parent-side GPU child process supervisor with crash recovery.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sap_domain::Transcript;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;

use crate::protocol::{
    ChildRequest, ChildResponse, Clip, ClipPolicy, ClipResult, LoadedModel, ModelSpec,
    PROTOCOL_VERSION, read_frame_async, write_frame_async,
};

/// Short write timeout when sending a cancellation frame to a child.
const CANCEL_WRITE_TIMEOUT: Duration = Duration::from_millis(100);
/// Short grace period for a child to respond or exit after cancellation.
const CANCEL_GRACE: Duration = Duration::from_millis(250);

/// How the supervisor groups models into child processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    /// One child process loads every configured model, sharing one GPU memory pool.
    Shared,
    /// Each model gets its own child process.
    PerModel,
}

impl std::str::FromStr for IsolationMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "shared" | "one" | "single" => Ok(Self::Shared),
            "per_model" | "per-model" | "separate" => Ok(Self::PerModel),
            other => Err(format!(
                "unknown GPU isolation mode '{other}'; expected shared or per_model"
            )),
        }
    }
}

/// Command line used to start the child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildCommand {
    /// Executable path (normally the same `sap` binary).
    pub program: PathBuf,
    /// Arguments selecting child mode.
    pub args: Vec<String>,
}

impl ChildCommand {
    /// Creates a command from an executable and arguments.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }

    /// Builds the production command that re-executes the current binary as `gpu-child`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the current executable path cannot be resolved.
    pub fn current_exe_gpu_child() -> std::io::Result<Self> {
        Ok(Self {
            program: std::env::current_exe()?,
            args: vec!["gpu-child".into()],
        })
    }
}

/// Supervisor limits and child startup configuration.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Child executable/arguments.
    pub command: ChildCommand,
    /// Shared child or one child per model.
    pub isolation: IsolationMode,
    /// Timeout for spawning, readiness, and model loading.
    pub load_timeout: Duration,
    /// Timeout for one transcription request (including a batch).
    pub transcribe_timeout: Duration,
    /// Stop restarting once this many consecutive child crashes occur.
    pub max_consecutive_crashes: u32,
    /// Maximum child crashes attributed to one clip before it is failed without retry.
    pub max_clip_crashes: u32,
    /// Delay before starting a replacement child.
    pub restart_backoff: Duration,
}

impl SupervisorConfig {
    /// Creates a configuration with production defaults for the supplied child command.
    #[must_use]
    pub const fn new(command: ChildCommand) -> Self {
        Self {
            command,
            isolation: IsolationMode::Shared,
            load_timeout: Duration::from_secs(300),
            transcribe_timeout: Duration::from_secs(120),
            max_consecutive_crashes: 3,
            max_clip_crashes: 2,
            restart_backoff: Duration::from_millis(100),
        }
    }
}

/// Errors surfaced by the GPU supervisor before a per-clip result is available.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum GpuError {
    /// No model with this id was registered on the supervisor.
    #[error("model '{0}' is not configured on this GPU worker")]
    UnknownModel(String),
    /// The model is configured but not currently loaded in a child process.
    #[error("model '{0}' is not loaded")]
    ModelNotLoaded(String),
    /// The circuit breaker is open after repeated child crashes.
    #[error("GPU worker is unhealthy after {crashes} consecutive crashes: {last_error}")]
    Unhealthy {
        /// Number of consecutive crashes observed.
        crashes: u32,
        /// Last crash reason.
        last_error: String,
    },
    /// Starting or messaging the child process failed.
    #[error("GPU child transport failed: {0}")]
    Transport(String),
    /// Loading a model failed or the child violated the protocol.
    #[error("GPU model load failed: {0}")]
    Load(String),
    /// The model returned a normal per-clip error (including a clip that crashed twice).
    #[error("{0}")]
    Clip(String),
}

/// Lease held by a live [`crate::GpuTranscriber`] for one model id.
///
/// The supervisor uses these active references to defer unloading models that
/// are still reachable from old snapshots, filtered snapshots, or cloned
/// transcribers (for example shadow evaluation).
pub struct ModelLease {
    supervisor: Arc<GpuSupervisor>,
    model_id: String,
}

impl std::fmt::Debug for ModelLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelLease")
            .field("model_id", &self.model_id)
            .finish_non_exhaustive()
    }
}

impl Drop for ModelLease {
    fn drop(&mut self) {
        let mut refs = self
            .supervisor
            .active_refs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = refs.get_mut(&self.model_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                refs.remove(&self.model_id);
            }
        }
    }
}

/// Health state for one configured model.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelHealth {
    /// Stable model id.
    pub id: String,
    /// Immutable model version.
    pub version: String,
    /// Precision/quantization label.
    pub precision: String,
    /// Requested compute backend.
    pub backend: String,
    /// Configured accelerator memory requirement in MiB.
    pub gpu_memory_mb: Option<u64>,
    /// Whether the child currently reports this model loaded and ready.
    pub loaded: bool,
    /// Last load or transcribe failure for this model, when any.
    pub last_error: Option<String>,
}

/// Point-in-time GPU worker health used by health checks, metrics, and cluster status.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GpuHealthSnapshot {
    /// Whether the supervisor is still allowed to restart children and serve work.
    pub healthy: bool,
    /// Total child process crashes observed.
    pub crashes_total: u64,
    /// Total successful child restarts.
    pub restarts_total: u64,
    /// Duration of the most recent restart, including model reload, in seconds.
    pub last_restart_seconds: Option<f64>,
    /// Consecutive crashes since the last successful transcription.
    pub consecutive_crashes: u32,
    /// Total transcription requests attempted, including retries.
    pub requests_total: u64,
    /// Requests that failed normally or crashed.
    pub failures_total: u64,
    /// Requests carrying more than one clip.
    pub batch_requests_total: u64,
    /// Total clips dispatched, including retries.
    pub clips_total: u64,
    /// Largest clips-per-request batch observed.
    pub max_batch_clips: u64,
    /// Last crash reason.
    pub last_error: Option<String>,
    /// Per-model health keyed by model id.
    pub models: BTreeMap<String, ModelHealth>,
}

impl GpuHealthSnapshot {
    /// Returns whether any GPU models are configured.
    #[must_use]
    // `BTreeMap::is_empty` is only const from Rust 1.101, and the GPU image pins an older one.
    #[allow(clippy::missing_const_for_fn)]
    pub fn has_models(&self) -> bool {
        !self.models.is_empty()
    }

    /// Returns total configured GPU memory requirement in MiB.
    #[must_use]
    pub fn configured_gpu_memory_mb(&self) -> u64 {
        self.models
            .values()
            .filter_map(|model| model.gpu_memory_mb)
            .fold(0, u64::saturating_add)
    }

    /// Renders Prometheus text metrics covering each model, restarts, and crashes.
    #[must_use]
    pub fn prometheus_text(&self) -> String {
        use std::fmt::Write as _;
        let mut output = String::new();
        output.push_str("# HELP sap_gpu_healthy Whether the GPU worker can serve work (1 healthy, 0 unhealthy).\n");
        output.push_str("# TYPE sap_gpu_healthy gauge\n");
        let _ = writeln!(output, "sap_gpu_healthy {}", u8::from(self.healthy));
        output.push_str("# HELP sap_gpu_child_crashes_total Total GPU child process crashes.\n");
        output.push_str("# TYPE sap_gpu_child_crashes_total counter\n");
        let _ = writeln!(output, "sap_gpu_child_crashes_total {}", self.crashes_total);
        output
            .push_str("# HELP sap_gpu_child_restarts_total Total successful GPU child restarts.\n");
        output.push_str("# TYPE sap_gpu_child_restarts_total counter\n");
        let _ = writeln!(
            output,
            "sap_gpu_child_restarts_total {}",
            self.restarts_total
        );
        output.push_str("# HELP sap_gpu_child_last_restart_seconds Duration of the last child restart including model reload.\n");
        output.push_str("# TYPE sap_gpu_child_last_restart_seconds gauge\n");
        let restart = self
            .last_restart_seconds
            .map_or_else(|| "NaN".to_owned(), |seconds| format!("{seconds:.6}"));
        let _ = writeln!(output, "sap_gpu_child_last_restart_seconds {restart}");
        output.push_str(
            "# HELP sap_gpu_requests_total Total GPU transcription requests including retries.\n",
        );
        output.push_str("# TYPE sap_gpu_requests_total counter\n");
        let _ = writeln!(output, "sap_gpu_requests_total {}", self.requests_total);
        output.push_str("# HELP sap_gpu_failures_total Total failed GPU transcription requests.\n");
        output.push_str("# TYPE sap_gpu_failures_total counter\n");
        let _ = writeln!(output, "sap_gpu_failures_total {}", self.failures_total);
        output.push_str(
            "# HELP sap_gpu_batch_requests_total Total GPU transcription requests carrying multiple clips.\n",
        );
        output.push_str("# TYPE sap_gpu_batch_requests_total counter\n");
        let _ = writeln!(
            output,
            "sap_gpu_batch_requests_total {}",
            self.batch_requests_total
        );
        output
            .push_str("# HELP sap_gpu_clips_total Total GPU clips dispatched including retries.\n");
        output.push_str("# TYPE sap_gpu_clips_total counter\n");
        let _ = writeln!(output, "sap_gpu_clips_total {}", self.clips_total);
        output
            .push_str("# HELP sap_gpu_batch_max_clips Largest clips-per-request batch observed.\n");
        output.push_str("# TYPE sap_gpu_batch_max_clips gauge\n");
        let _ = writeln!(output, "sap_gpu_batch_max_clips {}", self.max_batch_clips);
        output.push_str(
            "# HELP sap_gpu_model_ready Whether each configured GPU model is loaded and ready.\n",
        );
        output.push_str("# TYPE sap_gpu_model_ready gauge\n");
        for model in self.models.values() {
            let _ = writeln!(
                output,
                "sap_gpu_model_ready{{model=\"{}\",version=\"{}\",precision=\"{}\",backend=\"{}\"}} {}",
                escape_label(&model.id),
                escape_label(&model.version),
                escape_label(&model.precision),
                escape_label(&model.backend),
                u8::from(model.loaded)
            );
        }
        output
    }
}

fn escape_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Health/counter state guarded by a short synchronous lock.
#[derive(Debug, Default)]
struct HealthState {
    healthy: bool,
    crashes_total: u64,
    restarts_total: u64,
    last_restart_seconds: Option<f64>,
    consecutive_crashes: u32,
    requests_total: u64,
    failures_total: u64,
    batch_requests_total: u64,
    clips_total: u64,
    max_batch_clips: u64,
    last_error: Option<String>,
    models: BTreeMap<String, ModelHealth>,
    explicitly_unloaded: BTreeSet<String>,
}

impl HealthState {
    fn new() -> Self {
        Self {
            healthy: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SlotKey {
    Shared,
    Model(String),
}

struct ChildProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_request_id: u64,
}

impl ChildProcess {
    async fn send(
        &mut self,
        make_request: impl FnOnce(u64) -> ChildRequest,
        timeout: Duration,
    ) -> Result<ChildResponse, String> {
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        let request = make_request(request_id);
        let exchange = async {
            write_frame_async(&mut self.stdin, &request).await?;
            let response: Option<ChildResponse> = read_frame_async(&mut self.stdout).await?;
            response.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "child closed stdout")
            })
        };
        match tokio::time::timeout(timeout, exchange).await {
            Ok(Ok(response)) => {
                let response_id = match &response {
                    ChildResponse::Loaded { request_id, .. }
                    | ChildResponse::Unloaded { request_id, .. }
                    | ChildResponse::Result { request_id, .. }
                    | ChildResponse::Pong { request_id } => Some(*request_id),
                    ChildResponse::Error { request_id, .. } => *request_id,
                    ChildResponse::Ready { .. } => None,
                };
                if let Some(response_id) = response_id
                    && response_id != request_id
                {
                    return Err(format!(
                        "child response request id {response_id} did not match request {request_id}"
                    ));
                }
                if matches!(response, ChildResponse::Ready { .. }) {
                    return Err("unexpected Ready response after startup".into());
                }
                Ok(response)
            }
            Ok(Err(error)) => Err(format!("child transport error: {error}")),
            Err(_) => {
                let reason = format!("child timed out after {} ms", timeout.as_millis());
                let cancel = ChildRequest::Cancel { request_id };
                let _ = tokio::time::timeout(
                    CANCEL_WRITE_TIMEOUT,
                    write_frame_async(&mut self.stdin, &cancel),
                )
                .await;
                let _ = tokio::time::timeout(
                    CANCEL_GRACE,
                    read_frame_async::<_, ChildResponse>(&mut self.stdout),
                )
                .await;
                Err(reason)
            }
        }
    }
}

async fn stop_child(process: Option<ChildProcess>, reason: &str) {
    let Some(mut process) = process else {
        return;
    };
    if let Ok(Some(status)) = process.child.try_wait() {
        tracing::warn!(%status, reason, "GPU child exited");
    } else {
        let _ = process.child.kill().await;
        let _ = process.child.wait().await;
        tracing::warn!(reason, "GPU child killed and reaped");
    }
}

struct SlotState {
    process: Option<ChildProcess>,
    models: BTreeMap<String, ModelSpec>,
    loaded: BTreeMap<String, LoadedModel>,
}

impl SlotState {
    const fn new() -> Self {
        Self {
            process: None,
            models: BTreeMap::new(),
            loaded: BTreeMap::new(),
        }
    }
}

struct ChildSlot {
    state: AsyncMutex<SlotState>,
}

impl ChildSlot {
    fn new() -> Self {
        Self {
            state: AsyncMutex::new(SlotState::new()),
        }
    }
}

enum StartError {
    Message(String),
    Crash(String),
}

enum TranscribeAttempt {
    Success(Vec<Result<Transcript, String>>),
    NormalError(String),
    Crash(String),
}

/// Manages GPU model child processes and retries crashed batches clip by clip.
pub struct GpuSupervisor {
    config: SupervisorConfig,
    health: Mutex<HealthState>,
    active_refs: Mutex<BTreeMap<String, usize>>,
    slots: AsyncMutex<BTreeMap<SlotKey, std::sync::Arc<ChildSlot>>>,
}

impl std::fmt::Debug for GpuSupervisor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GpuSupervisor")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl GpuSupervisor {
    /// Creates a supervisor. Child processes start lazily on the first model load.
    #[must_use]
    pub fn new(config: SupervisorConfig) -> Self {
        Self {
            config,
            health: Mutex::new(HealthState::new()),
            active_refs: Mutex::new(BTreeMap::new()),
            slots: AsyncMutex::new(BTreeMap::new()),
        }
    }

    /// Registers a live transcriber reference for a model id.
    #[must_use]
    pub fn lease(supervisor: Arc<Self>, model_id: impl Into<String>) -> ModelLease {
        let model_id = model_id.into();
        {
            let mut refs = supervisor
                .active_refs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *refs.entry(model_id.clone()).or_insert(0) += 1;
        }
        ModelLease {
            supervisor,
            model_id,
        }
    }

    /// Returns the number of live transcribers currently referencing a model id.
    #[must_use]
    pub fn active_ref_count(&self, model_id: &str) -> usize {
        self.active_refs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(model_id)
            .copied()
            .unwrap_or(0)
    }

    /// Returns the active supervisor configuration.
    #[must_use]
    pub const fn config(&self) -> &SupervisorConfig {
        &self.config
    }

    fn lock_health(&self) -> std::sync::MutexGuard<'_, HealthState> {
        self.health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns whether any configured GPU models exist.
    #[must_use]
    pub fn has_models(&self) -> bool {
        !self.lock_health().models.is_empty()
    }

    /// Returns a snapshot of model, restart, and crash health.
    #[must_use]
    pub fn health_snapshot(&self) -> GpuHealthSnapshot {
        let health = self.lock_health();
        GpuHealthSnapshot {
            healthy: health.healthy,
            crashes_total: health.crashes_total,
            restarts_total: health.restarts_total,
            last_restart_seconds: health.last_restart_seconds,
            consecutive_crashes: health.consecutive_crashes,
            requests_total: health.requests_total,
            failures_total: health.failures_total,
            batch_requests_total: health.batch_requests_total,
            clips_total: health.clips_total,
            max_batch_clips: health.max_batch_clips,
            last_error: health.last_error.clone(),
            models: health.models.clone(),
        }
    }

    fn unhealthy_error(&self) -> Option<GpuError> {
        let health = self.lock_health();
        if health.healthy {
            None
        } else {
            Some(GpuError::Unhealthy {
                crashes: health.consecutive_crashes,
                last_error: health
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "child process failed".into()),
            })
        }
    }

    async fn slot_for(&self, model_id: &str) -> std::sync::Arc<ChildSlot> {
        let key = match self.config.isolation {
            IsolationMode::Shared => SlotKey::Shared,
            IsolationMode::PerModel => SlotKey::Model(model_id.to_owned()),
        };
        let mut slots = self.slots.lock().await;
        slots
            .entry(key)
            .or_insert_with(|| std::sync::Arc::new(ChildSlot::new()))
            .clone()
    }

    async fn spawn_child(&self) -> Result<ChildProcess, String> {
        let mut command = Command::new(&self.config.command.program);
        command
            .args(&self.config.command.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn {}: {error}", self.config.command.program.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "GPU child stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "GPU child stdout unavailable".to_owned())?;
        let mut stdout = BufReader::new(stdout);
        let ready = tokio::time::timeout(
            self.config.load_timeout,
            read_frame_async::<_, ChildResponse>(&mut stdout),
        )
        .await;
        let failure = match ready {
            Ok(Ok(Some(ChildResponse::Ready { protocol }))) if protocol == PROTOCOL_VERSION => None,
            Ok(Ok(Some(ChildResponse::Ready { protocol }))) => Some(format!(
                "GPU child protocol version {protocol}, expected {PROTOCOL_VERSION}"
            )),
            Ok(Ok(Some(other))) => Some(format!(
                "GPU child sent unexpected startup response: {other:?}"
            )),
            Ok(Ok(None)) => Some("GPU child exited before Ready".into()),
            Ok(Err(error)) => Some(format!("GPU child startup read failed: {error}")),
            Err(_) => Some(format!(
                "GPU child startup timed out after {} ms",
                self.config.load_timeout.as_millis()
            )),
        };
        if let Some(reason) = failure {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(reason);
        }
        Ok(ChildProcess {
            child,
            stdin,
            stdout,
            next_request_id: 1,
        })
    }

    async fn load_process_models(
        &self,
        process: &mut ChildProcess,
        models: &BTreeMap<String, ModelSpec>,
    ) -> Result<Vec<LoadedModel>, StartError> {
        let specs: Vec<ModelSpec> = models.values().cloned().collect();
        let response = process
            .send(
                |request_id| ChildRequest::Load {
                    request_id,
                    models: specs,
                },
                self.config.load_timeout,
            )
            .await;
        match response {
            Ok(ChildResponse::Loaded { models: loaded, .. }) => {
                for spec in models.values() {
                    if !loaded.iter().any(|model| loaded_matches_spec(model, spec)) {
                        return Err(StartError::Crash(format!(
                            "GPU child did not report loaded model '{}' version '{}'",
                            spec.id, spec.version
                        )));
                    }
                }
                Ok(loaded)
            }
            Ok(ChildResponse::Error { message, .. }) => Err(StartError::Message(message)),
            Ok(other) => Err(StartError::Crash(format!(
                "unexpected child response while loading models: {other:?}"
            ))),
            Err(reason) => Err(StartError::Crash(reason)),
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn mark_models_loaded(&self, loaded: &[LoadedModel]) {
        let mut health = self.lock_health();
        for model in loaded {
            health.explicitly_unloaded.remove(&model.id);
            let entry = health
                .models
                .entry(model.id.clone())
                .or_insert_with(|| ModelHealth {
                    id: model.id.clone(),
                    version: model.version.clone(),
                    precision: model.precision.clone(),
                    backend: model
                        .backend
                        .clone()
                        .unwrap_or_else(|| "unknown".to_owned()),
                    gpu_memory_mb: None,
                    loaded: true,
                    last_error: None,
                });
            entry.version.clone_from(&model.version);
            entry.precision.clone_from(&model.precision);
            entry.loaded = true;
            entry.last_error = None;
        }
    }

    fn mark_model_loaded_spec(&self, spec: &ModelSpec, loaded: &LoadedModel) {
        let mut health = self.lock_health();
        health.explicitly_unloaded.remove(&spec.id);
        health.models.insert(
            spec.id.clone(),
            ModelHealth {
                id: spec.id.clone(),
                version: loaded.version.clone(),
                precision: loaded.precision.clone(),
                backend: spec.backend.clone(),
                gpu_memory_mb: spec.gpu_memory_mb,
                loaded: true,
                last_error: None,
            },
        );
    }

    fn restore_model_health(
        &self,
        model_id: &str,
        previous_health: Option<&ModelHealth>,
        previous_explicit_unloaded: bool,
    ) {
        let mut health = self.lock_health();
        match previous_health {
            Some(entry) => {
                health.models.insert(model_id.to_owned(), entry.clone());
            }
            None => {
                health.models.remove(model_id);
            }
        }
        if previous_explicit_unloaded {
            health.explicitly_unloaded.insert(model_id.to_owned());
        } else {
            health.explicitly_unloaded.remove(model_id);
        }
    }

    fn mark_model_unloaded(&self, model_id: &str) {
        let mut health = self.lock_health();
        health.explicitly_unloaded.insert(model_id.to_owned());
        if let Some(entry) = health.models.get_mut(model_id) {
            entry.loaded = false;
        }
    }

    fn mark_model_unloaded_with_error(&self, model_id: &str, message: String) {
        let mut health = self.lock_health();
        health.explicitly_unloaded.insert(model_id.to_owned());
        if let Some(entry) = health.models.get_mut(model_id) {
            entry.loaded = false;
            entry.last_error = Some(message);
        }
    }

    fn mark_slot_models_unloaded(&self, models: &BTreeMap<String, ModelSpec>) {
        let mut health = self.lock_health();
        for model_id in models.keys() {
            health.explicitly_unloaded.remove(model_id);
            if let Some(entry) = health.models.get_mut(model_id) {
                entry.loaded = false;
            }
        }
    }

    fn mark_all_models_unloaded(&self) {
        let mut health = self.lock_health();
        for entry in health.models.values_mut() {
            entry.loaded = false;
        }
    }

    /// Registers and loads a model in the appropriate child process.
    ///
    /// # Errors
    ///
    /// Returns [`GpuError`] when the child cannot spawn/load the model or the
    /// node circuit breaker is open.
    #[allow(clippy::too_many_lines, clippy::significant_drop_tightening)]
    pub async fn ensure_model(&self, spec: ModelSpec) -> Result<(), GpuError> {
        if let Some(error) = self.unhealthy_error() {
            return Err(error);
        }
        let (previous_health, previous_explicit_unloaded) = {
            let health = self.lock_health();
            (
                health.models.get(&spec.id).cloned(),
                health.explicitly_unloaded.contains(&spec.id),
            )
        };
        let slot = self.slot_for(&spec.id).await;
        let mut state = slot.state.lock().await;
        if state
            .loaded
            .get(&spec.id)
            .is_some_and(|loaded| loaded_matches_spec(loaded, &spec))
        {
            let loaded = state.loaded[&spec.id].clone();
            self.mark_model_loaded_spec(&spec, &loaded);
            return Ok(());
        }
        let previous_spec = state.models.insert(spec.id.clone(), spec.clone());
        match state.process.as_mut() {
            None => {
                let mut process = match self.spawn_child().await {
                    Ok(process) => process,
                    Err(reason) => {
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        self.record_crash(&reason);
                        return Err(GpuError::Transport(reason));
                    }
                };
                match self.load_process_models(&mut process, &state.models).await {
                    Ok(models) => {
                        for loaded in &models {
                            state.loaded.insert(loaded.id.clone(), loaded.clone());
                        }
                        state.process = Some(process);
                        self.mark_models_loaded(&models);
                        if let Some(loaded) = models
                            .iter()
                            .find(|loaded| loaded_matches_spec(loaded, &spec))
                        {
                            self.mark_model_loaded_spec(&spec, loaded);
                        }
                        Ok(())
                    }
                    Err(StartError::Message(message)) => {
                        stop_child(Some(process), "model load error").await;
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        Err(GpuError::Load(message))
                    }
                    Err(StartError::Crash(reason)) => {
                        stop_child(Some(process), &reason).await;
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        self.record_crash(&reason);
                        Err(GpuError::Transport(reason))
                    }
                }
            }
            Some(process) => {
                let response = process
                    .send(
                        |request_id| ChildRequest::Load {
                            request_id,
                            models: vec![spec.clone()],
                        },
                        self.config.load_timeout,
                    )
                    .await;
                match response {
                    Ok(ChildResponse::Loaded { models, .. }) => {
                        if let Some(loaded) = models
                            .iter()
                            .find(|model| loaded_matches_spec(model, &spec))
                            .cloned()
                        {
                            state.loaded.insert(spec.id.clone(), loaded.clone());
                            self.mark_model_loaded_spec(&spec, &loaded);
                            Ok(())
                        } else {
                            let reason = format!(
                                "GPU child did not report loaded model '{}' version '{}'",
                                spec.id, spec.version
                            );
                            restore_spec(&mut state, &spec.id, previous_spec);
                            self.restore_model_health(
                                &spec.id,
                                previous_health.as_ref(),
                                previous_explicit_unloaded,
                            );
                            let process = state.process.take();
                            state.loaded.clear();
                            stop_child(process, &reason).await;
                            self.mark_slot_models_unloaded(&state.models);
                            self.record_crash(&reason);
                            Err(GpuError::Load(reason))
                        }
                    }
                    Ok(ChildResponse::Error { message, .. }) => {
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        Err(GpuError::Load(message))
                    }
                    Ok(other) => {
                        let reason = format!(
                            "unexpected child response while loading '{}': {other:?}",
                            spec.id
                        );
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        self.record_crash(&reason);
                        let process = state.process.take();
                        state.loaded.clear();
                        stop_child(process, &reason).await;
                        self.mark_slot_models_unloaded(&state.models);
                        Err(GpuError::Transport(reason))
                    }
                    Err(reason) => {
                        restore_spec(&mut state, &spec.id, previous_spec);
                        self.restore_model_health(
                            &spec.id,
                            previous_health.as_ref(),
                            previous_explicit_unloaded,
                        );
                        let result = self.handle_crash(&mut state, reason.clone()).await;
                        result?;
                        Err(GpuError::Load(format!(
                            "GPU child crashed while loading '{}': {reason}",
                            spec.id
                        )))
                    }
                }
            }
        }
    }

    fn record_crash(&self, reason: &str) {
        let mut health = self.lock_health();
        health.crashes_total = health.crashes_total.saturating_add(1);
        health.consecutive_crashes = health.consecutive_crashes.saturating_add(1);
        health.last_error = Some(reason.to_owned());
        if health.consecutive_crashes >= self.config.max_consecutive_crashes {
            health.healthy = false;
            tracing::error!(
                crashes = health.consecutive_crashes,
                %reason,
                "GPU worker circuit opened; stopping child restarts"
            );
        } else {
            tracing::warn!(
                crashes = health.consecutive_crashes,
                %reason,
                "GPU child crashed"
            );
        }
    }

    fn circuit_open_error(&self) -> Option<GpuError> {
        let health = self.lock_health();
        if health.healthy {
            None
        } else {
            Some(GpuError::Unhealthy {
                crashes: health.consecutive_crashes,
                last_error: health
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "child process failed".into()),
            })
        }
    }

    async fn handle_crash(&self, state: &mut SlotState, reason: String) -> Result<(), GpuError> {
        let process = state.process.take();
        stop_child(process, &reason).await;
        state.loaded.clear();
        self.mark_slot_models_unloaded(&state.models);
        self.record_crash(&reason);
        if let Some(error) = self.circuit_open_error() {
            return Err(error);
        }
        if !self.config.restart_backoff.is_zero() {
            tokio::time::sleep(self.config.restart_backoff).await;
        }
        let started = Instant::now();
        let restarted = async {
            let mut process = self.spawn_child().await?;
            let loaded = match self.load_process_models(&mut process, &state.models).await {
                Ok(models) => models,
                Err(StartError::Message(message)) => {
                    stop_child(Some(process), "model reload error").await;
                    return Err(message);
                }
                Err(StartError::Crash(reason)) => {
                    stop_child(Some(process), &reason).await;
                    return Err(reason);
                }
            };
            for model in &loaded {
                state.loaded.insert(model.id.clone(), model.clone());
            }
            state.process = Some(process);
            Ok::<Vec<LoadedModel>, String>(loaded)
        }
        .await;
        match restarted {
            Ok(loaded) => {
                let elapsed = started.elapsed().as_secs_f64();
                self.mark_models_loaded(&loaded);
                {
                    let mut health = self.lock_health();
                    health.restarts_total = health.restarts_total.saturating_add(1);
                    health.last_restart_seconds = Some(elapsed);
                }
                tracing::info!(
                    restart_ms = elapsed * 1000.0,
                    models = loaded.len(),
                    "GPU child restarted"
                );
                Ok(())
            }
            Err(reason) => {
                self.record_crash(&reason);
                if let Some(error) = self.circuit_open_error() {
                    return Err(error);
                }
                Err(GpuError::Transport(format!(
                    "GPU child failed to restart: {reason}"
                )))
            }
        }
    }

    /// Unloads a model from its child and releases its memory.
    ///
    /// In shared mode other loaded models stay in the same child; when the last
    /// model is removed the child is stopped. In per-model mode the child exits.
    ///
    /// # Errors
    ///
    /// Returns [`GpuError`] when the child rejects the unload or is unhealthy.
    #[allow(clippy::too_many_lines, clippy::significant_drop_tightening)]
    pub async fn unload_model(&self, model_id: &str) -> Result<(), GpuError> {
        let slot = self.slot_for(model_id).await;
        let mut state = slot.state.lock().await;
        if !state.models.contains_key(model_id) {
            self.mark_model_unloaded(model_id);
            return Ok(());
        }
        let response = match state.process.as_mut() {
            Some(process) => {
                process
                    .send(
                        |request_id| ChildRequest::Unload {
                            request_id,
                            model: model_id.to_owned(),
                        },
                        self.config.load_timeout,
                    )
                    .await
            }
            None => Ok(ChildResponse::Unloaded {
                request_id: 0,
                model: model_id.to_owned(),
            }),
        };
        match response {
            Ok(ChildResponse::Unloaded { model, .. }) if model == model_id => {
                state.models.remove(model_id);
                state.loaded.remove(model_id);
                self.mark_model_unloaded(model_id);
                if state.models.is_empty() && state.process.is_some() {
                    let process = state.process.take();
                    stop_child(process, "all models unloaded").await;
                    state.loaded.clear();
                }
                Ok(())
            }
            Ok(ChildResponse::Error { message, .. }) => {
                state.models.remove(model_id);
                state.loaded.remove(model_id);
                self.mark_model_unloaded_with_error(model_id, message.clone());
                if state.models.is_empty() && state.process.is_some() {
                    let process = state.process.take();
                    state.loaded.clear();
                    stop_child(process, "unload failed; all models removed").await;
                }
                Err(GpuError::Load(message))
            }
            Ok(other) => {
                let reason =
                    format!("unexpected child response while unloading '{model_id}': {other:?}");
                state.models.remove(model_id);
                state.loaded.remove(model_id);
                self.mark_model_unloaded(model_id);
                let process = state.process.take();
                state.loaded.clear();
                stop_child(process, &reason).await;
                self.mark_slot_models_unloaded(&state.models);
                self.record_crash(&reason);
                Err(GpuError::Transport(reason))
            }
            Err(reason) => {
                state.models.remove(model_id);
                state.loaded.remove(model_id);
                self.mark_model_unloaded(model_id);
                if state.models.is_empty() {
                    let process = state.process.take();
                    state.loaded.clear();
                    stop_child(process, &reason).await;
                    self.record_crash(&reason);
                    if let Some(error) = self.circuit_open_error() {
                        return Err(error);
                    }
                    Ok(())
                } else {
                    self.handle_crash(&mut state, reason).await
                }
            }
        }
    }

    /// Transcribes one PCM clip (16 kHz mono little-endian f32 bytes) with a loaded model.
    ///
    /// # Errors
    ///
    /// Returns [`GpuError`] for unknown/unavailable models, child crashes, or
    /// unhealthy supervisor state; ordinary per-clip errors are returned inside.
    pub async fn transcribe(
        &self,
        model: &str,
        audio: Vec<u8>,
        policy: ClipPolicy,
    ) -> Result<Transcript, GpuError> {
        let results = self
            .transcribe_batch(model, vec![Clip { audio, policy }])
            .await?;
        results
            .into_iter()
            .next()
            .unwrap_or_else(|| Err("GPU child returned no clip result".into()))
            .map_err(GpuError::Clip)
    }

    /// Transcribes a batch. If the child crashes mid-batch, every clip is retried
    /// individually; a clip that crashes twice fails without further retries.
    ///
    /// # Errors
    ///
    /// Returns [`GpuError`] for unknown models, supervisor transport failures,
    /// or an open circuit breaker; per-clip failures are returned in the result.
    #[allow(clippy::significant_drop_tightening)]
    pub async fn transcribe_batch(
        &self,
        model: &str,
        clips: Vec<Clip>,
    ) -> Result<Vec<Result<Transcript, String>>, GpuError> {
        let (configured, explicitly_unloaded) = {
            let health = self.lock_health();
            (
                health.models.contains_key(model),
                health.explicitly_unloaded.contains(model),
            )
        };
        if !configured {
            return Err(GpuError::UnknownModel(model.to_owned()));
        }
        if let Some(error) = self.unhealthy_error() {
            return Err(error);
        }
        if explicitly_unloaded {
            return Err(GpuError::ModelNotLoaded(model.to_owned()));
        }
        if clips.is_empty() {
            return Ok(Vec::new());
        }
        let mut all_results = Vec::new();
        for prepared in prepare_batches(clips, super::protocol::MAX_FRAME_BYTES) {
            match prepared {
                PreparedBatch::Oversize(message) => all_results.push(Err(message)),
                PreparedBatch::Request(chunk) => {
                    let mut results = self.transcribe_batch_chunk(model, chunk).await?;
                    all_results.append(&mut results);
                }
            }
        }
        Ok(all_results)
    }

    #[allow(clippy::significant_drop_tightening)]
    async fn transcribe_batch_chunk(
        &self,
        model: &str,
        clips: Vec<Clip>,
    ) -> Result<Vec<Result<Transcript, String>>, GpuError> {
        let slot = self.slot_for(model).await;
        let mut state = slot.state.lock().await;
        let attempt = self.try_transcribe(&mut state, model, &clips).await;
        match attempt {
            TranscribeAttempt::Success(results) => {
                self.record_attempt_success(model, &results, clips.len());
                Ok(results)
            }
            TranscribeAttempt::NormalError(message) => {
                self.record_attempt_normal_error(model, &message, clips.len());
                Ok(clips.iter().map(|_| Err(message.clone())).collect())
            }
            TranscribeAttempt::Crash(reason) => {
                self.record_attempt_crash_request(clips.len());
                self.handle_crash(&mut state, reason.clone()).await?;
                let mut results = Vec::with_capacity(clips.len());
                for clip in clips {
                    let result = self
                        .transcribe_clip_with_retries(
                            &mut state,
                            model,
                            clip,
                            1,
                            Some(reason.clone()),
                        )
                        .await;
                    results.push(result);
                }
                Ok(results)
            }
        }
    }

    async fn transcribe_clip_with_retries(
        &self,
        state: &mut SlotState,
        model: &str,
        clip: Clip,
        mut crashes: u32,
        mut last_reason: Option<String>,
    ) -> Result<Transcript, String> {
        loop {
            if crashes >= self.config.max_clip_crashes {
                return Err(format!(
                    "clip crashed {} times; not retrying again{}",
                    crashes,
                    last_reason
                        .as_deref()
                        .map_or_else(String::new, |reason| format!(": {reason}"))
                ));
            }
            if let Some(error) = self.unhealthy_error() {
                return Err(error.to_string());
            }
            match self
                .try_transcribe(state, model, std::slice::from_ref(&clip))
                .await
            {
                TranscribeAttempt::Success(mut results) => {
                    self.record_attempt_success(model, &results, 1);
                    return results
                        .pop()
                        .unwrap_or_else(|| Err("GPU child returned no clip result".into()));
                }
                TranscribeAttempt::NormalError(message) => {
                    self.record_attempt_normal_error(model, &message, 1);
                    return Err(message);
                }
                TranscribeAttempt::Crash(reason) => {
                    self.record_attempt_crash_request(1);
                    crashes = crashes.saturating_add(1);
                    last_reason = Some(reason.clone());
                    let crashed_again = crashes >= self.config.max_clip_crashes;
                    let restart = self.handle_crash(state, reason.clone()).await;
                    if let Err(error) = restart {
                        return Err(error.to_string());
                    }
                    if crashed_again {
                        return Err(format!(
                            "clip crashed {crashes} times; not retrying again: {reason}"
                        ));
                    }
                }
            }
        }
    }

    fn record_batch_shape(health: &mut HealthState, clips: usize) {
        let clips = u64::try_from(clips).unwrap_or(u64::MAX);
        health.clips_total = health.clips_total.saturating_add(clips);
        if clips > 1 {
            health.batch_requests_total = health.batch_requests_total.saturating_add(1);
        }
        health.max_batch_clips = health.max_batch_clips.max(clips);
    }

    #[allow(clippy::significant_drop_tightening)]
    fn record_attempt_success(
        &self,
        model_id: &str,
        results: &[Result<Transcript, String>],
        clips: usize,
    ) {
        let first_error = results
            .iter()
            .find_map(|result| result.as_ref().err().cloned());
        let mut health = self.lock_health();
        health.requests_total = health.requests_total.saturating_add(1);
        Self::record_batch_shape(&mut health, clips);
        health.consecutive_crashes = 0;
        if first_error.is_some() {
            health.failures_total = health.failures_total.saturating_add(1);
        }
        if let Some(entry) = health.models.get_mut(model_id) {
            entry.last_error = first_error;
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn record_attempt_normal_error(&self, model_id: &str, message: &str, clips: usize) {
        let mut health = self.lock_health();
        health.requests_total = health.requests_total.saturating_add(1);
        health.failures_total = health.failures_total.saturating_add(1);
        Self::record_batch_shape(&mut health, clips);
        health.consecutive_crashes = 0;
        if let Some(entry) = health.models.get_mut(model_id) {
            entry.last_error = Some(message.to_owned());
        }
    }

    #[allow(clippy::significant_drop_tightening)]
    fn record_attempt_crash_request(&self, clips: usize) {
        let mut health = self.lock_health();
        health.requests_total = health.requests_total.saturating_add(1);
        health.failures_total = health.failures_total.saturating_add(1);
        Self::record_batch_shape(&mut health, clips);
    }

    #[allow(clippy::too_many_lines)]
    async fn try_transcribe(
        &self,
        state: &mut SlotState,
        model: &str,
        clips: &[Clip],
    ) -> TranscribeAttempt {
        if state.process.is_none() {
            let mut process = match self.spawn_child().await {
                Ok(process) => process,
                Err(reason) => return TranscribeAttempt::Crash(reason),
            };
            match self.load_process_models(&mut process, &state.models).await {
                Ok(loaded) => {
                    for entry in &loaded {
                        state.loaded.insert(entry.id.clone(), entry.clone());
                    }
                    state.process = Some(process);
                    self.mark_models_loaded(&loaded);
                }
                Err(StartError::Message(message)) => {
                    stop_child(Some(process), "model reload error").await;
                    return TranscribeAttempt::NormalError(message);
                }
                Err(StartError::Crash(reason)) => {
                    stop_child(Some(process), &reason).await;
                    return TranscribeAttempt::Crash(reason);
                }
            }
        }
        if !state.loaded.contains_key(model)
            && let Some(spec) = state.models.get(model).cloned()
        {
            let Some(process) = state.process.as_mut() else {
                return TranscribeAttempt::Crash("GPU child process is unavailable".into());
            };
            let response = process
                .send(
                    |request_id| ChildRequest::Load {
                        request_id,
                        models: vec![spec.clone()],
                    },
                    self.config.load_timeout,
                )
                .await;
            match response {
                Ok(ChildResponse::Loaded { models, .. }) => {
                    if let Some(loaded) = models
                        .iter()
                        .find(|loaded| loaded_matches_spec(loaded, &spec))
                        .cloned()
                    {
                        state.loaded.insert(spec.id.clone(), loaded.clone());
                        self.mark_model_loaded_spec(&spec, &loaded);
                    } else {
                        return TranscribeAttempt::Crash(format!(
                            "GPU child did not report loaded model '{}' version '{}'",
                            spec.id, spec.version
                        ));
                    }
                }
                Ok(ChildResponse::Error { message, .. }) => {
                    return TranscribeAttempt::NormalError(message);
                }
                Ok(other) => {
                    return TranscribeAttempt::Crash(format!(
                        "unexpected child response while loading '{}': {other:?}",
                        spec.id
                    ));
                }
                Err(reason) => return TranscribeAttempt::Crash(reason),
            }
        }
        let Some(process) = state.process.as_mut() else {
            return TranscribeAttempt::Crash("GPU child process is unavailable".into());
        };
        tracing::debug!(
            model,
            clips = clips.len(),
            "dispatching GPU transcription batch"
        );
        let response = process
            .send(
                |request_id| ChildRequest::Transcribe {
                    request_id,
                    model: model.to_owned(),
                    clips: clips.to_vec(),
                },
                self.config.transcribe_timeout,
            )
            .await;
        match response {
            Ok(ChildResponse::Result { clips: results, .. }) if results.len() == clips.len() => {
                TranscribeAttempt::Success(
                    results
                        .into_iter()
                        .map(|result| match result {
                            ClipResult::Ok { transcript } => Ok(transcript),
                            ClipResult::Error { message } => Err(message),
                        })
                        .collect(),
                )
            }
            Ok(ChildResponse::Result { clips: results, .. }) => TranscribeAttempt::Crash(format!(
                "GPU child returned {} clip results for {} clips",
                results.len(),
                clips.len()
            )),
            Ok(ChildResponse::Error { message, .. }) => TranscribeAttempt::NormalError(message),
            Ok(other) => TranscribeAttempt::Crash(format!(
                "unexpected child response for transcribe: {other:?}"
            )),
            Err(reason) => TranscribeAttempt::Crash(reason),
        }
    }

    /// Sends shutdown to every child and waits for it to exit before killing it.
    #[allow(clippy::significant_drop_tightening)]
    pub async fn shutdown(&self) {
        let slots: Vec<std::sync::Arc<ChildSlot>> = {
            let slots = self.slots.lock().await;
            slots.values().cloned().collect()
        };
        for slot in slots {
            let mut state = slot.state.lock().await;
            let Some(mut process) = state.process.take() else {
                continue;
            };
            let _ = process
                .send(|_| ChildRequest::Shutdown, Duration::from_millis(500))
                .await;
            if !matches!(
                tokio::time::timeout(Duration::from_millis(500), process.child.wait()).await,
                Ok(Ok(_))
            ) {
                let _ = process.child.kill().await;
                let _ = process.child.wait().await;
            }
            state.loaded.clear();
            self.mark_all_models_unloaded();
        }
    }
}

const BATCH_FRAME_OVERHEAD_BYTES: usize = 64 * 1024;

enum PreparedBatch {
    Request(Vec<Clip>),
    Oversize(String),
}

fn estimated_clip_frame_bytes(clip: &Clip) -> usize {
    let encoded_audio = clip.audio.len().div_ceil(3).saturating_mul(4);
    let policy_bytes = serde_json::to_vec(&clip.policy).map_or(0, |bytes| bytes.len());
    encoded_audio
        .saturating_add(policy_bytes)
        .saturating_add(64)
}

fn prepare_batches(clips: Vec<Clip>, frame_limit: usize) -> Vec<PreparedBatch> {
    let budget = frame_limit
        .saturating_sub(BATCH_FRAME_OVERHEAD_BYTES)
        .max(1);
    let mut prepared = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0_usize;
    for clip in clips {
        let size = estimated_clip_frame_bytes(&clip);
        if size > budget {
            if !current.is_empty() {
                prepared.push(PreparedBatch::Request(std::mem::take(&mut current)));
                current_bytes = 0;
            }
            prepared.push(PreparedBatch::Oversize(format!(
                "GPU clip exceeds protocol frame budget ({size} > {budget} bytes)"
            )));
            continue;
        }
        if !current.is_empty() && current_bytes.saturating_add(size) > budget {
            prepared.push(PreparedBatch::Request(std::mem::take(&mut current)));
            current_bytes = 0;
        }
        current.push(clip);
        current_bytes = current_bytes.saturating_add(size);
    }
    if !current.is_empty() {
        prepared.push(PreparedBatch::Request(current));
    }
    prepared
}

fn restore_spec(state: &mut SlotState, model_id: &str, previous: Option<ModelSpec>) {
    match previous {
        Some(spec) => {
            state.models.insert(model_id.to_owned(), spec);
        }
        None => {
            state.models.remove(model_id);
        }
    }
}

fn loaded_matches_spec(loaded: &LoadedModel, spec: &ModelSpec) -> bool {
    loaded.id == spec.id && loaded.version == spec.version && loaded.precision == spec.precision
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(audio_len: usize) -> Clip {
        Clip {
            audio: vec![0; audio_len],
            policy: ClipPolicy::default(),
        }
    }

    #[test]
    fn prepare_batches_splits_under_frame_budget_and_rejects_oversize_clip() {
        let budget = BATCH_FRAME_OVERHEAD_BYTES + 300_000;
        let clips = vec![clip(90_000), clip(90_000), clip(90_000), clip(10_000_000)];
        let prepared = prepare_batches(clips, budget);
        let mut request_counts = Vec::new();
        let mut oversized = 0;
        for item in prepared {
            match item {
                PreparedBatch::Request(chunk) => {
                    let total: usize = chunk.iter().map(estimated_clip_frame_bytes).sum();
                    assert!(total <= budget - BATCH_FRAME_OVERHEAD_BYTES);
                    request_counts.push(chunk.len());
                }
                PreparedBatch::Oversize(message) => {
                    assert!(message.contains("frame budget"), "{message}");
                    oversized += 1;
                }
            }
        }
        assert_eq!(request_counts, vec![2, 1]);
        assert_eq!(oversized, 1);
    }

    #[test]
    fn prepare_batches_splits_actual_max_frame_budget_without_overflow() {
        let clips = vec![clip(51_000_000), clip(51_000_000)];
        let prepared = prepare_batches(clips, super::super::protocol::MAX_FRAME_BYTES);
        assert_eq!(prepared.len(), 2);
        for item in prepared {
            let PreparedBatch::Request(chunk) = item else {
                panic!("clip should fit under protocol budget");
            };
            assert_eq!(chunk.len(), 1);
            assert!(
                estimated_clip_frame_bytes(&chunk[0]) <= super::super::protocol::MAX_FRAME_BYTES
            );
        }
    }
}
