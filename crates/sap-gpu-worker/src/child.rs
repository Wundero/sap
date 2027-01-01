//! Child-side request loop and engine abstraction.

use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::Mutex;

use sap_domain::Transcript;

use crate::protocol::{
    ChildRequest, ChildResponse, Clip, ClipResult, LoadedModel, ModelSpec, PROTOCOL_VERSION,
    read_frame, write_frame,
};

/// Cooperative cancellation handle passed to one transcription request.
#[cfg(feature = "engine")]
pub type CancelHandle = transcribe_cpp::CancelToken;

/// Cooperative cancellation handle used when the native engine feature is off.
#[cfg(not(feature = "engine"))]
#[derive(Debug, Clone, Default)]
pub struct CancelHandle {
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(not(feature = "engine"))]
impl CancelHandle {
    /// Creates a fresh, uncancelled handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation.
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Returns whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Clears a previous cancellation request.
    pub fn reset(&self) {
        self.cancelled
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Model execution engine hosted inside the child process.
///
/// Implementations are only called from one child process at a time. Normal
/// model errors are returned as `Err(String)` and keep the child alive; process
/// aborts, panics that terminate the child, or hangs are handled by the parent.
pub trait Engine: Send + Sync {
    /// Loads or replaces a model in this child.
    ///
    /// # Errors
    ///
    /// Returns a plain error message when the model cannot be loaded; the child
    /// stays alive and reports the failure to the parent.
    fn load(&self, spec: &ModelSpec) -> Result<LoadedModel, String>;

    /// Unloads a model, releasing its GPU memory.
    ///
    /// # Errors
    ///
    /// Returns a plain error message when the model is not loaded or cannot be released.
    fn unload(&self, model: &str) -> Result<(), String>;

    /// Transcribes one clip with a loaded model.
    ///
    /// `cancel` is replaced for each request and may be triggered from the
    /// protocol reader thread while the engine is running.
    ///
    /// # Errors
    ///
    /// Returns a plain per-clip error message for ordinary model failures or
    /// when the request was cancelled.
    fn transcribe(
        &self,
        model: &str,
        clip: &Clip,
        cancel: &CancelHandle,
    ) -> Result<Transcript, String>;

    /// Transcribes a batch of clips in order, isolating per-clip failures.
    ///
    /// Implementations may override this to run a batched model path; the
    /// default runs each clip sequentially with the same cancellation handle.
    fn transcribe_batch(
        &self,
        model: &str,
        clips: &[Clip],
        cancel: &CancelHandle,
    ) -> Vec<Result<Transcript, String>> {
        clips
            .iter()
            .map(|clip| self.transcribe(model, clip, cancel))
            .collect()
    }
}

#[derive(Debug, Default)]
struct CancelState {
    inner: Mutex<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    active: Option<(u64, CancelHandle)>,
    pending: BTreeSet<u64>,
}

impl CancelState {
    fn begin(&self, request_id: u64) -> CancelHandle {
        let handle = CancelHandle::new();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.pending.remove(&request_id) {
            handle.cancel();
        }
        inner.active = Some((request_id, handle.clone()));
        handle
    }

    fn cancel(&self, request_id: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((active_id, handle)) = &inner.active
            && *active_id == request_id
        {
            handle.cancel();
        } else if inner.pending.len() < 64 {
            inner.pending.insert(request_id);
        }
    }

    fn end(&self, request_id: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner
            .active
            .as_ref()
            .is_some_and(|(active_id, _)| *active_id == request_id)
        {
            inner.active = None;
        }
    }
}

/// Runs the child protocol until shutdown or stdin EOF.
///
/// A healthy child starts by writing `Ready`, then serves requests one line at
/// a time. Stdin is read on a dedicated thread so `Cancel` can interrupt a
/// blocking model transcription. EOF exits cleanly so a parent crash cannot
/// leave an orphaned GPU-owning child behind.
///
/// # Errors
///
/// Returns a transport or JSON framing error from the stdin/stdout streams.
pub fn run_child_loop<E: Engine + ?Sized, R: BufRead + Send, W: Write>(
    engine: &E,
    reader: &mut R,
    writer: &mut W,
) -> std::io::Result<()> {
    write_frame(
        writer,
        &ChildResponse::Ready {
            protocol: PROTOCOL_VERSION,
        },
    )?;
    let (sender, receiver) = std::sync::mpsc::channel::<std::io::Result<Option<ChildRequest>>>();
    let cancel = Arc::new(CancelState::default());
    std::thread::scope(|scope| {
        let reader_cancel = Arc::clone(&cancel);
        let reader_thread = scope.spawn(move || {
            loop {
                match read_frame::<_, ChildRequest>(reader) {
                    Ok(Some(ChildRequest::Cancel { request_id })) => {
                        reader_cancel.cancel(request_id);
                    }
                    Ok(Some(ChildRequest::Shutdown)) => {
                        let _ = sender.send(Ok(Some(ChildRequest::Shutdown)));
                        return;
                    }
                    Ok(Some(request)) => {
                        if sender.send(Ok(Some(request))).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        let _ = sender.send(Ok(None));
                        return;
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        return;
                    }
                }
            }
        });
        let result = loop {
            match receiver.recv() {
                Ok(Ok(Some(request))) => {
                    if let Err(error) = handle_request(engine, request, &cancel, writer) {
                        break Err(error);
                    }
                }
                Ok(Ok(None)) | Err(_) => break Ok(()),
                Ok(Err(error)) => break Err(error),
            }
        };
        result?;
        drop(reader_thread);
        Ok(())
    })
}

fn handle_request<E: Engine + ?Sized, W: Write>(
    engine: &E,
    request: ChildRequest,
    cancel: &CancelState,
    writer: &mut W,
) -> std::io::Result<()> {
    match request {
        ChildRequest::Load { request_id, models } => {
            let mut loaded = Vec::with_capacity(models.len());
            let mut error = None;
            for spec in &models {
                match engine.load(spec) {
                    Ok(model) => loaded.push(model),
                    Err(message) => {
                        error = Some(message);
                        break;
                    }
                }
            }
            let response = error.map_or(
                ChildResponse::Loaded {
                    request_id,
                    models: loaded,
                },
                |message| ChildResponse::Error {
                    request_id: Some(request_id),
                    message,
                },
            );
            write_frame(writer, &response)
        }
        ChildRequest::Unload { request_id, model } => {
            let response = match engine.unload(&model) {
                Ok(()) => ChildResponse::Unloaded { request_id, model },
                Err(message) => ChildResponse::Error {
                    request_id: Some(request_id),
                    message,
                },
            };
            write_frame(writer, &response)
        }
        ChildRequest::Transcribe {
            request_id,
            model,
            clips,
        } => {
            let token = cancel.begin(request_id);
            let clips = engine
                .transcribe_batch(&model, &clips, &token)
                .into_iter()
                .map(|result| match result {
                    Ok(transcript) => ClipResult::Ok { transcript },
                    Err(message) => ClipResult::Error { message },
                })
                .collect();
            cancel.end(request_id);
            write_frame(writer, &ChildResponse::Result { request_id, clips })
        }
        ChildRequest::Ping { request_id } => {
            write_frame(writer, &ChildResponse::Pong { request_id })
        }
        ChildRequest::Cancel { .. } | ChildRequest::Shutdown => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use crate::protocol::ClipPolicy;

    struct BlockingEngine {
        started: mpsc::Sender<u64>,
        calls: AtomicUsize,
    }

    impl Engine for BlockingEngine {
        fn load(&self, spec: &ModelSpec) -> Result<LoadedModel, String> {
            Ok(LoadedModel {
                id: spec.id.clone(),
                version: spec.version.clone(),
                precision: spec.precision.clone(),
                backend: Some("fake".into()),
                device: None,
            })
        }

        fn unload(&self, _model: &str) -> Result<(), String> {
            Ok(())
        }

        fn transcribe(
            &self,
            _model: &str,
            clip: &Clip,
            cancel: &CancelHandle,
        ) -> Result<Transcript, String> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.started.send(call as u64);
            if clip.audio.starts_with(b"BLOCK") {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !cancel.is_cancelled() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                if cancel.is_cancelled() {
                    return Err("transcription aborted by cancel token".into());
                }
                return Err("transcription timed out waiting for cancel".into());
            }
            if cancel.is_cancelled() {
                return Err("stale cancel token".into());
            }
            Ok(Transcript {
                language_evidence: None,
                status: sap_domain::TranscriptStatus::Final,
                language: clip.policy.language.clone(),
                languages: Vec::new(),
                utterances: Vec::new(),
                model_provenance: Vec::new(),
                skipped_speaker_ids: Vec::new(),
                warnings: Vec::new(),
                skipped_audio_ms: 0,
                speech_disagreements: Vec::new(),
                second_check_model_ms: None,
                invented_text_removed: sap_domain::InventedTextRemovals::default(),
            })
        }
    }

    #[test]
    fn cancel_interrupts_blocked_transcribe_and_child_handles_next_request() {
        let (request_reader, mut request_writer) = std::io::pipe().unwrap();
        let (response_reader, response_writer) = std::io::pipe().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let engine = BlockingEngine {
            started: started_tx,
            calls: AtomicUsize::new(0),
        };
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(request_reader);
            let mut writer = response_writer;
            run_child_loop(&engine, &mut reader, &mut writer)
        });
        let mut responses = BufReader::new(response_reader);
        let ready: ChildResponse = read_frame(&mut responses).unwrap().unwrap();
        assert!(matches!(ready, ChildResponse::Ready { .. }));

        let spec = ModelSpec {
            id: "asr".into(),
            version: "1.0.0".into(),
            precision: "q4".into(),
            architecture: None,
            weights_path: "/tmp/asr.gguf".into(),
            backend: "fake".into(),
            device: None,
            gpu_memory_mb: None,
        };
        write_frame(
            &mut request_writer,
            &ChildRequest::Load {
                request_id: 1,
                models: vec![spec],
            },
        )
        .unwrap();
        let loaded: ChildResponse = read_frame(&mut responses).unwrap().unwrap();
        assert!(matches!(loaded, ChildResponse::Loaded { .. }));

        let clip = |audio: &[u8]| Clip {
            audio: audio.to_vec(),
            policy: ClipPolicy::default(),
        };
        write_frame(
            &mut request_writer,
            &ChildRequest::Transcribe {
                request_id: 2,
                model: "asr".into(),
                clips: vec![clip(b"BLOCK")],
            },
        )
        .unwrap();
        started_rx.recv().unwrap();
        write_frame(&mut request_writer, &ChildRequest::Cancel { request_id: 2 }).unwrap();
        let aborted: ChildResponse = read_frame(&mut responses).unwrap().unwrap();
        match aborted {
            ChildResponse::Result { request_id, clips } => {
                assert_eq!(request_id, 2);
                assert!(matches!(
                    &clips[0],
                    ClipResult::Error { message } if message.contains("aborted")
                ));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        write_frame(
            &mut request_writer,
            &ChildRequest::Transcribe {
                request_id: 3,
                model: "asr".into(),
                clips: vec![clip(b"ok")],
            },
        )
        .unwrap();
        let reused: ChildResponse = read_frame(&mut responses).unwrap().unwrap();
        match reused {
            ChildResponse::Result { request_id, clips } => {
                assert_eq!(request_id, 3);
                assert!(matches!(clips[0], ClipResult::Ok { .. }));
            }
            other => panic!("unexpected response: {other:?}"),
        }
        write_frame(&mut request_writer, &ChildRequest::Shutdown).unwrap();
        handle.join().unwrap().unwrap();
    }
}
