//! 统一错误类型。

use std::path::PathBuf;

/// crate 通用 Result 别名。
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("配置错误: {0}")]
    Config(String),

    #[error("IO 错误 ({path}): {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("{0}")]
    Other(String),
}

impl Error {
    /// 快捷构造 `Error::Io`。
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_renders_with_path() {
        let err = Error::io("/tmp/x", std::io::Error::other("boom"));
        assert!(err.to_string().contains("/tmp/x"));
        assert!(err.to_string().contains("boom"));
    }
}
