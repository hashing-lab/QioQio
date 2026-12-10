//! Cross-platform remote PTY handler over [`MuxStream`] using `rightkit-pty` (Unix PTY +
//! Windows ConPTY) with piped-stdio fallback in constrained container environments.

use std::process::Stdio;

use base64::Engine as _;
use qioqio_daemon::{MuxStream, PtyFrame, PtyOpenRequest};
use rightkit_pty::{PtyCommand, PtySize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::sync::mpsc;

use crate::workspace::{detect_default_shell, expand_remote_path};

/// Serves a single interactive remote shell over `stream` using newline-delimited [`PtyFrame`] JSON.
pub async fn serve_pty_stream(stream: MuxStream, req: PtyOpenRequest) {
    let cwd = expand_remote_path(&req.cwd);
    let shell = req
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(detect_default_shell);
    let rows = req.rows.max(4);
    let cols = req.cols.max(20);

    let io = stream.into_async_io();
    let (rd, mut wr) = tokio::io::split(io);
    let mut lines = BufReader::new(rd).lines();

    if !cwd.is_dir() {
        let _ = write_pty_frame(
            &mut wr,
            &PtyFrame::Error {
                message: format!("remote PTY cwd '{}' does not exist", cwd.display()),
            },
        )
        .await;
        return;
    }

    let mut pty_cmd = PtyCommand::new(&shell);
    pty_cmd.current_dir(&cwd);
    pty_cmd.size(PtySize::new(rows, cols));
    #[cfg(unix)]
    {
        pty_cmd.env("TERM", "xterm-256color");
    }

    match pty_cmd.spawn() {
        Ok(mut child) => {
            let Ok(Some(mut pty_reader)) = child.take_reader() else {
                let _ = write_pty_frame(
                    &mut wr,
                    &PtyFrame::Error {
                        message: "failed to acquire remote PTY reader".to_owned(),
                    },
                )
                .await;
                return;
            };
            let Ok(Some(mut pty_writer)) = child.take_writer() else {
                let _ = write_pty_frame(
                    &mut wr,
                    &PtyFrame::Error {
                        message: "failed to acquire remote PTY writer".to_owned(),
                    },
                )
                .await;
                return;
            };

            let (out_tx, mut out_rx) = mpsc::channel::<PtyFrame>(64);
            let out_tx_reader = out_tx.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match pty_reader.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let encoded =
                                base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                            if out_tx_reader
                                .send(PtyFrame::Output { data_b64: encoded })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });

            loop {
                tokio::select! {
                    maybe_out = out_rx.recv() => {
                        match maybe_out {
                            Some(frame) => {
                                if write_pty_frame(&mut wr, &frame).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    line_res = lines.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                let Ok(frame) = serde_json::from_str::<PtyFrame>(line.trim()) else {
                                    continue;
                                };
                                match frame {
                                    PtyFrame::Input { data_b64 } => {
                                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_b64)
                                            && pty_writer.write_all(&bytes).await.is_err()
                                        {
                                            break;
                                        }
                                    }
                                    PtyFrame::Resize { cols, rows } => {
                                        let _ = child.resize(PtySize::new(rows.max(4), cols.max(20)));
                                    }
                                    PtyFrame::Exit { .. } => break,
                                    PtyFrame::Output { .. } | PtyFrame::Error { .. } => {}
                                }
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
            let code = child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|s| s.code());
            drop(pty_writer);
            let _ = tokio::task::spawn_blocking(move || drop(child)).await;
            let _ = write_pty_frame(&mut wr, &PtyFrame::Exit { code }).await;
        }
        Err(_) => {
            // Constrained container fallback without PTY device nodes: piped shell.
            let Ok(mut child) = TokioCommand::new(&shell)
                .current_dir(&cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
            else {
                let _ = write_pty_frame(
                    &mut wr,
                    &PtyFrame::Error {
                        message: format!("failed spawning remote shell '{shell}'"),
                    },
                )
                .await;
                return;
            };
            let mut child_in = child.stdin.take();
            let (out_tx, mut out_rx) = mpsc::channel::<PtyFrame>(64);
            if let Some(mut stdout) = child.stdout.take() {
                let tx = out_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stdout.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let encoded = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                        if tx.send(PtyFrame::Output { data_b64: encoded }).await.is_err() {
                            break;
                        }
                    }
                });
            }
            if let Some(mut stderr) = child.stderr.take() {
                let tx = out_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stderr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let encoded = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                        if tx.send(PtyFrame::Output { data_b64: encoded }).await.is_err() {
                            break;
                        }
                    }
                });
            }
            drop(out_tx);

            loop {
                tokio::select! {
                    maybe_out = out_rx.recv() => {
                        match maybe_out {
                            Some(frame) => {
                                if write_pty_frame(&mut wr, &frame).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    line_res = lines.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                let Ok(PtyFrame::Input { data_b64 }) = serde_json::from_str::<PtyFrame>(line.trim()) else {
                                    continue;
                                };
                                if let (Ok(bytes), Some(stdin)) = (
                                    base64::engine::general_purpose::STANDARD.decode(data_b64),
                                    child_in.as_mut(),
                                ) && stdin.write_all(&bytes).await.is_err()
                                {
                                    break;
                                }
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
            let _ = child.kill().await;
            let code = child.wait().await.ok().and_then(|s| s.code());
            let _ = write_pty_frame(&mut wr, &PtyFrame::Exit { code }).await;
        }
    }
}

async fn write_pty_frame<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &PtyFrame,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(frame).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}
