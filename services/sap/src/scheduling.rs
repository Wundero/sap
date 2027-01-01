//! Process roles, per-kind work classes, live admission, and scheduling metrics.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Enabled process roles for one `sap-server` process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roles {
    /// Public HTTP/API endpoints.
    pub api: bool,
    /// Live text transcription handling.
    pub live: bool,
    /// Rolling correction workers.
    pub correction: bool,
    /// Recordings and final-pass workers.
    pub recordings: bool,
}

impl Roles {
    /// Enables every role in one process; the default for local installs.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            api: true,
            live: true,
            correction: true,
            recordings: true,
        }
    }

    /// Parses role names; `worker` is kept as a legacy alias for correction and recordings.
    ///
    /// # Errors
    ///
    /// Returns an error for empty or unknown role lists.
    pub fn parse(roles: &[String]) -> Result<Self, String> {
        let mut parsed = Self {
            api: false,
            live: false,
            correction: false,
            recordings: false,
        };
        let mut seen = false;
        for role in roles {
            let role = role.trim().to_ascii_lowercase();
            if role.is_empty() {
                continue;
            }
            seen = true;
            match role.as_str() {
                // Legacy `api` included live processing; use `api-only` to split it out.
                "api" => {
                    parsed.api = true;
                    parsed.live = true;
                }
                "api-only" | "api_only" => parsed.api = true,
                "live" => parsed.live = true,
                "correction" => parsed.correction = true,
                "recordings" => parsed.recordings = true,
                "worker" => {
                    parsed.correction = true;
                    parsed.recordings = true;
                }
                other => return Err(format!("unknown role '{other}'")),
            }
        }
        if !seen {
            return Err(
                "roles must include at least one of api, api-only, live, correction, recordings, or worker"
                    .into(),
            );
        }
        Ok(parsed)
    }

    /// Whether this process serves HTTP/WebSocket endpoints.
    #[must_use]
    pub const fn http(self) -> bool {
        self.api || self.live
    }

    /// Whether this process runs asynchronous worker roles.
    #[must_use]
    pub const fn worker(self) -> bool {
        self.correction || self.recordings
    }
}

/// The exact kind of work for queue classification and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WorkClass {
    /// Live provisional text.
    Live,
    /// Rolling correction work.
    Correction,
    /// Ordinary uploaded recording work.
    Recording,
    /// Final pass after a live session.
    LiveFinal,
}

impl WorkClass {
    /// All work classes in stable metric order.
    pub const ALL: [Self; 4] = [
        Self::Live,
        Self::Correction,
        Self::Recording,
        Self::LiveFinal,
    ];

    /// Returns the Prometheus label value for this class.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Correction => "correction",
            Self::Recording => "recording",
            Self::LiveFinal => "live_final",
        }
    }

    /// Maps a work queue to its work class.
    #[must_use]
    pub fn from_queue(queue: &str) -> Self {
        match queue {
            "live-final" => Self::LiveFinal,
            "correction" => Self::Correction,
            "live" => Self::Live,
            _ => Self::Recording,
        }
    }
}

#[derive(Default)]
struct ClassMetrics {
    waiting_nanos: AtomicU64,
    waits: AtomicU64,
    running_nanos: AtomicU64,
    runs: AtomicU64,
    running: AtomicI64,
    skipped: AtomicU64,
}

/// Per-class waiting, running, and skipped metrics rendered as Prometheus text.
#[derive(Default)]
pub struct WorkMetrics {
    live: ClassMetrics,
    correction: ClassMetrics,
    recording: ClassMetrics,
    live_final: ClassMetrics,
    skipped_reasons: Mutex<BTreeMap<(WorkClass, String), u64>>,
}

/// Records elapsed running time until dropped.
pub struct RunGuard<'a> {
    metrics: &'a WorkMetrics,
    class: WorkClass,
    started: Instant,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        let nanos = duration_nanos(self.started.elapsed());
        let class = self.metrics.class(self.class);
        class.running.fetch_sub(1, Ordering::Relaxed);
        class.running_nanos.fetch_add(nanos, Ordering::Relaxed);
        class.runs.fetch_add(1, Ordering::Relaxed);
    }
}

impl WorkMetrics {
    fn class(&self, class: WorkClass) -> &ClassMetrics {
        match class {
            WorkClass::Live => &self.live,
            WorkClass::Correction => &self.correction,
            WorkClass::Recording => &self.recording,
            WorkClass::LiveFinal => &self.live_final,
        }
    }

    /// Records how long work waited before starting.
    pub fn record_wait(&self, class: WorkClass, wait: Duration) {
        let metrics = self.class(class);
        metrics
            .waiting_nanos
            .fetch_add(duration_nanos(wait), Ordering::Relaxed);
        metrics.waits.fetch_add(1, Ordering::Relaxed);
    }

    /// Starts a running-time measurement for one unit of work.
    #[must_use]
    pub fn start_run(&self, class: WorkClass) -> RunGuard<'_> {
        self.class(class).running.fetch_add(1, Ordering::Relaxed);
        RunGuard {
            metrics: self,
            class,
            started: Instant::now(),
        }
    }

    /// Records one skipped unit of work and its reason.
    pub fn record_skip(&self, class: WorkClass, reason: &str) {
        self.class(class).skipped.fetch_add(1, Ordering::Relaxed);
        let mut reasons = self
            .skipped_reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *reasons.entry((class, reason.to_owned())).or_default() += 1;
    }

    /// Renders Prometheus counters for waiting, running, and skipped work.
    #[must_use]
    pub fn prometheus_text(&self) -> String {
        let mut out = String::new();
        for class in WorkClass::ALL {
            let metrics = self.class(class);
            let label = class.as_str();
            let waiting_seconds =
                metrics.waiting_nanos.load(Ordering::Relaxed) as f64 / 1_000_000_000.0;
            let running_seconds =
                metrics.running_nanos.load(Ordering::Relaxed) as f64 / 1_000_000_000.0;
            let _ = writeln!(
                out,
                "sap_work_waiting_seconds_sum{{class=\"{label}\"}} {waiting_seconds:.6}"
            );
            let _ = writeln!(
                out,
                "sap_work_waiting_seconds_count{{class=\"{label}\"}} {}",
                metrics.waits.load(Ordering::Relaxed)
            );
            let _ = writeln!(
                out,
                "sap_work_running{{class=\"{label}\"}} {}",
                metrics.running.load(Ordering::Relaxed)
            );
            let _ = writeln!(
                out,
                "sap_work_run_seconds_sum{{class=\"{label}\"}} {running_seconds:.6}"
            );
            let _ = writeln!(
                out,
                "sap_work_run_seconds_count{{class=\"{label}\"}} {}",
                metrics.runs.load(Ordering::Relaxed)
            );
            let _ = writeln!(
                out,
                "sap_work_skipped_total{{class=\"{label}\"}} {}",
                metrics.skipped.load(Ordering::Relaxed)
            );
        }
        let reasons = self
            .skipped_reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ((class, reason), count) in reasons.iter() {
            let _ = writeln!(
                out,
                "sap_work_skipped_reason_total{{class=\"{}\",reason=\"{}\"}} {count}",
                class.as_str(),
                reason.replace('\\', "\\\\").replace('"', "\\\"")
            );
        }
        out
    }
}

fn duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Live capacity is full; new sessions are refused instead of slowing existing ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("live capacity is full")]
pub struct LiveCapacityError;

/// Permit for one active live session; dropping it frees a live slot.
pub struct LivePermit {
    state: Arc<SchedulingState>,
}

impl Drop for LivePermit {
    fn drop(&mut self) {
        self.state.live_active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Process scheduling configuration and runtime metrics.
pub struct SchedulingState {
    /// Process roles enabled on this instance.
    pub roles: Roles,
    /// Work metrics shared by live, correction, and recording paths.
    pub metrics: WorkMetrics,
    /// Maximum pending correction windows before new windows are skipped (0 = unlimited).
    pub correction_max_pending: usize,
    /// Maximum correction window age in milliseconds before it is skipped (0 = no age limit).
    pub correction_max_age_ms: u64,
    live_limit: usize,
    live_active: AtomicUsize,
}

impl Default for SchedulingState {
    fn default() -> Self {
        Self::new(Roles::all(), 64, 64, 30_000)
    }
}

impl SchedulingState {
    /// Creates scheduling state for the configured roles and limits.
    #[must_use]
    pub fn new(
        roles: Roles,
        live_limit: usize,
        correction_max_pending: usize,
        correction_max_age_ms: u64,
    ) -> Self {
        Self {
            roles,
            metrics: WorkMetrics::default(),
            correction_max_pending,
            correction_max_age_ms,
            live_limit,
            live_active: AtomicUsize::new(0),
        }
    }

    /// Whether live transcription is handled by this process.
    #[must_use]
    pub const fn live_enabled(&self) -> bool {
        self.roles.live
    }

    /// Returns whether one live slot is currently available.
    #[must_use]
    pub fn live_available(&self) -> bool {
        self.live_limit == 0 || self.live_active.load(Ordering::SeqCst) < self.live_limit
    }

    /// Returns the number of active live session permits on this process.
    #[must_use]
    pub fn live_active_sessions(&self) -> usize {
        self.live_active.load(Ordering::SeqCst)
    }

    /// Acquires a live session permit or returns a capacity error and counts the refusal.
    ///
    /// # Errors
    ///
    /// Returns [`LiveCapacityError`] when the configured live limit is reached.
    pub fn try_acquire_live(self: &Arc<Self>) -> Result<LivePermit, LiveCapacityError> {
        if self.live_limit == 0 {
            self.live_active.fetch_add(1, Ordering::SeqCst);
            return Ok(LivePermit {
                state: Arc::clone(self),
            });
        }
        let mut current = self.live_active.load(Ordering::SeqCst);
        loop {
            if current >= self.live_limit {
                self.metrics.record_skip(WorkClass::Live, "capacity");
                return Err(LiveCapacityError);
            }
            match self.live_active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Ok(LivePermit {
                        state: Arc::clone(self),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Records a refused live session when admission fails before a permit is requested.
    pub fn record_live_capacity_refusal(&self) {
        self.metrics.record_skip(WorkClass::Live, "capacity");
    }

    /// Returns the correction pending limit to apply at enqueue time.
    #[must_use]
    pub const fn correction_pending_limit(&self) -> Option<usize> {
        if self.correction_max_pending == 0 {
            None
        } else {
            Some(self.correction_max_pending)
        }
    }

    /// Returns the correction max-age limit, when enabled.
    #[must_use]
    pub const fn correction_age_limit(&self) -> Option<Duration> {
        if self.correction_max_age_ms == 0 {
            None
        } else {
            Some(Duration::from_millis(self.correction_max_age_ms))
        }
    }

    /// Renders scheduling metrics including the live active-session gauge.
    #[must_use]
    pub fn prometheus_text(&self) -> String {
        let mut text = self.metrics.prometheus_text();
        let _ = writeln!(
            text,
            "sap_live_active_sessions {}",
            self.live_active.load(Ordering::SeqCst)
        );
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn roles_parse_all_legacy_and_default() {
        let all = Roles::all();
        assert!(all.api && all.live && all.correction && all.recordings);
        let legacy = Roles::parse(&["worker".to_owned()]).unwrap();
        assert!(!legacy.api && !legacy.live && legacy.correction && legacy.recordings);
        let split = Roles::parse(&[
            "api".into(),
            "live".into(),
            "correction".into(),
            "recordings".into(),
        ])
        .unwrap();
        assert_eq!(split, all);
        assert!(Roles::parse(&["unknown".into()]).is_err());
        assert!(Roles::parse(&[] as &[String]).is_err());
    }

    #[test]
    fn queues_map_to_work_classes() {
        assert_eq!(WorkClass::from_queue("live-final"), WorkClass::LiveFinal);
        assert_eq!(WorkClass::from_queue("recordings"), WorkClass::Recording);
        assert_eq!(WorkClass::from_queue("default"), WorkClass::Recording);
    }

    #[test]
    fn metrics_text_has_wait_run_and_skipped_for_every_class() {
        let metrics = WorkMetrics::default();
        metrics.record_wait(WorkClass::Live, std::time::Duration::from_millis(250));
        metrics.record_skip(WorkClass::Correction, "too_late");
        {
            let _run = metrics.start_run(WorkClass::Recording);
        }
        let text = metrics.prometheus_text();
        for class in WorkClass::ALL {
            let name = class.as_str();
            assert!(
                text.contains(&format!(
                    "sap_work_waiting_seconds_count{{class=\"{name}\"}}"
                )),
                "{text}"
            );
            assert!(
                text.contains(&format!("sap_work_run_seconds_count{{class=\"{name}\"}}")),
                "{text}"
            );
            assert!(
                text.contains(&format!("sap_work_skipped_total{{class=\"{name}\"}}")),
                "{text}"
            );
        }
        assert!(
            text.contains(
                "sap_work_skipped_reason_total{class=\"correction\",reason=\"too_late\"} 1"
            ),
            "{text}"
        );
        assert!(text.contains("sap_work_waiting_seconds_count{class=\"live\"} 1"));
        assert!(text.contains("sap_work_run_seconds_count{class=\"recording\"} 1"));
    }

    #[test]
    fn live_admission_refuses_at_limit_and_releases_on_drop() {
        let state = Arc::new(SchedulingState::new(Roles::all(), 1, 8, 30_000));
        let permit = state.try_acquire_live().expect("first permit");
        assert_eq!(state.live_active_sessions(), 1);
        assert!(state.try_acquire_live().is_err());
        let text = state.prometheus_text();
        assert!(text.contains("sap_live_active_sessions 1"), "{text}");
        assert!(
            text.contains("sap_work_skipped_reason_total{class=\"live\",reason=\"capacity\"} 1"),
            "{text}"
        );
        drop(permit);
        assert_eq!(state.live_active_sessions(), 0);
        assert!(state.try_acquire_live().is_ok());
        let unlimited = Arc::new(SchedulingState::new(Roles::all(), 0, 8, 30_000));
        assert!(unlimited.try_acquire_live().is_ok());
        assert!(unlimited.try_acquire_live().is_ok());
    }
}
