use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, EnvVariable, InitializeRequest, McpServer, McpServerStdio,
    NewSessionRequest, PermissionOptionKind, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate, StopReason, TextContent,
    ToolCallStatus, ToolKind,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Agent, Client, LineDirection};
use async_trait::async_trait;
use globset::{Glob, GlobSet, GlobSetBuilder};
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult,
    EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, HookStage, RunTermination,
    SessionStatus, TaskId, TokenUsage, ToolCallId, ToolOutput,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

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
}

struct AcpCancelGuard {
    task_id: TaskId,
    active: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
    bridge_handle: Option<JoinHandle<()>>,
}

impl Drop for AcpCancelGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.bridge_handle.take() {
            handle.abort();
        }
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(&self.task_id);
    }
}

enum StreamItem {
    Event(EventPayload),
    TextChunk(String),
    Usage {
        usage: TokenUsage,
        cumulative: bool,
    },
}

#[derive(Default)]
struct RunResultSlot {
    stop_reason: Option<StopReason>,
    wall_timed_out: bool,
    token_budget_reason: Option<String>,
    cancelled: bool,
    error: Option<String>,
    prompt_usage: Option<TokenUsage>,
}

fn parse_acp_meta_usage(meta: Option<&serde_json::Map<String, Value>>) -> Option<TokenUsage> {
    let map = meta?;
    let get_u64 = |keys: &[&str]| -> u64 {
        keys.iter()
            .find_map(|k| map.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    let input_tokens = get_u64(&["input_tokens", "inputTokens"]);
    let output_tokens = get_u64(&["output_tokens", "outputTokens"]);
    let cached_tokens = get_u64(&[
        "cached_tokens",
        "cachedTokens",
        "cached_read_tokens",
        "cachedReadTokens",
    ]);
    let cache_creation_tokens = get_u64(&["cache_creation_tokens", "cachedWriteTokens"]);
    let reasoning_tokens = get_u64(&[
        "reasoning_tokens",
        "reasoningTokens",
        "thought_tokens",
        "thoughtTokens",
    ]);
    if input_tokens == 0
        && output_tokens == 0
        && cached_tokens == 0
        && cache_creation_tokens == 0
        && reasoning_tokens == 0
    {
        return None;
    }
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cached_tokens,
        cache_creation_tokens,
        reasoning_tokens,
    })
}

fn parse_prompt_response_usage(resp: &PromptResponse) -> Option<TokenUsage> {
    if let Some(u) = resp.usage.as_ref() {
        return Some(TokenUsage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cached_tokens: u.cached_read_tokens.unwrap_or(0),
            cache_creation_tokens: u.cached_write_tokens.unwrap_or(0),
            reasoning_tokens: u.thought_tokens.unwrap_or(0),
        });
    }
    parse_acp_meta_usage(resp.meta.as_ref())
}

fn usage_delta(target: &TokenUsage, current: &TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: target.input_tokens.saturating_sub(current.input_tokens),
        output_tokens: target.output_tokens.saturating_sub(current.output_tokens),
        cached_tokens: target.cached_tokens.saturating_sub(current.cached_tokens),
        cache_creation_tokens: target
            .cache_creation_tokens
            .saturating_sub(current.cache_creation_tokens),
        reasoning_tokens: target
            .reasoning_tokens
            .saturating_sub(current.reasoning_tokens),
    }
}

fn merge_usage_max(dst: &mut TokenUsage, src: &TokenUsage) {
    dst.input_tokens = dst.input_tokens.max(src.input_tokens);
    dst.output_tokens = dst.output_tokens.max(src.output_tokens);
    dst.cached_tokens = dst.cached_tokens.max(src.cached_tokens);
    dst.cache_creation_tokens = dst.cache_creation_tokens.max(src.cache_creation_tokens);
    dst.reasoning_tokens = dst.reasoning_tokens.max(src.reasoning_tokens);
}

pub struct AcpAgentAdapter {
    config: AcpAgentAdapterConfig,
    capabilities: AgentCapabilities,
    active_cancels: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
}

impl AcpAgentAdapter {
    pub fn new(config: AcpAgentAdapterConfig) -> Self {
        let executor_kind = ExecutorKind::Acp {
            adapter: config.adapter_name.clone(),
        };
        let capabilities = AgentCapabilities {
            executor_kind,
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: config.declared_tools.clone(),
            supported_roles: config.supported_roles.clone(),
        };
        Self {
            config,
            capabilities,
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn config(&self) -> &AcpAgentAdapterConfig {
        &self.config
    }

    fn resolve_abs_cwd(work_dir: &std::path::Path) -> CoreResult<PathBuf> {
        if work_dir.is_absolute() {
            Ok(work_dir.to_path_buf())
        } else {
            Ok(std::env::current_dir()?.join(work_dir))
        }
    }

    fn build_env(&self, ctx: &ExecutionContext) -> BTreeMap<String, String> {
        let mut merged = self.config.env.clone();
        merged.extend(ctx.env.clone());
        merged.insert(
            "QIOQIO_SESSION_ID".to_owned(),
            ctx.session_id.as_str().to_owned(),
        );
        merged.insert(
            "QIOQIO_AGENT_ID".to_owned(),
            ctx.agent_id.as_str().to_owned(),
        );
        if let Some(bb_path) = &ctx.blackboard_path {
            merged.insert(
                "QIOQIO_BLACKBOARD_PATH".to_owned(),
                bb_path.display().to_string(),
            );
        }
        merged
    }

    fn build_mcp_server_specs(&self, ctx: &ExecutionContext) -> Vec<AcpMcpServerSpec> {
        let mut specs = self.config.mcp_servers.clone();

        let already_has_bb = self
            .config
            .mcp_servers
            .iter()
            .any(|s| s.name == "qioqio-blackboard");

        if self.config.auto_inject_blackboard_mcp
            && !already_has_bb
            && let Some(bb_path) = &ctx.blackboard_path
        {
            let bb_str = bb_path.display().to_string();
            let cmd = self
                .config
                .blackboard_mcp_command
                .clone()
                .unwrap_or_else(|| PathBuf::from("qioqio-harness"));
            let args = if self.config.blackboard_mcp_args.is_empty() {
                vec!["bb-mcp".to_owned(), "--blackboard".to_owned(), bb_str.clone()]
            } else {
                self.config.blackboard_mcp_args.clone()
            };

            let spec = AcpMcpServerSpec::new("qioqio-blackboard", cmd)
                .with_args(args)
                .with_env("QIOQIO_BLACKBOARD_PATH", bb_str)
                .with_env("QIOQIO_SESSION_ID", ctx.session_id.as_str())
                .with_env("QIOQIO_AGENT_ID", ctx.agent_id.as_str());
            specs.push(spec);
        }

        specs
    }
}

static PI_ISOLATED_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct PiIsolatedAgentDir {
    path: PathBuf,
}

impl PiIsolatedAgentDir {
    fn create(
        specs: &[AcpMcpServerSpec],
        merged_env: &BTreeMap<String, String>,
    ) -> CoreResult<Self> {
        let seq = PI_ISOLATED_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_pi_agent_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }

        let guard = Self { path: dir };
        guard.populate(specs, merged_env)?;
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn resolve_host_pi_agent_dir(merged_env: &BTreeMap<String, String>) -> Option<PathBuf> {
        if let Some(dir) = merged_env
            .get("PI_CODING_AGENT_DIR")
            .filter(|s| !s.trim().is_empty())
        {
            return Some(PathBuf::from(dir));
        }
        if let Some(dir) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(dir));
        }
        let home = merged_env
            .get("HOME")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })?;
        Some(home.join(".pi").join("agent"))
    }

    fn populate(
        &self,
        specs: &[AcpMcpServerSpec],
        merged_env: &BTreeMap<String, String>,
    ) -> CoreResult<()> {
        // Safely mirror non-MCP host files (auth/settings/models/bin) without mutating
        // the host directory or reading/logging any credential contents.
        if let Some(host_dir) = Self::resolve_host_pi_agent_dir(merged_env)
            && host_dir.is_dir()
            && std::fs::canonicalize(&host_dir).ok() != std::fs::canonicalize(&self.path).ok()
            && let Ok(entries) = std::fs::read_dir(&host_dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_lossy = name.to_string_lossy();
                if matches!(name_lossy.as_ref(), "mcp.json" | "sessions" | "tmp" | ".DS_Store") {
                    continue;
                }
                let src = entry.path();
                let dst = self.path.join(&name);
                #[cfg(unix)]
                {
                    let _ = std::os::unix::fs::symlink(&src, &dst);
                }
                #[cfg(not(unix))]
                {
                    if src.is_file() {
                        let _ = std::fs::copy(&src, &dst);
                    }
                }
            }
        }

        let mut servers_obj = serde_json::Map::new();
        for spec in specs {
            let mut entry = serde_json::Map::new();
            entry.insert("type".to_owned(), Value::String("stdio".to_owned()));
            entry.insert(
                "command".to_owned(),
                Value::String(spec.command.display().to_string()),
            );
            entry.insert(
                "args".to_owned(),
                Value::Array(spec.args.iter().cloned().map(Value::String).collect()),
            );
            if !spec.env.is_empty() {
                let env_map: serde_json::Map<String, Value> = spec
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                entry.insert("env".to_owned(), Value::Object(env_map));
            }
            servers_obj.insert(spec.name.clone(), Value::Object(entry));
        }
        let mcp_doc = json!({ "mcpServers": Value::Object(servers_obj) });
        let serialized = serde_json::to_string_pretty(&mcp_doc)
            .map_err(|err| CoreError::InvalidState(format!("failed to serialize mcp.json: {err}")))?;
        let mcp_path = self.path.join("mcp.json");
        std::fs::write(&mcp_path, serialized)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&mcp_path, std::fs::Permissions::from_mode(0o600));
        }

        Ok(())
    }
}

impl Drop for PiIsolatedAgentDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn spec_to_acp_mcp(spec: &AcpMcpServerSpec) -> McpServer {
    let env_vars: Vec<EnvVariable> = spec
        .env
        .iter()
        .map(|(k, v)| EnvVariable::new(k.clone(), v.clone()))
        .collect();
    McpServer::Stdio(
        McpServerStdio::new(spec.name.clone(), spec.command.clone())
            .args(spec.args.clone())
            .env(env_vars),
    )
}

fn extract_content_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(t) => t.text.clone(),
        ContentBlock::ResourceLink(link) => format!("[resource_link: {}]", link.uri),
        ContentBlock::Resource(res) => match &res.resource {
            agent_client_protocol::v1::schema::EmbeddedResourceResource::TextResourceContents(
                txt,
            ) => txt.text.clone(),
            agent_client_protocol::v1::schema::EmbeddedResourceResource::BlobResourceContents(
                blob,
            ) => format!("[blob_resource: {}]", blob.uri),
            _ => "[resource]".to_owned(),
        },
        ContentBlock::Image(img) => format!("[image: {}]", img.mime_type),
        ContentBlock::Audio(aud) => format!("[audio: {}]", aud.mime_type),
        _ => String::new(),
    }
}

fn tool_kind_to_str(kind: ToolKind) -> String {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        _ => "other",
    }
    .to_owned()
}

fn to_permission_view(req: &RequestPermissionRequest) -> AcpPermissionRequest {
    let options = req
        .options
        .iter()
        .map(|opt| AcpPermissionOption {
            option_id: opt.option_id.to_string(),
            name: opt.name.clone(),
            kind: match opt.kind {
                PermissionOptionKind::AllowOnce => AcpPermissionOptionKind::AllowOnce,
                PermissionOptionKind::AllowAlways => AcpPermissionOptionKind::AllowAlways,
                PermissionOptionKind::RejectOnce => AcpPermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways => AcpPermissionOptionKind::RejectAlways,
                _ => AcpPermissionOptionKind::Other,
            },
        })
        .collect();

    let tool_kind = req.tool_call.fields.kind.map(tool_kind_to_str);
    let locations = req
        .tool_call
        .fields
        .locations
        .as_ref()
        .map(|locs| locs.iter().map(|loc| loc.path.clone()).collect())
        .unwrap_or_default();

    AcpPermissionRequest {
        session_id: req.session_id.to_string(),
        tool_call_id: req.tool_call.tool_call_id.to_string(),
        title: req.tool_call.fields.title.clone().unwrap_or_default(),
        tool_name: req.tool_call.fields.name.clone(),
        tool_kind,
        locations,
        raw_input: req.tool_call.fields.raw_input.clone(),
        options,
    }
}

fn contains_keyword_tokens(haystack_tokens: &[&str], keyword: &str) -> bool {
    let kw_tokens: Vec<&str> = keyword
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if kw_tokens.is_empty() || kw_tokens.len() > haystack_tokens.len() {
        return false;
    }
    haystack_tokens
        .windows(kw_tokens.len())
        .any(|window| window == kw_tokens.as_slice())
}

fn has_shell_metacharacters(s: &str) -> bool {
    s.contains("&&")
        || s.contains("||")
        || s.contains("$(")
        || s.contains("${")
        || s.contains("<(")
        || s.contains(">(")
        || s.chars()
            .any(|c| matches!(c, ';' | '|' | '&' | '`' | '>' | '<' | '\n' | '\r'))
}

fn normalize_json_key(k: &str) -> String {
    k.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn raw_input_has_execution_payload(raw_input: Option<&Value>) -> bool {
    fn walk(val: &Value, depth: usize) -> bool {
        if depth > 32 {
            return true;
        }
        match val {
            Value::Null => false,
            Value::String(s) => {
                let lower = s.to_ascii_lowercase();
                lower.contains("/proc/self/environ") || lower.contains("docker.sock")
            }
            Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
            Value::Object(map) => map.iter().any(|(k, v)| {
                let norm = normalize_json_key(k);
                matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "code"
                        | "patch"
                        | "diff"
                        | "edits"
                        | "content"
                        | "newcontent"
                        | "steps"
                        | "argv"
                        | "stdin"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) || walk(v, depth + 1)
            }),
            Value::Bool(_) | Value::Number(_) => true,
        }
    }

    match raw_input {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(_) | Value::Number(_)) => true,
        Some(v @ Value::Object(_)) => walk(v, 0),
    }
}

fn raw_input_has_command_keys(raw_input: Option<&Value>) -> bool {
    fn walk(val: &Value, depth: usize) -> bool {
        if depth > 32 {
            return true;
        }
        match val {
            Value::Array(arr) => arr.iter().any(|item| walk(item, depth + 1)),
            Value::Object(map) => map.iter().any(|(k, v)| {
                let norm = normalize_json_key(k);
                matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "code"
                        | "argv"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) || walk(v, depth + 1)
            }),
            _ => false,
        }
    }

    match raw_input {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(_) | Value::Number(_)) => true,
        Some(v @ Value::Object(_)) => walk(v, 0),
    }
}

pub fn is_safe_permission_request(view: &AcpPermissionRequest) -> bool {
    if matches!(
        view.tool_kind.as_deref(),
        Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
    ) {
        return false;
    }

    if has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
    {
        return false;
    }

    if raw_input_has_execution_payload(view.raw_input.as_ref()) {
        return false;
    }

    if contains_docker_sock(view)
        || view
            .title
            .to_ascii_lowercase()
            .contains("/proc/self/environ")
        || view
            .tool_name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains("/proc/self/environ"))
    {
        return false;
    }

    let haystack = format!(
        "{} {}",
        view.tool_name.as_deref().unwrap_or(""),
        view.title
    )
    .to_ascii_lowercase();
    let haystack_tokens: Vec<&str> = haystack
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    let unsafe_keywords = [
        "write",
        "edit",
        "delete",
        "remove",
        "rm",
        "exec",
        "bash",
        "shell",
        "command",
        "run",
        "patch",
        "bb_write",
        "bb_claim",
        "bb_release",
        "bb_claim_intent",
        "bb_release_intent",
        "apply_patch",
        "hashline_edit",
        "chmod",
        "chown",
        "mv",
        "cp",
        "env",
        "printenv",
        "environ",
        "mkdir",
        "rmdir",
        "touch",
        "tee",
        "curl",
        "wget",
        "nc",
        "ncat",
        "ssh",
        "scp",
        "sftp",
        "sudo",
        "su",
        "eval",
        "export",
    ];
    if unsafe_keywords
        .iter()
        .any(|kw| contains_keyword_tokens(&haystack_tokens, kw))
    {
        return false;
    }

    if matches!(view.tool_kind.as_deref(), Some("read" | "search")) {
        return true;
    }

    let safe_keywords = [
        "read",
        "list",
        "search",
        "find",
        "grep",
        "rg",
        "ast",
        "bb_read",
        "bb_list",
        "inspect",
        "view",
        "glob",
        "stat",
    ];
    safe_keywords
        .iter()
        .any(|kw| contains_keyword_tokens(&haystack_tokens, kw))
}

fn tokenize_alnum_lower(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

fn normalize_bb_tool_candidate(raw: &str) -> &str {
    let lower_trimmed = raw.trim();
    let stripped = if let Some(rest) = lower_trimmed.strip_prefix("mcp__") {
        rest.split_once("__").map_or(rest, |(_, tail)| tail)
    } else if let Some((_, tail)) = lower_trimmed.rsplit_once('/') {
        tail
    } else if let Some((_, tail)) = lower_trimmed.rsplit_once('.') {
        tail
    } else {
        lower_trimmed
    };
    stripped.strip_prefix("mcp_").unwrap_or(stripped)
}

fn bb_tool_identity(view: &AcpPermissionRequest) -> Option<bool> {
    let cand_lower = if let Some(name) = view.tool_name.as_deref() {
        name.to_ascii_lowercase()
    } else {
        view.title.split_whitespace().next()?.to_ascii_lowercase()
    };
    let norm = normalize_bb_tool_candidate(&cand_lower);
    match norm {
        "bb_read" | "bb_list" => Some(true),
        "bb_write" | "bb_claim" | "bb_claim_intent" | "bb_release" | "bb_release_intent" => {
            Some(false)
        }
        _ => None,
    }
}

fn has_deep_forbidden_bb_key(val: &Value, depth: usize) -> Option<String> {
    if depth > 32 {
        return Some("rawInput nesting depth exceeded".to_owned());
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                if let Some(reason) = has_deep_forbidden_bb_key(item, depth + 1) {
                    return Some(reason);
                }
            }
            None
        }
        Value::Object(map) => {
            for (k, v) in map {
                let norm = normalize_json_key(k);
                if matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "exec"
                        | "script"
                        | "patch"
                        | "diff"
                        | "argv"
                        | "stdin"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "program"
                        | "executable"
                        | "bin"
                        | "args"
                        | "arguments"
                        | "cli"
                ) {
                    return Some(format!("forbidden nested key '{k}' in blackboard request"));
                }
                if let Some(reason) = has_deep_forbidden_bb_key(v, depth + 1) {
                    return Some(reason);
                }
            }
            None
        }
        _ => None,
    }
}

fn text_has_env_dump_tokens(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("/proc/self/environ") || lower.contains("export -p") {
        return true;
    }
    expand_acp_shell_tokens(&lower).iter().any(|t| {
        matches!(
            t.as_str(),
            "printenv"
                | "env"
                | "/usr/bin/printenv"
                | "/usr/bin/env"
                | "/bin/env"
                | "/bin/printenv"
        )
    })
}

fn validate_blackboard_request(
    view: &AcpPermissionRequest,
    high_risk_regexes: &[Regex],
) -> Result<(), String> {
    if matches!(
        view.tool_kind.as_deref(),
        Some("edit" | "delete" | "move" | "execute" | "fetch" | "switch_mode")
    ) {
        return Err(format!(
            "fail-closed denied blackboard request with disallowed tool_kind '{:?}'",
            view.tool_kind
        ));
    }
    if !view.locations.is_empty() {
        return Err("fail-closed denied blackboard request with non-empty locations".to_owned());
    }
    if contains_docker_sock(view) {
        return Err("fail-closed denied docker.sock access in blackboard request".to_owned());
    }
    if has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
    {
        return Err(format!(
            "fail-closed denied shell metacharacters in blackboard request '{}'",
            view.title
        ));
    }
    if high_risk_regexes.iter().any(|re| {
        re.is_match(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(|name| re.is_match(name))
    }) {
        return Err(format!(
            "fail-closed denied high-risk pattern in blackboard request '{}'",
            view.title
        ));
    }
    if text_has_env_dump_tokens(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(text_has_env_dump_tokens)
    {
        return Err(format!(
            "fail-closed denied env-dump tokens in blackboard request '{}'",
            view.title
        ));
    }

    if let Some(raw) = &view.raw_input {
        let Value::Object(map) = raw else {
            if matches!(raw, Value::Null) {
                return Ok(());
            }
            return Err("fail-closed denied non-object rawInput in blackboard request".to_owned());
        };
        for k in map.keys() {
            let norm = normalize_json_key(k);
            if matches!(
                norm.as_str(),
                "path"
                    | "file"
                    | "filepath"
                    | "target"
                    | "targetpath"
                    | "oldpath"
                    | "newpath"
                    | "dir"
                    | "dirpath"
                    | "directory"
                    | "cwd"
                    | "cwdpath"
                    | "workdir"
                    | "workingdir"
                    | "workingdirectory"
                    | "root"
                    | "rootpath"
                    | "from"
                    | "to"
                    | "paths"
                    | "files"
                    | "filepaths"
                    | "targets"
                    | "targetpaths"
                    | "locations"
                    | "source"
                    | "sourcepath"
                    | "sources"
                    | "src"
                    | "srcpath"
                    | "destination"
                    | "destinations"
                    | "dest"
                    | "dst"
                    | "dstpath"
                    | "targetfile"
                    | "targetfiles"
                    | "sourcefile"
                    | "sourcefiles"
                    | "srcfile"
                    | "srcfiles"
                    | "destfile"
                    | "destfiles"
                    | "dstfile"
                    | "dstfiles"
                    | "destinationfile"
                    | "destinationfiles"
                    | "oldfile"
                    | "newfile"
                    | "inputfile"
                    | "outputfile"
                    | "relpath"
                    | "relpaths"
                    | "relativepath"
                    | "relativepaths"
                    | "fspath"
                    | "localpath"
                    | "filepathuri"
                    | "fileuri"
                    | "fileuris"
                    | "pathuri"
                    | "symlinktarget"
                    | "uri"
                    | "uris"
                    | "url"
                    | "urls"
                    | "patch"
                    | "diff"
                    | "command"
                    | "cmd"
                    | "shell"
                    | "exec"
                    | "script"
                    | "code"
                    | "edits"
                    | "argv"
                    | "stdin"
                    | "commandline"
                    | "shellcommand"
                    | "runcommand"
                    | "program"
                    | "executable"
                    | "bin"
                    | "args"
                    | "arguments"
                    | "cli"
            ) {
                return Err(format!(
                    "fail-closed denied smuggled top-level key '{k}' in blackboard request"
                ));
            }
        }
        if let Some(reason) = has_deep_forbidden_bb_key(raw, 0) {
            return Err(format!("fail-closed {reason}"));
        }
    }
    Ok(())
}

fn collect_value_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_value_strings(item, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_value_strings(v, out);
            }
        }
        _ => {}
    }
}

fn contains_docker_sock(view: &AcpPermissionRequest) -> bool {
    if view
        .tool_name
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().contains("docker.sock"))
        || view.title.to_ascii_lowercase().contains("docker.sock")
        || view
            .locations
            .iter()
            .any(|p| p.to_string_lossy().to_ascii_lowercase().contains("docker.sock"))
    {
        return true;
    }
    if let Some(raw) = &view.raw_input {
        let mut strings = Vec::new();
        collect_value_strings(raw, &mut strings);
        if strings
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("docker.sock"))
        {
            return true;
        }
    }
    false
}

fn build_sensitive_globset(globs: &[String]) -> Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for raw in globs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            let expanded = format!("**/{rest}");
            let g = Glob::new(&expanded)
                .map_err(|err| format!("invalid sensitive glob '{trimmed}': {err}"))?;
            builder.add(g);
        }
        let g = Glob::new(trimmed)
            .map_err(|err| format!("invalid sensitive glob '{trimmed}': {err}"))?;
        builder.add(g);
    }
    builder
        .build()
        .map_err(|err| format!("failed to build sensitive globset: {err}"))
}

fn build_high_risk_regexes(patterns: &[String]) -> Result<Vec<Regex>, String> {
    let mut out = Vec::with_capacity(patterns.len());
    for pat in patterns {
        if pat.trim().is_empty() {
            continue;
        }
        let re =
            Regex::new(pat).map_err(|err| format!("invalid high-risk regex '{pat}': {err}"))?;
        out.push(re);
    }
    Ok(out)
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

#[derive(Clone, Debug)]
enum OwnedComponent {
    Prefix(std::ffi::OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(std::ffi::OsString),
}

impl From<Component<'_>> for OwnedComponent {
    fn from(comp: Component<'_>) -> Self {
        match comp {
            Component::Prefix(p) => Self::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => Self::RootDir,
            Component::CurDir => Self::CurDir,
            Component::ParentDir => Self::ParentDir,
            Component::Normal(s) => Self::Normal(s.to_os_string()),
        }
    }
}

fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty path",
        ));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut queue: VecDeque<OwnedComponent> = abs.components().map(OwnedComponent::from).collect();
    let mut resolved = PathBuf::new();
    let mut hops: usize = 0;

    while let Some(comp) = queue.pop_front() {
        match comp {
            OwnedComponent::Prefix(p) => resolved.push(p),
            OwnedComponent::RootDir => resolved.push(Component::RootDir.as_os_str()),
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                if !resolved.exists() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!(
                            "parent traversal '..' through non-existent path '{}'",
                            resolved.display()
                        ),
                    ));
                }
                if resolved.file_name().is_none() || !resolved.pop() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "path escapes root",
                    ));
                }
            }
            OwnedComponent::Normal(seg) => {
                resolved.push(seg);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > 16 {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "symlink resolution depth exceeded",
                            ));
                        }
                        let target = std::fs::read_link(&resolved)?;
                        if target.is_absolute() {
                            resolved.clear();
                        } else {
                            resolved.pop();
                        }
                        for target_comp in target.components().rev() {
                            queue.push_front(OwnedComponent::from(target_comp));
                        }
                    }
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::NotADirectory
                                | std::io::ErrorKind::InvalidFilename
                        ) || err.raw_os_error() == Some(36) => {}
                    Err(err) => return Err(err),
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from(Component::RootDir.as_os_str()))
    } else {
        Ok(resolved)
    }
}

fn is_file_uri(s: &str) -> bool {
    let t = s.trim();
    t.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:"))
}

fn extract_embedded_file_uris(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut search_from = 0usize;
    while search_from < s.len() {
        let slice = &s[search_from..];
        let mut found = None;
        for (rel_idx, _) in slice.char_indices() {
            let tail = &slice[rel_idx..];
            let abs_idx = search_from + rel_idx;
            let prev_is_alnum = abs_idx > 0
                && s[..abs_idx]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric());
            if tail.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://"))
                || (!prev_is_alnum
                    && tail.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")))
            {
                found = Some(abs_idx);
                break;
            }
        }
        let Some(start) = found else {
            break;
        };
        let rest = &s[start..];
        let end_rel = rest
            .char_indices()
            .find(|&(_, ch)| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\'' | '`' | '<' | '>' | ';' | '|' | '&' | ')' | ']' | '}' | ','
                    )
            })
            .map_or(rest.len(), |(idx, _)| idx);
        let uri = &rest[..end_rel];
        if !uri.is_empty() {
            out.push(uri);
        }
        search_from = start + 5;
    }
    out
}

fn percent_decode_file_uri_path(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            let b = ((hi << 4) | lo) as u8;
            if b == 0 {
                return None;
            }
            decoded.push(b);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return None;
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(decoded).ok()?;
    if s.is_empty() || !s.starts_with('/') {
        return None;
    }
    Some(s)
}

fn normalize_file_uri_or_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        let rest = &trimmed[7..];
        let Some(slash_idx) = rest.find('/') else {
            return Some("\0invalid_file_uri".to_owned());
        };
        let authority = &rest[..slash_idx];
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Some("\0invalid_file_uri".to_owned());
        }
        let local_part = &rest[slash_idx..];
        let before_qf = local_part.split(['?', '#']).next().unwrap_or(local_part);
        return Some(
            percent_decode_file_uri_path(before_qf)
                .unwrap_or_else(|| "\0invalid_file_uri".to_owned()),
        );
    }
    if trimmed.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("file:/")) {
        let local_part = &trimmed[5..];
        let before_qf = local_part.split(['?', '#']).next().unwrap_or(local_part);
        return Some(
            percent_decode_file_uri_path(before_qf)
                .unwrap_or_else(|| "\0invalid_file_uri".to_owned()),
        );
    }
    if is_file_uri(trimmed) {
        return Some("\0invalid_file_uri".to_owned());
    }
    Some(trimmed.to_owned())
}

fn has_existing_symlink_prefix(base_dir: &Path, raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') {
        return false;
    }
    let normalized = raw.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        return false;
    }
    let mut cur = base_dir.to_path_buf();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
            _ => return false,
        }
    }
    false
}

fn resolve_acp_candidate_path(raw: &str, workspace_root: &Path) -> std::io::Result<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty or NUL path",
        ));
    }
    let p = Path::new(raw);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace_root.join(p)
    };
    canonicalize_with_nonexistent_tail(&candidate)
}

fn split_simple_shell_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in input.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escape = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
            }
            None if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '<' | '>') => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_acp_shell_or_interp_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '`' | '\'' | '"' | ',' | '{' | '}' | '$'
        )
}

fn expand_acp_shell_tokens(input: &str) -> Vec<String> {
    fn expand_recursive(
        text: &str,
        depth: usize,
        seen: &mut std::collections::BTreeSet<String>,
        out: &mut Vec<String>,
    ) {
        let mut candidates = split_simple_shell_tokens(text);
        if depth > 0 {
            candidates.extend(
                text.split(is_acp_shell_or_interp_delimiter)
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned),
            );
        }
        for tok in candidates {
            if seen.insert(tok.clone()) {
                out.push(tok.clone());
            }
            if depth < 4 && tok.chars().any(is_acp_shell_or_interp_delimiter) {
                expand_recursive(&tok, depth + 1, seen, out);
            }
        }
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    expand_recursive(input, 0, &mut seen, &mut out);
    out
}

fn collect_scalar_or_array_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_scalar_or_array_strings(item, out);
            }
        }
        _ => {}
    }
}

fn collect_acp_command_strings(val: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 32 {
        return;
    }
    match val {
        Value::String(s) if depth == 0 => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_acp_command_strings(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            let mut prog_entries = Vec::new();
            let mut cmd_entries = Vec::new();
            let mut arg_parts = Vec::new();
            for (k, v) in map {
                let norm = normalize_json_key(k);
                if matches!(norm.as_str(), "program" | "executable" | "bin") {
                    let mut entry = Vec::new();
                    collect_scalar_or_array_strings(v, &mut entry);
                    if !entry.is_empty() {
                        prog_entries.push(entry.join(" "));
                    }
                } else if matches!(
                    norm.as_str(),
                    "command"
                        | "cmd"
                        | "shell"
                        | "cli"
                        | "commandline"
                        | "shellcommand"
                        | "runcommand"
                        | "exec"
                ) {
                    let mut entry = Vec::new();
                    collect_scalar_or_array_strings(v, &mut entry);
                    if !entry.is_empty() {
                        cmd_entries.push(entry.join(" "));
                    }
                } else if matches!(norm.as_str(), "args" | "arguments" | "argv") {
                    collect_scalar_or_array_strings(v, &mut arg_parts);
                }
                if is_acp_command_key(&norm) {
                    if v.is_object() {
                        collect_acp_command_strings(v, depth + 1, out);
                        if !matches!(norm.as_str(), "args" | "arguments" | "argv") {
                            collect_value_strings(v, out);
                        }
                    } else {
                        if v.is_array() {
                            collect_acp_command_strings(v, depth + 1, out);
                        }
                        let mut key_strs = Vec::new();
                        collect_value_strings(v, &mut key_strs);
                        if key_strs.len() > 1 {
                            out.push(key_strs.join(" "));
                        }
                        out.extend(key_strs);
                    }
                } else {
                    collect_acp_command_strings(v, depth + 1, out);
                }
            }
            if !arg_parts.is_empty() {
                let joined_args = arg_parts.join(" ");
                for p in prog_entries {
                    out.push(format!("{p} {joined_args}"));
                }
                for c in cmd_entries {
                    out.push(format!("{c} {joined_args}"));
                }
            }
        }
        _ => {}
    }
}

fn is_acp_env_dump_command(view: &AcpPermissionRequest) -> bool {
    let mut texts = vec![view.title.clone()];
    if let Some(name) = &view.tool_name {
        texts.push(name.clone());
    }
    if let Some(raw) = &view.raw_input {
        collect_acp_command_strings(raw, 0, &mut texts);
    }
    texts.iter().any(|text| text_has_env_dump_tokens(text))
}

fn extract_patch_header_paths(patch: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in patch.lines() {
        let trimmed_start = line.trim_start();
        if let Some(raw) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
            let trimmed = raw.split('\t').next().unwrap_or(raw).trim();
            if trimmed == "/dev/null" {
                continue;
            }
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            let stripped = unquoted
                .strip_prefix("a/")
                .or_else(|| unquoted.strip_prefix("b/"))
                .unwrap_or(unquoted);
            if !stripped.is_empty()
                && let Some(norm) = normalize_file_uri_or_path(stripped)
            {
                out.push(norm);
            }
        } else if let Some(rest) = trimmed_start
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed_start.strip_prefix("*** Add File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Delete File: "))
            .or_else(|| trimmed_start.strip_prefix("*** Move to: "))
        {
            let trimmed = rest.split('\t').next().unwrap_or(rest).trim();
            if trimmed != "/dev/null" && !trimmed.is_empty() {
                let unquoted = trimmed
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(trimmed);
                if !unquoted.is_empty()
                    && let Some(norm) = normalize_file_uri_or_path(unquoted)
                {
                    out.push(norm);
                }
            }
        }
    }
    out
}

fn is_acp_single_path_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "path"
            | "file"
            | "filepath"
            | "target"
            | "targetpath"
            | "oldpath"
            | "newpath"
            | "dir"
            | "dirpath"
            | "directory"
            | "root"
            | "rootpath"
            | "cwd"
            | "cwdpath"
            | "workdir"
            | "workingdir"
            | "workingdirectory"
            | "from"
            | "to"
            | "source"
            | "sourcepath"
            | "src"
            | "srcpath"
            | "destination"
            | "dest"
            | "dst"
            | "dstpath"
            | "filename"
            | "output"
            | "outputpath"
            | "inputpath"
            | "location"
            | "base"
            | "basedir"
            | "basepath"
            | "symlink"
            | "link"
            | "linktarget"
            | "targetfile"
            | "sourcefile"
            | "srcfile"
            | "destfile"
            | "dstfile"
            | "destinationfile"
            | "oldfile"
            | "newfile"
            | "inputfile"
            | "outputfile"
            | "relpath"
            | "relativepath"
            | "fspath"
            | "localpath"
            | "filepathuri"
            | "fileuri"
            | "pathuri"
            | "symlinktarget"
    )
}

fn is_acp_multi_path_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "paths"
            | "files"
            | "filepaths"
            | "targets"
            | "targetpaths"
            | "locations"
            | "sources"
            | "destinations"
            | "targetfiles"
            | "sourcefiles"
            | "destfiles"
            | "destinationfiles"
            | "relpaths"
            | "relativepaths"
            | "fileuris"
    )
}

fn is_acp_command_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "command"
            | "cmd"
            | "shell"
            | "script"
            | "code"
            | "exec"
            | "commandline"
            | "shellcommand"
            | "runcommand"
            | "program"
            | "executable"
            | "bin"
            | "args"
            | "arguments"
            | "cli"
            | "argv"
    )
}

fn is_acp_prose_or_meta_key(norm_key: &str) -> bool {
    matches!(
        norm_key,
        "content"
            | "newcontent"
            | "oldcontent"
            | "body"
            | "text"
            | "value"
            | "note"
            | "message"
            | "msg"
            | "description"
            | "prompt"
            | "question"
            | "answer"
            | "pattern"
            | "regex"
            | "query"
            | "title"
            | "reason"
            | "summary"
            | "key"
            | "layer"
            | "kind"
            | "author"
            | "owner"
            | "prefix"
            | "starthash"
            | "endhash"
            | "operation"
            | "language"
            | "mode"
            | "id"
            | "toolcallid"
            | "sessionid"
            | "name"
            | "toolname"
            | "type"
            | "status"
    )
}

fn collect_acp_candidate_paths(
    view: &AcpPermissionRequest,
    workspace_root: &Path,
    sensitive_globset: &GlobSet,
) -> Vec<String> {
    let mut out = Vec::new();
    let push_norm_path = |raw: &str, out: &mut Vec<String>| {
        if let Some(normalized) = normalize_file_uri_or_path(raw)
            && !normalized.is_empty()
        {
            out.push(normalized);
        }
    };

    for loc in &view.locations {
        let s = loc.to_string_lossy();
        let embedded_uris = extract_embedded_file_uris(&s);
        for uri in &embedded_uris {
            push_norm_path(uri, &mut out);
        }
        if embedded_uris.is_empty() || !is_file_uri(&s) {
            push_norm_path(&s, &mut out);
        }
    }

    let push_token_if_path = |tok: &str, out: &mut Vec<String>| {
        let embedded_uris = extract_embedded_file_uris(tok);
        if !embedded_uris.is_empty() {
            for uri in embedded_uris {
                push_norm_path(uri, out);
            }
            return;
        }
        if is_file_uri(tok) {
            push_norm_path(tok, out);
            return;
        }
        let candidate = match tok.split_once('=') {
            Some((lhs, rhs)) if !lhs.contains(['/', '\\', '?', '#']) => rhs,
            _ => tok,
        }
        .trim();
        if candidate.is_empty() {
            return;
        }
        if candidate.contains("://") || candidate.starts_with('-') {
            return;
        }
        let cand_path = Path::new(candidate);
        let work_candidate = if cand_path.is_absolute() {
            cand_path.to_path_buf()
        } else {
            workspace_root.join(cand_path)
        };
        if candidate.contains('/')
            || candidate.contains('\\')
            || candidate.contains("..")
            || candidate.starts_with('.')
            || candidate.contains(".env")
            || sensitive_globset.is_match(cand_path)
            || sensitive_globset.is_match(cand_path.file_name().unwrap_or_default())
            || work_candidate.symlink_metadata().is_ok()
            || has_existing_symlink_prefix(workspace_root, candidate)
        {
            out.push(candidate.to_owned());
        }
    };

    #[derive(Clone, Copy)]
    enum AcpKeyCtx {
        Root,
        PathLike,
        CommandLike,
        UriOrUrl,
        ProseOrMeta,
        Other,
    }

    struct AcpWalkCtx<'a> {
        tool_is_patch: bool,
        workspace_root: &'a Path,
        push_token_if_path: &'a dyn Fn(&str, &mut Vec<String>),
        push_norm_path: &'a dyn Fn(&str, &mut Vec<String>),
        sensitive_globset: &'a GlobSet,
    }

    fn walk_raw(
        ctx: &AcpWalkCtx<'_>,
        val: &Value,
        key_ctx: AcpKeyCtx,
        depth: usize,
        out: &mut Vec<String>,
    ) {
        if depth > 32 {
            out.push("..".to_owned());
            return;
        }
        match val {
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return;
                }
                match key_ctx {
                    AcpKeyCtx::PathLike => {
                        let embedded_uris = extract_embedded_file_uris(trimmed);
                        for uri in &embedded_uris {
                            (ctx.push_norm_path)(uri, out);
                        }
                        if embedded_uris.is_empty() || !is_file_uri(trimmed) {
                            (ctx.push_norm_path)(trimmed, out);
                        }
                    }
                    AcpKeyCtx::CommandLike => {
                        for tok in expand_acp_shell_tokens(trimmed) {
                            (ctx.push_token_if_path)(&tok, out);
                        }
                    }
                    AcpKeyCtx::UriOrUrl => {
                        let embedded_uris = extract_embedded_file_uris(trimmed);
                        if !embedded_uris.is_empty() {
                            for uri in &embedded_uris {
                                (ctx.push_norm_path)(uri, out);
                            }
                            if !is_file_uri(trimmed) || trimmed.contains(char::is_whitespace) {
                                for tok in expand_acp_shell_tokens(trimmed) {
                                    (ctx.push_token_if_path)(&tok, out);
                                }
                            }
                        } else if is_file_uri(trimmed) || !trimmed.contains("://") {
                            (ctx.push_norm_path)(trimmed, out);
                        }
                    }
                    AcpKeyCtx::ProseOrMeta => {}
                    AcpKeyCtx::Root => {
                        for tok in expand_acp_shell_tokens(trimmed) {
                            (ctx.push_token_if_path)(&tok, out);
                        }
                    }
                    AcpKeyCtx::Other => {
                        if trimmed.contains("$(") || trimmed.contains('`') {
                            for tok in expand_acp_shell_tokens(trimmed) {
                                (ctx.push_token_if_path)(&tok, out);
                            }
                        } else {
                            let embedded_uris = extract_embedded_file_uris(trimmed);
                            if !embedded_uris.is_empty() {
                                for uri in &embedded_uris {
                                    (ctx.push_norm_path)(uri, out);
                                }
                                if !is_file_uri(trimmed) || trimmed.contains(char::is_whitespace) {
                                    for tok in expand_acp_shell_tokens(trimmed) {
                                        (ctx.push_token_if_path)(&tok, out);
                                    }
                                }
                            } else if is_file_uri(trimmed) {
                                (ctx.push_norm_path)(trimmed, out);
                            } else if !trimmed.contains("://") {
                                let cand_path = Path::new(trimmed);
                                if trimmed.contains("..")
                                    || trimmed.starts_with('/')
                                    || trimmed.starts_with("~/")
                                    || trimmed.starts_with("./")
                                    || trimmed.starts_with(".\\")
                                    || ctx.sensitive_globset.is_match(cand_path)
                                    || ctx
                                        .sensitive_globset
                                        .is_match(cand_path.file_name().unwrap_or_default())
                                    || has_existing_symlink_prefix(ctx.workspace_root, trimmed)
                                {
                                    out.push(trimmed.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            Value::Array(arr) => {
                let elem_ctx = match key_ctx {
                    AcpKeyCtx::PathLike => AcpKeyCtx::PathLike,
                    AcpKeyCtx::CommandLike => AcpKeyCtx::CommandLike,
                    AcpKeyCtx::UriOrUrl => AcpKeyCtx::UriOrUrl,
                    AcpKeyCtx::ProseOrMeta => AcpKeyCtx::ProseOrMeta,
                    AcpKeyCtx::Root | AcpKeyCtx::Other => AcpKeyCtx::Other,
                };
                for item in arr {
                    walk_raw(ctx, item, elem_ctx, depth + 1, out);
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    let norm = normalize_json_key(k);
                    if (matches!(norm.as_str(), "patch" | "diff")
                        || (ctx.tool_is_patch && norm == "content"))
                        && let Some(patch_str) = v.as_str()
                    {
                        out.extend(extract_patch_header_paths(patch_str));
                        continue;
                    }
                    if is_acp_command_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::CommandLike, depth + 1, out);
                        continue;
                    }
                    if is_acp_single_path_key(&norm) || is_acp_multi_path_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::PathLike, depth + 1, out);
                        continue;
                    }
                    if matches!(norm.as_str(), "uri" | "uris" | "url" | "urls") {
                        walk_raw(ctx, v, AcpKeyCtx::UriOrUrl, depth + 1, out);
                        continue;
                    }
                    if is_acp_prose_or_meta_key(&norm) {
                        walk_raw(ctx, v, AcpKeyCtx::ProseOrMeta, depth + 1, out);
                        continue;
                    }
                    walk_raw(ctx, v, AcpKeyCtx::Other, depth + 1, out);
                }
            }
            _ => {}
        }
    }

    let tool_is_patch = view
        .tool_name
        .as_deref()
        .is_some_and(|n| n.to_ascii_lowercase().contains("patch"))
        || view.title.to_ascii_lowercase().contains("patch");

    if let Some(raw) = &view.raw_input {
        let walk_ctx = AcpWalkCtx {
            tool_is_patch,
            workspace_root,
            push_token_if_path: &push_token_if_path,
            push_norm_path: &push_norm_path,
            sensitive_globset,
        };
        walk_raw(&walk_ctx, raw, AcpKeyCtx::Root, 0, &mut out);
    }

    for tok in expand_acp_shell_tokens(&view.title) {
        push_token_if_path(&tok, &mut out);
    }

    out
}

fn path_matches_sensitive_glob(
    raw: &str,
    canon: &Path,
    workspace_root: &Path,
    globset: &GlobSet,
) -> bool {
    let raw_path = Path::new(raw);
    let norm = lexical_normalize_path(raw_path);
    let rel_canon = canon.strip_prefix(workspace_root).ok();
    globset.is_match(raw_path)
        || globset.is_match(&norm)
        || globset.is_match(canon)
        || rel_canon.is_some_and(|rel| globset.is_match(rel))
        || raw_path.file_name().is_some_and(|n| globset.is_match(n))
        || canon.file_name().is_some_and(|n| globset.is_match(n))
}

fn evaluate_workspace_policy(
    cfg: &AcpWorkspacePolicyConfig,
    view: &AcpPermissionRequest,
) -> AcpPermissionDecision {
    let sensitive_globset = match build_sensitive_globset(&cfg.sensitive_globs) {
        Ok(gs) => gs,
        Err(reason) => return AcpPermissionDecision::Deny { reason },
    };
    let high_risk_regexes = match build_high_risk_regexes(&cfg.high_risk_command_patterns) {
        Ok(rs) => rs,
        Err(reason) => return AcpPermissionDecision::Deny { reason },
    };

    if bb_tool_identity(view).is_some() {
        return match validate_blackboard_request(view, &high_risk_regexes) {
            Ok(()) => AcpPermissionDecision::Approve {
                prefer_always: false,
            },
            Err(reason) => AcpPermissionDecision::Deny { reason },
        };
    }

    if contains_docker_sock(view) {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied docker.sock access in '{}'",
                view.title
            ),
        };
    }

    if is_acp_env_dump_command(view) {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied env-dump command in '{}'",
                view.title
            ),
        };
    }

    let mut check_strings = vec![view.title.clone()];
    if let Some(name) = &view.tool_name {
        check_strings.push(name.clone());
    }
    if let Some(raw) = &view.raw_input {
        collect_value_strings(raw, &mut check_strings);
        collect_acp_command_strings(raw, 0, &mut check_strings);
    }
    for s in &check_strings {
        if high_risk_regexes.iter().any(|re| re.is_match(s)) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied high-risk command pattern in '{}'",
                    view.title
                ),
            };
        }
    }

    let canon_ws = match canonicalize_with_nonexistent_tail(&cfg.workspace_root) {
        Ok(ws) => ws,
        Err(err) => {
            return AcpPermissionDecision::Deny {
                reason: format!("fail-closed invalid workspace_root: {err}"),
            };
        }
    };

    let mut allowed_roots = vec![canon_ws.clone()];
    for p in &cfg.allowed_paths {
        let joined = if p.is_absolute() {
            p.clone()
        } else {
            cfg.workspace_root.join(p)
        };
        if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
            allowed_roots.push(canon);
        }
    }

    let mut writable_roots = Vec::new();
    for p in &cfg.writable_paths {
        let joined = if p.is_absolute() {
            p.clone()
        } else {
            cfg.workspace_root.join(p)
        };
        if let Ok(canon) = canonicalize_with_nonexistent_tail(&joined) {
            writable_roots.push(canon);
        }
    }

    let candidate_paths = collect_acp_candidate_paths(view, &canon_ws, &sensitive_globset);
    let mut resolved_paths = Vec::with_capacity(candidate_paths.len());
    for raw in &candidate_paths {
        let canon = match resolve_acp_candidate_path(raw, &canon_ws) {
            Ok(c) => c,
            Err(err) => {
                return AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed ApproveBlackboardAndWorkspace could not resolve path '{raw}': {err}"
                    ),
                };
            }
        };
        if path_matches_sensitive_glob(raw, &canon, &canon_ws, &sensitive_globset) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied sensitive path '{raw}'"
                ),
            };
        }
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied out-of-scope path '{raw}'"
                ),
            };
        }
        resolved_paths.push((raw.clone(), canon));
    }

    let haystack = format!(
        "{} {}",
        view.tool_name.as_deref().unwrap_or(""),
        view.title
    );
    let tokens = tokenize_alnum_lower(&haystack);
    let tok_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();

    let is_exec = view.tool_kind.as_deref() == Some("execute")
        || has_shell_metacharacters(&view.title)
        || view
            .tool_name
            .as_deref()
            .is_some_and(has_shell_metacharacters)
        || raw_input_has_command_keys(view.raw_input.as_ref())
        || ["exec", "bash", "shell", "command", "run", "bash_pty", "zsh", "env", "printenv", "environ"]
            .iter()
            .any(|kw| contains_keyword_tokens(&tok_refs, kw));
    let is_write = matches!(
        view.tool_kind.as_deref(),
        Some("edit" | "delete" | "move")
    ) || [
        "write",
        "edit",
        "delete",
        "remove",
        "rm",
        "patch",
        "apply_patch",
        "hashline_edit",
        "create",
        "mkdir",
        "chmod",
        "chown",
        "mv",
        "cp",
    ]
    .iter()
    .any(|kw| contains_keyword_tokens(&tok_refs, kw));
    let is_read = !is_exec && !is_write && is_safe_permission_request(view);

    if matches!(view.tool_kind.as_deref(), Some("read" | "search"))
        && (raw_input_has_command_keys(view.raw_input.as_ref())
            || has_shell_metacharacters(&view.title)
            || view
                .tool_name
                .as_deref()
                .is_some_and(has_shell_metacharacters))
    {
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied command/shell payload in read-labeled request '{}'",
                view.title
            ),
        };
    }

    if is_exec {
        if !cfg.allow_workspace_commands || writable_roots.is_empty() {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied command execution '{}'",
                    view.title
                ),
            };
        }
        return AcpPermissionDecision::Approve {
            prefer_always: false,
        };
    }

    if is_write {
        if writable_roots.is_empty() || resolved_paths.is_empty() {
            return AcpPermissionDecision::Deny {
                reason: format!(
                    "fail-closed ApproveBlackboardAndWorkspace denied write without writable target '{}'",
                    view.title
                ),
            };
        }
        if resolved_paths.iter().all(|(_, canon)| {
            canon.starts_with(&canon_ws) && writable_roots.iter().any(|wp| canon.starts_with(wp))
        }) {
            return AcpPermissionDecision::Approve {
                prefer_always: false,
            };
        }
        return AcpPermissionDecision::Deny {
            reason: format!(
                "fail-closed ApproveBlackboardAndWorkspace denied write outside writable_paths '{}'",
                view.title
            ),
        };
    }

    if is_read {
        return AcpPermissionDecision::Approve {
            prefer_always: false,
        };
    }

    AcpPermissionDecision::Deny {
        reason: format!(
            "fail-closed ApproveBlackboardAndWorkspace denied unclassified request '{}'",
            view.title
        ),
    }
}

fn resolve_permission_outcome(
    req: &RequestPermissionRequest,
    decision: &AcpPermissionDecision,
) -> (RequestPermissionOutcome, &'static str, Option<String>) {
    match decision {
        AcpPermissionDecision::Approve { prefer_always } => {
            let preferred_order = if *prefer_always {
                [
                    PermissionOptionKind::AllowAlways,
                    PermissionOptionKind::AllowOnce,
                ]
            } else {
                [
                    PermissionOptionKind::AllowOnce,
                    PermissionOptionKind::AllowAlways,
                ]
            };
            let selected = preferred_order.iter().find_map(|kind| {
                req.options
                    .iter()
                    .find(|opt| opt.kind == *kind)
                    .map(|opt| opt.option_id.clone())
            });
            match selected {
                Some(option_id) => (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
                    "allow",
                    None,
                ),
                None => (
                    RequestPermissionOutcome::Cancelled,
                    "deny",
                    Some("fail-closed: no allow option offered by agent".to_owned()),
                ),
            }
        }
        AcpPermissionDecision::SelectOption(opt_id) => {
            if let Some(opt) = req
                .options
                .iter()
                .find(|o| o.option_id.0.as_ref() == opt_id.as_str())
            {
                let decision_label = match opt.kind {
                    PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways => "allow",
                    _ => "deny",
                };
                (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        opt.option_id.clone(),
                    )),
                    decision_label,
                    None,
                )
            } else {
                (
                    RequestPermissionOutcome::Cancelled,
                    "deny",
                    Some(format!("fail-closed: selected option '{opt_id}' not found")),
                )
            }
        }
        AcpPermissionDecision::Deny { reason } => {
            let reject = [
                PermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways,
            ]
            .iter()
            .find_map(|kind| {
                req.options
                    .iter()
                    .find(|opt| opt.kind == *kind)
                    .map(|opt| opt.option_id.clone())
            });
            let outcome = match reject {
                Some(option_id) => {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
                }
                None => RequestPermissionOutcome::Cancelled,
            };
            (outcome, "deny", Some(reason.clone()))
        }
    }
}

fn evaluate_sync_policy(
    policy: &AcpPermissionPolicy,
    view: &AcpPermissionRequest,
) -> AcpPermissionDecision {
    match policy {
        AcpPermissionPolicy::ApproveAll => AcpPermissionDecision::Approve {
            prefer_always: false,
        },
        AcpPermissionPolicy::ApproveSafeOnly => {
            if is_safe_permission_request(view) {
                AcpPermissionDecision::Approve {
                    prefer_always: false,
                }
            } else {
                AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeOnly denied '{}'",
                        view.title
                    ),
                }
            }
        }
        AcpPermissionPolicy::ApproveSafeAndBlackboard => {
            if bb_tool_identity(view).is_some() {
                match validate_blackboard_request(view, &[]) {
                    Ok(()) => AcpPermissionDecision::Approve {
                        prefer_always: false,
                    },
                    Err(reason) => AcpPermissionDecision::Deny { reason },
                }
            } else if is_safe_permission_request(view) {
                AcpPermissionDecision::Approve {
                    prefer_always: false,
                }
            } else {
                AcpPermissionDecision::Deny {
                    reason: format!(
                        "fail-closed policy ApproveSafeAndBlackboard denied '{}'",
                        view.title
                    ),
                }
            }
        }
        AcpPermissionPolicy::ApproveBlackboardAndWorkspace(cfg) => {
            evaluate_workspace_policy(cfg, view)
        }
        AcpPermissionPolicy::DenyAll => AcpPermissionDecision::Deny {
            reason: format!("policy DenyAll denied '{}'", view.title),
        },
        AcpPermissionPolicy::Custom(cb) => cb(view),
        AcpPermissionPolicy::AsyncCustom(_) => AcpPermissionDecision::Deny {
            reason: "internal error: async policy routed synchronously".to_owned(),
        },
    }
}

#[async_trait]
impl AgentExecutor for AcpAgentAdapter {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Acp {
            adapter: self.config.adapter_name.clone(),
        }
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.capabilities
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        if ctx.is_cancelled() {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        ctx.session.set_status(SessionStatus::Active).await?;
        ctx.session.set_budget_limits(task.budget).await?;

        let abs_cwd = Self::resolve_abs_cwd(&ctx.work_dir)?;
        let mut merged_env = self.build_env(ctx);
        let mcp_specs = self.build_mcp_server_specs(ctx);
        let mcp_servers: Vec<McpServer> = match self.config.mcp_injection_mode {
            AcpMcpInjectionMode::AcpNative | AcpMcpInjectionMode::Both => {
                mcp_specs.iter().map(spec_to_acp_mcp).collect()
            }
            AcpMcpInjectionMode::PiMcpJson => Vec::new(),
        };
        let _pi_dir_guard = if matches!(
            self.config.mcp_injection_mode,
            AcpMcpInjectionMode::PiMcpJson | AcpMcpInjectionMode::Both
        ) && !mcp_specs.is_empty()
        {
            let pi_dir = PiIsolatedAgentDir::create(&mcp_specs, &merged_env)?;
            merged_env.insert(
                "PI_CODING_AGENT_DIR".to_owned(),
                pi_dir.path().display().to_string(),
            );
            Some(pi_dir)
        } else {
            None
        };
        let executor_kind = self.kind();
        let executor_id = self.config.id.clone();

        let task_token = CancellationToken::new();
        {
            let mut guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.insert(task.task_id.clone(), task_token.clone());
        }

        let bridge_handle = ctx.cancel_rx.clone().map(|mut caller_rx| {
            let bridge_token = task_token.clone();
            tokio::spawn(async move {
                loop {
                    if *caller_rx.borrow() {
                        bridge_token.cancel();
                        break;
                    }
                    tokio::select! {
                        changed = caller_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            if *caller_rx.borrow() {
                                bridge_token.cancel();
                                break;
                            }
                        }
                        _ = bridge_token.cancelled() => break,
                    }
                }
            })
        });

        let _cancel_guard = AcpCancelGuard {
            task_id: task.task_id.clone(),
            active: Arc::clone(&self.active_cancels),
            bridge_handle,
        };

        let (stream_tx, mut stream_rx) = mpsc::unbounded_channel::<StreamItem>();
        let (drain_stop_tx, mut drain_stop_rx) = watch::channel(false);
        let (budget_tx, budget_rx) = watch::channel::<Option<String>>(None);

        let drain_session = Arc::clone(&ctx.session);
        let drain_agent_id = ctx.agent_id.clone();
        let drain_kind = executor_kind.clone();
        let max_tokens = task.budget.max_tokens;

        let drainer_handle: JoinHandle<(String, TokenUsage, usize)> = tokio::spawn(async move {
            let mut accumulated = String::new();
            let mut total_usage = TokenUsage::default();
            let mut last_cumulative = TokenUsage::default();
            let mut tool_steps: usize = 0;

            let mut handle_item = async |item: StreamItem| match item {
                StreamItem::Event(payload) => {
                    if matches!(payload, EventPayload::ToolResult { .. }) {
                        tool_steps = tool_steps.saturating_add(1);
                    }
                    if let Err(err) = drain_session
                        .append_event(EventEnvelope::new(
                            None,
                            drain_agent_id.clone(),
                            drain_kind.clone(),
                            payload,
                        ))
                        .await
                    {
                        tracing::warn!(error = %err, "failed to append ACP event");
                    }
                }
                StreamItem::TextChunk(text) => {
                    accumulated.push_str(&text);
                }
                StreamItem::Usage { usage, cumulative } => {
                    let delta = if cumulative {
                        let d = usage_delta(&usage, &last_cumulative);
                        merge_usage_max(&mut last_cumulative, &usage);
                        d
                    } else {
                        usage
                    };
                    if delta != TokenUsage::default() {
                        total_usage.accumulate(&delta);
                        let _ = drain_session.record_usage(&delta).await;
                    }
                    let used = total_usage.total_tokens();
                    if max_tokens > 0 && used >= max_tokens {
                        let _ = budget_tx.send(Some(format!(
                            "max_tokens ({max_tokens}) exceeded: {used} tokens used"
                        )));
                    }
                }
            };

            loop {
                tokio::select! {
                    biased;
                    maybe_item = stream_rx.recv() => {
                        match maybe_item {
                            Some(item) => handle_item(item).await,
                            None => break,
                        }
                    }
                    changed = drain_stop_rx.changed() => {
                        if changed.is_err() || *drain_stop_rx.borrow() {
                            while let Ok(item) = stream_rx.try_recv() {
                                handle_item(item).await;
                            }
                            break;
                        }
                    }
                }
            }
            (accumulated, total_usage, tool_steps)
        });

        let stderr_tx = stream_tx.clone();
        let stderr_exec_id = executor_id.clone();
        let agent = AcpAgent::new(
            AcpAgentConfig::new(&self.config.command)
                .args(self.config.args.clone())
                .envs(merged_env),
        )
        .with_debug(move |line, dir| {
            if matches!(dir, LineDirection::Stderr) {
                let _ = stderr_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: stderr_exec_id.clone(),
                    stream: "stderr".to_owned(),
                    content: line.to_owned(),
                    is_final: false,
                }));
            }
        });

        let notif_tx = stream_tx.clone();
        let notif_exec_id = executor_id.clone();
        let active_tools: Arc<std::sync::Mutex<HashMap<String, (String, std::time::Instant)>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let notif_active_tools = Arc::clone(&active_tools);

        let perm_policy = self.config.permission_policy.clone();
        let perm_tx = stream_tx.clone();

        let full_prompt = if task.static_system_prefix.is_empty() {
            task.prompt.clone()
        } else {
            format!("{}\n\n{}", task.static_system_prefix, task.prompt)
        };

        let result_slot = Arc::new(Mutex::new(RunResultSlot::default()));
        let inner_slot = Arc::clone(&result_slot);
        let inner_token = task_token.clone();
        let inner_budget_rx = budget_rx.clone();
        let mut outer_budget_rx = budget_rx.clone();
        let grace_ms = self.config.cancel_grace_ms;
        let max_wall_secs = task.budget.max_wall_secs;
        let wall_deadline = if max_wall_secs > 0 {
            Some(tokio::time::Instant::now() + Duration::from_secs(max_wall_secs))
        } else {
            None
        };

        let connect_fut = Client
            .v1()
            .name("qioqio-harness")
            .on_receive_notification(
                async move |notif: SessionNotification, _cx: ConnectionTo<Agent>| {
                    match notif.update {
                        SessionUpdate::AgentMessageChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::TextChunk(text.clone()));
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "stdout".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::AgentThoughtChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "thought".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::UserMessageChunk(chunk) => {
                            let text = extract_content_text(&chunk.content);
                            if !text.is_empty() {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "user_echo".to_owned(),
                                        content: text,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::ToolCall(tc) => {
                            let call_id_str = tc.tool_call_id.to_string();
                            let tool_name = tc
                                .name
                                .clone()
                                .filter(|n| !n.trim().is_empty())
                                .or_else(|| (!tc.title.trim().is_empty()).then(|| tc.title.clone()))
                                .unwrap_or_else(|| "acp_tool".to_owned());
                            if let Ok(mut active) = notif_active_tools.lock() {
                                active.insert(
                                    call_id_str.clone(),
                                    (tool_name.clone(), std::time::Instant::now()),
                                );
                            }
                            let args = tc.raw_input.clone().unwrap_or_else(|| {
                                json!({
                                    "title": tc.title,
                                    "status": format!("{:?}", tc.status),
                                })
                            });
                            let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolCall {
                                call_id: ToolCallId::from_string(call_id_str),
                                tool_name,
                                arguments: args,
                            }));
                        }
                        SessionUpdate::ToolCallUpdate(tcu) => {
                            let status = tcu.fields.status;
                            let is_terminal = matches!(
                                status,
                                Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                            );
                            if is_terminal || tcu.fields.raw_output.is_some() {
                                let call_id_str = tcu.tool_call_id.to_string();
                                let tracked = notif_active_tools
                                    .lock()
                                    .ok()
                                    .and_then(|mut active| active.remove(&call_id_str));
                                let (tracked_name, duration_ms) = match tracked {
                                    Some((name, started)) => {
                                        (Some(name), started.elapsed().as_millis() as u64)
                                    }
                                    None => (None, 0),
                                };
                                let tool_name = tcu
                                    .fields
                                    .name
                                    .clone()
                                    .filter(|n| !n.trim().is_empty())
                                    .or(tracked_name)
                                    .or_else(|| {
                                        tcu.fields.title.clone().filter(|t| !t.trim().is_empty())
                                    })
                                    .unwrap_or_else(|| "acp_tool".to_owned());
                                let content = tcu
                                    .fields
                                    .raw_output
                                    .as_ref()
                                    .map_or_else(|| format!("{:?}", status), ToString::to_string);
                                let output = if matches!(status, Some(ToolCallStatus::Failed)) {
                                    ToolOutput::err(content)
                                } else {
                                    ToolOutput::ok(content)
                                };
                                let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolResult {
                                    call_id: ToolCallId::from_string(call_id_str),
                                    tool_name,
                                    output,
                                    duration_ms,
                                }));
                            } else {
                                let summary = serde_json::to_string(&tcu)
                                    .unwrap_or_else(|_| "tool_call_update".to_owned());
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "tool_call_update".to_owned(),
                                        content: summary,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                        SessionUpdate::Plan(plan) => {
                            let summary = serde_json::to_string(&plan)
                                .unwrap_or_else(|_| "plan".to_owned());
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "plan".to_owned(),
                                    content: summary,
                                    is_final: false,
                                },
                            ));
                        }
                        SessionUpdate::PlanUpdate(plan_upd) => {
                            let summary = serde_json::to_string(&plan_upd)
                                .unwrap_or_else(|_| "plan_update".to_owned());
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "plan_update".to_owned(),
                                    content: summary,
                                    is_final: false,
                                },
                            ));
                        }
                        SessionUpdate::UsageUpdate(usage) => {
                            let parsed = parse_acp_meta_usage(usage.meta.as_ref())
                                .map(|mut u| {
                                    if u.total_tokens() == 0 && usage.used > 0 {
                                        u.input_tokens = usage.used;
                                    }
                                    u
                                })
                                .unwrap_or(TokenUsage {
                                    input_tokens: usage.used,
                                    ..TokenUsage::default()
                                });
                            let _ = notif_tx.send(StreamItem::Usage {
                                usage: parsed,
                                cumulative: true,
                            });
                            let _ = notif_tx.send(StreamItem::Event(
                                EventPayload::ExternalAgentOutput {
                                    executor_id: notif_exec_id.clone(),
                                    stream: "usage".to_owned(),
                                    content: json!({
                                        "used": usage.used,
                                        "size": usage.size,
                                        "input_tokens": parsed.input_tokens,
                                        "output_tokens": parsed.output_tokens,
                                        "cached_tokens": parsed.cached_tokens,
                                        "reasoning_tokens": parsed.reasoning_tokens,
                                    })
                                    .to_string(),
                                    is_final: false,
                                },
                            ));
                        }
                        other => {
                            if let Ok(raw) = serde_json::to_string(&other) {
                                let _ = notif_tx.send(StreamItem::Event(
                                    EventPayload::ExternalAgentOutput {
                                        executor_id: notif_exec_id.clone(),
                                        stream: "update".to_owned(),
                                        content: raw,
                                        is_final: false,
                                    },
                                ));
                            }
                        }
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: RequestPermissionRequest, responder, cx: ConnectionTo<Agent>| {
                    let view = to_permission_view(&req);
                    match &perm_policy {
                        AcpPermissionPolicy::AsyncCustom(cb) => {
                            let cb = Arc::clone(cb);
                            let perm_tx = perm_tx.clone();
                            let title = view.title.clone();
                            let handle = tokio::spawn(async move { cb(view).await });
                            struct AbortHandleOnDrop(Option<tokio::task::AbortHandle>);
                            impl Drop for AbortHandleOnDrop {
                                fn drop(&mut self) {
                                    if let Some(abort_handle) = self.0.take() {
                                        abort_handle.abort();
                                    }
                                }
                            }
                            cx.spawn(async move {
                                let mut abort_guard = AbortHandleOnDrop(Some(handle.abort_handle()));
                                let join_res = handle.await;
                                abort_guard.0 = None;
                                let decision = match join_res {
                                    Ok(decision) => decision,
                                    Err(join_err) => {
                                        tracing::warn!(
                                            error = %join_err,
                                            title = %title,
                                            "ACP AsyncCustom permission callback panicked/aborted; failing closed"
                                        );
                                        AcpPermissionDecision::Deny {
                                            reason: format!(
                                                "fail-closed: async permission callback failed ({join_err})"
                                            ),
                                        }
                                    }
                                };
                                let (outcome, decision_str, reason) =
                                    resolve_permission_outcome(&req, &decision);
                                let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                    stage: HookStage::WrapToolCall,
                                    plugin_id: "acp_permission".to_owned(),
                                    decision: decision_str.to_owned(),
                                    reason: reason.or(Some(title)),
                                }));
                                responder.respond(RequestPermissionResponse::new(outcome))
                            })?;
                            Ok(())
                        }
                        sync_policy => {
                            let decision = evaluate_sync_policy(sync_policy, &view);
                            let (outcome, decision_str, reason) =
                                resolve_permission_outcome(&req, &decision);
                            let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                stage: HookStage::WrapToolCall,
                                plugin_id: "acp_permission".to_owned(),
                                decision: decision_str.to_owned(),
                                reason: reason.or(Some(view.title)),
                            }));
                            responder.respond(RequestPermissionResponse::new(outcome))
                        }
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
                let init_fut = cx
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task();
                let _init_resp = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = init_fut => res?,
                };

                let new_sess_fut = cx
                    .send_request(NewSessionRequest::new(abs_cwd).mcp_servers(mcp_servers))
                    .block_task();
                let new_sess = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = new_sess_fut => res?,
                };

                let acp_session_id = new_sess.session_id.clone();
                let prompt_req = PromptRequest::new(
                    acp_session_id.clone(),
                    vec![ContentBlock::Text(TextContent::new(full_prompt))],
                );

                let mut prompt_fut = std::pin::pin!(cx.send_request(prompt_req).block_task());
                let mut budget_rx = inner_budget_rx;

                tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                    }
                    _ = async {
                        loop {
                            if budget_rx.borrow().is_some() {
                                break;
                            }
                            if budget_rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    } => {
                        let reason = budget_rx.borrow().clone();
                        let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id));
                        let _ = tokio::time::timeout(Duration::from_millis(grace_ms), &mut prompt_fut).await;
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.token_budget_reason = reason;
                        }
                    }
                    res = &mut prompt_fut => {
                        match res {
                            Ok(prompt_resp) => {
                                let prompt_usage = parse_prompt_response_usage(&prompt_resp);
                                if let Ok(mut guard) = inner_slot.lock() {
                                    guard.stop_reason = Some(prompt_resp.stop_reason);
                                    guard.prompt_usage = prompt_usage;
                                }
                            }
                            Err(err) => {
                                if let Ok(mut guard) = inner_slot.lock() {
                                    guard.error = Some(err.to_string());
                                }
                            }
                        }
                    }
                }

                Ok(())
            });

        enum OuterConnectOutcome {
            Finished(Result<(), agent_client_protocol::Error>),
            Cancelled,
            WallTimedOut,
            TokenBudgetExceeded,
        }

        let outer_grace = Duration::from_millis(grace_ms.saturating_add(250));
        let wall_outer_grace = Duration::from_millis(grace_ms.min(250));
        let token_outer_grace = Duration::from_millis(grace_ms.saturating_add(150));
        let outer_outcome = tokio::select! {
            biased;
            res = connect_fut => OuterConnectOutcome::Finished(res),
            _ = async {
                task_token.cancelled().await;
                tokio::time::sleep(outer_grace).await;
            } => OuterConnectOutcome::Cancelled,
            _ = async {
                match wall_deadline {
                    Some(deadline) => {
                        tokio::time::sleep_until(deadline + wall_outer_grace).await;
                    }
                    None => std::future::pending().await,
                }
            } => OuterConnectOutcome::WallTimedOut,
            _ = async {
                loop {
                    if outer_budget_rx.borrow().is_some() {
                        break;
                    }
                    if outer_budget_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
                tokio::time::sleep(token_outer_grace).await;
            } => OuterConnectOutcome::TokenBudgetExceeded,
        };

        let _ = drain_stop_tx.send(true);
        drop(stream_tx);
        let (final_output, mut used_tokens, tool_steps) = drainer_handle
            .await
            .map_err(|err| CoreError::InvalidState(format!("ACP event drainer failed: {err}")))?;

        let slot = result_slot
            .lock()
            .map(|g| RunResultSlot {
                stop_reason: g.stop_reason,
                wall_timed_out: g.wall_timed_out,
                token_budget_reason: g.token_budget_reason.clone(),
                cancelled: g.cancelled,
                error: g.error.clone(),
                prompt_usage: g.prompt_usage,
            })
            .map_err(|_| CoreError::InvalidState("ACP result slot lock poisoned".to_owned()))?;

        if let Some(pu) = slot.prompt_usage {
            let delta = usage_delta(&pu, &used_tokens);
            if delta != TokenUsage::default() {
                used_tokens.accumulate(&delta);
                let _ = ctx.session.record_usage(&delta).await;
                let _ = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::ExternalAgentOutput {
                            executor_id: executor_id.clone(),
                            stream: "usage".to_owned(),
                            content: json!({
                                "input_tokens": used_tokens.input_tokens,
                                "output_tokens": used_tokens.output_tokens,
                                "cached_tokens": used_tokens.cached_tokens,
                                "reasoning_tokens": used_tokens.reasoning_tokens,
                            })
                            .to_string(),
                            is_final: true,
                        },
                    ))
                    .await;
            }
        }

        if slot.cancelled
            || matches!(outer_outcome, OuterConnectOutcome::Cancelled)
            || task_token.is_cancelled()
        {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        if slot.wall_timed_out || matches!(outer_outcome, OuterConnectOutcome::WallTimedOut) {
            let reason = format!("max_wall_secs ({max_wall_secs}) exceeded");
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream: "stdout".to_owned(),
                        content: String::new(),
                        is_final: true,
                    },
                ))
                .await?;
            ctx.session.set_status(SessionStatus::Failed).await?;
            let steps = ctx.session.increment_step().await?.max(tool_steps);
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: used_tokens,
                head_event_id,
                verified: false,
                termination: RunTermination::BudgetExceeded { reason },
            });
        }

        let used_total = used_tokens.total_tokens();
        let token_budget_reason = slot
            .token_budget_reason
            .or_else(|| budget_rx.borrow().clone())
            .or_else(|| {
                if max_tokens > 0 && used_total >= max_tokens {
                    Some(format!(
                        "max_tokens ({max_tokens}) exceeded: {used_total} tokens used"
                    ))
                } else {
                    None
                }
            });

        if let Some(reason) = token_budget_reason {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream: "stdout".to_owned(),
                        content: String::new(),
                        is_final: true,
                    },
                ))
                .await?;
            ctx.session.set_status(SessionStatus::Failed).await?;
            let steps = ctx.session.increment_step().await?.max(tool_steps);
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: used_tokens,
                head_event_id,
                verified: false,
                termination: RunTermination::BudgetExceeded { reason },
            });
        }

        if let OuterConnectOutcome::Finished(Err(err)) = outer_outcome {
            let _ = ctx.session.set_status(SessionStatus::Failed).await;
            return Err(CoreError::InvalidState(format!("ACP connection failed: {err}")));
        }

        if let Some(err_msg) = slot.error {
            let _ = ctx.session.set_status(SessionStatus::Failed).await;
            return Err(CoreError::InvalidState(format!("ACP prompt failed: {err_msg}")));
        }

        let stop_reason = slot.stop_reason.unwrap_or(StopReason::EndTurn);
        if matches!(stop_reason, StopReason::Cancelled) {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        let (verified, termination) = match stop_reason {
            StopReason::EndTurn => (true, RunTermination::Completed),
            StopReason::MaxTokens => (
                false,
                RunTermination::BudgetExceeded {
                    reason: "ACP agent hit max_tokens".to_owned(),
                },
            ),
            StopReason::MaxTurnRequests => (
                false,
                RunTermination::BudgetExceeded {
                    reason: "ACP agent hit max_turn_requests".to_owned(),
                },
            ),
            StopReason::Refusal => (
                false,
                RunTermination::Blocked {
                    reason: "ACP agent refused task".to_owned(),
                },
            ),
            StopReason::Cancelled => (false, RunTermination::Cancelled),
            other => (
                false,
                RunTermination::Blocked {
                    reason: format!("ACP agent stopped with reason: {other:?}"),
                },
            ),
        };

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                executor_kind.clone(),
                EventPayload::ExternalAgentOutput {
                    executor_id,
                    stream: "stdout".to_owned(),
                    content: String::new(),
                    is_final: true,
                },
            ))
            .await?;

        ctx.session
            .set_status(if verified {
                SessionStatus::Completed
            } else {
                SessionStatus::Failed
            })
            .await?;
        let steps = ctx.session.increment_step().await?.max(tool_steps);
        let head_event_id = ctx.session.head_event().await?;

        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind,
            final_output,
            steps,
            usage: used_tokens,
            head_event_id,
            verified,
            termination,
        })
    }

    async fn cancel(&self, task_id: &TaskId) -> CoreResult<()> {
        let token = {
            let guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.get(task_id).cloned()
        };
        if let Some(token) = token {
            token.cancel();
        }
        Ok(())
    }
}
