//! Dedicated iroh application protocol for remote model-step execution.
//!
//! The protocol uses its own ALPN so remote requests never share the gossip topic.
//! Each request opens one bidirectional QUIC stream and exchanges length-prefixed
//! control and data frames after an `Accepted`/`Refused` handshake.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use iroh::Endpoint;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::error::ClusterError;
use crate::id::NodeId;
use crate::remote::{
    RemoteAcceptedConnection, RemoteCompletion, RemoteEventStream, RemoteFailure,
    RemoteInputStream, RemoteOpen, RemoteRefusal, RemoteRequestHeader, RemoteServerEvent,
    RemoteService, RemoteTransport,
};

/// ALPN for the remote model-step execution protocol.
pub const REMOTE_ALPN: &[u8] = b"/sap/remote/1";

/// Maximum full wire frame payload accepted by either side of the remote protocol.
///
/// Header, chunk, and output limits are enforced on top of this framing bound, with
/// structured `PayloadTooLarge` failures instead of silent connection closes.
pub const REMOTE_MAX_FRAME_BYTES: usize = 1024 * 1024;

const FRAME_REQUEST: u8 = 1;
const FRAME_INPUT: u8 = 2;
const FRAME_INPUT_END: u8 = 3;
const FRAME_ACCEPTED: u8 = 0x81;
const FRAME_REFUSED: u8 = 0x82;
const FRAME_FAILED: u8 = 0x83;
const FRAME_OUTPUT: u8 = 0x84;
const FRAME_COMPLETED: u8 = 0x85;

const WIRE_CLIENT_CHANNEL: usize = 8;
const FINISH_GRACE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
struct WireRequest {
    header: RemoteRequestHeader,
    #[serde(default)]
    proof: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "control", rename_all = "snake_case")]
enum ServerControl {
    Accepted { executor: NodeId },
    Refused { refusal: RemoteRefusal },
    Failed { failure: RemoteFailure },
    Completed { completion: RemoteCompletion },
}

pub(crate) async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
    max_payload: usize,
) -> Result<(), ClusterError> {
    if payload.len() > max_payload {
        return Err(ClusterError::RemoteLimit {
            limit: u64::try_from(max_payload).unwrap_or(u64::MAX),
        });
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| ClusterError::MalformedMessage("frame exceeds u32 length".into()))?;
    writer
        .write_all(&[kind])
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    writer
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    writer
        .write_all(payload)
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    writer
        .flush()
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))
}

pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_payload: usize,
) -> Result<Option<(u8, Vec<u8>)>, ClusterError> {
    let mut kind = [0_u8; 1];
    match reader.read_exact(&mut kind).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(ClusterError::Runtime(error.to_string())),
    }
    let mut length = [0_u8; 4];
    reader
        .read_exact(&mut length)
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    let len = usize::try_from(u32::from_be_bytes(length))
        .map_err(|_| ClusterError::MalformedMessage("frame length overflow".into()))?;
    if len > max_payload {
        return Err(ClusterError::RemoteLimit {
            limit: u64::try_from(max_payload).unwrap_or(u64::MAX),
        });
    }
    let mut payload = vec![0_u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    Ok(Some((kind[0], payload)))
}

pub(crate) async fn finish_stream(send: &mut SendStream) {
    let _ = send.finish();
    let _ = tokio::time::timeout(FINISH_GRACE, send.stopped()).await;
}

fn encode_control(control: &ServerControl) -> Result<Vec<u8>, ClusterError> {
    serde_json::to_vec(control).map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> Result<T, ClusterError> {
    serde_json::from_slice(payload)
        .map_err(|error| ClusterError::MalformedMessage(error.to_string()))
}

async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    control: &ServerControl,
    max_payload: usize,
) -> Result<(), ClusterError> {
    let payload = encode_control(control)?;
    write_frame(writer, kind, &payload, max_payload).await
}

async fn send_control_and_finish(send: &mut SendStream, kind: u8, control: &ServerControl) {
    let _ = write_control(send, kind, control, REMOTE_MAX_FRAME_BYTES).await;
    finish_stream(send).await;
}

async fn send_failure_and_finish(send: &mut SendStream, failure: RemoteFailure) {
    send_control_and_finish(send, FRAME_FAILED, &ServerControl::Failed { failure }).await;
}

/// Protocol handler registered on the iroh router under [`REMOTE_ALPN`].
pub(crate) struct RemoteProtocolHandler {
    service: Arc<RemoteService>,
}

impl std::fmt::Debug for RemoteProtocolHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteProtocolHandler")
            .field("node_id", self.service.node_id())
            .finish()
    }
}

impl RemoteProtocolHandler {
    pub(crate) fn new(service: Arc<RemoteService>) -> Self {
        Self { service }
    }
}

impl ProtocolHandler for RemoteProtocolHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let Some(_connection_permit) = self.service.try_connection() else {
            connection.close(2_u32.into(), b"too many connections");
            return Ok(());
        };
        serve_connection(self.service.clone(), connection)
            .await
            .map_err(AcceptError::from_err)
    }
}

#[derive(Clone, Debug)]
enum InputTermination {
    Cancelled,
    Limit(u64),
    Malformed(String),
}

impl InputTermination {
    fn into_error(self) -> ClusterError {
        match self {
            Self::Cancelled => ClusterError::RemoteCancelled,
            Self::Limit(limit) => ClusterError::RemoteLimit { limit },
            Self::Malformed(message) => ClusterError::MalformedMessage(message),
        }
    }
}

struct InputSignal {
    termination: Arc<Mutex<Option<InputTermination>>>,
}

impl InputSignal {
    fn new() -> Self {
        Self {
            termination: Arc::new(Mutex::new(None)),
        }
    }

    fn terminate(&self, termination: InputTermination) {
        *self
            .termination
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(termination);
    }

    fn stream(&self, rx: mpsc::Receiver<Result<Bytes, ClusterError>>) -> ChannelInputStream {
        ChannelInputStream {
            rx,
            termination: self.termination.clone(),
            emitted: false,
        }
    }
}

enum PumpOutcome {
    Complete,
    Cancelled,
}

async fn serve_connection(
    service: Arc<RemoteService>,
    connection: Connection,
) -> Result<(), ClusterError> {
    let requester = NodeId::from_endpoint_id(connection.remote_id());
    let limits = service.limits().clone();
    let deadline = tokio::time::Instant::now() + limits.handshake_timeout;
    let (mut send, mut recv) = match tokio::time::timeout_at(deadline, connection.accept_bi()).await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            tracing::debug!(%error, "remote protocol accept_bi failed");
            connection.close(4_u32.into(), b"handshake failed");
            return Ok(());
        }
        Err(_) => {
            connection.close(3_u32.into(), b"handshake timeout");
            return Ok(());
        }
    };
    let frame = match tokio::time::timeout_at(
        deadline,
        read_frame(&mut recv, REMOTE_MAX_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(frame)) => frame,
        Ok(Err(ClusterError::RemoteLimit { limit })) => {
            send_failure_and_finish(&mut send, RemoteFailure::PayloadTooLarge { limit }).await;
            return Ok(());
        }
        Ok(Err(error)) => {
            tracing::debug!(%error, "remote protocol handshake read failed");
            connection.close(4_u32.into(), b"handshake failed");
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
        send_control_and_finish(
            &mut send,
            FRAME_REFUSED,
            &ServerControl::Refused {
                refusal: RemoteRefusal::InvalidRequest {
                    reason: format!("expected request frame, got {kind}"),
                },
            },
        )
        .await;
        return Ok(());
    }
    if payload.len() > limits.max_header_bytes {
        send_failure_and_finish(
            &mut send,
            RemoteFailure::PayloadTooLarge {
                limit: u64::try_from(limits.max_header_bytes).unwrap_or(u64::MAX),
            },
        )
        .await;
        return Ok(());
    }
    let wire: WireRequest = match decode_control(&payload) {
        Ok(wire) => wire,
        Err(error) => {
            send_control_and_finish(
                &mut send,
                FRAME_REFUSED,
                &ServerControl::Refused {
                    refusal: RemoteRefusal::InvalidRequest {
                        reason: error.to_string(),
                    },
                },
            )
            .await;
            return Ok(());
        }
    };
    let accept_result = tokio::select! {
        result = service.accept(requester, wire.header, wire.proof) => result,
        closed = connection.closed() => {
            tracing::debug!(%closed, "remote client disconnected while waiting for acceptance");
            return Ok(());
        }
    };
    let accepted = match accept_result {
        crate::remote::RemoteAccept::Refused(refusal) => {
            send_control_and_finish(
                &mut send,
                FRAME_REFUSED,
                &ServerControl::Refused { refusal },
            )
            .await;
            return Ok(());
        }
        crate::remote::RemoteAccept::Failed(failure) => {
            send_failure_and_finish(&mut send, failure).await;
            return Ok(());
        }
        crate::remote::RemoteAccept::Accepted(accepted) => *accepted,
    };
    let executor = accepted.executor().clone();
    let control = ServerControl::Accepted { executor };
    write_control(&mut send, FRAME_ACCEPTED, &control, REMOTE_MAX_FRAME_BYTES).await?;

    let (input_tx, input_rx) = mpsc::channel(limits.channel_capacity.max(1));
    let input_signal = InputSignal::new();
    let input: RemoteInputStream = Box::pin(input_signal.stream(input_rx));
    let mut events = service.execute(accepted, input);

    let pump_limits = limits.clone();
    let pump_input = async move {
        let mut total = 0_u64;
        let outcome = loop {
            match read_frame(&mut recv, REMOTE_MAX_FRAME_BYTES).await {
                Ok(None) => {
                    input_signal.terminate(InputTermination::Cancelled);
                    break PumpOutcome::Complete;
                }
                Ok(Some((FRAME_INPUT, payload))) => {
                    if payload.len() > pump_limits.max_chunk_bytes {
                        input_signal.terminate(InputTermination::Limit(
                            u64::try_from(pump_limits.max_chunk_bytes).unwrap_or(u64::MAX),
                        ));
                        break PumpOutcome::Complete;
                    }
                    let len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
                    total = total.saturating_add(len);
                    if total > pump_limits.max_input_bytes {
                        input_signal
                            .terminate(InputTermination::Limit(pump_limits.max_input_bytes));
                        break PumpOutcome::Complete;
                    }
                    if input_tx.send(Ok(Bytes::from(payload))).await.is_err() {
                        break PumpOutcome::Complete;
                    }
                }
                Ok(Some((FRAME_INPUT_END, _))) => break PumpOutcome::Complete,
                Ok(Some((kind, _))) => {
                    input_signal.terminate(InputTermination::Malformed(format!(
                        "unexpected client frame {kind}"
                    )));
                    break PumpOutcome::Complete;
                }
                Err(ClusterError::RemoteLimit { limit }) => {
                    input_signal.terminate(InputTermination::Limit(limit));
                    break PumpOutcome::Complete;
                }
                Err(error) => {
                    tracing::debug!(%error, "remote input read failed");
                    input_signal.terminate(InputTermination::Cancelled);
                    break PumpOutcome::Cancelled;
                }
            }
        };
        drop(input_tx);
        outcome
    };
    let write_limits = limits.clone();
    let write_events = async move {
        while let Some(event) = events.recv().await {
            match event {
                Ok(RemoteServerEvent::Output(bytes)) => {
                    write_frame(
                        &mut send,
                        FRAME_OUTPUT,
                        &bytes,
                        write_limits.max_chunk_bytes,
                    )
                    .await?;
                }
                Ok(RemoteServerEvent::Completed(completion)) => {
                    let control = ServerControl::Completed { completion };
                    write_control(&mut send, FRAME_COMPLETED, &control, REMOTE_MAX_FRAME_BYTES)
                        .await?;
                    break;
                }
                Err(failure) => {
                    let control = ServerControl::Failed { failure };
                    write_control(&mut send, FRAME_FAILED, &control, REMOTE_MAX_FRAME_BYTES)
                        .await?;
                    break;
                }
            }
        }
        finish_stream(&mut send).await;
        Ok::<(), ClusterError>(())
    };
    tokio::pin!(pump_input);
    tokio::pin!(write_events);
    tokio::select! {
        outcome = &mut pump_input => {
            match outcome {
                PumpOutcome::Complete => {
                    if let Err(error) = (&mut write_events).await {
                        tracing::debug!(%error, "remote output writer ended with error");
                    }
                }
                PumpOutcome::Cancelled => {
                    connection.close(4_u32.into(), b"cancelled");
                }
            }
        }
        result = &mut write_events => {
            if let Err(error) = result {
                tracing::debug!(%error, "remote output writer ended with error");
            }
        }
    }
    Ok(())
}

struct ChannelInputStream {
    rx: mpsc::Receiver<Result<Bytes, ClusterError>>,
    termination: Arc<Mutex<Option<InputTermination>>>,
    emitted: bool,
}

impl Stream for ChannelInputStream {
    type Item = Result<Bytes, ClusterError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.emitted {
            return Poll::Ready(None);
        }
        match this.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(item)) => Poll::Ready(Some(item)),
            Poll::Ready(None) => {
                this.emitted = true;
                let termination = this
                    .termination
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                match termination {
                    Some(termination) => Poll::Ready(Some(Err(termination.into_error()))),
                    None => Poll::Ready(None),
                }
            }
        }
    }
}

/// Real iroh-backed transport for remote model-step requests.
#[derive(Debug, Clone)]
pub struct IrohRemoteTransport {
    endpoint: Endpoint,
}

impl IrohRemoteTransport {
    /// Creates a transport using an existing iroh endpoint.
    #[must_use]
    pub fn new(endpoint: Endpoint) -> Self {
        Self { endpoint }
    }
}

struct IrohAccepted {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

#[async_trait]
impl RemoteTransport for IrohRemoteTransport {
    async fn open(
        &self,
        _requester: &NodeId,
        target: &NodeId,
        header: RemoteRequestHeader,
        proof: Option<String>,
    ) -> Result<RemoteOpen, ClusterError> {
        let wire = WireRequest { header, proof };
        let payload = serde_json::to_vec(&wire)
            .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
        if payload.len() > REMOTE_MAX_FRAME_BYTES {
            return Ok(RemoteOpen::Failed(RemoteFailure::PayloadTooLarge {
                limit: u64::try_from(REMOTE_MAX_FRAME_BYTES).unwrap_or(u64::MAX),
            }));
        }
        let target_id = target.to_endpoint_id()?;
        let connection = self
            .endpoint
            .connect(target_id, REMOTE_ALPN)
            .await
            .map_err(|error| {
                ClusterError::Runtime(format!("remote connect to '{target}' failed: {error}"))
            })?;
        let (mut send, mut recv) = connection
            .open_bi()
            .await
            .map_err(|error| ClusterError::Runtime(error.to_string()))?;
        write_frame(&mut send, FRAME_REQUEST, &payload, REMOTE_MAX_FRAME_BYTES).await?;
        let Some((kind, payload)) = read_frame(&mut recv, REMOTE_MAX_FRAME_BYTES).await? else {
            return Ok(RemoteOpen::Failed(RemoteFailure::Protocol {
                message: "remote closed connection before responding".into(),
            }));
        };
        let control: ServerControl = match decode_control(&payload) {
            Ok(control) => control,
            Err(error) => {
                connection.close(0_u32.into(), b"protocol error");
                return Ok(RemoteOpen::Failed(RemoteFailure::Protocol {
                    message: error.to_string(),
                }));
            }
        };
        match (kind, control) {
            (FRAME_ACCEPTED, ServerControl::Accepted { executor }) => Ok(RemoteOpen::Accepted {
                executor,
                connection: Box::new(IrohAccepted {
                    connection,
                    send,
                    recv,
                }),
            }),
            (FRAME_REFUSED, ServerControl::Refused { refusal }) => {
                let _ = send.finish();
                connection.close(0_u32.into(), b"refused");
                Ok(RemoteOpen::Refused(refusal))
            }
            (FRAME_FAILED, ServerControl::Failed { failure }) => {
                let _ = send.finish();
                connection.close(0_u32.into(), b"failed");
                Ok(RemoteOpen::Failed(failure))
            }
            (kind, _) => {
                connection.close(0_u32.into(), b"unexpected frame");
                Ok(RemoteOpen::Failed(RemoteFailure::Protocol {
                    message: format!("unexpected control frame {kind}"),
                }))
            }
        }
    }
}

#[async_trait]
impl RemoteAcceptedConnection for IrohAccepted {
    async fn run(
        self: Box<Self>,
        mut input: RemoteInputStream,
    ) -> Result<RemoteEventStream, ClusterError> {
        let Self {
            connection,
            send,
            mut recv,
        } = *self;
        let (event_tx, event_rx) =
            mpsc::channel::<Result<RemoteServerEvent, RemoteFailure>>(WIRE_CLIENT_CHANNEL);
        let input_failure: Arc<Mutex<Option<RemoteFailure>>> = Arc::new(Mutex::new(None));

        let input_errors = input_failure.clone();
        let input_task = tokio::spawn(async move {
            let mut send = send;
            loop {
                match input.next().await {
                    Some(Ok(bytes)) => {
                        if let Err(error) =
                            write_frame(&mut send, FRAME_INPUT, &bytes, REMOTE_MAX_FRAME_BYTES)
                                .await
                        {
                            let failure = match error {
                                ClusterError::RemoteLimit { limit } => {
                                    RemoteFailure::PayloadTooLarge { limit }
                                }
                                other => RemoteFailure::Protocol {
                                    message: other.to_string(),
                                },
                            };
                            *input_errors.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some(failure);
                            let _ = send.reset(1_u32.into());
                            return;
                        }
                    }
                    Some(Err(error)) => {
                        *input_errors.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some(RemoteFailure::Protocol {
                                message: format!("input stream failed: {error}"),
                            });
                        let _ = send.reset(1_u32.into());
                        return;
                    }
                    None => break,
                }
            }
            let _ = write_frame(&mut send, FRAME_INPUT_END, &[], REMOTE_MAX_FRAME_BYTES).await;
            let _ = send.finish();
        });

        tokio::spawn(async move {
            let event_tx = event_tx;
            loop {
                let frame = tokio::select! {
                    () = event_tx.closed() => {
                        input_task.abort();
                        connection.close(1_u32.into(), b"cancelled");
                        return;
                    }
                    frame = read_frame(&mut recv, REMOTE_MAX_FRAME_BYTES) => frame,
                };
                match frame {
                    Ok(Some((FRAME_OUTPUT, payload))) => {
                        let send = tokio::select! {
                            result = event_tx.send(Ok(RemoteServerEvent::Output(Bytes::from(payload)))) => result,
                            () = event_tx.closed() => {
                                input_task.abort();
                                connection.close(1_u32.into(), b"cancelled");
                                return;
                            }
                        };
                        if send.is_err() {
                            input_task.abort();
                            connection.close(1_u32.into(), b"cancelled");
                            return;
                        }
                    }
                    Ok(Some((FRAME_COMPLETED, payload))) => {
                        let event = match decode_control::<ServerControl>(&payload) {
                            Ok(ServerControl::Completed { completion }) => {
                                Ok(RemoteServerEvent::Completed(completion))
                            }
                            Ok(_) => Err(RemoteFailure::Protocol {
                                message: "invalid completion control".into(),
                            }),
                            Err(error) => Err(RemoteFailure::Protocol {
                                message: error.to_string(),
                            }),
                        };
                        let _ = event_tx.send(event).await;
                        break;
                    }
                    Ok(Some((FRAME_FAILED, payload))) => {
                        let event = match decode_control::<ServerControl>(&payload) {
                            Ok(ServerControl::Failed { failure }) => Err(failure),
                            _ => Err(RemoteFailure::Protocol {
                                message: "invalid failure control".into(),
                            }),
                        };
                        let _ = event_tx.send(event).await;
                        break;
                    }
                    Ok(Some((kind, _))) => {
                        let _ = event_tx
                            .send(Err(RemoteFailure::Protocol {
                                message: format!("unexpected server frame {kind}"),
                            }))
                            .await;
                        break;
                    }
                    Ok(None) | Err(_) => {
                        let failure = input_failure
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()
                            .unwrap_or_else(|| RemoteFailure::Protocol {
                                message: "remote closed stream before completion".into(),
                            });
                        let _ = event_tx.send(Err(failure)).await;
                        break;
                    }
                }
            }
            input_task.abort();
            connection.close(0_u32.into(), b"done");
        });

        Ok(RemoteEventStream::from_receiver(event_rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn channel_input_yields_out_of_band_termination_after_queued_chunks() {
        let (tx, rx) = mpsc::channel(1);
        tx.send(Ok(Bytes::from_static(b"queued"))).await.unwrap();
        let signal = InputSignal::new();
        signal.terminate(InputTermination::Cancelled);
        drop(tx);
        let mut stream = signal.stream(rx);
        assert_eq!(stream.next().await.unwrap().unwrap(), "queued");
        assert!(matches!(
            stream.next().await,
            Some(Err(ClusterError::RemoteCancelled))
        ));
        assert!(stream.next().await.is_none());

        let (tx, rx) = mpsc::channel(1);
        let signal = InputSignal::new();
        signal.terminate(InputTermination::Limit(64));
        drop(tx);
        let mut stream = signal.stream(rx);
        assert!(matches!(
            stream.next().await,
            Some(Err(ClusterError::RemoteLimit { limit: 64 }))
        ));
        assert!(stream.next().await.is_none());
    }
}
