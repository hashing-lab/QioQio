use std::path::PathBuf;
use thiserror::Error;

pub type ProfileResult<T> = Result<T, ProfileError>;

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to read profile file '{path}': {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse TOML in layer '{layer}': {source}")]
    TomlParse {
        layer: String,
        #[source]
        source: toml::de::Error,
    },

    #[error("TOML serialization error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("profile deserialization error: {0}")]
    Deserialize(String),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid CLI override '{expr}': {reason}")]
    InvalidOverride { expr: String, reason: String },

    #[error("invalid $unset directive at '{path}': {reason}")]
    InvalidUnset { path: String, reason: String },

    #[error("profile validation error in '{field}': {message}")]
    Validation { field: String, message: String },

    #[error("profile not found: {0}")]
    NotFound(String),

    #[error("core error: {0}")]
    Core(#[from] qioqio_core::CoreError),
}

impl ProfileError {
    pub fn read_file(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::ReadFile {
            path: path.into(),
            source,
        }
    }

    pub fn toml_parse(layer: impl Into<String>, source: toml::de::Error) -> Self {
        Self::TomlParse {
            layer: layer.into(),
            source,
        }
    }

    pub fn invalid_override(expr: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidOverride {
            expr: expr.into(),
            reason: reason.into(),
        }
    }

    pub fn invalid_unset(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidUnset {
            path: path.into(),
            reason: reason.into(),
        }
    }

    pub fn validation(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Validation {
            field: field.into(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn profile_error_is_send_sync_and_displays_context() {
        assert_send_sync::<ProfileError>();

        let val = ProfileError::validation("model.default_model", "must not be empty");
        assert_eq!(
            val.to_string(),
            "profile validation error in 'model.default_model': must not be empty"
        );

        let unset = ProfileError::invalid_unset("a..b", "empty path segment");
        assert_eq!(
            unset.to_string(),
            "invalid $unset directive at 'a..b': empty path segment"
        );

        let ovr = ProfileError::invalid_override("bad", "missing '='");
        assert_eq!(ovr.to_string(), "invalid CLI override 'bad': missing '='");

        let nf = ProfileError::NotFound("unknown-scenario".to_owned());
        assert_eq!(nf.to_string(), "profile not found: unknown-scenario");
    }
}
