use std::collections::BTreeMap;
use std::path::PathBuf;

use qioqio_core::{BudgetLimits, SandboxKind, SandboxSpec};
use serde::{Deserialize, Deserializer, Serialize};

use super::NetworkPolicy;


fn deserialize_sandbox_kind<'de, D>(deserializer: D) -> Result<SandboxKind, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    match raw.as_str() {
        "local" => Ok(SandboxKind::Local),
        "git_worktree" | "worktree" => Ok(SandboxKind::GitWorktree),
        "docker" => Ok(SandboxKind::Docker),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["local", "git_worktree", "worktree", "docker"],
        )),
    }
}

fn default_denied_paths() -> Vec<String> {
    vec![
        ".env".to_owned(),
        ".env.*".to_owned(),
        "**/*.pem".to_owned(),
        "**/*.key".to_owned(),
        "**/id_rsa*".to_owned(),
        "~/.ssh/**".to_owned(),
        "/etc/shadow".to_owned(),
        "/var/run/docker.sock".to_owned(),
    ]
}

fn default_env_allowlist() -> Vec<String> {
    vec![
        "PATH".to_owned(),
        "HOME".to_owned(),
        "TERM".to_owned(),
        "LANG".to_owned(),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetProfileConfig {
    pub max_steps: usize,
    pub max_tokens: u64,
    pub max_wall_secs: u64,
}

impl Default for BudgetProfileConfig {
    fn default() -> Self {
        let core = BudgetLimits::default();
        Self {
            max_steps: core.max_steps,
            max_tokens: core.max_tokens,
            max_wall_secs: core.max_wall_secs,
        }
    }
}

impl BudgetProfileConfig {
    pub fn to_budget_limits(self) -> BudgetLimits {
        BudgetLimits {
            max_steps: self.max_steps,
            max_tokens: self.max_tokens,
            max_wall_secs: self.max_wall_secs,
        }
    }
}

impl From<BudgetLimits> for BudgetProfileConfig {
    fn from(value: BudgetLimits) -> Self {
        Self {
            max_steps: value.max_steps,
            max_tokens: value.max_tokens,
            max_wall_secs: value.max_wall_secs,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SafetyConfig {
    pub fail_closed: bool,
    pub network_mode: NetworkPolicy,
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub denied_paths: Vec<String>,
    #[serde(default)]
    pub denied_commands: Vec<String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    pub budget: BudgetProfileConfig,
    #[serde(default)]
    pub hitl_required_actions: Vec<String>,
    #[serde(default)]
    pub pinned_constraints: Vec<String>,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            network_mode: NetworkPolicy::Offline,
            allowed_cidrs: Vec::new(),
            allowed_domains: Vec::new(),
            allowed_paths: vec![".".to_owned()],
            denied_paths: default_denied_paths(),
            denied_commands: Vec::new(),
            env_allowlist: default_env_allowlist(),
            budget: BudgetProfileConfig::default(),
            hitl_required_actions: Vec::new(),
            pinned_constraints: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    #[serde(deserialize_with = "deserialize_sandbox_kind")]
    pub kind: SandboxKind,
    #[serde(default)]
    pub writable_paths: Vec<String>,
    #[serde(default)]
    pub denied_paths: Vec<String>,
    pub network_allowed: bool,
    #[serde(default)]
    pub docker_image: Option<String>,
    pub forbid_docker_sock: bool,
    pub read_only_rootfs: bool,
    #[serde(default)]
    pub cpu_limit: Option<f32>,
    #[serde(default)]
    pub memory_limit_mb: Option<u64>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    pub worktree_auto_merge: bool,
    /// Sandbox enforcement tier for `m06_sandbox_isolation`:
    /// `guard` (denylist-only default; legacy `workspace_write` still parses) |
    /// `strict_untrusted` | `off`.
    #[serde(default = "default_sandbox_mode")]
    pub mode: String,
    /// `guard` mode: prompt once (default `Allow once`) when a structured write tool
    /// touches an ordinary file outside the workspace. `false` silences the reminder.
    #[serde(default = "default_true")]
    pub cross_workspace_write_prompt: bool,
}

fn default_sandbox_mode() -> String {
    "guard".to_owned()
}

fn default_true() -> bool {
    true
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            kind: SandboxKind::Local,
            writable_paths: vec![".".to_owned()],
            denied_paths: default_denied_paths(),
            network_allowed: false,
            docker_image: None,
            forbid_docker_sock: true,
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
            env: BTreeMap::new(),
            env_allowlist: default_env_allowlist(),
            worktree_auto_merge: true,
            mode: default_sandbox_mode(),
            cross_workspace_write_prompt: true,
        }
    }
}

impl SandboxConfig {
    pub fn to_sandbox_spec(&self, workspace_root: impl Into<PathBuf>) -> SandboxSpec {
        let root = workspace_root.into();
        let writable_paths = self
            .writable_paths
            .iter()
            .map(|p| {
                if p == "." {
                    root.clone()
                } else {
                    PathBuf::from(p)
                }
            })
            .collect();
        let denied_paths = self.denied_paths.iter().map(PathBuf::from).collect();

        SandboxSpec {
            kind: self.kind,
            workspace_root: root,
            writable_paths,
            denied_paths,
            network_allowed: self.network_allowed,
            docker_image: self.docker_image.clone(),
            env: self.env.clone(),
            env_allowlist: self.env_allowlist.clone(),
            read_only_rootfs: self.read_only_rootfs,
            cpu_limit: self.cpu_limit,
            memory_limit_mb: self.memory_limit_mb,
        }
    }
}
