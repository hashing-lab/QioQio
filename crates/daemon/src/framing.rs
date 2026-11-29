use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    ClientFrame, OutboundRedactor, ServerFrame, decode_client_frame, encode_server_frame,
};

/// Transport-agnostic frame reader used by [`crate::server::serve_frame_session`].
#[async_trait]
pub trait FrameReader: Send {
    /// Reads the next client frame, or `Ok(None)` on clean EOF.
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>>;
}

/// Transport-agnostic frame writer used by [`crate::server::serve_frame_session`].
#[async_trait]
pub trait FrameWriter: Send {
    /// Redacts and transmits a server frame.
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()>;
}

/// Cancel-safe UTF-8 NDJSON frame reader that tolerates `\r\n` and `\n`.
pub struct NdjsonFrameReader<R> {
    reader: BufReader<R>,
    buf: Vec<u8>,
    max_bytes: usize,
}

impl<R: AsyncRead + Unpin + Send> NdjsonFrameReader<R> {
    /// Wraps an async byte stream for bounded NDJSON frame reading.
    pub fn new(reader: R, max_bytes: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            buf: Vec::new(),
            max_bytes,
        }
    }
}

#[async_trait]
impl<R: AsyncRead + Unpin + Send> FrameReader for NdjsonFrameReader<R> {
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>> {
        loop {
            let line = loop {
                let available = self.reader.fill_buf().await?;
                if available.is_empty() {
                    if self.buf.is_empty() {
                        return Ok(None);
                    }
                    let taken = std::mem::take(&mut self.buf);
                    break taken;
                }
                if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                    let take = pos + 1;
                    if self.buf.len().saturating_add(take) > self.max_bytes {
                        self.buf.clear();
                        return Err(DaemonError::Protocol(format!(
                            "NDJSON frame exceeds max size of {} bytes",
                            self.max_bytes
                        )));
                    }
                    self.buf.extend_from_slice(&available[..take]);
                    self.reader.consume(take);
                    let taken = std::mem::take(&mut self.buf);
                    break taken;
                }
                if self.buf.len().saturating_add(available.len()) > self.max_bytes {
                    self.buf.clear();
                    return Err(DaemonError::Protocol(format!(
                        "NDJSON frame exceeds max size of {} bytes",
                        self.max_bytes
                    )));
                }
                let len = available.len();
                self.buf.extend_from_slice(available);
                self.reader.consume(len);
            };

            let mut bytes = line;
            while matches!(bytes.last(), Some(b'\n' | b'\r')) {
                bytes.pop();
            }
            if bytes.is_empty() {
                continue;
            }
            let text = String::from_utf8(bytes)
                .map_err(|e| DaemonError::Protocol(format!("invalid UTF-8 frame: {e}")))?;
            return Ok(Some(decode_client_frame(&text)?));
        }
    }
}

/// UTF-8 NDJSON frame writer emitting compact `\n`-terminated frames through [`OutboundRedactor`].
pub struct NdjsonFrameWriter<W> {
    writer: W,
}

impl<W: AsyncWrite + Unpin + Send> NdjsonFrameWriter<W> {
    /// Wraps an async byte sink for NDJSON frame writing.
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

#[async_trait]
impl<W: AsyncWrite + Unpin + Send> FrameWriter for NdjsonFrameWriter<W> {
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()> {
        let encoded = encode_server_frame(frame, redactor)?;
        self.writer.write_all(encoded.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(())
    }
}
