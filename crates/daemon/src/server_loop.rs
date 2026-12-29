use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::broadcast;

use crate::error::{DaemonError, DaemonResult};
use crate::framing::{FrameReader, FrameWriter, NdjsonFrameReader, NdjsonFrameWriter};
use crate::protocol::{ClientFrame, PROTOCOL_VERSION, ServerFrame};
use crate::server::{CommandOutcome, DaemonSessionHost, LivePush};

struct AttachedGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> AttachedGuard<'a> {
    fn acquire(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for AttachedGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serves a single NDJSON stream client connection (IPC socket, named pipe, or stdio tunnel).
pub async fn serve_connection<R, W>(
    host: Arc<DaemonSessionHost>,
    reader: R,
    writer: W,
) -> DaemonResult<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let frame_reader = NdjsonFrameReader::new(reader, host.max_frame_bytes());
    let frame_writer = NdjsonFrameWriter::new(writer);
    serve_frame_session(host, frame_reader, frame_writer).await
}

/// Shared protocol loop for both NDJSON streams and WebSocket connections.
pub async fn serve_frame_session<R, W>(
    host: Arc<DaemonSessionHost>,
    mut reader: R,
    mut writer: W,
) -> DaemonResult<()>
where
    R: FrameReader,
    W: FrameWriter,
{
    let redactor = host.redactor();

    let first = match reader.recv_frame().await {
        Ok(Some(frame)) => frame,
        Ok(None) => return Ok(()),
        Err(err) => {
            let _ = writer
                .send_frame(
                    &ServerFrame::Error {
                        code: "invalid_hello".to_owned(),
                        message: err.to_string(),
                    },
                    redactor,
                )
                .await;
            return Err(err);
        }
    };

    let (protocol_version, auth_token, subscribe_from_seq) = match first {
        ClientFrame::Hello {
            protocol_version,
            auth_token,
            subscribe_from_seq,
            ..
        } => (protocol_version, auth_token, subscribe_from_seq),
        _ => {
            let err_frame = ServerFrame::Error {
                code: "expected_hello".to_owned(),
                message: "first client frame must be hello".to_owned(),
            };
            let _ = writer.send_frame(&err_frame, redactor).await;
            return Err(DaemonError::Protocol(
                "first client frame must be hello".to_owned(),
            ));
        }
    };

    if protocol_version != PROTOCOL_VERSION {
        let err_frame = ServerFrame::Error {
            code: "unsupported_protocol_version".to_owned(),
            message: format!(
                "unsupported protocol version {protocol_version}; daemon speaks {PROTOCOL_VERSION}"
            ),
        };
        let _ = writer.send_frame(&err_frame, redactor).await;
        return Err(DaemonError::Protocol(format!(
            "unsupported protocol version {protocol_version}"
        )));
    }

    if !host.verify_auth(auth_token.as_deref()) {
        let err_frame = ServerFrame::Error {
            code: "unauthorized".to_owned(),
            message: "invalid or missing auth token".to_owned(),
        };
        let _ = writer.send_frame(&err_frame, redactor).await;
        return Err(DaemonError::Unauthorized(
            "invalid or missing auth token".to_owned(),
        ));
    }

    let _guard = AttachedGuard::acquire(&host.attached_clients);
    let (welcome, catchup, pending_hitl, mut live_rx) =
        host.attach_handshake(subscribe_from_seq).await;
    writer.send_frame(&welcome, redactor).await?;

    let mut last_sent_seq = subscribe_from_seq;
    for (seq, event) in catchup {
        if seq > last_sent_seq {
            last_sent_seq = seq;
            writer
                .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                .await?;
        }
    }

    let mut sent_hitl_ids = HashSet::new();
    for item in pending_hitl {
        if sent_hitl_ids.insert(item.request_id.clone()) {
            writer
                .send_frame(
                    &ServerFrame::PendingHitl {
                        request_id: item.request_id,
                        prompt: item.prompt,
                        high_risk_reason: item.high_risk_reason,
                        options: item.options,
                        default_option: item.default_option,
                        high_risk: item.high_risk,
                        is_ask_user: item.is_ask_user,
                    },
                    redactor,
                )
                .await?;
        }
    }

    let mut shutdown_rx = host.subscribe_shutdown();
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        tokio::select! {
            incoming = reader.recv_frame() => {
                match incoming {
                    Ok(Some(frame)) => {
                        match host.handle_client_command(frame).await {
                            CommandOutcome::None => {}
                            CommandOutcome::Reply(reply) => {
                                writer.send_frame(&reply, redactor).await?;
                            }
                            CommandOutcome::Detach | CommandOutcome::Shutdown => {
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = writer.send_frame(
                            &ServerFrame::Error {
                                code: "protocol_error".to_owned(),
                                message: err.to_string(),
                            },
                            redactor,
                        ).await;
                        return Err(err);
                    }
                }
            }
            pushed = live_rx.recv() => {
                match pushed {
                    Ok(LivePush::Event { seq, event }) => {
                        if seq > last_sent_seq {
                            last_sent_seq = seq;
                            writer
                                .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                                .await?;
                        }
                    }
                    Ok(LivePush::PendingHitl(item)) => {
                        if sent_hitl_ids.insert(item.request_id.clone()) {
                            writer
                                .send_frame(
                                    &ServerFrame::PendingHitl {
                                        request_id: item.request_id,
                                        prompt: item.prompt,
                                        high_risk_reason: item.high_risk_reason,
                                        options: item.options,
                                        default_option: item.default_option,
                                        high_risk: item.high_risk,
                                        is_ask_user: item.is_ask_user,
                                    },
                                    redactor,
                                )
                                .await?;
                        }
                    }
                    Ok(LivePush::ActionableAlert { kind, message, options }) => {
                        writer
                            .send_frame(
                                &ServerFrame::ActionableAlert { kind, message, options },
                                redactor,
                            )
                            .await?;
                    }
                    Ok(LivePush::StatusUpdate(status_snapshot)) => {
                        writer
                            .send_frame(&ServerFrame::StatusUpdate { status_snapshot }, redactor)
                            .await?;
                    }
                    Ok(LivePush::MissionSummarySnapshot(snapshot)) => {
                        writer
                            .send_frame(&ServerFrame::MissionSummarySnapshot(snapshot), redactor)
                            .await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for (seq, event) in host.events_after(last_sent_seq).await {
                            if seq > last_sent_seq {
                                last_sent_seq = seq;
                                writer
                                    .send_frame(&ServerFrame::EventDelta { seq, event }, redactor)
                                    .await?;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    Ok(())
}
