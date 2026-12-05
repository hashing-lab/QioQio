//! 字节级双向 relay（archive `ProxyHandler._pipe` 的 Tokio 对应物）。
//!
//! `tokio::io::copy_bidirectional` 提供背压（写侧窗口满即阻塞）与半关闭
//! （一侧 EOF → shutdown 另一侧的写方向），语义与 Python `select+sendall`
//! 循环一致；两侧各自计数用于连接元数据事件。

use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use tokio::io::{AsyncRead, AsyncWrite};

/// 读取侧计数包装（从该侧读到的字节数 = 该方向流量）。
struct Counted<S> {
    inner: S,
    counter: Arc<AtomicU64>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        if let std::task::Poll::Ready(Ok(())) = &result {
            let read = (buf.filled().len() - before) as u64;
            this.counter.fetch_add(read, Ordering::Relaxed);
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// 双向 relay 直到两侧 EOF/错误；返回 (a→b 字节数, b→a 字节数)。
///
/// 所有调用点的流都是 Unpin（TcpStream / TlsStream / TokioIo<Upgraded>）。
pub async fn relay_bidirectional<A, B>(a: A, b: B) -> (u64, u64)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let to_b = Arc::new(AtomicU64::new(0));
    let to_a = Arc::new(AtomicU64::new(0));
    let mut side_a = Counted {
        inner: a,
        counter: Arc::clone(&to_b),
    };
    let mut side_b = Counted {
        inner: b,
        counter: Arc::clone(&to_a),
    };
    // EOF 半关闭由 copy_bidirectional 处理；单侧写错误同样终止。
    let _ = tokio::io::copy_bidirectional(&mut side_a, &mut side_b).await;
    (to_b.load(Ordering::Relaxed), to_a.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    /// 双向字节流 + 半关闭：client EOF → upstream 看到 EOF；
    /// upstream 回包后 EOF → client 读到全部数据与 EOF。
    #[tokio::test]
    async fn relays_both_directions_with_half_close() {
        let (a_side, mut client_end) = duplex(64);
        let (b_side, mut upstream_end) = duplex(64);

        let client_half = tokio::spawn(async move {
            client_end.write_all(b"ping").await.unwrap();
            client_end.shutdown().await.unwrap();
            let mut buf = Vec::new();
            client_end.read_to_end(&mut buf).await.unwrap();
            buf
        });
        let upstream_half = tokio::spawn(async move {
            let mut buf = Vec::new();
            upstream_end.read_to_end(&mut buf).await.unwrap();
            upstream_end.write_all(b"pong").await.unwrap();
            upstream_end.shutdown().await.unwrap();
            buf
        });

        let (to_upstream, to_client) = relay_bidirectional(a_side, b_side).await;
        assert_eq!(to_upstream, 4, "bytes client→upstream");
        assert_eq!(to_client, 4, "bytes upstream→client");
        assert_eq!(upstream_half.await.unwrap(), b"ping");
        assert_eq!(client_half.await.unwrap(), b"pong");
    }
}
