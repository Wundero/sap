//! Child-side request loop and engine abstraction.

use std::io::{BufRead, Write};

use sap_domain::Transcript;

use crate::protocol::{
    ChildRequest, ChildResponse, Clip, ClipResult, LoadedModel, ModelSpec, PROTOCOL_VERSION,
    read_frame, write_frame,
};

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
    /// # Errors
    ///
    /// Returns a plain per-clip error message for ordinary model failures.
    fn transcribe(&self, model: &str, clip: &Clip) -> Result<Transcript, String>;
}

/// Runs the child protocol until shutdown or stdin EOF.
///
/// A healthy child starts by writing `Ready`, then serves requests one line at
/// a time. EOF exits cleanly so a parent crash cannot leave an orphaned
/// GPU-owning child behind.
///
/// # Errors
///
/// Returns a transport or JSON framing error from the stdin/stdout streams.
pub fn run_child_loop<E: Engine + ?Sized, R: BufRead, W: Write>(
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
    loop {
        let Some(request) = read_frame::<_, ChildRequest>(reader)? else {
            return Ok(());
        };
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
                write_frame(writer, &response)?;
            }
            ChildRequest::Unload { request_id, model } => {
                let response = match engine.unload(&model) {
                    Ok(()) => ChildResponse::Unloaded { request_id, model },
                    Err(message) => ChildResponse::Error {
                        request_id: Some(request_id),
                        message,
                    },
                };
                write_frame(writer, &response)?;
            }
            ChildRequest::Transcribe {
                request_id,
                model,
                clips,
            } => {
                let clips = clips
                    .iter()
                    .map(|clip| match engine.transcribe(&model, clip) {
                        Ok(transcript) => ClipResult::Ok { transcript },
                        Err(message) => ClipResult::Error { message },
                    })
                    .collect();
                write_frame(writer, &ChildResponse::Result { request_id, clips })?;
            }
            ChildRequest::Ping { request_id } => {
                write_frame(writer, &ChildResponse::Pong { request_id })?;
            }
            ChildRequest::Shutdown => return Ok(()),
        }
    }
}
