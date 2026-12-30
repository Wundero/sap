//! Dedicated iroh application protocol for gateway session forwarding.
//!
//! One bidirectional QUIC stream carries a JSON request/accept handshake followed by
//! bounded WebSocket message frames. The connection is encrypted by iroh and admitted
//! with the cluster allowlist or shared-secret HMAC proof.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::JoinHandle;

use crate::error::ClusterError;
use crate::forward::{
    ForwardFrame, ForwardIo, ForwardLimits, ForwardReceiver, ForwardRefusal, ForwardRequestHeader,
    ForwardSender, ForwardService,
};
use crate::id::NodeId;
use crate::remote_wire::{finish_stream, read_frame, write_frame};

/// ALPN for the encrypted gateway session forwarding protocol.
pub const FORWARD_ALPN: &[u8] = b"/sap/forward/1";

const FRAME_REQUEST: u8 = 1;
const FRAME_ACCEPTED: u8 = 2;
const FRAME_REFUSED: u8 = 3;
const FRAME_FAILED: u8 = 4;
const FRAME_TEXT: u8 = 5;
const FRAME_BINARY: u8 = 6;
const FRAME_CLOSE: u8 = 7;
const FRAME_PING: u8 = 8;
const FRAME_PONG: u8 = 9;

const FINISH_GRACE: Duration = Duration::from_secs(5);

fn request_frame_limit(limits: &ForwardLimits) -> usize {
    // The wire request envelope is admitted against the header bound so unauthenticated
    // peers cannot force a large pre-admission allocation.
    limits.max_header_bytes.max(1)
}

#[derive(Serialize, Deserialize)]
struct WireRequest {
    header: ForwardRequestHeader,
    #[serde(default)]
    proof: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
enum ForwardControl {
    Accepted { executor: NodeId },
    Refused { refusal: ForwardRefusal },
    Failed { reason: String },
}

#[derive(Serialize, Deserialize)]
struct ClosePayload {
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    reason: String,
}

fn encode_control(control: &ForwardControl) -> Result<Vec<u8>, ClusterError> {
    serde_json::to_vec(control).map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

fn decode_control<T: serde::de::DeserializeOwned>(payload: &[u8]) -> Result<T, ClusterError> {
    serde_json::from_slice(payload)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

async fn write_control<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    control: &ForwardControl,
    max_payload: usize,
) -> Result<(), ClusterError> {
    let payload = encode_control(control)?;
    write_frame(writer, kind, &payload, max_payload).await
}

async fn send_control_and_finish(
    send: &mut iroh::endpoint::SendStream,
    kind: u8,
    control: &ForwardControl,
) {
    let _ = write_control(send, kind, control, 64 * 1024).await;
    finish_stream(send).await;
}

fn encode_frame(frame: &ForwardFrame, max_frame: usize) -> Result<(u8, Vec<u8>), ClusterError> {
    let (kind, payload) = match frame {
        ForwardFrame::Text(text) => (FRAME_TEXT, text.as_bytes().to_vec()),
        ForwardFrame::Binary(bytes) => (FRAME_BINARY, bytes.to_vec()),
        ForwardFrame::Close { code, reason } => (
            FRAME_CLOSE,
            serde_json::to_vec(&ClosePayload {
                code: *code,
                reason: reason.clone(),
            })
            .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?,
        ),
        ForwardFrame::Ping(bytes) => (FRAME_PING, bytes.to_vec()),
        ForwardFrame::Pong(bytes) => (FRAME_PONG, bytes.to_vec()),
    };
    if payload.len() > max_frame {
        return Err(ClusterError::RemoteLimit {
            limit: u64::try_from(max_frame).unwrap_or(u64::MAX),
        });
    }
    Ok((kind, payload))
}

fn decode_frame(kind: u8, payload: Vec<u8>) -> Result<ForwardFrame, ClusterError> {
    match kind {
        FRAME_TEXT => String::from_utf8(payload)
            .map(ForwardFrame::Text)
            .map_err(|_| ClusterError::MalformedMessage("forward text frame is not UTF-8".into())),
        FRAME_BINARY => Ok(ForwardFrame::Binary(Bytes::from(payload))),
        FRAME_CLOSE => {
            let close: ClosePayload = decode_control(&payload)?;
            Ok(ForwardFrame::Close {
                code: close.code,
                reason: close.reason,
            })
        }
        FRAME_PING => Ok(ForwardFrame::Ping(Bytes::from(payload))),
        FRAME_PONG => Ok(ForwardFrame::Pong(Bytes::from(payload))),
        other => Err(ClusterError::MalformedMessage(format!(
            "unexpected forward frame {other}"
        ))),
    }
}

fn touch(activity: &Mutex<std::time::Instant>) {
    *activity.lock().unwrap_or_else(PoisonError::into_inner) = std::time::Instant::now();
}

fn elapsed(activity: &Mutex<std::time::Instant>) -> Duration {
    activity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .elapsed()
}

async fn wait_for_idle(activity: Arc<Mutex<std::time::Instant>>, idle: Duration) {
    loop {
        let elapsed = elapsed(&activity);
        if elapsed >= idle {
            return;
        }
        let remaining = idle.saturating_sub(elapsed);
        let step = remaining
            .min(Duration::from_millis(50))
            .max(Duration::from_millis(1));
        tokio::time::sleep(step).await;
    }
}

/// Protocol handler registered on the iroh router under [`FORWARD_ALPN`].
pub(crate) struct ForwardProtocolHandler {
    service: Arc<ForwardService>,
}

impl std::fmt::Debug for ForwardProtocolHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ForwardProtocolHandler")
            .field("node_id", self.service.node_id())
            .finish()
    }
}

impl ForwardProtocolHandler {
    pub(crate) fn new(service: Arc<ForwardService>) -> Self {
        Self { service }
    }
}

impl ProtocolHandler for ForwardProtocolHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let Some(front_door) = self.service.try_front_door() else {
            connection.close(2_u32.into(), b"overloaded");
            return Ok(());
        };
        let permit = self.service.try_connection();
        serve_connection(self.service.clone(), connection, permit, front_door)
            .await
            .map_err(AcceptError::from_err)
    }
}

async fn refuse(
    send: &mut iroh::endpoint::SendStream,
    connection: &Connection,
    deadline: tokio::time::Instant,
    refusal: ForwardRefusal,
) {
    if tokio::time::timeout_at(
        deadline,
        send_control_and_finish(send, FRAME_REFUSED, &ForwardControl::Refused { refusal }),
    )
    .await
    .is_err()
    {
        connection.close(3_u32.into(), b"handshake timeout");
    }
}

async fn serve_connection(
    service: Arc<ForwardService>,
    connection: Connection,
    permit: Option<OwnedSemaphorePermit>,
    _front_door: OwnedSemaphorePermit,
) -> Result<(), ClusterError> {
    let requester = NodeId::from_endpoint_id(connection.remote_id());
    let limits = service.limits().clone();
    let deadline = tokio::time::Instant::now() + limits.handshake_timeout;
    let (mut send, mut recv) = match tokio::time::timeout_at(deadline, connection.accept_bi()).await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            tracing::debug!(%error, "forward protocol accept_bi failed");
            connection.close(4_u32.into(), b"handshake failed");
            return Ok(());
        }
        Err(_) => {
            connection.close(3_u32.into(), b"handshake timeout");
            return Ok(());
        }
    };
    let request_limit = request_frame_limit(&limits);
    let frame = match tokio::time::timeout_at(deadline, read_frame(&mut recv, request_limit)).await
    {
        Ok(Ok(frame)) => frame,
        Ok(Err(error)) => {
            refuse(
                &mut send,
                &connection,
                deadline,
                ForwardRefusal::InvalidRequest {
                    reason: error.to_string(),
                },
            )
            .await;
            return Ok(());
        }
        Err(_) => {
            connection.close(3_u32.into(), b"handshake timeout");
            return Ok(());
        }
    };
    let Some((kind, payload)) = frame else {
        return Ok(());
    };
    if kind != FRAME_REQUEST {
        refuse(
            &mut send,
            &connection,
            deadline,
            ForwardRefusal::InvalidRequest {
                reason: format!("expected request frame, got {kind}"),
            },
        )
        .await;
        return Ok(());
    }
    if payload.len() > limits.max_header_bytes {
        refuse(
            &mut send,
            &connection,
            deadline,
            ForwardRefusal::InvalidRequest {
                reason: format!("forward header exceeds {} bytes", limits.max_header_bytes),
            },
        )
        .await;
        return Ok(());
    }
    let wire: WireRequest = match decode_control(&payload) {
        Ok(wire) => wire,
        Err(error) => {
            refuse(
                &mut send,
                &connection,
                deadline,
                ForwardRefusal::InvalidRequest {
                    reason: error.to_string(),
                },
            )
            .await;
            return Ok(());
        }
    };
    if permit.is_none() {
        let refusal =
            match service.verify_admission(&requester, &wire.header, wire.proof.as_deref()) {
                Ok(()) => ForwardRefusal::Overloaded,
                Err(refusal) => refusal,
            };
        refuse(&mut send, &connection, deadline, refusal).await;
        return Ok(());
    }
    let accept = tokio::select! {
        result = tokio::time::timeout_at(
            deadline,
            service.accept(requester.clone(), wire.header.clone(), wire.proof),
        ) => match result {
            Ok(result) => result,
            Err(_) => {
                connection.close(3_u32.into(), b"handshake timeout");
                return Ok(());
            }
        },
        closed = connection.closed() => {
            tracing::debug!(%closed, "forward client disconnected during handshake");
            return Ok(());
        }
    };
    if let Err(refusal) = accept {
        refuse(&mut send, &connection, deadline, refusal).await;
        return Ok(());
    }
    match tokio::time::timeout_at(
        deadline,
        write_control(
            &mut send,
            FRAME_ACCEPTED,
            &ForwardControl::Accepted {
                executor: service.node_id().clone(),
            },
            64 * 1024,
        ),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            connection.close(3_u32.into(), b"handshake timeout");
            return Ok(());
        }
    }
    let _permit = permit;

    let capacity = limits.channel_capacity.max(1);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(capacity);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(capacity);
    let activity = Arc::new(Mutex::new(std::time::Instant::now()));

    let read_activity = activity.clone();
    let read_connection = connection.clone();
    let read_idle = limits.idle_timeout;
    let max_frame = limits.max_frame_bytes;
    let pump_in: JoinHandle<()> = tokio::spawn(async move {
        loop {
            let read = tokio::select! {
                frame = read_frame(&mut recv, max_frame) => frame,
                () = wait_for_idle(read_activity.clone(), read_idle) => {
                    let _ = in_tx
                        .send(Err(ClusterError::Runtime("forward idle timeout".into())))
                        .await;
                    read_connection.close(3_u32.into(), b"idle timeout");
                    return;
                }
            };
            let frame = match read {
                Ok(Some((kind, payload))) => match decode_frame(kind, payload) {
                    Ok(frame) => frame,
                    Err(error) => {
                        let _ = in_tx.send(Err(error)).await;
                        read_connection.close(4_u32.into(), b"protocol error");
                        return;
                    }
                },
                Ok(None) => return,
                Err(error) => {
                    let _ = in_tx.send(Err(error)).await;
                    return;
                }
            };
            touch(&read_activity);
            if in_tx.send(Ok(frame)).await.is_err() {
                return;
            }
        }
    });

    let write_activity = activity.clone();
    let write_connection = connection.clone();
    let write_idle = limits.idle_timeout;
    let pump_out: JoinHandle<()> = tokio::spawn(async move {
        let mut out_rx = out_rx;
        loop {
            let next = tokio::select! {
                frame = out_rx.recv() => frame,
                () = wait_for_idle(write_activity.clone(), write_idle) => {
                    write_connection.close(3_u32.into(), b"idle timeout");
                    return;
                }
            };
            match next {
                Some(Ok(frame)) => {
                    let (kind, payload) = match encode_frame(&frame, max_frame) {
                        Ok(encoded) => encoded,
                        Err(_) => {
                            write_connection.close(4_u32.into(), b"frame too large");
                            return;
                        }
                    };
                    if write_frame(&mut send, kind, &payload, max_frame)
                        .await
                        .is_err()
                    {
                        write_connection.close(4_u32.into(), b"write failed");
                        return;
                    }
                    touch(&write_activity);
                }
                Some(Err(_)) | None => {
                    finish_stream(&mut send).await;
                    return;
                }
            }
        }
    });

    let handler = service.handler();
    let io = ForwardIo {
        sender: ForwardSender::new(out_tx),
        receiver: ForwardReceiver::new(in_rx),
    };
    let mut run = Box::pin(handler.run(requester, wire.header, io));
    let closed = connection.closed();
    tokio::pin!(closed);
    let idle = wait_for_idle(activity.clone(), limits.idle_timeout);
    tokio::pin!(idle);
    tokio::select! {
        result = &mut run => {
            if let Err(error) = result {
                tracing::debug!(%error, "forward handler ended with error");
            }
        }
        closed = &mut closed => {
            tracing::debug!(%closed, "forward client closed connection");
        }
        () = &mut idle => {
            connection.close(3_u32.into(), b"idle timeout");
        }
    }
    drop(run);
    pump_in.abort();
    let _ = tokio::time::timeout(FINISH_GRACE, pump_out).await;
    connection.close(0_u32.into(), b"done");
    Ok(())
}

struct ConnectionGuard {
    connection: Connection,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.connection.close(0_u32.into(), b"closed");
    }
}

/// Accepted gateway-side forward connection.
pub struct ForwardConnection {
    sender: ForwardSender,
    receiver: ForwardReceiver,
    _guard: Arc<ConnectionGuard>,
}

impl ForwardConnection {
    /// Returns a cloneable sender for frames destined for the owner.
    #[must_use]
    pub fn sender(&self) -> ForwardSender {
        self.sender.clone()
    }

    /// Receives the next frame from the owner.
    pub async fn recv(&mut self) -> Option<Result<ForwardFrame, ClusterError>> {
        self.receiver.recv().await
    }
}

/// Opens an encrypted forward connection to `target` and completes the handshake.
///
/// # Errors
///
/// Returns [`ClusterError::ForwardRefused`] when the owner refuses admission, the
/// header, or the handler, and [`ClusterError::ForwardUnavailable`] on transport or
/// handshake failures.
pub async fn open_forward(
    endpoint: &Endpoint,
    target: &NodeId,
    header: ForwardRequestHeader,
    proof: Option<String>,
    limits: &ForwardLimits,
) -> Result<ForwardConnection, ClusterError> {
    let wire = WireRequest { header, proof };
    let payload = serde_json::to_vec(&wire)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
    if payload.len() > limits.max_header_bytes {
        return Err(ClusterError::ForwardRefused {
            node: target.clone(),
            refusal: ForwardRefusal::InvalidRequest {
                reason: format!("forward header exceeds {} bytes", limits.max_header_bytes),
            },
        });
    }
    let target_id = target.to_endpoint_id()?;
    let deadline = tokio::time::Instant::now() + limits.handshake_timeout;
    let handshake = async {
        let connection = endpoint
            .connect(target_id, FORWARD_ALPN)
            .await
            .map_err(|error| ClusterError::ForwardUnavailable {
                node: target.clone(),
                reason: format!("connect failed: {error}"),
            })?;
        let (mut send, mut recv) =
            connection
                .open_bi()
                .await
                .map_err(|error| ClusterError::ForwardUnavailable {
                    node: target.clone(),
                    reason: format!("open stream failed: {error}"),
                })?;
        let request_limit = request_frame_limit(limits);
        write_frame(&mut send, FRAME_REQUEST, &payload, request_limit)
            .await
            .map_err(|error| ClusterError::ForwardUnavailable {
                node: target.clone(),
                reason: error.to_string(),
            })?;
        let frame = read_frame(&mut recv, request_limit)
            .await
            .map_err(|error| ClusterError::ForwardUnavailable {
                node: target.clone(),
                reason: error.to_string(),
            })?;
        let Some((kind, payload)) = frame else {
            return Err(ClusterError::ForwardUnavailable {
                node: target.clone(),
                reason: "owner closed connection before responding".into(),
            });
        };
        let control: ForwardControl =
            decode_control(&payload).map_err(|error| ClusterError::ForwardUnavailable {
                node: target.clone(),
                reason: error.to_string(),
            })?;
        match (kind, control) {
            (FRAME_ACCEPTED, ForwardControl::Accepted { .. }) => Ok((connection, send, recv)),
            (FRAME_REFUSED, ForwardControl::Refused { refusal }) => {
                let _ = send.finish();
                connection.close(0_u32.into(), b"refused");
                Err(ClusterError::ForwardRefused {
                    node: target.clone(),
                    refusal,
                })
            }
            (FRAME_FAILED, ForwardControl::Failed { reason }) => {
                let _ = send.finish();
                connection.close(0_u32.into(), b"failed");
                Err(ClusterError::ForwardUnavailable {
                    node: target.clone(),
                    reason,
                })
            }
            (kind, _) => {
                connection.close(0_u32.into(), b"unexpected frame");
                Err(ClusterError::ForwardUnavailable {
                    node: target.clone(),
                    reason: format!("unexpected control frame {kind}"),
                })
            }
        }
    };
    let (connection, mut send, mut recv) = tokio::time::timeout_at(deadline, handshake)
        .await
        .map_err(|_| ClusterError::ForwardUnavailable {
            node: target.clone(),
            reason: "forward handshake timed out".into(),
        })??;

    let capacity = limits.channel_capacity.max(1);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(capacity);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(capacity);
    let activity = Arc::new(Mutex::new(std::time::Instant::now()));

    let read_activity = activity.clone();
    let read_connection = connection.clone();
    let read_idle = limits.idle_timeout;
    let max_frame = limits.max_frame_bytes;
    let pump_in = tokio::spawn(async move {
        loop {
            let read = tokio::select! {
                frame = read_frame(&mut recv, max_frame) => frame,
                () = wait_for_idle(read_activity.clone(), read_idle) => {
                    let _ = in_tx
                        .send(Err(ClusterError::Runtime("forward idle timeout".into())))
                        .await;
                    read_connection.close(3_u32.into(), b"idle timeout");
                    return;
                }
            };
            let frame = match read {
                Ok(Some((kind, payload))) => match decode_frame(kind, payload) {
                    Ok(frame) => frame,
                    Err(error) => {
                        let _ = in_tx.send(Err(error)).await;
                        return;
                    }
                },
                Ok(None) => return,
                Err(error) => {
                    let _ = in_tx.send(Err(error)).await;
                    return;
                }
            };
            touch(&read_activity);
            if in_tx.send(Ok(frame)).await.is_err() {
                return;
            }
        }
    });

    let write_activity = activity.clone();
    let write_connection = connection.clone();
    let write_idle = limits.idle_timeout;
    let pump_out = tokio::spawn(async move {
        let mut out_rx = out_rx;
        loop {
            let next = tokio::select! {
                frame = out_rx.recv() => frame,
                () = wait_for_idle(write_activity.clone(), write_idle) => {
                    write_connection.close(3_u32.into(), b"idle timeout");
                    return;
                }
            };
            match next {
                Some(Ok(frame)) => {
                    let (kind, payload) = match encode_frame(&frame, max_frame) {
                        Ok(encoded) => encoded,
                        Err(error) => {
                            write_connection.close(4_u32.into(), b"frame too large");
                            tracing::debug!(%error, "forward frame encode rejected");
                            return;
                        }
                    };
                    if write_frame(&mut send, kind, &payload, max_frame)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    touch(&write_activity);
                }
                Some(Err(_)) | None => {
                    finish_stream(&mut send).await;
                    return;
                }
            }
        }
    });
    let guard = Arc::new(ConnectionGuard {
        connection,
        tasks: vec![pump_in, pump_out],
    });
    Ok(ForwardConnection {
        sender: ForwardSender::new(out_tx),
        receiver: ForwardReceiver::new(in_rx),
        _guard: guard,
    })
}
