//! Carries an M06 operator grant through the current tool's async hook chain.

use std::future::Future;
use std::path::{Path, PathBuf};

use qioqio_core::SessionId;

tokio::task_local! {
    static APPROVED_WRITES: (SessionId, Vec<PathBuf>);
}

pub async fn with_approved_write_scope<F: Future>(
    session_id: &SessionId,
    paths: Vec<PathBuf>,
    run: F,
) -> F::Output {
    APPROVED_WRITES
        .scope((session_id.clone(), paths), run)
        .await
}

pub fn is_write_approved(session_id: &SessionId, canonical_path: &Path) -> bool {
    APPROVED_WRITES
        .try_with(|(owner, paths)| {
            owner == session_id && paths.iter().any(|path| canonical_path == path)
        })
        .unwrap_or(false)
}
