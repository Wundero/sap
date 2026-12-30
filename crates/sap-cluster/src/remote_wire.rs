//! Dedicated iroh application protocol for remote model-step execution.
//!
//! The protocol uses its own ALPN so remote requests never share the gossip topic.
//! Each request opens one bidirectional QUIC stream and exchanges length-prefixed
//! control and data frames after an `Accepted`/`Refused` handshake.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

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

const FRAME_REQUEST: u8 = 1;
const FRAME_INPUT: u8 = 2;
const FRAME_INPUT_END: u8 = 3;
const FRAME_ACCEPTED: u8 = 0x81;
const FRAME_REFUSED: u8 = 0x82;
const FRAME_FAILED: u8 = 0x83;
const FRAME_OUTPUT: u8 = 0x84;
const FRAME_COMPLETED: u8 = 0x85;

const WIRE_CLIENT_MAX_FRAME: usize = 1024 * 1024;
const WIRE_CLIENT_CHANNEL: usize = 8;
const FINISH_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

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

async fn write_frame<W: AsyncWrite + Unpin>(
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

async fn read_frame<R: AsyncRead + Unpin>(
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

async fn finish_stream(send: &mut SendStream) {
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
        serve_connection(self.service.clone(), connection)
            .await
            .map_err(AcceptError::from_err)
    }
}

async fn serve_connection(
    service: Arc<RemoteService>,
    connection: Connection,
) -> Result<(), ClusterError> {
    let requester = NodeId::from_endpoint_id(connection.remote_id());
    let (mut send, mut recv) = connection
        .accept_bi()
        .await
        .map_err(|error| ClusterError::Runtime(error.to_string()))?;
    let limits = service.limits().clone();
    let frame = read_frame(&mut recv, limits.max_header_bytes).await?;
    let Some((kind, payload)) = frame else {
        return Ok(());
    };
    if kind != FRAME_REQUEST {
        let refusal = ServerControl::Refused {
            refusal: RemoteRefusal::InvalidRequest {
                reason: format!("expected request frame, got {kind}"),
            },
        };
        let _ = write_control(&mut send, FRAME_REFUSED, &refusal, limits.max_header_bytes).await;
        finish_stream(&mut send).await;
        return Ok(());
    }
    let wire: WireRequest = match decode_control(&payload) {
        Ok(wire) => wire,
        Err(error) => {
            let refusal = ServerControl::Refused {
                refusal: RemoteRefusal::InvalidRequest {
                    reason: error.to_string(),
                },
            };
            let _ =
                write_control(&mut send, FRAME_REFUSED, &refusal, limits.max_header_bytes).await;
            finish_stream(&mut send).await;
            return Ok(());
        }
    };
    let accepted = match service.accept(requester, wire.header, wire.proof).await {
        crate::remote::RemoteAccept::Refused(refusal) => {
            let control = ServerControl::Refused { refusal };
            let _ =
                write_control(&mut send, FRAME_REFUSED, &control, limits.max_header_bytes).await;
            finish_stream(&mut send).await;
            return Ok(());
        }
        crate::remote::RemoteAccept::Failed(failure) => {
            let control = ServerControl::Failed { failure };
            let _ = write_control(&mut send, FRAME_FAILED, &control, limits.max_header_bytes).await;
            finish_stream(&mut send).await;
            return Ok(());
        }
        crate::remote::RemoteAccept::Accepted(accepted) => *accepted,
    };
    let executor = accepted.executor().clone();
    let control = ServerControl::Accepted { executor };
    write_control(&mut send, FRAME_ACCEPTED, &control, limits.max_header_bytes).await?;

    let (input_tx, input_rx) = mpsc::channel(limits.channel_capacity.max(1));
    let input: RemoteInputStream = Box::pin(ChannelInputStream { rx: input_rx });
    let mut events = service.execute(accepted, input);

    let pump_limits = limits.clone();
    let pump_input = async move {
        let mut total = 0_u64;
        loop {
            match read_frame(
                &mut recv,
                pump_limits
                    .max_header_bytes
                    .max(pump_limits.max_chunk_bytes),
            )
            .await
            {
                Ok(None) => break,
                Ok(Some((FRAME_INPUT, payload))) => {
                    let len = u64::try_from(payload.len()).unwrap_or(u64::MAX);
                    if payload.len() > pump_limits.max_chunk_bytes {
                        let _ = input_tx
                            .send(Err(ClusterError::RemoteLimit {
                                limit: u64::try_from(pump_limits.max_chunk_bytes)
                                    .unwrap_or(u64::MAX),
                            }))
                            .await;
                        break;
                    }
                    total = total.saturating_add(len);
                    if total > pump_limits.max_input_bytes {
                        let _ = input_tx
                            .send(Err(ClusterError::RemoteLimit {
                                limit: pump_limits.max_input_bytes,
                            }))
                            .await;
                        break;
                    }
                    if input_tx.send(Ok(Bytes::from(payload))).await.is_err() {
                        break;
                    }
                }
                Ok(Some((FRAME_INPUT_END, _))) => break,
                Ok(Some((kind, _))) => {
                    let _ = input_tx
                        .send(Err(ClusterError::MalformedMessage(format!(
                            "unexpected client frame {kind}"
                        ))))
                        .await;
                    break;
                }
                Err(error) => {
                    let _ = input_tx.send(Err(error)).await;
                    break;
                }
            }
        }
        drop(input_tx);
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
                    write_control(
                        &mut send,
                        FRAME_COMPLETED,
                        &control,
                        write_limits.max_header_bytes,
                    )
                    .await?;
                    break;
                }
                Err(failure) => {
                    let control = ServerControl::Failed { failure };
                    write_control(
                        &mut send,
                        FRAME_FAILED,
                        &control,
                        write_limits.max_header_bytes,
                    )
                    .await?;
                    break;
                }
            }
        }
        finish_stream(&mut send).await;
        Ok::<(), ClusterError>(())
    };
    let ((), write_result) = tokio::join!(pump_input, write_events);
    if let Err(error) = write_result {
        tracing::debug!(%error, "remote output writer ended with error");
    }
    Ok(())
}

struct ChannelInputStream {
    rx: mpsc::Receiver<Result<Bytes, ClusterError>>,
}

impl Stream for ChannelInputStream {
    type Item = Result<Bytes, ClusterError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().rx.poll_recv(cx)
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
        let wire = WireRequest { header, proof };
        let payload = serde_json::to_vec(&wire)
            .map_err(|error| ClusterError::MalformedMessage(error.to_string()))?;
        write_frame(&mut send, FRAME_REQUEST, &payload, WIRE_CLIENT_MAX_FRAME).await?;
        let Some((kind, payload)) = read_frame(&mut recv, WIRE_CLIENT_MAX_FRAME).await? else {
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
        let completed = Arc::new(AtomicBool::new(false));

        let input_tx = event_tx.clone();
        let input_completed = completed.clone();
        let input_task = tokio::spawn(async move {
            let input_tx = input_tx;
            let mut send = send;
            loop {
                match input.next().await {
                    Some(Ok(bytes)) => {
                        if let Err(error) =
                            write_frame(&mut send, FRAME_INPUT, &bytes, WIRE_CLIENT_MAX_FRAME).await
                        {
                            if !input_completed.load(Ordering::SeqCst) {
                                let failure = match error {
                                    ClusterError::RemoteLimit { limit } => {
                                        RemoteFailure::PayloadTooLarge { limit }
                                    }
                                    other => RemoteFailure::Protocol {
                                        message: other.to_string(),
                                    },
                                };
                                let _ = input_tx.send(Err(failure)).await;
                            }
                            return;
                        }
                    }
                    Some(Err(error)) => {
                        if !input_completed.load(Ordering::SeqCst) {
                            let _ = input_tx
                                .send(Err(RemoteFailure::Protocol {
                                    message: format!("input stream failed: {error}"),
                                }))
                                .await;
                        }
                        let _ = send.reset(1_u32.into());
                        return;
                    }
                    None => {
                        break;
                    }
                }
            }
            let _ = write_frame(&mut send, FRAME_INPUT_END, &[], WIRE_CLIENT_MAX_FRAME).await;
            let _ = send.finish();
        });

        let output_completed = completed;
        tokio::spawn(async move {
            let event_tx = event_tx;
            loop {
                match read_frame(&mut recv, WIRE_CLIENT_MAX_FRAME).await {
                    Ok(Some((FRAME_OUTPUT, payload))) => {
                        if event_tx
                            .send(Ok(RemoteServerEvent::Output(Bytes::from(payload))))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(Some((FRAME_COMPLETED, payload))) => {
                        output_completed.store(true, Ordering::SeqCst);
                        match decode_control::<ServerControl>(&payload) {
                            Ok(ServerControl::Completed { completion }) => {
                                let _ = event_tx
                                    .send(Ok(RemoteServerEvent::Completed(completion)))
                                    .await;
                            }
                            Ok(_) => {
                                let _ = event_tx
                                    .send(Err(RemoteFailure::Protocol {
                                        message: "invalid completion control".into(),
                                    }))
                                    .await;
                            }
                            Err(error) => {
                                let _ = event_tx
                                    .send(Err(RemoteFailure::Protocol {
                                        message: error.to_string(),
                                    }))
                                    .await;
                            }
                        }
                        break;
                    }
                    Ok(Some((FRAME_FAILED, payload))) => {
                        output_completed.store(true, Ordering::SeqCst);
                        match decode_control::<ServerControl>(&payload) {
                            Ok(ServerControl::Failed { failure }) => {
                                let _ = event_tx.send(Err(failure)).await;
                            }
                            _ => {
                                let _ = event_tx
                                    .send(Err(RemoteFailure::Protocol {
                                        message: "invalid failure control".into(),
                                    }))
                                    .await;
                            }
                        }
                        break;
                    }
                    Ok(Some((kind, _))) => {
                        output_completed.store(true, Ordering::SeqCst);
                        let _ = event_tx
                            .send(Err(RemoteFailure::Protocol {
                                message: format!("unexpected server frame {kind}"),
                            }))
                            .await;
                        break;
                    }
                    Ok(None) => {
                        output_completed.store(true, Ordering::SeqCst);
                        let _ = event_tx
                            .send(Err(RemoteFailure::Protocol {
                                message: "remote closed stream before completion".into(),
                            }))
                            .await;
                        break;
                    }
                    Err(error) => {
                        output_completed.store(true, Ordering::SeqCst);
                        let _ = event_tx
                            .send(Err(RemoteFailure::Protocol {
                                message: error.to_string(),
                            }))
                            .await;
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
