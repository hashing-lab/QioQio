//! 请求体上限包装（超限显式失败，绝不静默截断）。

use bytes::Bytes;
use std::{
    error::Error,
    pin::Pin,
    task::{Context, Poll},
};

use http_body::Body;

/// body 上限错误（沿 hyper 错误链可下钻判定，映射 413）。
#[derive(Debug)]
pub enum BodyLimitError {
    /// 超过配置上限。
    TooLarge,
    /// 内层 body 自身错误。
    Inner(Box<dyn Error + Send + Sync>),
}

impl std::fmt::Display for BodyLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => f.write_str("request body exceeds configured limit"),
            Self::Inner(err) => write!(f, "body error: {err}"),
        }
    }
}

impl Error for BodyLimitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::TooLarge => None,
            Self::Inner(err) => Some(err.as_ref()),
        }
    }
}

/// 限额 body 包装（调用点的 body 类型均 Unpin：`Incoming` / `Full<Bytes>`）。
pub struct LimitBody<B> {
    inner: B,
    remaining: u64,
}

impl<B> LimitBody<B> {
    pub fn new(inner: B, max_bytes: u64) -> Self {
        Self {
            inner,
            remaining: max_bytes,
        }
    }
}

impl<B> Body for LimitBody<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    type Data = Bytes;
    type Error = BodyLimitError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let inner = std::pin::Pin::new(&mut this.inner);
        match inner.poll_frame(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => {
                Poll::Ready(Some(Err(BodyLimitError::Inner(err.into()))))
            }
            Poll::Ready(Some(Ok(frame))) => {
                let size = frame.data_ref().map(|data| data.len() as u64).unwrap_or(0);
                if size > this.remaining {
                    return Poll::Ready(Some(Err(BodyLimitError::TooLarge)));
                }
                this.remaining -= size;
                Poll::Ready(Some(Ok(frame)))
            }
        }
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// 沿错误链查找 [`BodyLimitError::TooLarge`]（hyper 会把 body 错误包进
/// `hyper::Error`）。
pub fn is_body_limit_error(err: &(dyn Error + 'static)) -> bool {
    let mut current = Some(err);
    while let Some(err) = current {
        if let Some(limit) = err.downcast_ref::<BodyLimitError>() {
            return matches!(limit, BodyLimitError::TooLarge);
        }
        current = err.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::{BodyExt, Full};

    #[tokio::test]
    async fn under_limit_passes_through() {
        let body = LimitBody::new(Full::new(Bytes::from("hello")), 10);
        let collected = body.collect().await.unwrap();
        assert_eq!(collected.to_bytes(), &Bytes::from("hello"));
    }

    #[tokio::test]
    async fn over_limit_fails_with_too_large() {
        let body = LimitBody::new(Full::new(Bytes::from_static(b"0123456789")), 5);
        let err = body.collect().await.unwrap_err();
        assert!(matches!(err, BodyLimitError::TooLarge));
    }

    #[test]
    fn limit_error_found_in_hyper_chain() {
        // hyper 用 source() 链包装 body 错误；io::Error::other 不会把 cause
        // 暴露为 source，所以测试用一个显式走 source() 链的包装（模拟
        // hyper::Error::Inner）。
        #[derive(Debug)]
        struct Wrapper(BodyLimitError);
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "wrapper({})", self.0)
            }
        }
        impl Error for Wrapper {
            fn source(&self) -> Option<&(dyn Error + 'static)> {
                Some(&self.0)
            }
        }
        let wrapped: Box<dyn Error + Send + Sync> = Box::new(Wrapper(BodyLimitError::TooLarge));
        assert!(is_body_limit_error(wrapped.as_ref()));
        let plain: Box<dyn Error + Send + Sync> = Box::new(std::io::Error::other("x"));
        assert!(!is_body_limit_error(plain.as_ref()));
    }
}
