use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use qioqio_core::{
    CoreError, CoreResult, ExecOutput, ExecRequest, SandboxHandle, SandboxKind, SandboxProvider,
    SandboxSpec,
};

use crate::local::{
    canonicalize_with_nonexistent_tail, normalize_lexical, run_command_with_limits,
};

mod args;
mod provider;
mod socket_guard;

pub use args::{build_docker_exec_args, build_docker_rm_args, build_docker_run_args};
pub use provider::DockerProvider;
pub use socket_guard::validate_docker_args;

const META_CONTAINER_WORK_DIR: &str = "qioqio.container_work_dir";
const META_DOCKER_BINARY: &str = "qioqio.docker_binary";

/// Docker container network mode policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "network", rename_all = "snake_case")]
pub enum DockerNetworkPolicy {
    None,
    Bridge,
    Custom(String),
}

/// Additional bind mount specification for [`DockerConfig`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerMount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}

/// Configuration for [`DockerProvider`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockerConfig {
    pub default_image: String,
    pub network_policy: Option<DockerNetworkPolicy>,
    pub pids_limit: Option<u64>,
    pub default_cpu_limit: Option<f32>,
    pub default_memory_limit_mb: Option<u64>,
    pub extra_mounts: Vec<DockerMount>,
    pub extra_args: Vec<String>,
    pub container_work_dir: PathBuf,
    pub drop_all_caps: bool,
    pub no_new_privileges: bool,
    pub docker_binary: String,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            default_image: "ubuntu:24.04".to_owned(),
            network_policy: None,
            pids_limit: Some(256),
            default_cpu_limit: None,
            default_memory_limit_mb: None,
            extra_mounts: Vec::new(),
            extra_args: Vec::new(),
            container_work_dir: PathBuf::from("/workspace"),
            drop_all_caps: true,
            no_new_privileges: true,
            docker_binary: "docker".to_owned(),
        }
    }
}
