use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::json;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use qioqio_core::{
    ConflictReport, CoreError, CoreResult, ExecOutput, ExecRequest, MergeOutcome, SandboxHandle,
    SandboxKind, SandboxProvider, SandboxSpec, WorktreeMergeQueue,
};

use crate::local::{
    META_ENV_ALLOWLIST_KEY, allowlist_from_metadata, build_sanitized_env,
    canonicalize_with_nonexistent_tail, normalize_lexical, resolve_confined_path,
};
use crate::net_proxy::ScopedNetProxy;
use crate::os_sandbox::{
    LocalSandboxConfig, OsNetworkMode, SandboxPolicyInputs, ScopedSandboxTempDir,
    ensure_os_sandbox_supported, maybe_start_scoped_proxy, run_sandboxed_exec,
};

mod git;
mod provider;
mod remap;

pub use provider::GitWorktreeProvider;
pub(crate) use git::run_git;
