use std::path::PathBuf;

use qioqio_core::SandboxKind;
use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m06_sandbox_isolation";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SandboxIsolationConfig {
    pub kind: SandboxKind,
    pub require_sandbox: bool,
    pub strict_kind_match: bool,
    pub writable_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub network_allowed: bool,
    pub docker_image: Option<String>,
    pub env_allowlist: Vec<String>,
    pub read_only_rootfs: bool,
    pub cpu_limit: Option<f32>,
    pub memory_limit_mb: Option<u64>,
    pub target_branch: String,
    pub auto_merge_on_success: bool,
    pub teardown_on_exit: bool,
    #[serde(default = "default_true")]
    pub teardown_on_drop: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SandboxIsolationConfig {
    fn default() -> Self {
        Self {
            kind: SandboxKind::Local,
            require_sandbox: true,
            strict_kind_match: true,
            writable_paths: Vec::new(),
            denied_paths: vec![PathBuf::from(".env")],
            network_allowed: false,
            docker_image: None,
            env_allowlist: vec![
                "PATH".to_owned(),
                "HOME".to_owned(),
                "TERM".to_owned(),
                "LANG".to_owned(),
                "RUST_BACKTRACE".to_owned(),
            ],
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
            target_branch: "main".to_owned(),
            auto_merge_on_success: true,
            teardown_on_exit: true,
            teardown_on_drop: true,
        }
    }
}
