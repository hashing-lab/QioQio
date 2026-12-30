use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::schema::{
    EnvVariable, HttpHeader, McpServer, McpServerHttp, McpServerSse, McpServerStdio,
    PromptResponse, StopReason,
};
use qioqio_core::{
    AgentCapabilities, CoreError, CoreResult, EventPayload, ExecutionContext, ExecutorKind, TaskId,
    TokenUsage,
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::persistent::PersistentAcpHandle;
use super::types::{AcpAgentAdapterConfig, AcpMcpServerSpec, AcpMcpTransport, AcpSupervisorAction};

pub(super) struct AcpCancelGuard {
    pub(super) task_id: TaskId,
    pub(super) active: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
    pub(super) bridge_handle: Option<JoinHandle<()>>,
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

pub(super) enum StreamItem {
    Event(EventPayload),
    TextChunk(String),
    ThoughtChunk(String),
    Usage {
        usage: TokenUsage,
        cumulative: bool,
        context_used: u64,
        context_size: u64,
        is_provider_usage: bool,
    },
}

#[derive(Default)]
pub(super) struct RunResultSlot {
    pub(super) stop_reason: Option<StopReason>,
    pub(super) wall_timed_out: bool,
    pub(super) token_budget_reason: Option<String>,
    pub(super) supervisor_action: Option<AcpSupervisorAction>,
    pub(super) cancelled: bool,
    pub(super) error: Option<String>,
    pub(super) prompt_usage: Option<TokenUsage>,
    pub(super) stderr_tail: Vec<String>,
}

impl RunResultSlot {
    const MAX_STDERR_LINES: usize = 32;

    pub(super) fn push_stderr_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.stderr_tail.len() >= Self::MAX_STDERR_LINES {
            self.stderr_tail.remove(0);
        }
        self.stderr_tail.push(trimmed.to_owned());
    }
}

pub(super) fn parse_acp_meta_usage(meta: Option<&serde_json::Map<String, Value>>) -> Option<TokenUsage> {
    let map = meta?;
    let nested_usage = map.get("usage").and_then(Value::as_object);
    let prompt_details = nested_usage
        .and_then(|u| u.get("prompt_tokens_details"))
        .and_then(Value::as_object)
        .or_else(|| {
            map.get("prompt_tokens_details")
                .and_then(Value::as_object)
        });
    let completion_details = nested_usage
        .and_then(|u| u.get("completion_tokens_details"))
        .and_then(Value::as_object)
        .or_else(|| {
            map.get("completion_tokens_details")
                .and_then(Value::as_object)
        });
    let lookup_u64 = |sources: &[Option<&serde_json::Map<String, Value>>], keys: &[&str]| -> u64 {
        for src in sources.iter().flatten() {
            for k in keys {
                if let Some(v) = src.get(*k).and_then(Value::as_u64) {
                    return v;
                }
            }
        }
        0
    };
    let input_tokens = lookup_u64(
        &[Some(map), nested_usage],
        &["input_tokens", "inputTokens", "prompt_tokens", "promptTokens"],
    );
    let output_tokens = lookup_u64(
        &[Some(map), nested_usage],
        &[
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
        ],
    );
    let cached_tokens = lookup_u64(
        &[prompt_details, Some(map), nested_usage],
        &[
            "cached_tokens",
            "cachedTokens",
            "cached_read_tokens",
            "cachedReadTokens",
            "cache_read_input_tokens",
        ],
    );
    let cache_creation_tokens = lookup_u64(
        &[prompt_details, Some(map), nested_usage],
        &[
            "cache_creation_tokens",
            "cachedWriteTokens",
            "cache_creation_input_tokens",
        ],
    );
    let reasoning_tokens = lookup_u64(
        &[completion_details, Some(map), nested_usage],
        &[
            "reasoning_tokens",
            "reasoningTokens",
            "thought_tokens",
            "thoughtTokens",
        ],
    );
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

pub(super) fn parse_prompt_response_usage(resp: &PromptResponse) -> Option<TokenUsage> {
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

pub(super) fn usage_delta(target: &TokenUsage, current: &TokenUsage) -> TokenUsage {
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

pub(super) fn merge_usage_max(dst: &mut TokenUsage, src: &TokenUsage) {
    dst.input_tokens = dst.input_tokens.max(src.input_tokens);
    dst.output_tokens = dst.output_tokens.max(src.output_tokens);
    dst.cached_tokens = dst.cached_tokens.max(src.cached_tokens);
    dst.cache_creation_tokens = dst.cache_creation_tokens.max(src.cache_creation_tokens);
    dst.reasoning_tokens = dst.reasoning_tokens.max(src.reasoning_tokens);
}

/// Computes `(inner_cancel_grace, outer_abort_grace)` for ACP wall-clock deadlines.
///
/// Short deadlines (`< 15s`, e.g. handshake-hang tests) keep tight bounds so hung subprocesses
/// abort promptly; long turns (`>= 15s`) grant a 2.5s inner / 3.0s outer window so ACP agents
/// can flush `PromptResponse(Cancelled)` with real `PromptResponse.usage`.
pub(super) fn wall_cancel_grace_windows(
    max_wall_secs: u64,
    cancel_grace_ms: u64,
) -> (std::time::Duration, std::time::Duration) {
    if max_wall_secs >= 15 {
        let inner_ms = cancel_grace_ms.max(2_500);
        (
            std::time::Duration::from_millis(inner_ms),
            std::time::Duration::from_millis(inner_ms.saturating_add(500)),
        )
    } else {
        (
            std::time::Duration::from_millis(cancel_grace_ms),
            std::time::Duration::from_millis(cancel_grace_ms.min(250)),
        )
    }
}

pub struct AcpAgentAdapter {
    pub(super) config: AcpAgentAdapterConfig,
    pub(super) capabilities: AgentCapabilities,
    pub(super) active_cancels: Arc<Mutex<HashMap<TaskId, CancellationToken>>>,
    pub(super) persistent: Arc<tokio::sync::Mutex<Option<PersistentAcpHandle>>>,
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
            persistent: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    pub fn config(&self) -> &AcpAgentAdapterConfig {
        &self.config
    }

    pub(super) fn resolve_abs_cwd(work_dir: &std::path::Path) -> CoreResult<PathBuf> {
        if work_dir.is_absolute() {
            Ok(work_dir.to_path_buf())
        } else {
            Ok(std::env::current_dir()?.join(work_dir))
        }
    }

    /// Builds an [`agent_client_protocol::AcpAgentConfig`] whose child subprocess starts with
    /// its OS working directory set to `abs_cwd` (so ACP agents like CodeBuddy whose built-in
    /// file tools consult `process.cwd()` honor `--workdir` even when `NewSessionRequest.cwd`
    /// differs from the parent harness process cwd).
    pub(super) fn build_agent_spawn_config(
        &self,
        abs_cwd: &Path,
        mut merged_env: BTreeMap<String, String>,
    ) -> agent_client_protocol::AcpAgentConfig {
        merged_env.insert("PWD".to_owned(), abs_cwd.display().to_string());
        #[cfg(target_os = "linux")]
        if abs_cwd.is_dir() && Path::new("/usr/bin/env").is_file() {
            let mut env_args = Vec::with_capacity(self.config.args.len() + 3);
            env_args.push("-C".to_owned());
            env_args.push(abs_cwd.display().to_string());
            env_args.push(self.config.command.display().to_string());
            env_args.extend(self.config.args.iter().cloned());
            return agent_client_protocol::AcpAgentConfig::new("/usr/bin/env")
                .args(env_args)
                .envs(merged_env);
        }
        agent_client_protocol::AcpAgentConfig::new(&self.config.command)
            .args(self.config.args.clone())
            .envs(merged_env)
    }

    pub(super) fn build_env(&self, ctx: &ExecutionContext) -> BTreeMap<String, String> {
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

    pub(super) fn build_mcp_server_specs(&self, ctx: &ExecutionContext) -> Vec<AcpMcpServerSpec> {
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
            specs.insert(0, spec);
        }

        specs
    }
}

static PI_ISOLATED_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct PiIsolatedAgentDir {
    path: PathBuf,
}

impl PiIsolatedAgentDir {
    pub(super) fn create(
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

    pub(super) fn path(&self) -> &Path {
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
        let gw_base = merged_env
            .get("QIOQIO_ACP_GATEWAY_BASE_URL")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_BASE_URL").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let gw_token = merged_env
            .get("QIOQIO_ACP_GATEWAY_TOKEN")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_TOKEN").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let gw_model = merged_env
            .get("QIOQIO_ACP_GATEWAY_MODEL")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_MODEL").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let inject_gateway_models = gw_base.is_some() && gw_token.is_some() && gw_model.is_some();

        let host_dir = Self::resolve_host_pi_agent_dir(merged_env);
        // Safely mirror non-MCP host files (auth/settings/models/bin) without mutating
        // the host directory or reading/logging any credential contents.
        if let Some(ref host_dir) = host_dir
            && host_dir.is_dir()
            && std::fs::canonicalize(host_dir).ok() != std::fs::canonicalize(&self.path).ok()
            && let Ok(entries) = std::fs::read_dir(host_dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_lossy = name.to_string_lossy();
                if matches!(name_lossy.as_ref(), "mcp.json" | "sessions" | "tmp" | ".DS_Store")
                    || (inject_gateway_models && name_lossy.as_ref() == "models.json")
                {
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

        if let (Some(base_url), Some(token), Some(model_id)) = (gw_base, gw_token, gw_model) {
            let mut models_doc = host_dir
                .as_ref()
                .map(|d| d.join("models.json"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({ "providers": {} }));
            if !models_doc.get("providers").is_some_and(Value::is_object)
                && let Some(obj) = models_doc.as_object_mut()
            {
                obj.insert("providers".to_owned(), json!({}));
            }
            if let Some(providers) = models_doc.get_mut("providers").and_then(Value::as_object_mut)
            {
                providers.insert(
                    "qioqio-gateway".to_owned(),
                    json!({
                        "baseUrl": base_url,
                        "apiKey": token,
                        "api": "openai-completions",
                        "models": [{ "id": model_id, "name": model_id }]
                    }),
                );
            }
            let models_path = self.path.join("models.json");
            let serialized = serde_json::to_string_pretty(&models_doc).map_err(|err| {
                CoreError::InvalidState(format!("failed to serialize isolated models.json: {err}"))
            })?;
            std::fs::write(&models_path, serialized)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&models_path, std::fs::Permissions::from_mode(0o600));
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

static ZCODE_ISOLATED_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct ZcodeIsolatedHomeDir {
    path: PathBuf,
}

impl ZcodeIsolatedHomeDir {
    pub(super) fn create(merged_env: &BTreeMap<String, String>) -> CoreResult<Self> {
        let seq = ZCODE_ISOLATED_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_zcode_home_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("v2"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::set_permissions(dir.join("v2"), std::fs::Permissions::from_mode(0o700));
        }

        let guard = Self { path: dir };
        guard.populate(merged_env)?;
        Ok(guard)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn resolve_host_zcode_home(merged_env: &BTreeMap<String, String>) -> Option<PathBuf> {
        if let Some(dir) = merged_env
            .get("ZCODE_HOME")
            .filter(|s| !s.trim().is_empty())
        {
            return Some(PathBuf::from(dir));
        }
        if let Some(dir) = std::env::var_os("ZCODE_HOME").filter(|s| !s.is_empty()) {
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
        Some(home.join(".zcode"))
    }

    fn populate(&self, merged_env: &BTreeMap<String, String>) -> CoreResult<()> {
        let gw_base = merged_env
            .get("QIOQIO_ACP_GATEWAY_BASE_URL")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_BASE_URL").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let gw_token = merged_env
            .get("QIOQIO_ACP_GATEWAY_TOKEN")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_TOKEN").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let gw_model = merged_env
            .get("QIOQIO_ACP_GATEWAY_MODEL")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_GATEWAY_MODEL").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let host_home = Self::resolve_host_zcode_home(merged_env);
        if let Some(ref host_home) = host_home
            && host_home.is_dir()
            && std::fs::canonicalize(host_home).ok() != std::fs::canonicalize(&self.path).ok()
        {
            if let Ok(entries) = std::fs::read_dir(host_home) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy() == "v2" {
                        continue;
                    }
                    let dst = self.path.join(&name);
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(entry.path(), &dst);
                }
            }
            let host_v2 = host_home.join("v2");
            if host_v2.is_dir()
                && let Ok(entries) = std::fs::read_dir(&host_v2)
            {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy() == "config.json" {
                        continue;
                    }
                    let dst = self.path.join("v2").join(&name);
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(entry.path(), &dst);
                }
            }
        }

        if let (Some(base_url), Some(token), Some(model_id)) = (gw_base, gw_token, gw_model) {
            let mut cfg_doc = host_home
                .as_ref()
                .map(|d| d.join("v2").join("config.json"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            if !cfg_doc.get("provider").is_some_and(Value::is_object)
                && let Some(obj) = cfg_doc.as_object_mut()
            {
                obj.insert("provider".to_owned(), json!({}));
            }
            if let Some(providers) = cfg_doc.get_mut("provider").and_then(Value::as_object_mut) {
                providers.insert(
                    "qioqio-gateway".to_owned(),
                    json!({
                        "name": "QioQio Gateway",
                        "kind": "openai-compatible",
                        "options": {
                            "baseURL": base_url,
                            "apiKey": token,
                        },
                        "models": {
                            model_id.clone(): { "name": model_id }
                        }
                    }),
                );
            }
            let cfg_path = self.path.join("v2").join("config.json");
            let serialized = serde_json::to_string_pretty(&cfg_doc).map_err(|err| {
                CoreError::InvalidState(format!("failed to serialize isolated zcode config: {err}"))
            })?;
            std::fs::write(&cfg_path, serialized)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o600));
            }
        }
        Ok(())
    }
}

impl Drop for ZcodeIsolatedHomeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(super) fn parse_node_major_minor(version_output: &str) -> Option<(u32, u32)> {
    let trimmed = version_output.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

fn probe_node_version(bin: &Path) -> Option<(u32, u32)> {
    if !bin.is_file() {
        return None;
    }
    let out = std::process::Command::new(bin)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_node_major_minor(&String::from_utf8_lossy(&out.stdout))
}

fn find_first_on_path(bin_name: &str, path_val: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_val) {
        let cand = dir.join(bin_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Auto-discovers a Node.js >= 22.16 binary for `zcode-acp` when `ZCODE_NODE` is not set
/// and the default `node` on `PATH` is missing or too old (missing `node:sqlite`).
pub(super) fn resolve_compatible_zcode_node(
    merged_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if merged_env
        .get("ZCODE_NODE")
        .is_some_and(|s| !s.trim().is_empty())
        || std::env::var_os("ZCODE_NODE").is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    let min_ver = (22u32, 16u32);
    let effective_path = merged_env
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    if let Some(current_node) = find_first_on_path("node", &effective_path)
        && let Some(ver) = probe_node_version(&current_node)
        && ver >= min_ver
    {
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let home = merged_env
        .get("HOME")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
    if let Some(home) = home {
        let nvm_root = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(nvm_root) {
            for entry in entries.flatten() {
                candidates.push(entry.path().join("bin/node"));
            }
        }
        let fnm_root = home.join(".fnm/node-versions");
        if let Ok(entries) = std::fs::read_dir(fnm_root) {
            for entry in entries.flatten() {
                candidates.push(entry.path().join("installation/bin/node"));
            }
        }
        let volta_root = home.join(".volta/tools/image/node");
        if let Ok(entries) = std::fs::read_dir(volta_root) {
            for entry in entries.flatten() {
                candidates.push(entry.path().join("bin/node"));
            }
        }
    }
    for sys in ["/usr/local/bin/node", "/usr/bin/node"] {
        candidates.push(PathBuf::from(sys));
    }

    let mut best: Option<((u32, u32), PathBuf)> = None;
    for cand in candidates {
        if let Some(ver) = probe_node_version(&cand)
            && ver >= min_ver
            && best.as_ref().is_none_or(|(bver, _)| ver > *bver)
        {
            best = Some((ver, cand));
        }
    }
    best.map(|(_, path)| path)
}

pub(super) fn spec_to_acp_mcp(spec: &AcpMcpServerSpec) -> McpServer {
    match spec.transport {
        AcpMcpTransport::Stdio => {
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
        AcpMcpTransport::Http => {
            let hdrs: Vec<HttpHeader> = spec
                .headers
                .iter()
                .map(|(k, v)| HttpHeader::new(k.clone(), v.clone()))
                .collect();
            McpServer::Http(
                McpServerHttp::new(spec.name.clone(), spec.url.clone().unwrap_or_default())
                    .headers(hdrs),
            )
        }
        AcpMcpTransport::Sse => {
            let hdrs: Vec<HttpHeader> = spec
                .headers
                .iter()
                .map(|(k, v)| HttpHeader::new(k.clone(), v.clone()))
                .collect();
            McpServer::Sse(
                McpServerSse::new(spec.name.clone(), spec.url.clone().unwrap_or_default())
                    .headers(hdrs),
            )
        }
    }
}
