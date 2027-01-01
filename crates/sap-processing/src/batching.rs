//! Bounded cross-recording batching for windowed ASR segments.

use std::collections::{BTreeMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use sap_domain::Transcript;
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::{AudioInput, TranscribeError, TranscribePolicy, Transcriber};

/// Default maximum clips submitted in one model batch.
pub const DEFAULT_BATCH_SIZE: usize = 4;
/// Default maximum pending batch wait in milliseconds.
pub const DEFAULT_BATCH_WAIT_MS: u64 = 20;
/// Default maximum in-flight segments per recording.
pub const DEFAULT_MAX_PARALLEL_SEGMENTS: usize = 8;
/// Default maximum queued audio bytes across all recordings.
pub const DEFAULT_MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
/// Default duration bucket width for grouping similar clip lengths.
pub const DEFAULT_LENGTH_BUCKET_MS: u64 = 5_000;
const MAX_CONFIGURED_BATCH_SIZE: usize = 64;
const OOM_RECOVERY_COOLDOWN_BATCHES: u32 = 2;

/// Batching and segment-parallelism limits for chunked transcription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchConfig {
    /// Maximum clips sent to the model in one batch.
    pub batch_size: usize,
    /// Maximum time to wait to fill a batch before dispatching a partial batch.
    pub batch_wait_ms: u64,
    /// Maximum in-flight segments per recording.
    pub max_parallel_segments: usize,
    /// Maximum queued encoded audio bytes across recordings before backpressure.
    pub max_queued_bytes: usize,
    /// Duration bucket width used to group clips of similar length.
    pub length_bucket_ms: u64,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            batch_size: DEFAULT_BATCH_SIZE,
            batch_wait_ms: DEFAULT_BATCH_WAIT_MS,
            max_parallel_segments: DEFAULT_MAX_PARALLEL_SEGMENTS,
            max_queued_bytes: DEFAULT_MAX_QUEUED_BYTES,
            length_bucket_ms: DEFAULT_LENGTH_BUCKET_MS,
        }
    }
}

impl BatchConfig {
    /// Disables cross-segment parallelism and batching (legacy sequential path).
    #[must_use]
    pub const fn sequential() -> Self {
        Self {
            batch_size: 1,
            batch_wait_ms: 0,
            max_parallel_segments: 1,
            max_queued_bytes: DEFAULT_MAX_QUEUED_BYTES,
            length_bucket_ms: DEFAULT_LENGTH_BUCKET_MS,
        }
    }

    pub(crate) fn normalized(mut self) -> Self {
        self.batch_size = self.batch_size.clamp(1, MAX_CONFIGURED_BATCH_SIZE);
        self.max_parallel_segments = self.max_parallel_segments.max(1);
        self.max_queued_bytes = self.max_queued_bytes.max(1);
        self.length_bucket_ms = self.length_bucket_ms.max(1);
        self
    }
}

/// Counters describing batch scheduler behavior since startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchMetrics {
    /// Batches dispatched to the inner transcriber, including OOM retries.
    pub batches_total: u64,
    /// Clips dispatched to the inner transcriber, including OOM retries.
    pub clips_total: u64,
    /// Clips whose final attempt failed.
    pub failed_clips_total: u64,
    /// Clips retried after an out-of-memory batch failure.
    pub oom_retries_total: u64,
    /// Largest batch observed.
    pub max_observed_batch_size: usize,
    /// Largest number of clips queued while waiting for a batch.
    pub peak_queued_clips: usize,
    /// Largest number of audio bytes queued while waiting for a batch.
    pub peak_queued_bytes: usize,
    /// Current adaptive batch-size limit.
    pub current_batch_limit: usize,
}

/// One independently timed speech region ready for transcription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrSegment {
    /// Stable ordering index within the recording (also the stage index).
    pub index: i64,
    /// Start offset in milliseconds.
    pub start_ms: u64,
    /// End offset in milliseconds.
    pub end_ms: u64,
    /// Mono 16 kHz signed 16-bit PCM samples.
    pub pcm: Vec<i16>,
}

/// Stable suffix appended after redaction when the raw model error was OOM.
///
/// Punctuation-only so redaction of one-character policy terms cannot remove it
/// or leak a term through it; `is_out_of_memory_error` recognizes it explicitly.
pub const OOM_ERROR_MARKER: &str = " [!]";

/// Returns whether an error message describes accelerator/host memory exhaustion.
#[must_use]
pub fn is_out_of_memory_error(message: &str) -> bool {
    if message.contains(OOM_ERROR_MARKER) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    if [
        "out of memory",
        "allocation failed",
        "failed to allocate",
        "cuda_error_out_of_memory",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|token| token == "oom")
}

struct PendingClip {
    recording_id: u64,
    seq: u64,
    policy_key: String,
    policy: Arc<TranscribePolicy>,
    bucket: u64,
    audio: Vec<u8>,
    media_type: String,
    reserved_bytes: usize,
    tx: oneshot::Sender<Result<Transcript, TranscribeError>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BatchGroup {
    policy_key: String,
    bucket: u64,
}

#[derive(Default)]
struct QueueState {
    pending: Vec<PendingClip>,
    queued_bytes: usize,
    metrics: BatchMetrics,
}

/// Shared batching coordinator used by all recordings in one `ChunkedTranscriber`.
pub(crate) struct BatchCoordinator {
    inner: Arc<dyn Transcriber>,
    config: BatchConfig,
    state: Arc<Mutex<QueueState>>,
    wake_tx: mpsc::UnboundedSender<()>,
    wake_rx: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
    space: Arc<Semaphore>,
    started: AtomicBool,
    alive: Arc<AtomicBool>,
    next_recording: AtomicU64,
    next_seq: AtomicU64,
}

impl BatchCoordinator {
    pub(crate) fn new(inner: Arc<dyn Transcriber>, config: BatchConfig) -> Arc<Self> {
        let config = config.normalized();
        let (wake_tx, wake_rx) = mpsc::unbounded_channel();
        let permits = config.max_queued_bytes.max(1);
        let state = QueueState {
            metrics: BatchMetrics {
                current_batch_limit: config.batch_size,
                ..BatchMetrics::default()
            },
            ..QueueState::default()
        };
        Arc::new(Self {
            inner,
            config,
            state: Arc::new(Mutex::new(state)),
            wake_tx,
            wake_rx: Mutex::new(Some(wake_rx)),
            space: Arc::new(Semaphore::new(permits)),
            started: AtomicBool::new(false),
            alive: Arc::new(AtomicBool::new(true)),
            next_recording: AtomicU64::new(0),
            next_seq: AtomicU64::new(0),
        })
    }

    pub(crate) fn next_recording_id(&self) -> u64 {
        self.next_recording.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn metrics(&self) -> BatchMetrics {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .metrics
            .clone()
    }

    fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let receiver = self
            .wake_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(receiver) = receiver else {
            return;
        };
        let inner = self.inner.clone();
        let state = self.state.clone();
        let config = self.config.clone();
        let space = self.space.clone();
        let alive = self.alive.clone();
        let cleanup_state = self.state.clone();
        let cleanup_alive = self.alive.clone();
        tokio::spawn(async move {
            let outcome = AssertUnwindSafe(run_batch_loop(inner, state, config, space, receiver))
                .catch_unwind()
                .await;
            cleanup_alive.store(false, Ordering::SeqCst);
            let mut state = cleanup_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let message = if outcome.is_err() {
                "batch worker panicked"
            } else {
                "batch worker stopped"
            };
            for clip in state.pending.drain(..) {
                let _ = clip.tx.send(Err(TranscribeError::new(message)));
            }
            state.queued_bytes = 0;
            alive.store(false, Ordering::SeqCst);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit(
        self: &Arc<Self>,
        recording_id: u64,
        duration_ms: u64,
        audio: Vec<u8>,
        media_type: &str,
        policy: &TranscribePolicy,
    ) -> Result<Transcript, TranscribeError> {
        self.start();
        if !self.alive.load(Ordering::SeqCst) {
            return Err(TranscribeError::new("batch coordinator is not running"));
        }
        let audio_len = audio.len();
        let reserved_bytes = if audio_len > 0 && audio_len <= self.config.max_queued_bytes {
            audio_len
        } else {
            0
        };
        if reserved_bytes > 0 {
            let permits = u32::try_from(reserved_bytes).map_err(|_| {
                TranscribeError::new("audio segment is too large to queue for batching")
            })?;
            self.space
                .acquire_many(permits)
                .await
                .map_err(|_| TranscribeError::new("batch queue is closed"))?
                .forget();
        }
        let policy = Arc::new(policy.clone());
        let policy_json =
            serde_json::to_string(policy.as_ref()).unwrap_or_else(|_| "policy".to_owned());
        let policy_key = match policy.batch_isolation_key.as_deref() {
            Some(isolation) if !isolation.is_empty() => format!("{isolation}\u{0}{policy_json}"),
            _ => policy_json,
        };
        let bucket = duration_ms.saturating_sub(1) / self.config.length_bucket_ms;
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.queued_bytes = state.queued_bytes.saturating_add(audio_len);
            state.pending.push(PendingClip {
                recording_id,
                seq,
                policy_key,
                policy,
                bucket,
                audio,
                media_type: media_type.to_owned(),
                reserved_bytes,
                tx,
            });
            let pending_count = state.pending.len();
            let queued_bytes = state.queued_bytes;
            state.metrics.peak_queued_clips = state.metrics.peak_queued_clips.max(pending_count);
            state.metrics.peak_queued_bytes = state.metrics.peak_queued_bytes.max(queued_bytes);
        }
        if self.wake_tx.send(()).is_err() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(position) = state.pending.iter().position(|clip| clip.seq == seq) {
                let clip = state.pending.remove(position);
                state.queued_bytes = state.queued_bytes.saturating_sub(clip.audio.len());
                if clip.reserved_bytes > 0 {
                    self.space.add_permits(clip.reserved_bytes);
                }
            }
            return Err(TranscribeError::new("batch coordinator stopped"));
        }
        rx.await
            .unwrap_or_else(|_| Err(TranscribeError::new("batch coordinator stopped")))
    }
}

async fn run_batch_loop(
    inner: Arc<dyn Transcriber>,
    state: Arc<Mutex<QueueState>>,
    config: BatchConfig,
    space: Arc<Semaphore>,
    mut wake_rx: mpsc::UnboundedReceiver<()>,
) {
    let max_batch_size = config.batch_size.max(1);
    let mut limit = max_batch_size;
    let mut recovery_cooldown = 0_u32;
    let mut last_group: Option<BatchGroup> = None;
    let mut closed = false;
    loop {
        let has_pending = {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            !state.pending.is_empty()
        };
        if !has_pending {
            if closed {
                return;
            }
            match wake_rx.recv().await {
                Some(()) => {}
                None => {
                    closed = true;
                    let still_pending = !state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .pending
                        .is_empty();
                    if !still_pending {
                        return;
                    }
                }
            }
        }
        if config.batch_wait_ms > 0 {
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(config.batch_wait_ms);
            loop {
                let full = {
                    let state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    full_batch_ready(&state.pending, limit, last_group.as_ref())
                };
                if full {
                    break;
                }
                let sleep = tokio::time::sleep_until(deadline);
                tokio::pin!(sleep);
                tokio::select! {
                    () = &mut sleep => break,
                    message = wake_rx.recv() => {
                        if message.is_none() {
                            closed = true;
                            break;
                        }
                    }
                }
            }
        }
        let selected = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (selected, group) = select_clips(&mut state.pending, limit, last_group.as_ref());
            let released: usize = selected.iter().map(|clip| clip.audio.len()).sum();
            state.queued_bytes = state.queued_bytes.saturating_sub(released);
            last_group = group;
            selected
        };
        if selected.is_empty() {
            if closed {
                let still_pending = !state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pending
                    .is_empty();
                if !still_pending {
                    return;
                }
            }
            continue;
        }
        let permits: usize = selected.iter().map(|clip| clip.reserved_bytes).sum();
        if permits > 0 {
            space.add_permits(permits);
        }
        dispatch_batch(
            &inner,
            &state,
            selected,
            &mut limit,
            max_batch_size,
            &mut recovery_cooldown,
        )
        .await;
    }
}

fn seed_group(pending: &[PendingClip], avoid: Option<&BatchGroup>) -> Option<BatchGroup> {
    let mut oldest: BTreeMap<(String, u64), u64> = BTreeMap::new();
    for clip in pending {
        let key = (clip.policy_key.clone(), clip.bucket);
        let entry = oldest.entry(key).or_insert(clip.seq);
        *entry = (*entry).min(clip.seq);
    }
    let mut candidates: Vec<((String, u64), u64)> = oldest.into_iter().collect();
    if let Some(avoid) = avoid {
        let others: Vec<_> = candidates
            .iter()
            .filter(|((policy_key, bucket), _)| {
                !(policy_key == &avoid.policy_key && *bucket == avoid.bucket)
            })
            .cloned()
            .collect();
        if !others.is_empty() {
            candidates = others;
        }
    }
    candidates
        .into_iter()
        .min_by_key(|(_, seq)| *seq)
        .map(|((policy_key, bucket), _)| BatchGroup { policy_key, bucket })
}

fn full_batch_ready(pending: &[PendingClip], limit: usize, avoid: Option<&BatchGroup>) -> bool {
    let Some(group) = seed_group(pending, avoid) else {
        return false;
    };
    if limit <= 1 {
        return true;
    }
    pending
        .iter()
        .filter(|clip| clip.policy_key == group.policy_key && clip.bucket == group.bucket)
        .count()
        >= limit
}

fn select_clips(
    pending: &mut Vec<PendingClip>,
    limit: usize,
    avoid: Option<&BatchGroup>,
) -> (Vec<PendingClip>, Option<BatchGroup>) {
    if pending.is_empty() || limit == 0 {
        return (Vec::new(), None);
    }
    let Some(group) = seed_group(pending, avoid) else {
        return (Vec::new(), None);
    };
    let mut candidates: Vec<usize> = pending
        .iter()
        .enumerate()
        .filter(|(_, clip)| clip.policy_key == group.policy_key && clip.bucket == group.bucket)
        .map(|(index, _)| index)
        .collect();
    candidates.sort_by_key(|index| pending[*index].seq);
    let mut recording_order = Vec::new();
    let mut queues: BTreeMap<u64, VecDeque<usize>> = BTreeMap::new();
    for index in candidates {
        let recording = pending[index].recording_id;
        if !queues.contains_key(&recording) {
            recording_order.push(recording);
        }
        queues.entry(recording).or_default().push_back(index);
    }
    let mut selected_indices = Vec::with_capacity(limit);
    loop {
        let mut progressed = false;
        for recording in &recording_order {
            if selected_indices.len() >= limit {
                break;
            }
            if let Some(queue) = queues.get_mut(recording)
                && let Some(index) = queue.pop_front()
            {
                selected_indices.push(index);
                progressed = true;
            }
        }
        if selected_indices.len() >= limit || !progressed {
            break;
        }
    }
    let mut slots: Vec<Option<PendingClip>> = pending.drain(..).map(Some).collect();
    let selected: Vec<PendingClip> = selected_indices
        .into_iter()
        .filter_map(|index| slots.get_mut(index).and_then(Option::take))
        .collect();
    pending.extend(slots.into_iter().flatten());
    (selected, Some(group))
}

async fn dispatch_batch(
    inner: &Arc<dyn Transcriber>,
    state: &Arc<Mutex<QueueState>>,
    clips: Vec<PendingClip>,
    limit: &mut usize,
    max_batch_size: usize,
    recovery_cooldown: &mut u32,
) {
    let mut work = VecDeque::from([clips]);
    while let Some(mut clips) = work.pop_front() {
        if clips.len() > *limit {
            let tail = clips.split_off(*limit);
            work.push_front(tail);
        }
        let batch_size = clips.len();
        let policy = clips[0].policy.clone();
        let outcome = {
            let inputs: Vec<AudioInput<'_>> = clips
                .iter()
                .map(|clip| AudioInput {
                    bytes: &clip.audio,
                    media_type: &clip.media_type,
                })
                .collect();
            AssertUnwindSafe(inner.transcribe_batch(&inputs, &policy))
                .catch_unwind()
                .await
        };
        let Ok(batch_results) = outcome else {
            {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.metrics.batches_total = state.metrics.batches_total.saturating_add(1);
                state.metrics.clips_total = state
                    .metrics
                    .clips_total
                    .saturating_add(u64::try_from(batch_size).unwrap_or(u64::MAX));
                state.metrics.failed_clips_total = state
                    .metrics
                    .failed_clips_total
                    .saturating_add(u64::try_from(batch_size).unwrap_or(u64::MAX));
                state.metrics.max_observed_batch_size =
                    state.metrics.max_observed_batch_size.max(batch_size);
                state.metrics.current_batch_limit = *limit;
            }
            for clip in clips {
                let _ = clip
                    .tx
                    .send(Err(TranscribeError::new("ASR batch worker panicked")));
            }
            continue;
        };
        let mut results: VecDeque<Result<Transcript, TranscribeError>> = batch_results.into();
        let mut retry = Vec::new();
        let mut failed = 0_u64;
        let mut oom_retries = 0_u64;
        for clip in clips {
            let result = results.pop_front().unwrap_or_else(|| {
                Err(TranscribeError::new(
                    "model returned fewer batch results than clips",
                ))
            });
            match result {
                Ok(transcript) => {
                    let _ = clip.tx.send(Ok(transcript));
                }
                Err(error) if batch_size > 1 && is_out_of_memory_error(&error.0) => {
                    oom_retries = oom_retries.saturating_add(1);
                    retry.push(clip);
                }
                Err(error) => {
                    failed = failed.saturating_add(1);
                    let _ = clip.tx.send(Err(error));
                }
            }
        }
        if !retry.is_empty() {
            *limit = (*limit).min(batch_size / 2).max(1);
            *recovery_cooldown = OOM_RECOVERY_COOLDOWN_BATCHES;
        } else if failed == 0 && oom_retries == 0 && batch_size == *limit {
            if *recovery_cooldown > 0 {
                *recovery_cooldown -= 1;
            } else if *limit < max_batch_size {
                *limit = (*limit + 1).min(max_batch_size);
            }
        }
        {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.metrics.batches_total = state.metrics.batches_total.saturating_add(1);
            state.metrics.clips_total = state
                .metrics
                .clips_total
                .saturating_add(u64::try_from(batch_size).unwrap_or(u64::MAX));
            state.metrics.failed_clips_total =
                state.metrics.failed_clips_total.saturating_add(failed);
            state.metrics.oom_retries_total =
                state.metrics.oom_retries_total.saturating_add(oom_retries);
            state.metrics.max_observed_batch_size =
                state.metrics.max_observed_batch_size.max(batch_size);
            state.metrics.current_batch_limit = *limit;
        }
        if !retry.is_empty() {
            let mut retry = retry;
            while !retry.is_empty() {
                let take = retry.len().min(*limit);
                let chunk: Vec<PendingClip> = retry.drain(..take).collect();
                work.push_back(chunk);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(recording_id: u64, seq: u64, policy: &str, bucket: u64) -> PendingClip {
        let (tx, _rx) = oneshot::channel();
        PendingClip {
            recording_id,
            seq,
            policy_key: policy.to_owned(),
            policy: Arc::new(TranscribePolicy::default()),
            bucket,
            audio: vec![0; 16],
            media_type: "audio/wav".to_owned(),
            reserved_bytes: 0,
            tx,
        }
    }

    #[test]
    fn is_out_of_memory_error_matches_common_messages_without_false_positives() {
        assert!(is_out_of_memory_error("CUDA out of memory"));
        assert!(is_out_of_memory_error("ggml allocation failed"));
        assert!(is_out_of_memory_error("CUDNN_STATUS_OOM"));
        assert!(is_out_of_memory_error(&format!(
            "redacted engine failure{OOM_ERROR_MARKER}"
        )));
        assert!(!is_out_of_memory_error("classroom microphone failed"));
        assert!(!is_out_of_memory_error("model returned HTTP 500"));
    }

    #[test]
    fn selection_round_robins_recordings_and_groups_policy_and_length() {
        let mut queue = vec![
            pending(1, 0, "en", 0),
            pending(1, 1, "en", 0),
            pending(1, 2, "en", 0),
            pending(2, 3, "en", 0),
            pending(2, 4, "en", 0),
            pending(3, 5, "de", 0),
            pending(4, 6, "en", 1),
        ];
        let (selected, group) = select_clips(&mut queue, 3, None);
        let markers: Vec<(u64, u64)> = selected
            .iter()
            .map(|clip| (clip.recording_id, clip.seq))
            .collect();
        assert_eq!(markers, vec![(1, 0), (2, 3), (1, 1)]);
        assert_eq!(
            group,
            Some(BatchGroup {
                policy_key: "en".into(),
                bucket: 0
            })
        );
        let (next, next_group) = select_clips(&mut queue, 3, group.as_ref());
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].seq, 5, "different policy not mixed");
        assert_eq!(next_group.as_ref().unwrap().policy_key, "de");

        let (en_again, en_group) = select_clips(&mut queue, 3, next_group.as_ref());
        let en_markers: Vec<(u64, u64)> = en_again
            .iter()
            .map(|clip| (clip.recording_id, clip.seq))
            .collect();
        assert_eq!(en_markers, vec![(1, 2), (2, 4)]);
        assert_eq!(en_group.as_ref().unwrap().policy_key, "en");

        let (length_single, _) = select_clips(&mut queue, 4, en_group.as_ref());
        assert_eq!(length_single.len(), 1);
        assert_eq!(length_single[0].seq, 6, "different length bucket not mixed");
    }

    #[test]
    fn selection_rotates_across_groups_so_one_bucket_cannot_starve_another() {
        let mut queue = vec![
            pending(1, 0, "en", 0),
            pending(1, 1, "en", 0),
            pending(1, 2, "en", 0),
            pending(1, 3, "en", 0),
            pending(2, 4, "en", 1),
        ];
        let (first, first_group) = select_clips(&mut queue, 1, None);
        assert_eq!(first[0].seq, 0);
        assert_eq!(first_group.as_ref().unwrap().bucket, 0);
        let (second, second_group) = select_clips(&mut queue, 1, first_group.as_ref());
        assert_eq!(
            second[0].seq, 4,
            "waiting different-length bucket must not starve behind busy bucket"
        );
        assert_eq!(second_group.as_ref().unwrap().bucket, 1);
        let (third, _) = select_clips(&mut queue, 1, second_group.as_ref());
        assert_eq!(third[0].seq, 1);
    }

    #[test]
    fn full_batch_ready_requires_matching_policy_and_bucket() {
        let queue = vec![
            pending(1, 0, "en", 0),
            pending(1, 1, "en", 0),
            pending(2, 2, "en", 1),
        ];
        assert!(!full_batch_ready(&queue, 3, None));
        assert!(full_batch_ready(&queue, 2, None));
    }

    #[test]
    fn tenant_isolation_key_partitions_batch_group() {
        let policy_a = TranscribePolicy {
            language: Some("en".into()),
            batch_isolation_key: Some("tenant-a:app".into()),
            ..TranscribePolicy::default()
        };
        let policy_b = TranscribePolicy {
            language: Some("en".into()),
            batch_isolation_key: Some("tenant-b:app".into()),
            ..TranscribePolicy::default()
        };
        let key_a = format!(
            "{}\0{}",
            policy_a.batch_isolation_key.as_deref().unwrap_or_default(),
            serde_json::to_string(&policy_a).unwrap()
        );
        let key_b = format!(
            "{}\0{}",
            policy_b.batch_isolation_key.as_deref().unwrap_or_default(),
            serde_json::to_string(&policy_b).unwrap()
        );
        assert_ne!(key_a, key_b);
    }
}
