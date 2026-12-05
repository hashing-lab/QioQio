use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::safety::is_safe_permission_request;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMcpServerSpec {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl AcpMcpServerSpec {
    pub fn new(name: impl Into<String>, command: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn with_envs<I, K, V>(mut self, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(env.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn blackboard_mcp(
        command: impl Into<PathBuf>,
        blackboard_path: &std::path::Path,
        session_id: &str,
        agent_id: &str,
    ) -> Self {
        let bb_str = blackboard_path.display().to_string();
        Self::new("qioqio-blackboard", command)
            .with_args(["bb-mcp", "--blackboard", &bb_str])
            .with_env("QIOQIO_BLACKBOARD_PATH", bb_str)
            .with_env("QIOQIO_SESSION_ID", session_id)
            .with_env("QIOQIO_AGENT_ID", agent_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpPermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpPermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: AcpPermissionOptionKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcpPermissionRequest {
    pub session_id: String,
    pub tool_call_id: String,
    pub title: String,
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_kind: Option<String>,
    #[serde(default)]
    pub locations: Vec<PathBuf>,
    pub raw_input: Option<Value>,
    pub options: Vec<AcpPermissionOption>,
}

impl AcpPermissionRequest {
    pub fn is_safe_read_only(&self) -> bool {
        is_safe_permission_request(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcpPermissionDecision {
    Approve { prefer_always: bool },
    SelectOption(String),
    Deny { reason: String },
}

pub type AcpPermissionCallback =
    Arc<dyn Fn(&AcpPermissionRequest) -> AcpPermissionDecision + Send + Sync>;

pub type AcpAsyncPermissionCallback = Arc<
    dyn Fn(AcpPermissionRequest) -> Pin<Box<dyn Future<Output = AcpPermissionDecision> + Send>>
        + Send
        + Sync,
>;

fn default_acp_sensitive_globs() -> Vec<String> {
    vec![
        "**/.env".to_owned(),
        "**/.env.*".to_owned(),
        "**/*.pem".to_owned(),
        "**/*.key".to_owned(),
        "**/*.p12".to_owned(),
        "**/*.pfx".to_owned(),
        "**/id_rsa*".to_owned(),
        "**/id_ed25519*".to_owned(),
        "**/id_ecdsa*".to_owned(),
        "**/.ssh/**".to_owned(),
        "**/.aws/credentials".to_owned(),
        "**/.netrc".to_owned(),
        "**/.npmrc".to_owned(),
        "**/.pypirc".to_owned(),
        "**/credentials.json".to_owned(),
        "**/secrets.*".to_owned(),
        "/etc/shadow".to_owned(),
        "/etc/sudoers".to_owned(),
    ]
}

fn default_acp_high_risk_patterns() -> Vec<String> {
    vec![
        r"(?i)\brm\s+-rf\b".to_owned(),
        r"(?i)\bgit\s+push\s+--force\b".to_owned(),
        r"(?i)\bmkfs\b".to_owned(),
        r"(?i)\bdd\s+if=".to_owned(),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpWorkspacePolicyConfig {
    pub workspace_root: PathBuf,
    pub writable_paths: Vec<PathBuf>,
    pub allowed_paths: Vec<PathBuf>,
    pub sensitive_globs: Vec<String>,
    pub high_risk_command_patterns: Vec<String>,
    pub allow_workspace_commands: bool,
}

impl AcpWorkspacePolicyConfig {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let ws = workspace_root.into();
        Self {
            writable_paths: vec![ws.clone()],
            allowed_paths: vec![ws.clone()],
            workspace_root: ws,
            sensitive_globs: default_acp_sensitive_globs(),
            high_risk_command_patterns: default_acp_high_risk_patterns(),
            allow_workspace_commands: false,
        }
    }

    pub fn with_writable_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.writable_paths = paths.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_allowed_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.allowed_paths = paths.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_sensitive_globs<I, S>(mut self, globs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.sensitive_globs = globs.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_high_risk_command_patterns<I, S>(mut self, patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.high_risk_command_patterns = patterns.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_allow_workspace_commands(mut self, allow: bool) -> Self {
        self.allow_workspace_commands = allow;
        self
    }
}

#[derive(Clone, Default)]
pub enum AcpPermissionPolicy {
    ApproveAll,
    #[default]
    ApproveSafeOnly,
    ApproveSafeAndBlackboard,
    ApproveBlackboardAndWorkspace(AcpWorkspacePolicyConfig),
    DenyAll,
    Custom(AcpPermissionCallback),
    AsyncCustom(AcpAsyncPermissionCallback),
}

impl fmt::Debug for AcpPermissionPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApproveAll => f.write_str("ApproveAll"),
            Self::ApproveSafeOnly => f.write_str("ApproveSafeOnly"),
            Self::ApproveSafeAndBlackboard => f.write_str("ApproveSafeAndBlackboard"),
            Self::ApproveBlackboardAndWorkspace(cfg) => f
                .debug_tuple("ApproveBlackboardAndWorkspace")
                .field(&cfg.workspace_root)
                .finish(),
            Self::DenyAll => f.write_str("DenyAll"),
            Self::Custom(_) => f.write_str("Custom(<callback>)"),
            Self::AsyncCustom(_) => f.write_str("AsyncCustom(<async_callback>)"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpMcpInjectionMode {
    #[default]
    AcpNative,
    PiMcpJson,
    Both,
}

#[derive(Debug, Clone)]
pub struct AcpAgentAdapterConfig {
    pub id: String,
    pub adapter_name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub supported_roles: Vec<String>,
    pub declared_tools: Vec<String>,
    pub mcp_servers: Vec<AcpMcpServerSpec>,
    pub auto_inject_blackboard_mcp: bool,
    pub mcp_injection_mode: AcpMcpInjectionMode,
    pub blackboard_mcp_command: Option<PathBuf>,
    pub blackboard_mcp_args: Vec<String>,
    pub permission_policy: AcpPermissionPolicy,
    pub cancel_grace_ms: u64,
    /// When `true`, keeps the ACP child process and `sessionId` alive across
    /// multiple `execute()` calls (Zed-style multi-turn ACP session).
    pub persistent_session: bool,
}

impl AcpAgentAdapterConfig {
    pub fn new(
        id: impl Into<String>,
        adapter_name: impl Into<String>,
        command: impl Into<PathBuf>,
    ) -> Self {
        Self {
            id: id.into(),
            adapter_name: adapter_name.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            supported_roles: vec!["worker".to_owned()],
            declared_tools: Vec::new(),
            mcp_servers: Vec::new(),
            auto_inject_blackboard_mcp: true,
            mcp_injection_mode: AcpMcpInjectionMode::AcpNative,
            blackboard_mcp_command: None,
            blackboard_mcp_args: Vec::new(),
            permission_policy: AcpPermissionPolicy::ApproveSafeOnly,
            cancel_grace_ms: 400,
            persistent_session: false,
        }
    }

    pub fn pi_acp(id: impl Into<String>) -> Self {
        Self::new(id, "pi-acp", "pi-acp").with_mcp_injection_mode(AcpMcpInjectionMode::Both)
    }

    pub fn claude_code(id: impl Into<String>) -> Self {
        Self::new(id, "claude-agent-acp", "npx")
            .with_args(["-y", "@agentclientprotocol/claude-agent-acp"])
    }

    pub fn codex(id: impl Into<String>) -> Self {
        Self::new(id, "codex-acp", "npx").with_args(["-y", "@zed-industries/codex-acp"])
    }

    pub fn gemini_cli(id: impl Into<String>) -> Self {
        Self::new(id, "gemini-cli", "gemini-cli").with_args(["--acp"])
    }

    pub fn opencode(id: impl Into<String>) -> Self {
        Self::new(id, "opencode", "opencode").with_args(["acp"])
    }

    pub fn with_command(mut self, command: impl Into<PathBuf>) -> Self {
        self.command = command.into();
        self
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn with_envs<I, K, V>(mut self, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(env.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn with_supported_roles(mut self, roles: Vec<String>) -> Self {
        self.supported_roles = roles;
        self
    }

    pub fn with_declared_tools(mut self, tools: Vec<String>) -> Self {
        self.declared_tools = tools;
        self
    }

    pub fn with_mcp_server(mut self, spec: AcpMcpServerSpec) -> Self {
        self.mcp_servers.push(spec);
        self
    }

    pub fn with_mcp_servers(mut self, specs: Vec<AcpMcpServerSpec>) -> Self {
        self.mcp_servers = specs;
        self
    }

    pub fn with_auto_inject_blackboard_mcp(mut self, enabled: bool) -> Self {
        self.auto_inject_blackboard_mcp = enabled;
        self
    }

    pub fn with_mcp_injection_mode(mut self, mode: AcpMcpInjectionMode) -> Self {
        self.mcp_injection_mode = mode;
        self
    }

    pub fn with_blackboard_mcp_command(mut self, cmd: impl Into<PathBuf>) -> Self {
        self.blackboard_mcp_command = Some(cmd.into());
        self
    }

    pub fn with_blackboard_mcp_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.blackboard_mcp_args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_permission_policy(mut self, policy: AcpPermissionPolicy) -> Self {
        self.permission_policy = policy;
        self
    }

    pub fn with_cancel_grace_ms(mut self, grace_ms: u64) -> Self {
        self.cancel_grace_ms = grace_ms;
        self
    }

    pub fn with_persistent_session(mut self, enabled: bool) -> Self {
        self.persistent_session = enabled;
        self
    }
}
