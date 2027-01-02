//! Capability Center 能力发现、生命周期治理与动态执行契约状态存储。
//!
//! 职责与边界：
//! - 严格只读扫描本机 Claude Code (`~/.claude`, `~/.claude.json`)、Pi (`~/.pi`, `~/.agents`)
//!   与 Codex (`~/.codex`) 的 Skills 与 MCP 元数据配置，绝不修改任何外部 Agent 文件；
//! - 绝不暴露或持久化任何环境变量密钥值（仅提取 `envKeys` 键名）；
//! - 严格区分「已发现」「已解析」「已注册执行器」「已授权」「当前可调用」五阶段，绝不伪造 MCP 工具或把 Plugin `configSchema` 暴露为可执行 Tool；
//! - 外部发现的 MCP Server 默认 `authorized = false`，绝不因扫描自动连接或派生子进程；
//! - 持久化用户侧启停开关、冲突裁决、策略规则与活动日志到 `<home>/config/capabilities.json` (0600)。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
#[cfg(any(target_os = "macos", test))]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qioqio_contract::{ExternalMcpServerConfig, PluginLifecycleState, PluginRecord};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::agents::find_real_binary_in_dirs;
use crate::paths::write_private_atomic;

const SCHEMA_VERSION: u32 = 1;
const MAX_SKILL_CONTENT_BYTES: usize = 64 * 1024;
const MAX_SKILLS_PER_DIR: usize = 256;
const MAX_ACTIVITY_EVENTS: usize = 200;
const MAX_SIMILAR_CANDIDATES: usize = 40;
const MAX_DELTAS: usize = 256;
const MAX_PACKAGE_FILES_PER_KIND: usize = 64;

/// 外部/内部能力来源状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSourceRecord {
    pub id: String,
    pub label: String,
    pub detected: bool,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<String>,
    pub skill_scan_status: String,
    pub mcp_scan_status: String,
    pub skill_count: usize,
    pub mcp_count: usize,
    pub plugin_count: usize,
    pub last_scanned_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// 发现的 Skill（QioQio 自有或外部 Agent 只读）。
/// Capability 生命周期五阶段（严格区分「已发现」「已解析」「已注册执行器」「已授权」「当前可调用」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStage {
    #[default]
    Discovered,
    Parsed,
    Registered,
    Allowed,
    Callable,
}

/// 权威权限判定结论（`Ask` 绝不可隐式视为 `Allow`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityDecision {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl CapabilityDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

/// 配置策略模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyMode {
    AlwaysAllow,
    Allow,
    Auto,
    Ask,
    Deny,
    Inherit,
}

#[must_use]
pub fn parse_policy_mode(raw: &str) -> PolicyMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "always_allow" | "always-allow" | "alwaysallow" => PolicyMode::AlwaysAllow,
        "allow" => PolicyMode::Allow,
        "auto" => PolicyMode::Auto,
        "ask" => PolicyMode::Ask,
        "deny" => PolicyMode::Deny,
        _ => PolicyMode::Inherit,
    }
}

/// 归一化受支持的配置策略字符串；未知值返回 `None`。
#[must_use]
pub fn normalize_policy_mode_str(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "always_allow" | "always-allow" | "alwaysallow" => Some("always_allow"),
        "allow" => Some("allow"),
        "auto" => Some("auto"),
        "ask" => Some("ask"),
        "deny" => Some("deny"),
        _ => None,
    }
}

/// 判断工具在 `auto` 模式下是否可自动放行（只读且非剪贴板读取类工具自动放行；写操作/命令执行/本地请求/剪贴板需审批）。
#[must_use]
pub fn is_auto_allowed_tool(tool: &DiscoveredToolRecord) -> bool {
    tool.parent_mcp_id.is_none() && tool.read_only && tool.name != "qioqio.clipboard.read"
}

/// 权威权限评估结果（附带版本与快照 Revision 供执行准入二次核验）。
#[derive(Debug, Clone)]
pub struct PolicyEval<T> {
    pub decision: CapabilityDecision,
    pub reason: String,
    pub revision: u64,
    pub capability_version: String,
    pub record: Option<T>,
}

fn default_ask_policy_string() -> String {
    "ask".to_string()
}

/// 运行时能力目录增量变更记录（按单调递增 `capability_revision` 索引）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityDelta {
    pub revision: u64,
    pub at: u64,
    pub kind: String,
    pub capability_type: String,
    pub capability_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 同名/同目标 MCP Server 结构去重冲突组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConflictGroup {
    pub conflict_key: String,
    pub name: String,
    pub server_ids: Vec<String>,
    pub sources: Vec<String>,
    pub same_target: bool,
}

/// 同名 Tool 跨来源冲突组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolConflictGroup {
    pub tool_name: String,
    pub tool_ids: Vec<String>,
    pub sources: Vec<String>,
    #[serde(default)]
    pub schema_identical: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LiveMcpRuntimeState {
    pub connection_status: String,
    pub declared_tools: Vec<McpDeclaredItem>,
    pub declared_resources: Vec<McpDeclaredItem>,
    pub declared_prompts: Vec<McpDeclaredItem>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSkillRecord {
    pub id: String,
    pub name: String,
    pub normalized_name: String,
    pub description: String,
    pub source: String,
    pub source_label: String,
    pub read_only: bool,
    pub version: String,
    pub content_hash: String,
    pub file_path: String,
    pub canonical_path: String,
    pub content: String,
    pub truncated: bool,
    pub updated_at: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub stage: CapabilityStage,
    #[serde(default)]
    pub callable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default)]
    pub package_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_root: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    #[serde(default)]
    pub has_scripts: bool,
    #[serde(default)]
    pub effective_policy: String,
    #[serde(default)]
    pub requires_approval: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDeclaredItem {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
}

/// 统一 MCP Server 视图（QioQio 自有可写 + 外部 Agent 只读）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredMcpRecord {
    pub id: String,
    pub name: String,
    pub source: String,
    pub source_label: String,
    pub read_only: bool,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    pub config_path: String,
    pub transport: String,
    pub command_or_url: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_keys: Vec<String>,
    pub connection_status: String,
    pub config_enabled: bool,
    #[serde(default)]
    pub declared_tools: Vec<McpDeclaredItem>,
    #[serde(default)]
    pub declared_resources: Vec<McpDeclaredItem>,
    #[serde(default)]
    pub declared_prompts: Vec<McpDeclaredItem>,
    #[serde(default)]
    pub stage: CapabilityStage,
    #[serde(default)]
    pub authorized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub effective_policy: String,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default, skip_serializing)]
    pub equivalence_hash: String,
}

/// 统一 Tools 视图（Native Builtin / Explicit Executable Plugin / Live Connected MCP）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredToolRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub origin: String,
    pub source: String,
    pub source_label: String,
    pub execution_source: String,
    pub runtime_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_mcp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_plugin_id: Option<String>,
    pub read_only: bool,
    pub schema: Value,
    #[serde(default)]
    pub stage: CapabilityStage,
    #[serde(default)]
    pub callable: bool,
    #[serde(default)]
    pub has_handler: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default = "default_ask_policy_string")]
    pub effective_policy: String,
    #[serde(default)]
    pub requires_approval: bool,
}

/// 完全重复（同名且 SHA-256 一致）归并组。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub normalized_name: String,
    pub content_hash: String,
    pub canonical_skill_id: String,
    pub skill_ids: Vec<String>,
    pub sources: Vec<String>,
    pub file_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictVariant {
    pub skill_id: String,
    pub source: String,
    pub source_label: String,
    pub version: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub package_hash: String,
    pub file_path: String,
    pub content: String,
    pub read_only: bool,
}

/// 同名不同内容冲突组。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictGroup {
    pub conflict_key: String,
    pub name: String,
    pub variants: Vec<ConflictVariant>,
}

/// 名称相似候选。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimilarCandidate {
    pub id: String,
    pub skill_a_id: String,
    pub skill_a_name: String,
    pub skill_a_source: String,
    pub skill_b_id: String,
    pub skill_b_name: String,
    pub skill_b_source: String,
    pub similarity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GlobalCapabilityPolicy {
    pub skills_enabled: bool,
    pub tools_enabled: bool,
    pub mcp_enabled: bool,
    pub external_discovery_enabled: bool,
    pub default_skill_policy: String,
    pub default_tool_policy: String,
    pub default_mcp_policy: String,
    #[serde(default)]
    pub workspace_roots: Vec<String>,
}

impl Default for GlobalCapabilityPolicy {
    fn default() -> Self {
        Self {
            skills_enabled: true,
            tools_enabled: true,
            mcp_enabled: true,
            external_discovery_enabled: true,
            default_skill_policy: "allow".into(),
            default_tool_policy: "auto".into(),
            default_mcp_policy: "allow".into(),
            workspace_roots: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteCapabilityPolicy {
    pub id: String,
    pub domain: String,
    pub skill_policy: String,
    pub tool_policy: String,
    pub mcp_policy: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentClientCapabilityPolicy {
    pub agent_id: String,
    pub agent_name: String,
    pub skill_policy: String,
    pub tool_policy: String,
    pub mcp_policy: String,
    #[serde(default)]
    pub allowed_sources: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerCapabilityPolicy {
    pub server_id: String,
    pub server_name: String,
    pub mode: String,
    pub read_only_config: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCapabilityPolicy {
    pub tool_id: String,
    pub server_id: String,
    pub tool_name: String,
    pub mode: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapabilityPolicies {
    pub global: GlobalCapabilityPolicy,
    pub websites: Vec<WebsiteCapabilityPolicy>,
    pub agent_clients: Vec<AgentClientCapabilityPolicy>,
    pub mcp_servers: Vec<McpServerCapabilityPolicy>,
    pub mcp_tools: Vec<McpToolCapabilityPolicy>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictResolutionRecord {
    pub conflict_key: String,
    pub strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_skill_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub resolved_at: u64,
    /// 裁决时各冲突变体的 `skillId -> contentHash` 指纹，用于检测来源变更后旧裁决是否失效。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_variant_hashes: BTreeMap<String, String>,
    /// 裁决时各冲突变体的 `skillId -> packageHash` 指纹（包含包内 references/resources/scripts 变更）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resolved_variant_package_hashes: BTreeMap<String, String>,
    /// 当任一冲突来源内容变化、增删变体或原规范 Skill 消失时标记为 true。
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityActivityEvent {
    pub id: String,
    pub at: u64,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub level: String,
}

/// 持久化治理状态（`<home>/config/capabilities.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapabilityGovernanceState {
    pub version: u32,
    #[serde(default)]
    pub revision: u64,
    pub skill_enabled: BTreeMap<String, bool>,
    pub tool_enabled: BTreeMap<String, bool>,
    #[serde(default)]
    pub skill_policies: BTreeMap<String, String>,
    #[serde(default)]
    pub tool_policies: BTreeMap<String, String>,
    pub mcp_server_enabled: BTreeMap<String, bool>,
    pub mcp_tool_enabled: BTreeMap<String, bool>,
    #[serde(default)]
    pub mcp_authorized: BTreeMap<String, bool>,
    pub policies: CapabilityPolicies,
    pub resolutions: Vec<ConflictResolutionRecord>,
    pub dismissed_similar_ids: Vec<String>,
    #[serde(default)]
    pub dismissed_conflict_keys: Vec<String>,
    pub activity: Vec<CapabilityActivityEvent>,
}

impl Default for CapabilityGovernanceState {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            revision: 0,
            skill_enabled: BTreeMap::new(),
            tool_enabled: BTreeMap::new(),
            skill_policies: BTreeMap::new(),
            tool_policies: BTreeMap::new(),
            mcp_server_enabled: BTreeMap::new(),
            mcp_tool_enabled: BTreeMap::new(),
            mcp_authorized: BTreeMap::new(),
            policies: CapabilityPolicies::default(),
            resolutions: Vec::new(),
            dismissed_similar_ids: Vec::new(),
            dismissed_conflict_keys: Vec::new(),
            activity: Vec::new(),
        }
    }
}

/// 完整 Capability Center 快照（API `GET /api/capabilities/snapshot` 返回形状）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySnapshot {
    pub last_scanned_at: u64,
    #[serde(default)]
    pub capability_revision: u64,
    #[serde(default)]
    pub oldest_retained_revision: u64,
    #[serde(default)]
    pub effective_catalog_hash: String,
    pub sources: Vec<AgentSourceRecord>,
    pub skills: Vec<DiscoveredSkillRecord>,
    pub mcp_servers: Vec<DiscoveredMcpRecord>,
    pub tools: Vec<DiscoveredToolRecord>,
    pub exact_duplicates: Vec<DuplicateGroup>,
    pub conflicts: Vec<ConflictGroup>,
    pub similar_candidates: Vec<SimilarCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_conflicts: Vec<McpConflictGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_conflicts: Vec<ToolConflictGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deltas: Vec<CapabilityDelta>,
    pub governance: CapabilityGovernanceState,
}

#[derive(Debug, Clone)]
pub enum CapabilityUpdateError {
    RevisionConflict { expected: u64, current: u64 },
    Validation(String),
    Storage(String),
}

impl std::fmt::Display for CapabilityUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RevisionConflict { expected, current } => {
                write!(
                    f,
                    "governance revision conflict: expected {expected}, current {current}"
                )
            }
            Self::Validation(msg) | Self::Storage(msg) => write!(f, "{msg}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CapabilityScanOutcome {
    pub snapshot: CapabilitySnapshot,
    pub deltas: Vec<CapabilityDelta>,
    pub catalog_changed: bool,
}

#[derive(Debug, Default)]
struct CapabilityStateInner {
    snapshot: CapabilitySnapshot,
    plugins: Vec<PluginRecord>,
    registered_handlers: BTreeSet<String>,
    live_mcp_states: BTreeMap<String, LiveMcpRuntimeState>,
}

/// 线程安全 Capability Center 存储与只读外部扫描器。
pub struct CapabilityStore {
    governance_path: Option<PathBuf>,
    write_lock: Mutex<()>,
    inner: Mutex<CapabilityStateInner>,
}

impl CapabilityStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            governance_path: None,
            write_lock: Mutex::new(()),
            inner: Mutex::new(CapabilityStateInner {
                snapshot: CapabilitySnapshot::default(),
                plugins: Vec::new(),
                registered_handlers: default_builtin_handler_ids(),
                live_mcp_states: BTreeMap::new(),
            }),
        }
    }

    #[must_use]
    pub fn load_or_init(governance_path: PathBuf) -> Self {
        let governance = fs::read_to_string(&governance_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<CapabilityGovernanceState>(&raw).ok())
            .unwrap_or_default();
        Self {
            governance_path: Some(governance_path),
            write_lock: Mutex::new(()),
            inner: Mutex::new(CapabilityStateInner {
                snapshot: CapabilitySnapshot {
                    governance,
                    ..CapabilitySnapshot::default()
                },
                plugins: Vec::new(),
                registered_handlers: default_builtin_handler_ids(),
                live_mcp_states: BTreeMap::new(),
            }),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> CapabilitySnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
            .clone()
    }

    #[must_use]
    pub fn workspace_roots(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot
            .governance
            .policies
            .global
            .workspace_roots
            .clone()
    }

    /// 同步 `ToolRuntime` 实际已注册执行器 ID 集合，重新计算五阶段状态、Catalog Hash 与 Delta。
    pub fn sync_registered_handlers(
        &self,
        handler_ids: BTreeSet<String>,
        now_ms: u64,
    ) -> CapabilityScanOutcome {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.registered_handlers = handler_ids;
        recompute_inner_state(&mut guard, now_ms)
    }

    /// 更新指定 MCP Server 的运行态连接与工具声明（由 `McpClientManager` 驱动）。
    pub fn set_live_mcp_state(
        &self,
        server_id: &str,
        state: LiveMcpRuntimeState,
        now_ms: u64,
    ) -> CapabilityScanOutcome {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.live_mcp_states.insert(server_id.to_string(), state);
        recompute_inner_state(&mut guard, now_ms)
    }

    /// 清除指定 MCP Server 的运行态连接与动态工具（断连/禁用/取消授权后调用）。
    pub fn clear_live_mcp_state(&self, server_id: &str, now_ms: u64) -> CapabilityScanOutcome {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.live_mcp_states.remove(server_id);
        recompute_inner_state(&mut guard, now_ms)
    }

    /// 查询指定 `capability_revision` 之后的增量变化列表、`oldest_retained_revision` 及当前最新 `capability_revision`。
    #[must_use]
    pub fn deltas_since_with_oldest(
        &self,
        since_revision: u64,
    ) -> (u64, u64, Vec<CapabilityDelta>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = guard.snapshot.capability_revision;
        let oldest = guard.snapshot.oldest_retained_revision;
        let filtered = guard
            .snapshot
            .deltas
            .iter()
            .filter(|d| d.revision > since_revision)
            .cloned()
            .collect();
        (current, oldest, filtered)
    }

    /// 查询指定 `capability_revision` 之后的增量变化列表，以及当前最新 `capability_revision`。
    #[must_use]
    pub fn deltas_since(&self, since_revision: u64) -> (u64, Vec<CapabilityDelta>) {
        let (current, _oldest, filtered) = self.deltas_since_with_oldest(since_revision);
        (current, filtered)
    }

    /// 权威 Skill 权限评估（`Allow` / `Ask` / `Deny`），绝不将 `Ask` 隐式视为 `Allow`。
    #[must_use]
    pub fn evaluate_skill_policy(
        &self,
        skill_id_or_name: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        agent_registry_policy: Option<&str>,
    ) -> PolicyEval<DiscoveredSkillRecord> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snap = &guard.snapshot;
        let Some(skill) = snap
            .skills
            .iter()
            .find(|s| s.id == skill_id_or_name)
            .or_else(|| snap.skills.iter().find(|s| s.name == skill_id_or_name))
        else {
            return PolicyEval {
                decision: CapabilityDecision::Deny,
                reason: format!("skill '{skill_id_or_name}' not found"),
                revision: snap.capability_revision,
                capability_version: String::new(),
                record: None,
            };
        };
        evaluate_skill_record(skill, snap, agent_id, site_domain, agent_registry_policy)
    }

    /// 权威 MCP Server 权限评估（`Allow` / `Ask` / `Deny`）。
    #[must_use]
    pub fn evaluate_mcp_policy(
        &self,
        server_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        agent_registry_policy: Option<&str>,
    ) -> PolicyEval<DiscoveredMcpRecord> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snap = &guard.snapshot;
        let Some(srv) = snap.mcp_servers.iter().find(|m| m.id == server_id) else {
            return PolicyEval {
                decision: CapabilityDecision::Deny,
                reason: format!("MCP server '{server_id}' not found"),
                revision: snap.capability_revision,
                capability_version: String::new(),
                record: None,
            };
        };
        evaluate_mcp_record(srv, snap, agent_id, site_domain, agent_registry_policy)
    }

    /// 权威 Tool 权限评估（`Allow` / `Ask` / `Deny`），统一覆盖 Native / Plugin / MCP。
    #[must_use]
    pub fn evaluate_tool_policy(
        &self,
        tool_id_or_name: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        agent_registry_policy: Option<&str>,
    ) -> PolicyEval<DiscoveredToolRecord> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snap = &guard.snapshot;
        if let Some(exact) = snap.tools.iter().find(|t| t.id == tool_id_or_name) {
            return evaluate_tool_record(
                exact,
                snap,
                &guard.plugins,
                &guard.registered_handlers,
                agent_id,
                site_domain,
                agent_registry_policy,
            );
        }
        let matching: Vec<&DiscoveredToolRecord> = snap
            .tools
            .iter()
            .filter(|t| t.name == tool_id_or_name)
            .collect();
        if matching.is_empty() {
            return PolicyEval {
                decision: CapabilityDecision::Deny,
                reason: format!("tool '{tool_id_or_name}' not found"),
                revision: snap.capability_revision,
                capability_version: String::new(),
                record: None,
            };
        }
        let mut best_ask: Option<PolicyEval<DiscoveredToolRecord>> = None;
        let mut first_deny: Option<PolicyEval<DiscoveredToolRecord>> = None;
        for cand in matching {
            let eval = evaluate_tool_record(
                cand,
                snap,
                &guard.plugins,
                &guard.registered_handlers,
                agent_id,
                site_domain,
                agent_registry_policy,
            );
            match eval.decision {
                CapabilityDecision::Allow => return eval,
                CapabilityDecision::Ask => {
                    if best_ask.is_none() {
                        best_ask = Some(eval);
                    }
                }
                CapabilityDecision::Deny => {
                    if first_deny.is_none() {
                        first_deny = Some(eval);
                    }
                }
            }
        }
        best_ask.or(first_deny).expect("matching non-empty")
    }

    /// 确认 MCP Server 在当前最新快照与治理下是否被允许建立连接与发现工具。
    ///
    /// # Errors
    /// 未授权、被全局/Server/来源策略禁止或原始配置禁用的 MCP 返回明确原因。
    pub fn ensure_mcp_connect_allowed(
        &self,
        server_id: &str,
    ) -> Result<DiscoveredMcpRecord, String> {
        let eval = self.evaluate_mcp_policy(server_id, None, None, None);
        if eval.decision == CapabilityDecision::Deny {
            return Err(eval.reason);
        }
        eval.record
            .ok_or_else(|| format!("MCP server '{server_id}' not found"))
    }

    /// 在真正加载/使用 Skill 前读取最新快照与治理策略进行无审批路径准入检查（`Ask` 严格拒绝）。
    ///
    /// # Errors
    /// Skill 不存在、未解析、被禁用、需要 `Ask` 审批或被策略拒绝时返回明确原因。
    pub fn check_skill_callable(
        &self,
        skill_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> Result<DiscoveredSkillRecord, String> {
        let eval = self.evaluate_skill_policy(skill_id, agent_id, site_domain, None);
        match eval.decision {
            CapabilityDecision::Allow => eval
                .record
                .ok_or_else(|| format!("skill '{skill_id}' not found")),
            CapabilityDecision::Ask => Err(format!("approval_required: {}", eval.reason)),
            CapabilityDecision::Deny => Err(eval.reason),
        }
    }

    /// 在真正调度 Tool 前读取最新快照与治理策略进行无审批路径准入检查（`Ask` 严格拒绝）。
    ///
    /// # Errors
    /// Tool 不存在、没有真实注册执行器、所属 MCP/Plugin 未就绪、需要 `Ask` 审批或被策略禁用时返回明确原因。
    pub fn check_tool_callable(
        &self,
        tool_id_or_name: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> Result<DiscoveredToolRecord, String> {
        let eval = self.evaluate_tool_policy(tool_id_or_name, agent_id, site_domain, None);
        match eval.decision {
            CapabilityDecision::Allow => eval
                .record
                .ok_or_else(|| format!("tool '{tool_id_or_name}' not found")),
            CapabilityDecision::Ask => Err(format!("approval_required: {}", eval.reason)),
            CapabilityDecision::Deny => Err(eval.reason),
        }
    }

    /// 扫描指定家目录中的外部 Agent 能力并与 QioQio 自有 Plugins/MCP 归并，返回完整快照、Delta 与变化标志。
    #[allow(clippy::too_many_arguments)]
    pub fn scan_with_dirs_checked(
        &self,
        home_dir: Option<&Path>,
        search_dirs: &[PathBuf],
        shim_dir: Option<&Path>,
        plugins: &[PluginRecord],
        own_mcp: &[ExternalMcpServerConfig],
        qioqio_skills_dir: Option<&Path>,
        now_ms: u64,
    ) -> CapabilityScanOutcome {
        let mut scanned = build_capability_snapshot(
            home_dir,
            search_dirs,
            shim_dir,
            plugins,
            own_mcp,
            qioqio_skills_dir,
            CapabilityGovernanceState::default(),
            now_ms,
        );

        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        guard.plugins = plugins.to_vec();
        let existing_mcp_ids: BTreeSet<String> =
            scanned.mcp_servers.iter().map(|m| m.id.clone()).collect();
        guard
            .live_mcp_states
            .retain(|id, _| existing_mcp_ids.contains(id));
        merge_live_mcp_states(&mut scanned.mcp_servers, &guard.live_mcp_states);
        scanned.tools = build_tools_catalog(&guard.plugins, &scanned.mcp_servers);

        let prev_snapshot = guard.snapshot.clone();
        let mut live_gov = guard.snapshot.governance.clone();
        live_gov.version = SCHEMA_VERSION;
        let res_changed = validate_conflict_resolutions(
            &scanned.conflicts,
            &scanned.skills,
            &mut live_gov.resolutions,
        );
        push_activity(
            &mut live_gov.activity,
            CapabilityActivityEvent {
                id: format!("cap-scan-{now_ms}"),
                at: now_ms,
                kind: "discovery".into(),
                title: "完成本机 Agent 与能力扫描".into(),
                detail: Some(format!(
                    "{} 个来源 · {} Skills · {} MCP · {} 冲突",
                    scanned.sources.iter().filter(|s| s.detected).count(),
                    scanned.skills.len(),
                    scanned.mcp_servers.len(),
                    scanned.conflicts.len(),
                )),
                source: Some("qioqio".into()),
                level: if scanned.conflicts.is_empty() && !res_changed {
                    "ok".into()
                } else {
                    "warn".into()
                },
            },
        );
        if res_changed {
            live_gov.revision = live_gov.revision.saturating_add(1);
        }
        self.persist_governance(&live_gov);
        scanned.governance = live_gov;

        let (deltas, catalog_changed) = finalize_runtime_snapshot(
            &mut scanned,
            Some(&prev_snapshot),
            &guard.plugins,
            &guard.registered_handlers,
            now_ms,
        );
        guard.snapshot = scanned.clone();
        CapabilityScanOutcome {
            snapshot: scanned,
            deltas,
            catalog_changed,
        }
    }

    /// 扫描指定家目录中的外部 Agent 能力并与 QioQio 自有 Plugins/MCP 归并。
    #[allow(clippy::too_many_arguments)]
    pub fn scan_with_dirs(
        &self,
        home_dir: Option<&Path>,
        search_dirs: &[PathBuf],
        shim_dir: Option<&Path>,
        plugins: &[PluginRecord],
        own_mcp: &[ExternalMcpServerConfig],
        qioqio_skills_dir: Option<&Path>,
        now_ms: u64,
    ) -> CapabilitySnapshot {
        self.scan_with_dirs_checked(
            home_dir,
            search_dirs,
            shim_dir,
            plugins,
            own_mcp,
            qioqio_skills_dir,
            now_ms,
        )
        .snapshot
    }

    /// 带乐观并发控制与保守撤销保护地更新并持久化治理配置。
    ///
    /// # Errors
    /// 乐观锁 revision 冲突、校验失败或原子写盘失败时返回 `CapabilityUpdateError`。
    pub fn update_governance_checked(
        &self,
        mut next_gov: CapabilityGovernanceState,
        expected_revision: Option<u64>,
        event: Option<CapabilityActivityEvent>,
        now_ms: u64,
    ) -> Result<(CapabilityGovernanceState, CapabilityScanOutcome), CapabilityUpdateError> {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let cur_gov = guard.snapshot.governance.clone();
        if let Some(exp) = expected_revision
            && exp != cur_gov.revision
        {
            return Err(CapabilityUpdateError::RevisionConflict {
                expected: exp,
                current: cur_gov.revision,
            });
        }

        next_gov.version = SCHEMA_VERSION;
        if expected_revision.is_none() && next_gov.revision < cur_gov.revision {
            // 保留并发期间服务器端新增的活动记录与已有撤销决策，防止老快照恢复已撤销权限。
            merge_older_governance_conservatively(&cur_gov, &mut next_gov);
        }
        next_gov.revision = cur_gov.revision.saturating_add(1);

        let conflicts_by_key: BTreeMap<&str, &ConflictGroup> = guard
            .snapshot
            .conflicts
            .iter()
            .map(|c| (c.conflict_key.as_str(), c))
            .collect();
        let skill_map: BTreeMap<&str, &DiscoveredSkillRecord> = guard
            .snapshot
            .skills
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        let prev_res_by_key: BTreeMap<&str, &ConflictResolutionRecord> = cur_gov
            .resolutions
            .iter()
            .map(|r| (r.conflict_key.as_str(), r))
            .collect();
        for res in &mut next_gov.resolutions {
            if let Some(group) = conflicts_by_key.get(res.conflict_key.as_str()) {
                let unchanged_legacy = prev_res_by_key
                    .get(res.conflict_key.as_str())
                    .is_some_and(|prev| prev.resolved_at == res.resolved_at && prev.stale);
                if !res.stale && !unchanged_legacy {
                    if res.resolved_variant_hashes.is_empty() {
                        res.resolved_variant_hashes = group
                            .variants
                            .iter()
                            .map(|v| (v.skill_id.clone(), v.content_hash.clone()))
                            .collect();
                    }
                    if res.resolved_variant_package_hashes.is_empty() {
                        res.resolved_variant_package_hashes = group
                            .variants
                            .iter()
                            .map(|v| {
                                (
                                    v.skill_id.clone(),
                                    skill_variant_package_hash(
                                        &skill_map,
                                        &v.skill_id,
                                        &v.content_hash,
                                    ),
                                )
                            })
                            .collect();
                    }
                }
            }
        }
        validate_conflict_resolutions(
            &guard.snapshot.conflicts,
            &guard.snapshot.skills,
            &mut next_gov.resolutions,
        );

        if let Some(ev) = event {
            push_activity(&mut next_gov.activity, ev);
        }
        if next_gov.activity.len() > MAX_ACTIVITY_EVENTS {
            next_gov.activity.truncate(MAX_ACTIVITY_EVENTS);
        }
        self.persist_governance_strict(&next_gov)
            .map_err(CapabilityUpdateError::Storage)?;
        guard.snapshot.governance = next_gov.clone();
        let outcome = recompute_inner_state(&mut guard, now_ms);
        Ok((next_gov, outcome))
    }

    /// 更新并持久化治理配置（启停开关、冲突裁决、策略规则、活动记录）。
    ///
    /// # Errors
    /// 序列化或原子写盘失败。
    pub fn update_governance(
        &self,
        next_gov: CapabilityGovernanceState,
        event: Option<CapabilityActivityEvent>,
    ) -> Result<CapabilityGovernanceState, String> {
        let now_ms = event.as_ref().map_or(0, |e| e.at);
        self.update_governance_checked(next_gov, None, event, now_ms)
            .map(|(saved, _)| saved)
            .map_err(|e| e.to_string())
    }

    /// 原子切换单个能力条目的启用/禁用状态，避免全量覆盖造成并发丢失。
    ///
    /// # Errors
    /// 未知 `kind` 或磁盘持久化失败时返回错误。
    pub fn set_item_enabled(
        &self,
        kind: &str,
        id: &str,
        enabled: bool,
        now_ms: u64,
    ) -> Result<(CapabilityGovernanceState, CapabilityScanOutcome), CapabilityUpdateError> {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut next_gov = guard.snapshot.governance.clone();
        next_gov.version = SCHEMA_VERSION;
        next_gov.revision = next_gov.revision.saturating_add(1);
        match kind {
            "skill" => {
                next_gov.skill_enabled.insert(id.to_string(), enabled);
            }
            "tool" => {
                next_gov.tool_enabled.insert(id.to_string(), enabled);
            }
            "mcp_server" => {
                next_gov.mcp_server_enabled.insert(id.to_string(), enabled);
                if !enabled {
                    guard.live_mcp_states.remove(id);
                }
            }
            "mcp_tool" => {
                next_gov.mcp_tool_enabled.insert(id.to_string(), enabled);
            }
            other => {
                return Err(CapabilityUpdateError::Validation(format!(
                    "unsupported capability kind '{other}'"
                )));
            }
        }
        push_activity(
            &mut next_gov.activity,
            CapabilityActivityEvent {
                id: format!("cap-toggle-{now_ms}-{}", &sha256_hex(id.as_bytes())[..8]),
                at: now_ms,
                kind: "policy".into(),
                title: format!("{} {kind} '{id}'", if enabled { "启用" } else { "禁用" }),
                detail: None,
                source: Some("qioqio".into()),
                level: "info".into(),
            },
        );
        self.persist_governance_strict(&next_gov)
            .map_err(CapabilityUpdateError::Storage)?;
        guard.snapshot.governance = next_gov.clone();
        let outcome = recompute_inner_state(&mut guard, now_ms);
        Ok((next_gov, outcome))
    }

    /// 显式授权或撤销外部发现 MCP Server 的可连接权限（取消授权同时清理连接状态）。
    ///
    /// # Errors
    /// 磁盘持久化失败时返回错误。
    pub fn set_mcp_authorized(
        &self,
        server_id: &str,
        authorized: bool,
        now_ms: u64,
    ) -> Result<(CapabilityGovernanceState, CapabilityScanOutcome), CapabilityUpdateError> {
        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if !guard.snapshot.mcp_servers.iter().any(|m| m.id == server_id) {
            return Err(CapabilityUpdateError::Validation(format!(
                "MCP server '{server_id}' not found"
            )));
        }

        let mut next_gov = guard.snapshot.governance.clone();
        next_gov.version = SCHEMA_VERSION;
        next_gov.revision = next_gov.revision.saturating_add(1);
        next_gov
            .mcp_authorized
            .insert(server_id.to_string(), authorized);
        if !authorized {
            guard.live_mcp_states.remove(server_id);
        }
        push_activity(
            &mut next_gov.activity,
            CapabilityActivityEvent {
                id: format!(
                    "cap-mcp-auth-{now_ms}-{}",
                    &sha256_hex(server_id.as_bytes())[..8]
                ),
                at: now_ms,
                kind: "mcp".into(),
                title: format!(
                    "{} MCP Server '{server_id}'",
                    if authorized {
                        "授权连接"
                    } else {
                        "撤销授权并断开"
                    }
                ),
                detail: None,
                source: Some("qioqio".into()),
                level: if authorized {
                    "ok".into()
                } else {
                    "warn".into()
                },
            },
        );
        self.persist_governance_strict(&next_gov)
            .map_err(CapabilityUpdateError::Storage)?;
        guard.snapshot.governance = next_gov.clone();
        let outcome = recompute_inner_state(&mut guard, now_ms);
        Ok((next_gov, outcome))
    }

    fn persist_governance(&self, gov: &CapabilityGovernanceState) {
        let _ = self.persist_governance_strict(gov);
    }

    /// 运行时交互确认后，动态将一个安全的工作区目录加入全局允许白名单并原子持久化。
    ///
    /// # Errors
    /// 当路径为空、包含空字符、为系统敏感目录或根目录、或磁盘持久化失败时返回错误。
    pub fn add_workspace_root(
        &self,
        raw_root: &str,
        now_ms: u64,
    ) -> Result<(Vec<String>, CapabilityScanOutcome), CapabilityUpdateError> {
        let trimmed = raw_root.trim();
        let clean = if trimmed == "/" {
            "/".to_string()
        } else {
            trimmed.trim_end_matches('/').to_string()
        };
        if clean.is_empty() || clean.contains('\0') {
            return Err(CapabilityUpdateError::Validation(
                "workspace root path cannot be empty".into(),
            ));
        }
        let path = Path::new(&clean);
        if crate::local_tools::is_forbidden_grant_root(path) {
            return Err(CapabilityUpdateError::Validation(format!(
                "refusing to add sensitive or system directory '{clean}' to workspace roots"
            )));
        }

        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut next_gov = guard.snapshot.governance.clone();
        if !next_gov.policies.global.workspace_roots.contains(&clean) {
            next_gov.policies.global.workspace_roots.push(clean.clone());
        }
        next_gov.version = SCHEMA_VERSION;
        next_gov.revision = next_gov.revision.saturating_add(1);
        push_activity(
            &mut next_gov.activity,
            CapabilityActivityEvent {
                id: format!("cap-ws-{now_ms}-{}", &sha256_hex(clean.as_bytes())[..8]),
                at: now_ms,
                kind: "policy".into(),
                title: format!("已授权访问目录 '{clean}'"),
                detail: None,
                source: Some("qioqio".into()),
                level: "ok".into(),
            },
        );
        self.persist_governance_strict(&next_gov)
            .map_err(CapabilityUpdateError::Storage)?;
        guard.snapshot.governance = next_gov.clone();
        let outcome = recompute_inner_state(&mut guard, now_ms);
        Ok((next_gov.policies.global.workspace_roots, outcome))
    }

    /// 显式将单项能力或 MCP Tool 的决策持久化为 `"always_allow"` / `"allow"` / `"auto"` / `"ask"` / `"deny"`。
    ///
    /// # Errors
    /// 非法 `kind`/`mode` 或磁盘持久化失败时返回错误。
    pub fn set_policy_decision(
        &self,
        kind: &str,
        id: &str,
        mode: &str,
        now_ms: u64,
    ) -> Result<(CapabilityGovernanceState, CapabilityScanOutcome), CapabilityUpdateError> {
        let Some(normalized_str) = normalize_policy_mode_str(mode) else {
            return Err(CapabilityUpdateError::Validation(format!(
                "unsupported policy mode '{mode}'"
            )));
        };
        let normalized_mode = normalized_str.to_string();

        if kind == "workspace_root" {
            if matches!(normalized_mode.as_str(), "always_allow" | "allow") {
                let (_, outcome) = self.add_workspace_root(id, now_ms)?;
                let gov = self.snapshot().governance;
                return Ok((gov, outcome));
            }
            let outcome = self.sync_registered_handlers(
                self.inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .registered_handlers
                    .clone(),
                now_ms,
            );
            return Ok((self.snapshot().governance, outcome));
        }

        let _write_guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut next_gov = guard.snapshot.governance.clone();
        next_gov.version = SCHEMA_VERSION;
        next_gov.revision = next_gov.revision.saturating_add(1);

        match kind {
            "skill" => {
                next_gov
                    .skill_policies
                    .insert(id.to_string(), normalized_mode.clone());
                match normalized_mode.as_str() {
                    "always_allow" | "allow" => {
                        next_gov.skill_enabled.insert(id.to_string(), true);
                    }
                    "deny" => {
                        next_gov.skill_enabled.insert(id.to_string(), false);
                    }
                    _ => {
                        next_gov.skill_enabled.remove(id);
                    }
                }
            }
            "tool" => {
                let matched_tool = guard
                    .snapshot
                    .tools
                    .iter()
                    .find(|t| t.id == id || t.name == id);
                let canonical_id = matched_tool
                    .map(|t| t.id.clone())
                    .unwrap_or_else(|| id.to_string());
                let maybe_mcp = matched_tool.and_then(|t| {
                    t.parent_mcp_id
                        .as_ref()
                        .map(|mid| (mid.clone(), t.name.clone()))
                });
                next_gov
                    .tool_policies
                    .insert(canonical_id.clone(), normalized_mode.clone());
                match normalized_mode.as_str() {
                    "always_allow" | "allow" => {
                        next_gov.tool_enabled.insert(canonical_id.clone(), true);
                        if maybe_mcp.is_some() {
                            next_gov.mcp_tool_enabled.insert(canonical_id.clone(), true);
                        }
                    }
                    "deny" => {
                        next_gov.tool_enabled.insert(canonical_id.clone(), false);
                        if maybe_mcp.is_some() {
                            next_gov
                                .mcp_tool_enabled
                                .insert(canonical_id.clone(), false);
                        }
                    }
                    _ => {
                        next_gov.tool_enabled.remove(&canonical_id);
                        next_gov.mcp_tool_enabled.remove(&canonical_id);
                    }
                }
                if let Some((server_id, tool_name)) = maybe_mcp {
                    if let Some(existing) = next_gov
                        .policies
                        .mcp_tools
                        .iter_mut()
                        .find(|p| p.tool_id == canonical_id)
                    {
                        existing.mode = normalized_mode.clone();
                    } else {
                        next_gov.policies.mcp_tools.push(McpToolCapabilityPolicy {
                            tool_id: canonical_id,
                            server_id,
                            tool_name,
                            mode: normalized_mode.clone(),
                        });
                    }
                }
            }
            "mcp_server" | "mcp" => {
                match normalized_mode.as_str() {
                    "always_allow" | "allow" => {
                        next_gov.mcp_server_enabled.insert(id.to_string(), true);
                    }
                    "deny" => {
                        next_gov.mcp_server_enabled.insert(id.to_string(), false);
                        guard.live_mcp_states.remove(id);
                    }
                    _ => {
                        next_gov.mcp_server_enabled.remove(id);
                    }
                }
                let server_name = guard
                    .snapshot
                    .mcp_servers
                    .iter()
                    .find(|m| m.id == id)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| id.to_string());
                if let Some(existing) = next_gov
                    .policies
                    .mcp_servers
                    .iter_mut()
                    .find(|p| p.server_id == id)
                {
                    existing.mode = normalized_mode.clone();
                } else {
                    next_gov
                        .policies
                        .mcp_servers
                        .push(McpServerCapabilityPolicy {
                            server_id: id.to_string(),
                            server_name,
                            mode: normalized_mode.clone(),
                            read_only_config: true,
                        });
                }
            }
            other => {
                return Err(CapabilityUpdateError::Validation(format!(
                    "unsupported capability kind '{other}'"
                )));
            }
        }

        push_activity(
            &mut next_gov.activity,
            CapabilityActivityEvent {
                id: format!("cap-pol-{now_ms}-{}", &sha256_hex(id.as_bytes())[..8]),
                at: now_ms,
                kind: "policy".into(),
                title: format!("策略更新 {kind} '{id}' -> {normalized_mode}"),
                detail: None,
                source: Some("qioqio".into()),
                level: if normalized_mode == "deny" {
                    "warn".into()
                } else {
                    "ok".into()
                },
            },
        );
        self.persist_governance_strict(&next_gov)
            .map_err(CapabilityUpdateError::Storage)?;
        guard.snapshot.governance = next_gov.clone();
        let outcome = recompute_inner_state(&mut guard, now_ms);
        Ok((next_gov, outcome))
    }

    fn persist_governance_strict(&self, gov: &CapabilityGovernanceState) -> Result<(), String> {
        let Some(path) = self.governance_path.as_deref() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(gov)
            .map_err(|e| format!("serialize capabilities governance failed: {e}"))?;
        write_private_atomic(path, &bytes)
            .map_err(|e| format!("persist capabilities governance failed: {e}"))
    }
}

fn push_activity(list: &mut Vec<CapabilityActivityEvent>, ev: CapabilityActivityEvent) {
    list.insert(0, ev);
    if list.len() > MAX_ACTIVITY_EVENTS {
        list.truncate(MAX_ACTIVITY_EVENTS);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_capability_snapshot(
    home_dir: Option<&Path>,
    search_dirs: &[PathBuf],
    shim_dir: Option<&Path>,
    plugins: &[PluginRecord],
    own_mcp: &[ExternalMcpServerConfig],
    qioqio_skills_dir: Option<&Path>,
    governance: CapabilityGovernanceState,
    now_ms: u64,
) -> CapabilitySnapshot {
    let mut sources = Vec::new();
    let mut skills = Vec::new();
    let mut mcp_servers = Vec::new();

    // 1. QioQio 自有 Skills 与 Plugins + Own External MCP
    let mut qioqio_skills = Vec::new();
    if let Some(dir) = qioqio_skills_dir
        && !is_symlink_to_macos_tcc_folder(dir, home_dir)
        && dir.is_dir()
    {
        qioqio_skills.extend(scan_skills_dir(
            dir, "qioqio", "QioQio", false, home_dir, now_ms,
        ));
    }
    for p in plugins {
        if p.manifest.capabilities.iter().any(|c| c == "skill_pack") {
            let content = format!(
                "# {}\n\n{}\n\n- Plugin ID: `{}`\n- Version: `{}`\n- Entrypoint: `{}`\n",
                p.manifest.name,
                p.manifest.description,
                p.manifest.plugin_id,
                p.manifest.version,
                p.manifest.entrypoint
            );
            let norm = normalize_skill_name(&p.manifest.name);
            let hash = sha256_hex(content.as_bytes());
            qioqio_skills.push(DiscoveredSkillRecord {
                id: format!("skill-qioqio-{}", p.manifest.plugin_id),
                name: p.manifest.name.clone(),
                normalized_name: norm,
                description: p.manifest.description.clone(),
                source: "qioqio".into(),
                source_label: "QioQio".into(),
                read_only: false,
                version: p.manifest.version.clone(),
                package_hash: hash.clone(),
                content_hash: hash,
                file_path: format!("plugin://{}", p.manifest.plugin_id),
                canonical_path: format!("plugin://{}", p.manifest.plugin_id),
                content,
                truncated: false,
                updated_at: (p.updated_at * 1000.0) as u64,
                tags: vec!["plugin-skill-pack".into()],
                stage: CapabilityStage::Discovered,
                callable: false,
                blocked_reason: None,
                package_root: None,
                references: Vec::new(),
                resources: Vec::new(),
                scripts: Vec::new(),
                has_scripts: false,
                effective_policy: "allow".into(),
                requires_approval: false,
            });
        }
    }
    for m in own_mcp {
        let key_only_env: BTreeMap<String, String> = m
            .env_keys
            .iter()
            .map(|k| (k.clone(), "<key-only>".to_string()))
            .collect();
        let equivalence_hash = compute_mcp_equivalence_hash(
            &m.transport,
            &m.command_or_url,
            &m.args,
            &key_only_env,
            &BTreeMap::new(),
        );
        mcp_servers.push(DiscoveredMcpRecord {
            id: m.id.clone(),
            name: m.name.clone(),
            source: "qioqio".into(),
            source_label: "QioQio".into(),
            read_only: false,
            scope: "qioqio".into(),
            project_path: None,
            config_path: "<home>/config/external-mcp.json".into(),
            transport: m.transport.clone(),
            command_or_url: sanitize_mcp_command_or_url(&m.command_or_url),
            args: sanitize_mcp_args(&m.args),
            env_keys: m.env_keys.clone(),
            connection_status: "config_only".into(),
            config_enabled: m.enabled,
            declared_tools: vec![],
            declared_resources: vec![],
            declared_prompts: vec![],
            stage: CapabilityStage::Discovered,
            authorized: true,
            last_error: None,
            effective_policy: "allow".into(),
            requires_approval: false,
            equivalence_hash,
        });
    }
    sources.push(AgentSourceRecord {
        id: "qioqio".into(),
        label: "QioQio".into(),
        detected: true,
        read_only: false,
        binary_path: None,
        config_dir: qioqio_skills_dir.map(|d| d.display().to_string()),
        skill_scan_status: if qioqio_skills.is_empty() {
            "empty".into()
        } else {
            "ok".into()
        },
        mcp_scan_status: if own_mcp.is_empty() {
            "empty".into()
        } else {
            "ok".into()
        },
        skill_count: qioqio_skills.len(),
        mcp_count: own_mcp.len(),
        plugin_count: plugins.len(),
        last_scanned_at: now_ms,
        notes: Some("QioQio 自有扩展、本地 Skills 包与受管 MCP 配置".into()),
    });
    skills.extend(qioqio_skills);

    // 2. Claude Code (~/.claude, ~/.claude.json)
    let (claude_src, claude_skills, claude_mcps) =
        scan_claude_code(home_dir, search_dirs, shim_dir, now_ms);
    sources.push(claude_src);
    skills.extend(claude_skills);
    mcp_servers.extend(claude_mcps);

    // 3. Pi (~/.pi, ~/.agents/skills)
    let (pi_src, pi_skills, pi_mcps) = scan_pi(home_dir, search_dirs, shim_dir, now_ms);
    sources.push(pi_src);
    skills.extend(pi_skills);
    mcp_servers.extend(pi_mcps);

    // 4. Codex (~/.codex, ~/.codex/config.toml)
    let (codex_src, codex_skills, codex_mcps) = scan_codex(home_dir, search_dirs, shim_dir, now_ms);
    sources.push(codex_src);
    skills.extend(codex_skills);
    mcp_servers.extend(codex_mcps);

    // 5. CodeBuddy (~/.codebuddy/skills, ~/.codebuddy/settings.json)
    let (cb_src, cb_skills, cb_mcps) = scan_codebuddy(home_dir, search_dirs, shim_dir, now_ms);
    sources.push(cb_src);
    skills.extend(cb_skills);
    mcp_servers.extend(cb_mcps);

    // 5. Tools 聚合：Native + Plugins + MCP
    let tools = build_tools_catalog(plugins, &mcp_servers);

    // 6. 去重、冲突与相似能力分析
    let (exact_duplicates, conflicts, similar_candidates) = analyze_skills(&skills);
    let mcp_conflicts = analyze_mcp_conflicts(&mcp_servers);
    let tool_conflicts = analyze_tool_conflicts(&tools);

    CapabilitySnapshot {
        last_scanned_at: now_ms,
        capability_revision: 0,
        oldest_retained_revision: 0,
        effective_catalog_hash: String::new(),
        sources,
        skills,
        mcp_servers,
        tools,
        exact_duplicates,
        conflicts,
        similar_candidates,
        mcp_conflicts,
        tool_conflicts,
        deltas: Vec::new(),
        governance,
    }
}

fn scan_claude_code(
    home_dir: Option<&Path>,
    search_dirs: &[PathBuf],
    shim_dir: Option<&Path>,
    now_ms: u64,
) -> (
    AgentSourceRecord,
    Vec<DiscoveredSkillRecord>,
    Vec<DiscoveredMcpRecord>,
) {
    let bin = find_real_binary_in_dirs(&["claude"], search_dirs, shim_dir);
    let Some(home) = home_dir else {
        return (
            AgentSourceRecord {
                id: "claude-code".into(),
                label: "Claude Code".into(),
                detected: bin.is_some(),
                read_only: true,
                binary_path: bin,
                config_dir: None,
                skill_scan_status: "not_found".into(),
                mcp_scan_status: "not_found".into(),
                skill_count: 0,
                mcp_count: 0,
                plugin_count: 0,
                last_scanned_at: now_ms,
                notes: None,
            },
            vec![],
            vec![],
        );
    };

    let claude_dir = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let settings_json = claude_dir.join("settings.json");
    let detected = bin.is_some() || claude_dir.is_dir() || claude_json.is_file();

    let skills_dir = claude_dir.join("skills");
    let (skill_status, skills) =
        if !is_symlink_to_macos_tcc_folder(&skills_dir, Some(home)) && skills_dir.is_dir() {
            let items = scan_skills_dir(
                &skills_dir,
                "claude-code",
                "Claude Code",
                true,
                Some(home),
                now_ms,
            );
            let st = if items.is_empty() { "empty" } else { "ok" };
            (st.to_string(), items)
        } else {
            ("not_found".to_string(), vec![])
        };

    let mut mcps = Vec::new();
    let mut mcp_status = "not_found".to_string();
    if claude_json.is_file() {
        match fs::read_to_string(&claude_json) {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(doc) => {
                    if let Some(map) = doc.get("mcpServers").and_then(Value::as_object) {
                        for (name, val) in map {
                            if let Some(rec) = parse_json_mcp_entry(
                                name,
                                val,
                                "claude-code",
                                "Claude Code",
                                "global",
                                None,
                                &claude_json,
                            ) {
                                mcps.push(rec);
                            }
                        }
                    }
                    if let Some(projs) = doc.get("projects").and_then(Value::as_object) {
                        for (proj_path, proj_val) in projs {
                            if let Some(map) = proj_val.get("mcpServers").and_then(Value::as_object)
                            {
                                for (name, val) in map {
                                    if let Some(rec) = parse_json_mcp_entry(
                                        name,
                                        val,
                                        "claude-code",
                                        "Claude Code",
                                        "project",
                                        Some(proj_path.clone()),
                                        &claude_json,
                                    ) {
                                        mcps.push(rec);
                                    }
                                }
                            }
                        }
                    }
                    mcp_status = if mcps.is_empty() { "empty" } else { "ok" }.into();
                }
                Err(_) => mcp_status = "error".into(),
            },
            Err(_) => mcp_status = "error".into(),
        }
    }

    let plugin_count = fs::read_to_string(&settings_json)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|doc| {
            doc.get("enabledPlugins")
                .and_then(Value::as_object)
                .map(|m| m.values().filter(|v| v.as_bool() == Some(true)).count())
        })
        .unwrap_or(0);

    let record = AgentSourceRecord {
        id: "claude-code".into(),
        label: "Claude Code".into(),
        detected,
        read_only: true,
        binary_path: bin,
        config_dir: claude_dir
            .is_dir()
            .then(|| claude_dir.display().to_string()),
        skill_scan_status: skill_status,
        mcp_scan_status: mcp_status,
        skill_count: skills.len(),
        mcp_count: mcps.len(),
        plugin_count,
        last_scanned_at: now_ms,
        notes: Some("只读扫描 ~/.claude/skills、~/.claude/settings.json 与 ~/.claude.json".into()),
    };
    (record, skills, mcps)
}

fn scan_pi(
    home_dir: Option<&Path>,
    search_dirs: &[PathBuf],
    shim_dir: Option<&Path>,
    now_ms: u64,
) -> (
    AgentSourceRecord,
    Vec<DiscoveredSkillRecord>,
    Vec<DiscoveredMcpRecord>,
) {
    let bin = find_real_binary_in_dirs(&["pi"], search_dirs, shim_dir);
    let Some(home) = home_dir else {
        return (
            AgentSourceRecord {
                id: "pi".into(),
                label: "Pi".into(),
                detected: bin.is_some(),
                read_only: true,
                binary_path: bin,
                config_dir: None,
                skill_scan_status: "not_found".into(),
                mcp_scan_status: "not_found".into(),
                skill_count: 0,
                mcp_count: 0,
                plugin_count: 0,
                last_scanned_at: now_ms,
                notes: None,
            },
            vec![],
            vec![],
        );
    };

    let pi_dir = home.join(".pi");
    let pi_agent_dir = pi_dir.join("agent");
    let agents_skills_dir = home.join(".agents").join("skills");
    let detected = bin.is_some() || pi_dir.is_dir();

    let mut skills = Vec::new();
    let mut seen_canonical_paths = BTreeSet::new();
    let mut any_skill_dir_found = false;

    for cand_dir in [
        pi_agent_dir.join("skills"),
        pi_dir.join("skills"),
        agents_skills_dir.clone(),
    ] {
        if !is_symlink_to_macos_tcc_folder(&cand_dir, Some(home)) && cand_dir.is_dir() {
            any_skill_dir_found = true;
            for item in scan_skills_dir(&cand_dir, "pi", "Pi", true, Some(home), now_ms) {
                if seen_canonical_paths.insert(item.canonical_path.clone()) {
                    skills.push(item);
                }
            }
        }
    }
    let skill_status = if !any_skill_dir_found {
        "not_found"
    } else if skills.is_empty() {
        "empty"
    } else {
        "ok"
    };

    let mut mcps = Vec::new();
    let mut mcp_status = "not_found".to_string();
    for mcp_file in [
        pi_agent_dir.join("mcp.json"),
        pi_agent_dir.join("settings.json"),
        pi_dir.join("mcp.json"),
    ] {
        if mcp_file.is_file() {
            match fs::read_to_string(&mcp_file) {
                Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(doc) => {
                        if let Some(map) = doc.get("mcpServers").and_then(Value::as_object) {
                            for (name, val) in map {
                                if let Some(rec) = parse_json_mcp_entry(
                                    name, val, "pi", "Pi", "global", None, &mcp_file,
                                ) {
                                    mcps.push(rec);
                                }
                            }
                        }
                        if mcp_status == "not_found" {
                            mcp_status = if mcps.is_empty() { "empty" } else { "ok" }.into();
                        }
                    }
                    Err(_) => mcp_status = "error".into(),
                },
                Err(_) => mcp_status = "error".into(),
            }
        }
    }

    let settings_note = fs::read_to_string(pi_agent_dir.join("settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(|doc| {
            let prov = doc
                .get("defaultProvider")
                .and_then(Value::as_str)
                .unwrap_or("—");
            let model = doc
                .get("defaultModel")
                .and_then(Value::as_str)
                .unwrap_or("—");
            format!("默认模型 {prov}/{model} · 兼容 ~/.pi/agent/skills 与 ~/.agents/skills")
        });

    let record = AgentSourceRecord {
        id: "pi".into(),
        label: "Pi".into(),
        detected,
        read_only: true,
        binary_path: bin,
        config_dir: pi_dir.is_dir().then(|| pi_dir.display().to_string()),
        skill_scan_status: skill_status.into(),
        mcp_scan_status: mcp_status,
        skill_count: skills.len(),
        mcp_count: mcps.len(),
        plugin_count: 0,
        last_scanned_at: now_ms,
        notes: settings_note
            .or_else(|| Some("只读扫描 ~/.pi/agent/settings.json 与 ~/.agents/skills".into())),
    };
    (record, skills, mcps)
}

fn scan_codex(
    home_dir: Option<&Path>,
    search_dirs: &[PathBuf],
    shim_dir: Option<&Path>,
    now_ms: u64,
) -> (
    AgentSourceRecord,
    Vec<DiscoveredSkillRecord>,
    Vec<DiscoveredMcpRecord>,
) {
    let bin = find_real_binary_in_dirs(&["codex"], search_dirs, shim_dir);
    let Some(home) = home_dir else {
        return (
            AgentSourceRecord {
                id: "codex".into(),
                label: "Codex".into(),
                detected: bin.is_some(),
                read_only: true,
                binary_path: bin,
                config_dir: None,
                skill_scan_status: "not_found".into(),
                mcp_scan_status: "not_found".into(),
                skill_count: 0,
                mcp_count: 0,
                plugin_count: 0,
                last_scanned_at: now_ms,
                notes: None,
            },
            vec![],
            vec![],
        );
    };

    let codex_dir = home.join(".codex");
    let config_toml = codex_dir.join("config.toml");
    let detected = bin.is_some() || codex_dir.is_dir();

    let skills_dir = codex_dir.join("skills");
    let (skill_status, skills) = if !is_symlink_to_macos_tcc_folder(&skills_dir, Some(home))
        && skills_dir.is_dir()
    {
        let mut items = scan_skills_dir(&skills_dir, "codex", "Codex", true, Some(home), now_ms);
        let sys_dir = skills_dir.join(".system");
        if !is_symlink_to_macos_tcc_folder(&sys_dir, Some(home)) && sys_dir.is_dir() {
            for mut item in scan_skills_dir(&sys_dir, "codex", "Codex", true, Some(home), now_ms) {
                item.tags.push("codex-system".into());
                items.push(item);
            }
        }
        let st = if items.is_empty() { "empty" } else { "ok" };
        (st.to_string(), items)
    } else {
        ("not_found".to_string(), vec![])
    };

    let mut mcps = Vec::new();
    let mut mcp_status = "not_found".to_string();
    let mut plugin_count = 0usize;
    if config_toml.is_file() {
        match fs::read_to_string(&config_toml) {
            Ok(raw) => {
                let (parsed_mcps, plugins_cnt) = parse_codex_config_toml(&raw, &config_toml);
                mcps = parsed_mcps;
                plugin_count = plugins_cnt;
                mcp_status = if mcps.is_empty() { "empty" } else { "ok" }.into();
            }
            Err(_) => mcp_status = "error".into(),
        }
    }

    let record = AgentSourceRecord {
        id: "codex".into(),
        label: "Codex".into(),
        detected,
        read_only: true,
        binary_path: bin,
        config_dir: codex_dir.is_dir().then(|| codex_dir.display().to_string()),
        skill_scan_status: skill_status,
        mcp_scan_status: mcp_status,
        skill_count: skills.len(),
        mcp_count: mcps.len(),
        plugin_count,
        last_scanned_at: now_ms,
        notes: Some("只读扫描 ~/.codex/skills 与 ~/.codex/config.toml（仅提取 envKeys）".into()),
    };
    (record, skills, mcps)
}

fn scan_codebuddy(
    home_dir: Option<&Path>,
    search_dirs: &[PathBuf],
    shim_dir: Option<&Path>,
    now_ms: u64,
) -> (
    AgentSourceRecord,
    Vec<DiscoveredSkillRecord>,
    Vec<DiscoveredMcpRecord>,
) {
    let bin = find_real_binary_in_dirs(&["codebuddy"], search_dirs, shim_dir);
    let Some(home) = home_dir else {
        return (
            AgentSourceRecord {
                id: "codebuddy".into(),
                label: "CodeBuddy".into(),
                detected: bin.is_some(),
                read_only: true,
                binary_path: bin,
                config_dir: None,
                skill_scan_status: "not_found".into(),
                mcp_scan_status: "not_found".into(),
                skill_count: 0,
                mcp_count: 0,
                plugin_count: 0,
                last_scanned_at: now_ms,
                notes: None,
            },
            vec![],
            vec![],
        );
    };

    let cb_dir = home.join(".codebuddy");
    let settings_json = cb_dir.join("settings.json");
    let mcp_json = cb_dir.join("mcp.json");
    let dot_mcp_json = cb_dir.join(".mcp.json");
    let detected = bin.is_some() || cb_dir.is_dir();

    let skills_dir = cb_dir.join("skills");
    let (skill_status, skills) =
        if !is_symlink_to_macos_tcc_folder(&skills_dir, Some(home)) && skills_dir.is_dir() {
            let items = scan_skills_dir(
                &skills_dir,
                "codebuddy",
                "CodeBuddy",
                true,
                Some(home),
                now_ms,
            );
            let st = if items.is_empty() { "empty" } else { "ok" };
            (st.to_string(), items)
        } else {
            ("not_found".to_string(), vec![])
        };

    let mut mcps = Vec::new();
    let mut mcp_status = "not_found".to_string();
    let mut hook_rule_count = 0usize;
    let mut plugin_count = 0usize;
    let mut seen_mcp_names: BTreeSet<String> = BTreeSet::new();

    for candidate in [&settings_json, &mcp_json, &dot_mcp_json] {
        if !candidate.is_file() {
            continue;
        }
        match fs::read_to_string(candidate) {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(doc) => {
                    if let Some(map) = doc.get("mcpServers").and_then(Value::as_object) {
                        for (name, val) in map {
                            if seen_mcp_names.insert(name.clone())
                                && let Some(rec) = parse_json_mcp_entry(
                                    name,
                                    val,
                                    "codebuddy",
                                    "CodeBuddy",
                                    "global",
                                    None,
                                    candidate,
                                )
                            {
                                mcps.push(rec);
                            }
                        }
                    }
                    if candidate == &settings_json {
                        if let Some(hooks_obj) = doc.get("hooks").and_then(Value::as_object) {
                            for entries in hooks_obj.values() {
                                if let Some(arr) = entries.as_array() {
                                    hook_rule_count += arr.len();
                                }
                            }
                        }
                        if let Some(plugins_obj) =
                            doc.get("enabledPlugins").and_then(Value::as_object)
                        {
                            plugin_count = plugins_obj
                                .values()
                                .filter(|v| v.as_bool() == Some(true))
                                .count();
                        }
                    }
                    if mcp_status != "error" {
                        mcp_status = if mcps.is_empty() { "empty" } else { "ok" }.into();
                    }
                }
                Err(_) => mcp_status = "error".into(),
            },
            Err(_) => mcp_status = "error".into(),
        }
    }

    let notes = if hook_rule_count > 0 {
        format!(
            "只读扫描 ~/.codebuddy/skills、~/.codebuddy/settings.json（MCP / Hooks / skillOverrides）；已发现 {hook_rule_count} 条 Hook 规则"
        )
    } else {
        "只读扫描 ~/.codebuddy/skills、~/.codebuddy/settings.json（MCP / Hooks / skillOverrides）"
            .to_owned()
    };

    let record = AgentSourceRecord {
        id: "codebuddy".into(),
        label: "CodeBuddy".into(),
        detected,
        read_only: true,
        binary_path: bin,
        config_dir: cb_dir.is_dir().then(|| cb_dir.display().to_string()),
        skill_scan_status: skill_status,
        mcp_scan_status: mcp_status,
        skill_count: skills.len(),
        mcp_count: mcps.len(),
        plugin_count,
        last_scanned_at: now_ms,
        notes: Some(notes),
    };
    (record, skills, mcps)
}

#[cfg(any(target_os = "macos", test))]
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn tcc_protected_roots(home_dir: &Path) -> Vec<PathBuf> {
    const PROTECTED_SUBS: &[&str] = &[
        "Desktop",
        "Documents",
        "Downloads",
        "Library/Mobile Documents",
    ];
    let mut roots = Vec::with_capacity(PROTECTED_SUBS.len() * 2);
    let norm_home = normalize_lexical(home_dir);
    for sub in PROTECTED_SUBS {
        roots.push(norm_home.join(sub));
    }
    if let Ok(canon_home) = fs::canonicalize(home_dir)
        && canon_home != norm_home
    {
        for sub in PROTECTED_SUBS {
            roots.push(canon_home.join(sub));
        }
    }
    roots
}

#[cfg(any(target_os = "macos", test))]
fn is_path_in_roots(candidate: &Path, roots: &[PathBuf]) -> bool {
    let norm = normalize_lexical(candidate);
    roots
        .iter()
        .any(|root| norm == *root || norm.starts_with(root))
}

#[cfg(any(target_os = "macos", test))]
fn symlink_targets_tcc_dir(path: &Path, home_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let roots = tcc_protected_roots(home_dir);
    let mut current = path.to_path_buf();
    for _ in 0..8 {
        let Ok(link_meta) = fs::symlink_metadata(&current) else {
            break;
        };
        if !link_meta.file_type().is_symlink() {
            return is_path_in_roots(&current, &roots);
        }
        let Ok(raw_target) = fs::read_link(&current) else {
            break;
        };
        let resolved = if raw_target.is_absolute() {
            normalize_lexical(&raw_target)
        } else {
            let base = current.parent().unwrap_or_else(|| Path::new("/"));
            normalize_lexical(&base.join(raw_target))
        };
        if is_path_in_roots(&resolved, &roots) {
            return true;
        }
        current = resolved;
    }
    false
}

/// 仅通过 `lstat` + `readlink` + 纯词法路径规约判定符号链接是否指向 macOS TCC 受保护目录（Desktop/Documents/Downloads/iCloud Drive），
/// 避免 LaunchAgent 升级重启或轮询时因 `cdhash` 变更触发 kernel/`sandboxd` TCC 阻塞。
pub(crate) fn is_symlink_to_macos_tcc_folder(path: &Path, home_dir: Option<&Path>) -> bool {
    #[cfg(target_os = "macos")]
    {
        if std::env::var("QIOQIO_ALLOW_TCC_SYMLINK_SCAN").is_ok_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }) {
            return false;
        }
        if let Some(home) = home_dir {
            return symlink_targets_tcc_dir(path, home);
        }
        if let Some(env_home) = std::env::var_os("HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
        {
            return symlink_targets_tcc_dir(path, &env_home);
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, home_dir);
        false
    }
}

fn scan_skills_dir(
    dir: &Path,
    source: &str,
    source_label: &str,
    read_only: bool,
    home_dir: Option<&Path>,
    now_ms: u64,
) -> Vec<DiscoveredSkillRecord> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .collect();
    paths.sort();

    for entry_path in paths.into_iter().take(MAX_SKILLS_PER_DIR) {
        let Some(file_name) = entry_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        if is_symlink_to_macos_tcc_folder(&entry_path, home_dir) {
            continue;
        }
        // 使用 metadata（follow symlinks safely）；坏软链跳过不 panic。
        let Ok(meta) = fs::metadata(&entry_path) else {
            continue;
        };
        let (skill_file, fallback_name) = if meta.is_dir() {
            let md = entry_path.join("SKILL.md");
            if !is_symlink_to_macos_tcc_folder(&md, home_dir) && md.is_file() {
                (md, file_name.to_string())
            } else {
                let readme = entry_path.join("README.md");
                if !is_symlink_to_macos_tcc_folder(&readme, home_dir) && readme.is_file() {
                    (readme, file_name.to_string())
                } else {
                    continue;
                }
            }
        } else if meta.is_file()
            && entry_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            let stem = entry_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file_name)
                .to_string();
            (entry_path.clone(), stem)
        } else {
            continue;
        };

        if is_symlink_to_macos_tcc_folder(&skill_file, home_dir) {
            continue;
        }
        let Ok(bytes) = fs::read(&skill_file) else {
            continue;
        };
        let hash = sha256_hex(&bytes);
        let truncated = bytes.len() > MAX_SKILL_CONTENT_BYTES;
        let slice = if truncated {
            &bytes[..MAX_SKILL_CONTENT_BYTES]
        } else {
            &bytes[..]
        };
        let content = String::from_utf8_lossy(slice).into_owned();
        let fm = parse_skill_frontmatter(&content);
        let name = fm.name.unwrap_or(fallback_name);
        let normalized_name = normalize_skill_name(&name);
        let description = fm
            .description
            .unwrap_or_else(|| extract_first_prose_line(&content));
        let version = fm.version.unwrap_or_else(|| "local".to_string());
        let canonical_path = fs::canonicalize(&skill_file)
            .unwrap_or_else(|_| skill_file.clone())
            .display()
            .to_string();
        let file_path = skill_file.display().to_string();
        let updated_at = fs::metadata(&skill_file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(now_ms, |d| d.as_millis() as u64);
        let short_id = sha256_hex(format!("{source}:{file_path}").as_bytes());
        let id = format!("skill-{source}-{}", &short_id[..12]);
        let (package_root, references, resources, scripts, package_hash) = if meta.is_dir() {
            scan_skill_package_assets(&entry_path, &hash, home_dir)
        } else {
            (None, Vec::new(), Vec::new(), Vec::new(), hash.clone())
        };
        let has_scripts = !scripts.is_empty();

        out.push(DiscoveredSkillRecord {
            id,
            name,
            normalized_name,
            description,
            source: source.to_string(),
            source_label: source_label.to_string(),
            read_only,
            version,
            content_hash: hash,
            file_path,
            canonical_path,
            content,
            truncated,
            updated_at,
            tags: fm.tags,
            stage: CapabilityStage::Discovered,
            callable: false,
            blocked_reason: None,
            package_hash,
            package_root,
            references,
            resources,
            scripts,
            has_scripts,
            effective_policy: "allow".into(),
            requires_approval: false,
        });
    }
    out
}

#[derive(Default)]
pub(crate) struct SkillFrontmatter {
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) repository: Option<String>,
    pub(crate) upstream: Option<String>,
    pub(crate) update_url: Option<String>,
    pub(crate) tags: Vec<String>,
}

pub(crate) fn parse_skill_frontmatter(content: &str) -> SkillFrontmatter {
    let mut fm = SkillFrontmatter::default();
    let mut metadata_version: Option<String> = None;
    let mut in_metadata = false;
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return fm;
    };
    let Some((yaml_block, _)) = rest
        .split_once("\n---")
        .or_else(|| rest.split_once("\r\n---"))
    else {
        return fm;
    };
    for line in yaml_block.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ') || line.starts_with('\t');
        if !indented {
            in_metadata = false;
        }
        let Some((k, v)) = trimmed_line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
        if !indented && key == "metadata" && val.is_empty() {
            in_metadata = true;
            continue;
        }
        if val.is_empty() {
            continue;
        }
        if in_metadata && indented {
            match key {
                "version" => metadata_version = Some(val),
                "source" if fm.source.is_none() => fm.source = Some(val),
                "repository" | "repo" if fm.repository.is_none() => fm.repository = Some(val),
                "upstream" if fm.upstream.is_none() => fm.upstream = Some(val),
                "update_url" | "updateUrl" | "update-url" if fm.update_url.is_none() => {
                    fm.update_url = Some(val);
                }
                _ => {}
            }
            continue;
        }
        match key {
            "name" => fm.name = Some(val),
            "description" => fm.description = Some(val),
            "version" => fm.version = Some(val),
            "source" => fm.source = Some(val),
            "repository" | "repo" => fm.repository = Some(val),
            "upstream" => fm.upstream = Some(val),
            "update_url" | "updateUrl" | "update-url" => fm.update_url = Some(val),
            "license" => fm.tags.push(format!("license:{val}")),
            _ => {}
        }
    }
    if fm.version.is_none() {
        fm.version = metadata_version;
    }
    fm
}

fn extract_first_prose_line(content: &str) -> String {
    let body = if let Some(rest) = content.trim_start().strip_prefix("---") {
        rest.split_once("\n---").map_or(content, |(_, after)| after)
    } else {
        content
    };
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("```"))
        .unwrap_or("无描述")
        .chars()
        .take(180)
        .collect()
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RawExternalMcpExec {
    pub command_or_url: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub env_keys: BTreeSet<String>,
    pub enabled: bool,
}

fn compute_mcp_equivalence_hash(
    transport: &str,
    command_or_url: &str,
    args: &[String],
    env_pairs: &BTreeMap<String, String>,
    headers: &BTreeMap<String, String>,
) -> String {
    let mut buf = format!("t={transport}\ncmd={command_or_url}\n");
    for a in args {
        buf.push_str("arg=");
        buf.push_str(a);
        buf.push('\n');
    }
    for (k, v) in env_pairs {
        buf.push_str("env:");
        buf.push_str(k);
        buf.push('=');
        buf.push_str(v);
        buf.push('\n');
    }
    for (k, v) in headers {
        buf.push_str("hdr:");
        buf.push_str(k);
        buf.push('=');
        buf.push_str(v);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

fn parse_json_mcp_entry(
    name: &str,
    val: &Value,
    source: &str,
    source_label: &str,
    scope: &str,
    project_path: Option<String>,
    config_file: &Path,
) -> Option<DiscoveredMcpRecord> {
    let obj = val.as_object()?;
    let raw_type = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let url = obj.get("url").and_then(Value::as_str).unwrap_or("").trim();
    let cmd = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let transport = if raw_type == "sse" {
        "sse"
    } else if raw_type == "http"
        || raw_type == "streamable_http"
        || (!url.is_empty() && cmd.is_empty())
    {
        "streamable_http"
    } else {
        "stdio"
    };
    let raw_cmd_or_url = if !cmd.is_empty() {
        cmd
    } else if !url.is_empty() {
        url
    } else {
        return None;
    };
    let command_or_url = sanitize_mcp_command_or_url(raw_cmd_or_url);
    let raw_args: Vec<String> = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let args = sanitize_mcp_args(&raw_args);
    // 严格只保留 env 键名，未脱敏值仅在内存中用于计算不透明 equivalence_hash，绝不落盘或序列化。
    let raw_env: BTreeMap<String, String> = obj
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let raw_headers: BTreeMap<String, String> = obj
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let equivalence_hash =
        compute_mcp_equivalence_hash(transport, raw_cmd_or_url, &raw_args, &raw_env, &raw_headers);
    let mut env_keys: Vec<String> = obj
        .get("env")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    env_keys.sort();
    let enabled = obj.get("disabled").and_then(Value::as_bool) != Some(true);
    let seed = format!(
        "{source}:{scope}:{}:{name}",
        project_path.as_deref().unwrap_or("")
    );
    let id = format!("mcp-ext-{source}-{}", &sha256_hex(seed.as_bytes())[..12]);
    Some(DiscoveredMcpRecord {
        id,
        name: name.to_string(),
        source: source.to_string(),
        source_label: source_label.to_string(),
        read_only: true,
        scope: scope.to_string(),
        project_path,
        config_path: config_file.display().to_string(),
        transport: transport.to_string(),
        command_or_url,
        args,
        env_keys,
        connection_status: "external_readonly".into(),
        config_enabled: enabled,
        declared_tools: vec![],
        declared_resources: vec![],
        declared_prompts: vec![],
        stage: CapabilityStage::Discovered,
        authorized: false,
        last_error: None,
        effective_policy: "allow".into(),
        requires_approval: false,
        equivalence_hash,
    })
}

pub(crate) fn parse_codex_toml_raw_map(raw: &str) -> (BTreeMap<String, RawExternalMcpExec>, usize) {
    #[derive(Default)]
    struct RawCodexBuilder {
        command: String,
        url: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        headers: BTreeMap<String, String>,
        env_keys: BTreeSet<String>,
        enabled: bool,
    }

    let mut servers: BTreeMap<String, RawCodexBuilder> = BTreeMap::new();
    let mut plugins_count = 0usize;
    let mut current_section = String::new();

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_string();
            if current_section.starts_with("plugins.") {
                plugins_count += 1;
            }
            if let Some(rest) = current_section.strip_prefix("mcp_servers.") {
                let server_name = rest
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .trim_matches('"')
                    .trim_matches('\'');
                if !server_name.is_empty() {
                    servers
                        .entry(server_name.to_string())
                        .or_insert_with(|| RawCodexBuilder {
                            enabled: true,
                            ..RawCodexBuilder::default()
                        });
                }
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val_str = v.trim();
        let Some(rest) = current_section.strip_prefix("mcp_servers.") else {
            continue;
        };
        let mut parts = rest.splitn(2, '.');
        let server_name = parts
            .next()
            .unwrap_or("")
            .trim_matches('"')
            .trim_matches('\'');
        let sub = parts.next().map(str::trim);
        let Some(entry) = servers.get_mut(server_name) else {
            continue;
        };
        let unquoted_key = key.trim_matches('"').trim_matches('\'').to_string();
        if sub == Some("env") {
            entry.env_keys.insert(unquoted_key.clone());
            entry.env.insert(unquoted_key, strip_toml_string(val_str));
            continue;
        }
        if matches!(sub, Some("http_headers" | "headers")) {
            entry
                .headers
                .insert(unquoted_key, strip_toml_string(val_str));
            continue;
        }
        if sub.is_some() {
            continue;
        }
        match key {
            "command" => entry.command = strip_toml_string(val_str),
            "url" => entry.url = strip_toml_string(val_str),
            "enabled" => entry.enabled = val_str != "false",
            "args" => entry.args = parse_toml_string_array(val_str),
            "env_vars" => {
                for item in parse_toml_string_array(val_str) {
                    entry.env_keys.insert(item);
                }
            }
            "bearer_token_env_var" => {
                let var_name = strip_toml_string(val_str);
                if !var_name.is_empty() {
                    entry.env_keys.insert(var_name);
                }
            }
            "env" => {
                for (ek, ev) in parse_toml_inline_table(val_str) {
                    entry.env_keys.insert(ek.clone());
                    entry.env.insert(ek, ev);
                }
            }
            "http_headers" | "headers" => {
                for (hk, hv) in parse_toml_inline_table(val_str) {
                    entry.headers.insert(hk, hv);
                }
            }
            _ => {}
        }
    }

    let resolved = servers
        .into_iter()
        .filter_map(|(name, item)| {
            let command_or_url = if !item.command.is_empty() {
                item.command
            } else {
                item.url
            };
            if command_or_url.trim().is_empty() {
                return None;
            }
            Some((
                name,
                RawExternalMcpExec {
                    command_or_url,
                    args: item.args,
                    env: item.env,
                    headers: item.headers,
                    env_keys: item.env_keys,
                    enabled: item.enabled,
                },
            ))
        })
        .collect();
    (resolved, plugins_count)
}

fn parse_toml_inline_table(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let trimmed = strip_toml_comment(raw).trim();
    let Some(inner) = trimmed
        .strip_prefix('{')
        .and_then(|s| s.rsplit_once('}').map(|(a, _)| a))
    else {
        return out;
    };
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            cur.push(ch);
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == ',' && !in_single && !in_double {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    for pair in parts {
        if let Some((k, v)) = pair.split_once('=') {
            let key = k.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() {
                out.insert(key, strip_toml_string(v));
            }
        }
    }
    out
}

fn parse_codex_config_toml(raw: &str, config_path: &Path) -> (Vec<DiscoveredMcpRecord>, usize) {
    let (servers, plugins_count) = parse_codex_toml_raw_map(raw);
    let mut out = Vec::new();
    for (name, item) in servers {
        let trimmed = item.command_or_url.trim();
        let transport = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            "streamable_http"
        } else {
            "stdio"
        };
        let command_or_url = sanitize_mcp_command_or_url(&item.command_or_url);
        if command_or_url.is_empty() {
            continue;
        }
        let equivalence_hash = compute_mcp_equivalence_hash(
            transport,
            &item.command_or_url,
            &item.args,
            &item.env,
            &item.headers,
        );
        let id = format!(
            "mcp-ext-codex-{}",
            &sha256_hex(format!("codex:global:{name}").as_bytes())[..12]
        );
        out.push(DiscoveredMcpRecord {
            id,
            name,
            source: "codex".into(),
            source_label: "Codex".into(),
            read_only: true,
            scope: "global".into(),
            project_path: None,
            config_path: config_path.display().to_string(),
            transport: transport.into(),
            command_or_url,
            args: sanitize_mcp_args(&item.args),
            env_keys: item.env_keys.into_iter().collect(),
            connection_status: "external_readonly".into(),
            config_enabled: item.enabled,
            declared_tools: vec![],
            declared_resources: vec![],
            declared_prompts: vec![],
            stage: CapabilityStage::Discovered,
            authorized: false,
            last_error: None,
            effective_policy: "allow".into(),
            requires_approval: false,
            equivalence_hash,
        });
    }
    (out, plugins_count)
}

fn strip_toml_comment(raw: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_single && !in_double {
            return &raw[..idx];
        }
    }
    raw
}

fn strip_toml_string(raw: &str) -> String {
    let s = strip_toml_comment(raw).trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        return s[1..s.len() - 1].to_string();
    }
    s.to_string()
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = strip_toml_comment(raw).trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.rsplit_once(']').map(|(a, _)| a))
        .unwrap_or(trimmed);
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            cur.push(ch);
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == ',' && !in_single && !in_double {
            let val = strip_toml_string(&cur);
            if !val.is_empty() {
                items.push(val);
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let tail = strip_toml_string(&cur);
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

fn is_sensitive_key_name(key: &str) -> bool {
    let norm: String = key
        .trim()
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    matches!(
        norm.as_str(),
        "key"
            | "apikey"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "sessiontoken"
            | "secret"
            | "clientsecret"
            | "password"
            | "passwd"
            | "pwd"
            | "auth"
            | "authorization"
            | "bearer"
            | "credential"
            | "credentials"
            | "sig"
            | "signature"
            | "privatekey"
            | "xapikey"
            | "dsn"
            | "connectionstring"
    ) || norm.ends_with("apikey")
        || norm.ends_with("token")
        || norm.ends_with("secret")
        || norm.ends_with("password")
        || norm.ends_with("passwd")
}

fn looks_like_secret_value(raw: &str) -> bool {
    let v = raw.trim().trim_matches('"').trim_matches('\'');
    if v.is_empty() || v == "<REDACTED>" {
        return false;
    }
    let prefixes = [
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "AIza",
        "AKIA",
        "ASIA",
        "Bearer ",
        "bearer ",
        "Basic ",
        "basic ",
    ];
    if prefixes.iter().any(|p| v.starts_with(p)) {
        return true;
    }
    v.starts_with("eyJ") && v.matches('.').count() >= 2 && v.len() > 24
}

fn sanitize_url_like(raw: &str) -> String {
    let Some(scheme_pos) = raw.find("://") else {
        return raw.to_string();
    };
    let scheme = &raw[..scheme_pos];
    if !scheme
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return raw.to_string();
    }
    let after_scheme = &raw[scheme_pos + 3..];
    let tail_idx = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..tail_idx];
    let tail = &after_scheme[tail_idx..];

    let sanitized_auth = if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
        if let Some((user, _pass)) = userinfo.split_once(':') {
            format!("{user}:<REDACTED>@{hostport}")
        } else {
            format!("<REDACTED>@{hostport}")
        }
    } else {
        authority.to_string()
    };

    let (path_and_query, fragment) = match tail.split_once('#') {
        Some((pq, frag)) => (pq, Some(frag)),
        None => (tail, None),
    };
    let sanitized_pq = match path_and_query.split_once('?') {
        Some((path, query)) => {
            let pairs: Vec<String> = query
                .split('&')
                .map(|part| match part.split_once('=') {
                    Some((k, v)) if is_sensitive_key_name(k) || looks_like_secret_value(v) => {
                        format!("{k}=<REDACTED>")
                    }
                    Some((k, v)) => format!("{k}={v}"),
                    None => part.to_string(),
                })
                .collect();
            format!("{path}?{}", pairs.join("&"))
        }
        None => path_and_query.to_string(),
    };
    let sanitized_frag = match fragment {
        Some(frag) if looks_like_secret_value(frag) || frag.contains("token=") => {
            "#<REDACTED>".to_string()
        }
        Some(frag) => format!("#{frag}"),
        None => String::new(),
    };
    format!("{scheme}://{sanitized_auth}{sanitized_pq}{sanitized_frag}")
}

/// 脱敏 MCP 命令或 URL（剥离 URL userinfo 密码、敏感 query 参数与内联密钥）。
#[must_use]
pub(crate) fn sanitize_mcp_command_or_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        return sanitize_url_like(trimmed);
    }
    if looks_like_secret_value(trimmed) {
        return "<REDACTED>".to_string();
    }
    trimmed.to_string()
}

fn is_header_flag(arg: &str) -> bool {
    matches!(arg.trim(), "-H" | "--header")
}

fn is_secret_value_flag(arg: &str) -> bool {
    let trimmed = arg.trim();
    if trimmed.contains('=') {
        return false;
    }
    if matches!(trimmed, "-u" | "--user" | "-k") {
        return true;
    }
    trimmed.starts_with("--") && is_sensitive_key_name(trimmed)
}

fn sanitize_header_pair(val: &str) -> String {
    if let Some((hdr_name, hdr_val)) = val.split_once(':') {
        let name_norm = hdr_name.trim().to_ascii_lowercase();
        if matches!(
            name_norm.as_str(),
            "authorization"
                | "proxy-authorization"
                | "x-api-key"
                | "api-key"
                | "x-auth-token"
                | "cookie"
                | "set-cookie"
        ) || is_sensitive_key_name(&name_norm)
            || looks_like_secret_value(hdr_val.trim())
        {
            return format!("{hdr_name}: <REDACTED>");
        }
    }
    if looks_like_secret_value(val) {
        return "<REDACTED>".to_string();
    }
    sanitize_url_like(val)
}

/// 脱敏 MCP CLI 参数（覆盖 `--api-key xxx`、`--token=xxx`、`--header Authorization: ...`、`KEY=val` 与 DSN）。
#[must_use]
pub(crate) fn sanitize_mcp_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next_secret = false;
    let mut redact_next_header = false;
    for arg in args {
        if redact_next_secret {
            out.push("<REDACTED>".to_string());
            redact_next_secret = false;
            continue;
        }
        if redact_next_header {
            out.push(sanitize_header_pair(arg));
            redact_next_header = false;
            continue;
        }
        if let Some((lhs, rhs)) = arg.split_once('=') {
            if is_header_flag(lhs) {
                out.push(format!("{lhs}={}", sanitize_header_pair(rhs)));
                continue;
            }
            if is_sensitive_key_name(lhs) || looks_like_secret_value(rhs) {
                out.push(format!("{lhs}=<REDACTED>"));
                continue;
            }
            out.push(format!("{lhs}={}", sanitize_mcp_command_or_url(rhs)));
            continue;
        }
        if is_header_flag(arg) {
            out.push(arg.clone());
            redact_next_header = true;
            continue;
        }
        if is_secret_value_flag(arg) {
            out.push(arg.clone());
            redact_next_secret = true;
            continue;
        }
        let header_sanitized = sanitize_header_pair(arg);
        if header_sanitized != arg.as_str() {
            out.push(header_sanitized);
            continue;
        }
        out.push(sanitize_mcp_command_or_url(arg));
    }
    out
}

fn validate_conflict_resolutions(
    conflicts: &[ConflictGroup],
    skills: &[DiscoveredSkillRecord],
    resolutions: &mut [ConflictResolutionRecord],
) -> bool {
    let mut changed = false;
    let conflict_map: BTreeMap<&str, &ConflictGroup> = conflicts
        .iter()
        .map(|c| (c.conflict_key.as_str(), c))
        .collect();
    let skill_map: BTreeMap<&str, &DiscoveredSkillRecord> =
        skills.iter().map(|s| (s.id.as_str(), s)).collect();

    for res in resolutions {
        let prev_stale = res.stale;
        let prev_reason = res.stale_reason.clone();
        if let Some(group) = conflict_map.get(res.conflict_key.as_str()) {
            let current_hashes: BTreeMap<String, String> = group
                .variants
                .iter()
                .map(|v| (v.skill_id.clone(), v.content_hash.clone()))
                .collect();
            let current_pkg_hashes: BTreeMap<String, String> = group
                .variants
                .iter()
                .map(|v| {
                    (
                        v.skill_id.clone(),
                        skill_variant_package_hash(&skill_map, &v.skill_id, &v.content_hash),
                    )
                })
                .collect();
            if matches!(res.strategy.as_str(), "dismissed" | "ignored") {
                res.stale = false;
                res.stale_reason = None;
            } else if res.strategy == "canonical"
                && !res
                    .canonical_skill_id
                    .as_deref()
                    .is_some_and(|cid| current_hashes.contains_key(cid))
            {
                res.stale = true;
                res.stale_reason = Some("原选定的规范版本已不存在，请重新选择".into());
            } else if !res.resolved_variant_package_hashes.is_empty() {
                if res.resolved_variant_package_hashes != current_pkg_hashes {
                    res.stale = true;
                    res.stale_reason =
                        Some("冲突来源 Skill 包或变体集合已更新，请重新确认裁决".into());
                } else {
                    res.stale = false;
                    res.stale_reason = None;
                }
            } else if !res.resolved_variant_hashes.is_empty() {
                if res.resolved_variant_hashes != current_hashes {
                    res.stale = true;
                    res.stale_reason =
                        Some("冲突来源的内容或变体集合已更新，请重新确认裁决".into());
                } else {
                    res.stale = false;
                    res.stale_reason = None;
                }
            } else if res.resolved_at > 0
                && group
                    .variants
                    .iter()
                    .filter_map(|v| skill_map.get(v.skill_id.as_str()))
                    .any(|s| s.updated_at > res.resolved_at)
            {
                res.stale = true;
                res.stale_reason = Some("冲突来源文件在裁决后发生变化，请重新确认裁决".into());
            }
        } else if !res.resolved_variant_package_hashes.is_empty() {
            let all_unchanged =
                res.resolved_variant_package_hashes
                    .iter()
                    .all(|(sid, pkg_hash)| {
                        skill_map.get(sid.as_str()).is_some_and(|s| {
                            let cur = if s.package_hash.is_empty() {
                                &s.content_hash
                            } else {
                                &s.package_hash
                            };
                            cur == pkg_hash
                        })
                    });
            if !all_unchanged {
                res.stale = true;
                res.stale_reason = Some("原冲突变体包已被修改或移除".into());
            }
        } else if !res.resolved_variant_hashes.is_empty() {
            // 若原冲突中的某一变体被删改导致冲突状态解除，检查原变体内容是否仍原样存在。
            let all_unchanged = res.resolved_variant_hashes.iter().all(|(sid, hash)| {
                skill_map
                    .get(sid.as_str())
                    .is_some_and(|s| &s.content_hash == hash)
            });
            if !all_unchanged {
                res.stale = true;
                res.stale_reason = Some("原冲突变体来源已被修改或移除".into());
            }
        }
        if res.stale != prev_stale || res.stale_reason != prev_reason {
            changed = true;
        }
    }
    changed
}

fn skill_variant_package_hash(
    skill_map: &BTreeMap<&str, &DiscoveredSkillRecord>,
    skill_id: &str,
    fallback_content_hash: &str,
) -> String {
    skill_map.get(skill_id).map_or_else(
        || fallback_content_hash.to_string(),
        |s| {
            if s.package_hash.is_empty() {
                s.content_hash.clone()
            } else {
                s.package_hash.clone()
            }
        },
    )
}

#[must_use]
pub fn default_builtin_handler_ids() -> BTreeSet<String> {
    [
        "qioqio.capabilities.list",
        "qioqio.skills.search",
        "qioqio.skills.describe",
        "qioqio.skills.load",
        "qioqio.tools.search",
        "qioqio.tools.schema",
        "qioqio.tools.read_output",
        "qioqio.runtime.status",
        "qioqio.agents.list",
        "qioqio.requests.recent",
        "qioqio.policy.dry_run",
        "qioqio.fs.list_dir",
        "qioqio.fs.find_files",
        "qioqio.fs.read_file",
        "qioqio.fs.search",
        "qioqio.fs.edit_file",
        "qioqio.fs.write_file",
        "qioqio.git.status",
        "qioqio.git.diff",
        "qioqio.git.log",
        "qioqio.shell.exec",
        "qioqio.clipboard.read",
        "qioqio.clipboard.write",
        "qioqio.http.local_request",
        "qioqio.schedule.manage",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// 判断是否为内置只读能力发现工具（`defaultToolPolicy == "ask"` 下仍允许自主发现，除非显式 Ask/Deny）。
#[must_use]
pub fn is_builtin_discovery_tool(tool: &DiscoveredToolRecord) -> bool {
    tool.origin == "builtin"
        && matches!(
            tool.id.as_str(),
            "tool-builtin-capabilities-list"
                | "tool-builtin-skills-search"
                | "tool-builtin-skills-describe"
                | "tool-builtin-skills-load"
                | "tool-builtin-tools-search"
                | "tool-builtin-tools-schema"
                | "tool-builtin-tools-read-output"
        )
}

/// 计算 MCP Server 下单个声明 Tool 的无冲突稳定 ID（同 Server 内归一化重名时自动追加哈希后缀）。
#[must_use]
pub fn mcp_tool_id_for_item(
    server_id: &str,
    tool_name: &str,
    all_items: &[McpDeclaredItem],
) -> String {
    let slug = normalize_skill_name(tool_name);
    let collision_count = all_items
        .iter()
        .filter(|item| normalize_skill_name(&item.name) == slug)
        .count();
    if collision_count > 1 {
        let suffix = &sha256_hex(tool_name.as_bytes())[..6];
        format!("tool-mcp-{server_id}-{slug}-{suffix}")
    } else {
        format!("tool-mcp-{server_id}-{slug}")
    }
}

fn builtin_tool_record(
    id: &str,
    name: &str,
    description: &str,
    origin: &str,
    execution_source: &str,
    read_only: bool,
    schema: Value,
) -> DiscoveredToolRecord {
    DiscoveredToolRecord {
        id: id.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        origin: origin.to_string(),
        source: "qioqio".into(),
        source_label: if origin == "builtin" {
            "QioQio Discovery".into()
        } else {
            "QioQio Native".into()
        },
        execution_source: execution_source.to_string(),
        runtime_status: "runtime_builtin".into(),
        parent_mcp_id: None,
        parent_plugin_id: None,
        read_only,
        schema,
        stage: CapabilityStage::Registered,
        callable: false,
        has_handler: true,
        version: "1.0.0".into(),
        blocked_reason: None,
        effective_policy: "ask".into(),
        requires_approval: origin != "builtin",
    }
}

fn build_tools_catalog(
    plugins: &[PluginRecord],
    mcp_servers: &[DiscoveredMcpRecord],
) -> Vec<DiscoveredToolRecord> {
    let mut tools = vec![
        builtin_tool_record(
            "tool-builtin-capabilities-list",
            "qioqio.capabilities.list",
            "列出当前生效的 Skills、Tools 与已连接 MCP Server 目录摘要",
            "builtin",
            "qioqio-daemon::ToolRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["all", "skills", "tools", "mcp"] },
                    "callableOnly": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-skills-search",
            "qioqio.skills.search",
            "按关键词搜索当前可调用的 Skill 元数据目录（不直接注入正文）",
            "builtin",
            "qioqio-daemon::SkillRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-skills-describe",
            "qioqio.skills.describe",
            "查询指定 Skill 的摘要、来源版本以及包内 references/resources/scripts 资产清单",
            "builtin",
            "qioqio-daemon::SkillRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "skillId": { "type": "string", "minLength": 1 }
                },
                "required": ["skillId"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-skills-load",
            "qioqio.skills.load",
            "按需加载指定 Skill 的 SKILL.md 正文或包内受限参考文件（scripts 只读不可执行）",
            "builtin",
            "qioqio-daemon::SkillRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "skillId": { "type": "string", "minLength": 1 },
                    "referencePath": { "type": "string" }
                },
                "required": ["skillId"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-tools-search",
            "qioqio.tools.search",
            "搜索当前已注册执行器并允许调用的工具清单",
            "builtin",
            "qioqio-daemon::ToolRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-tools-schema",
            "qioqio.tools.schema",
            "获取指定可执行工具的完整 Input Schema 与权限状态",
            "builtin",
            "qioqio-daemon::ToolRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "toolIdOrName": { "type": "string", "minLength": 1 }
                },
                "required": ["toolIdOrName"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-builtin-tools-read-output",
            "qioqio.tools.read_output",
            "按字符偏移分页读取被压缩或截断的大工具完整输出",
            "builtin",
            "qioqio-daemon::ToolRuntime",
            true,
            json!({
                "type": "object",
                "properties": {
                    "outputId": { "type": "string", "minLength": 1 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 256, "maximum": 26000 }
                },
                "required": ["outputId"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-runtime-status",
            "qioqio.runtime.status",
            "只读查询 QioQio 运行态、全局流量模式、HTTPS 拦截与当前 Capability Revision",
            "native",
            "qioqio-daemon::RuntimeStatusTool",
            true,
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-agents-list",
            "qioqio.agents.list",
            "只读查询统一 Agent Registry 中已注册的 CLI / Desktop / Web Agent 列表",
            "native",
            "qioqio-daemon::AgentsListTool",
            true,
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["cli", "desktop", "web", "custom", "unknown"] }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-requests-recent",
            "qioqio.requests.recent",
            "只读查询最近经过 QioQio Gateway 的脱敏请求元数据摘要",
            "native",
            "qioqio-daemon::RequestsRecentTool",
            true,
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-policy-dry-run",
            "qioqio.policy.dry_run",
            "针对目标主机/端口/Agent 试运行 QioQio 路由决策并解释匹配原因",
            "native",
            "qioqio-daemon::PolicyDryRunTool",
            true,
            json!({
                "type": "object",
                "properties": {
                    "host": { "type": "string", "minLength": 1 },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "agentId": { "type": "string" }
                },
                "required": ["host", "port"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-list-dir",
            "qioqio.fs.list_dir",
            "列出工作区白名单目录内的文件与子目录结构（自动跳过依赖与构建产物目录）",
            "native",
            "qioqio-daemon::LocalFsTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "maxDepth": { "type": "integer", "minimum": 1, "maximum": 5 },
                    "maxEntries": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "includeHidden": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-find-files",
            "qioqio.fs.find_files",
            "在工作区白名单目录内按 glob 模式查找文件（如 **/*.rs、src/*.ts）",
            "native",
            "qioqio-daemon::LocalFsTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "minLength": 1 },
                    "path": { "type": "string" },
                    "maxResults": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "includeHidden": { "type": "boolean" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-read-file",
            "qioqio.fs.read_file",
            "按起止行号读取工作区白名单目录内的文本文件（自动拒绝敏感凭证与二进制文件）",
            "native",
            "qioqio-daemon::LocalFsTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "startLine": { "type": "integer", "minimum": 1 },
                    "endLine": { "type": "integer", "minimum": 1 },
                    "maxBytes": { "type": "integer", "minimum": 256, "maximum": 64000 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-search",
            "qioqio.fs.search",
            "在工作区白名单目录内按文本或正则搜索文件内容，返回命中文件路径、行号与片段",
            "native",
            "qioqio-daemon::LocalFsTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1 },
                    "path": { "type": "string" },
                    "filePattern": { "type": "string" },
                    "isRegex": { "type": "boolean" },
                    "caseSensitive": { "type": "boolean" },
                    "maxMatches": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-edit-file",
            "qioqio.fs.edit_file",
            "精准替换工作区白名单目录内文件中的指定文本片段（原子写入，审批时展示 Diff）",
            "native",
            "qioqio-daemon::LocalFsTools",
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "oldText": { "type": "string", "minLength": 1 },
                    "newText": { "type": "string" },
                    "replaceAll": { "type": "boolean" }
                },
                "required": ["path", "oldText", "newText"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-fs-write-file",
            "qioqio.fs.write_file",
            "在工作区白名单目录内新建或覆写文本文件（默认禁止意外覆盖，审批时展示预览）",
            "native",
            "qioqio-daemon::LocalFsTools",
            false,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "content": { "type": "string" },
                    "overwrite": { "type": "boolean" },
                    "createDirs": { "type": "boolean" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-git-status",
            "qioqio.git.status",
            "只读查询工作区 Git 仓库当前分支、暂存区、未暂存改动与未跟踪文件",
            "native",
            "qioqio-daemon::LocalGitTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-git-diff",
            "qioqio.git.diff",
            "只读查询工作区 Git 仓库的未提交变更、暂存区或指定提交的 Diff",
            "native",
            "qioqio-daemon::LocalGitTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "staged": { "type": "boolean" },
                    "commit": { "type": "string" },
                    "filePath": { "type": "string" },
                    "statOnly": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-git-log",
            "qioqio.git.log",
            "只读查询工作区 Git 仓库最近的提交历史摘要",
            "native",
            "qioqio-daemon::LocalGitTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "filePath": { "type": "string" }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-shell-exec",
            "qioqio.shell.exec",
            "在工作区白名单目录内执行本机 Shell 命令（支持超时控制与输出截断）",
            "native",
            "qioqio-daemon::LocalShellTool",
            false,
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "minLength": 1 },
                    "cwd": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 1000, "maximum": 120000 }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-clipboard-read",
            "qioqio.clipboard.read",
            "读取当前系统剪贴板文本内容（受隐私保护，auto 模式下仍需人工确认）",
            "native",
            "qioqio-daemon::LocalClipboardTools",
            true,
            json!({
                "type": "object",
                "properties": {
                    "maxChars": { "type": "integer", "minimum": 64, "maximum": 64000 }
                },
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-clipboard-write",
            "qioqio.clipboard.write",
            "将文本内容写入当前系统剪贴板",
            "native",
            "qioqio-daemon::LocalClipboardTools",
            false,
            json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string" }
                },
                "required": ["content"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-http-local-request",
            "qioqio.http.local_request",
            "向本机回环开发服务（127.0.0.1 / localhost）发起 HTTP 联调请求（禁止访问控制端口与重定向）",
            "native",
            "qioqio-daemon::LocalHttpTool",
            false,
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "minLength": 1 },
                    "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"] },
                    "headers": { "type": "object" },
                    "body": { "type": "string" },
                    "timeoutMs": { "type": "integer", "minimum": 500, "maximum": 30000 }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
        ),
        builtin_tool_record(
            "tool-native-schedule-manage",
            "qioqio.schedule.manage",
            "查询、创建、修改、暂停、恢复、删除或立即触发定时/周期任务（Once / Interval / 5 字段 Cron 含宏与英文名），由 qioqiod 持久调度执行",
            "native",
            "qioqio-daemon::ScheduleStore",
            false,
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "history", "create", "update", "pause", "resume", "delete", "run_now"] },
                    "id": { "type": "string" },
                    "projectId": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "threadId": { "type": "string" },
                    "sessionMode": { "type": "string", "enum": ["reuse_thread", "new_thread_each_run"] },
                    "sessionDir": { "type": "string" },
                    "title": { "type": "string" },
                    "prompt": { "type": "string" },
                    "triggerKind": { "type": "string", "enum": ["once", "interval", "cron"] },
                    "runAt": { "type": "string" },
                    "runAtMs": { "type": "integer" },
                    "everySecs": { "type": "integer", "minimum": 60 },
                    "interval": { "type": "string" },
                    "cron": { "type": "string" },
                    "workMode": { "type": "string", "enum": ["plan", "act", "auto", "full_access"] },
                    "enabled": { "type": "boolean" },
                    "tzOffsetSecs": { "type": "integer" },
                    "maxRuns": { "type": "integer", "minimum": 1 },
                    "model": { "type": "string" },
                    "provider": { "type": "string" },
                    "profile": { "type": "string" },
                    "executor": { "type": "string" },
                    "maxRetries": { "type": "integer", "minimum": 0, "maximum": 5 },
                    "retryBackoffSecs": { "type": "integer", "minimum": 60, "maximum": 3600 },
                    "webhookUrl": { "type": "string" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
    ];

    // 仅显式声明 `executable_tool` 能力的 Plugin 才会出现在可执行 Tool 目录；
    // 绝不把普通声明式插件的 `configSchema` 伪装成可调用 Tool Schema。
    for p in plugins {
        if !p
            .manifest
            .capabilities
            .iter()
            .any(|c| c == "executable_tool")
        {
            continue;
        }
        let enabled = p.state == PluginLifecycleState::Enabled;
        tools.push(DiscoveredToolRecord {
            id: format!("tool-plugin-{}", p.manifest.plugin_id),
            name: format!("plugin.{}", normalize_skill_name(&p.manifest.plugin_id)),
            description: format!(
                "{}（{}）",
                p.manifest.description,
                if enabled {
                    "插件已启用"
                } else {
                    "插件未启用"
                }
            ),
            origin: "plugin".into(),
            source: p.manifest.plugin_id.clone(),
            source_label: p.manifest.name.clone(),
            execution_source: format!("plugin::{}", p.manifest.adapter_type),
            runtime_status: "plugin_executable".into(),
            parent_mcp_id: None,
            parent_plugin_id: Some(p.manifest.plugin_id.clone()),
            read_only: false,
            schema: p
                .manifest
                .config_schema
                .as_object()
                .filter(|m| m.get("type").and_then(Value::as_str) == Some("object"))
                .map(|_| p.manifest.config_schema.clone())
                .unwrap_or_else(|| json!({ "type": "object" })),
            stage: CapabilityStage::Parsed,
            callable: false,
            has_handler: false,
            version: p.manifest.version.clone(),
            blocked_reason: Some("no_registered_handler".into()),
            effective_policy: "ask".into(),
            requires_approval: true,
        });
    }

    // 仅从真实连接拉取到的 `srv.declared_tools` 构造 MCP Tool；不再伪造 `::metadata` 假工具。
    for srv in mcp_servers {
        for t in &srv.declared_tools {
            let schema = t
                .input_schema
                .clone()
                .unwrap_or_else(|| json!({ "type": "object" }));
            let schema_hash = &sha256_hex(
                serde_json::to_string(&schema)
                    .unwrap_or_default()
                    .as_bytes(),
            )[..10];
            tools.push(DiscoveredToolRecord {
                id: mcp_tool_id_for_item(&srv.id, &t.name, &srv.declared_tools),
                name: t.name.clone(),
                description: t.description.clone(),
                origin: if srv.read_only {
                    "external".into()
                } else {
                    "mcp".into()
                },
                source: srv.source.clone(),
                source_label: format!("{} · {}", srv.source_label, srv.name),
                execution_source: format!("mcp::{}", srv.name),
                runtime_status: if srv.connection_status == "connected" {
                    "mcp_live".into()
                } else {
                    srv.connection_status.clone()
                },
                parent_mcp_id: Some(srv.id.clone()),
                parent_plugin_id: None,
                read_only: srv.read_only,
                schema,
                stage: CapabilityStage::Parsed,
                callable: false,
                has_handler: false,
                version: format!("mcp-{schema_hash}"),
                blocked_reason: Some("mcp_not_connected".into()),
                effective_policy: "ask".into(),
                requires_approval: true,
            });
        }
    }

    tools
}

fn hash_file_streaming(path: &Path) -> Option<[u8; 32]> {
    let mut file = fs::File::open(path).ok()?;
    let mut file_hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        file_hasher.update(&buf[..n]);
    }
    Some(file_hasher.finalize().into())
}

fn scan_skill_package_assets(
    package_dir: &Path,
    skill_md_hash: &str,
    home_dir: Option<&Path>,
) -> (
    Option<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    String,
) {
    let canonical_root =
        fs::canonicalize(package_dir).unwrap_or_else(|_| package_dir.to_path_buf());
    let mut references = collect_package_subdir(&canonical_root, "references", home_dir);
    let mut resources = collect_package_subdir(&canonical_root, "resources", home_dir);
    let mut scripts = collect_package_subdir(&canonical_root, "scripts", home_dir);

    references.sort();
    resources.sort();
    scripts.sort();

    let mut hasher = Sha256::new();
    hasher.update(skill_md_hash.as_bytes());
    for (kind, rel_path) in references
        .iter()
        .map(|p| ("ref", p))
        .chain(resources.iter().map(|p| ("res", p)))
        .chain(scripts.iter().map(|p| ("scr", p)))
    {
        hasher.update(kind.as_bytes());
        hasher.update(b":");
        hasher.update(rel_path.as_bytes());
        hasher.update(b":");
        if let Some(digest) = hash_file_streaming(&canonical_root.join(rel_path)) {
            hasher.update(digest);
        }
    }
    let pkg_hash = {
        use std::fmt::Write;
        let digest = hasher.finalize();
        let mut s = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };

    (
        Some(canonical_root.display().to_string()),
        references,
        resources,
        scripts,
        pkg_hash,
    )
}

fn collect_package_subdir(
    package_root: &Path,
    subdir: &str,
    home_dir: Option<&Path>,
) -> Vec<String> {
    let target = package_root.join(subdir);
    if is_symlink_to_macos_tcc_folder(&target, home_dir) {
        return Vec::new();
    }
    let Ok(canonical_sub) = fs::canonicalize(&target) else {
        return Vec::new();
    };
    if !canonical_sub.starts_with(package_root) || !canonical_sub.is_dir() {
        return Vec::new();
    }
    let mut collected = Vec::new();
    let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    visited_dirs.insert(canonical_sub.clone());
    let mut stack = vec![canonical_sub];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            if collected.len() >= MAX_PACKAGE_FILES_PER_KIND {
                return collected;
            }
            let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if is_symlink_to_macos_tcc_folder(&child, home_dir) {
                continue;
            }
            let Ok(canon_child) = fs::canonicalize(&child) else {
                continue;
            };
            if !canon_child.starts_with(package_root) {
                continue;
            }
            let Ok(meta) = fs::metadata(&canon_child) else {
                continue;
            };
            if meta.is_dir() {
                if visited_dirs.insert(canon_child.clone()) {
                    stack.push(canon_child);
                }
            } else if meta.is_file()
                && let Ok(rel) = canon_child.strip_prefix(package_root)
            {
                collected.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    collected
}

fn merge_live_mcp_states(
    servers: &mut [DiscoveredMcpRecord],
    live_states: &BTreeMap<String, LiveMcpRuntimeState>,
) {
    for srv in servers {
        if let Some(live) = live_states.get(&srv.id) {
            srv.connection_status = live.connection_status.clone();
            srv.declared_tools = live.declared_tools.clone();
            srv.declared_resources = live.declared_resources.clone();
            srv.declared_prompts = live.declared_prompts.clone();
            srv.last_error = live.last_error.clone();
        } else {
            srv.connection_status = if srv.read_only {
                "external_readonly".into()
            } else {
                "config_only".into()
            };
            srv.declared_tools.clear();
            srv.declared_resources.clear();
            srv.declared_prompts.clear();
            srv.last_error = None;
        }
    }
}

fn merge_older_governance_conservatively(
    cur: &CapabilityGovernanceState,
    next: &mut CapabilityGovernanceState,
) {
    let existing_ids: BTreeSet<String> = next.activity.iter().map(|e| e.id.clone()).collect();
    let mut merged_activity = Vec::new();
    for ev in &cur.activity {
        if !existing_ids.contains(&ev.id) {
            merged_activity.push(ev.clone());
        }
    }
    merged_activity.extend(next.activity.clone());
    next.activity = merged_activity;

    for (k, &v) in &cur.skill_enabled {
        if !v {
            next.skill_enabled.insert(k.clone(), false);
        }
    }
    for (k, &v) in &cur.tool_enabled {
        if !v {
            next.tool_enabled.insert(k.clone(), false);
        }
    }
    for (k, v) in &cur.skill_policies {
        if parse_policy_mode(v) == PolicyMode::Deny {
            next.skill_policies.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &cur.tool_policies {
        if parse_policy_mode(v) == PolicyMode::Deny {
            next.tool_policies.insert(k.clone(), v.clone());
        }
    }
    for (k, &v) in &cur.mcp_server_enabled {
        if !v {
            next.mcp_server_enabled.insert(k.clone(), false);
        }
    }
    for (k, &v) in &cur.mcp_tool_enabled {
        if !v {
            next.mcp_tool_enabled.insert(k.clone(), false);
        }
    }
    for (k, &v) in &cur.mcp_authorized {
        if !v {
            next.mcp_authorized.insert(k.clone(), false);
        }
    }
    for key in &cur.dismissed_conflict_keys {
        if !next.dismissed_conflict_keys.contains(key) {
            next.dismissed_conflict_keys.push(key.clone());
        }
    }
    for id in &cur.dismissed_similar_ids {
        if !next.dismissed_similar_ids.contains(id) {
            next.dismissed_similar_ids.push(id.clone());
        }
    }
}

fn recompute_inner_state(guard: &mut CapabilityStateInner, now_ms: u64) -> CapabilityScanOutcome {
    let prev = guard.snapshot.clone();
    let mut next = guard.snapshot.clone();
    next.last_scanned_at = prev.last_scanned_at.max(now_ms);
    merge_live_mcp_states(&mut next.mcp_servers, &guard.live_mcp_states);
    next.tools = build_tools_catalog(&guard.plugins, &next.mcp_servers);
    next.mcp_conflicts = analyze_mcp_conflicts(&next.mcp_servers);
    next.tool_conflicts = analyze_tool_conflicts(&next.tools);

    let (deltas, catalog_changed) = finalize_runtime_snapshot(
        &mut next,
        Some(&prev),
        &guard.plugins,
        &guard.registered_handlers,
        now_ms,
    );
    guard.snapshot = next.clone();
    CapabilityScanOutcome {
        snapshot: next,
        deltas,
        catalog_changed,
    }
}

fn finalize_runtime_snapshot(
    snap: &mut CapabilitySnapshot,
    prev: Option<&CapabilitySnapshot>,
    plugins: &[PluginRecord],
    registered_handlers: &BTreeSet<String>,
    now_ms: u64,
) -> (Vec<CapabilityDelta>, bool) {
    snap.mcp_conflicts = analyze_mcp_conflicts(&snap.mcp_servers);
    snap.tool_conflicts = analyze_tool_conflicts(&snap.tools);
    apply_runtime_stages(snap, plugins, registered_handlers);
    let new_hash = compute_effective_catalog_hash(snap);
    snap.effective_catalog_hash = new_hash.clone();

    let Some(prev) = prev else {
        snap.capability_revision = 1;
        snap.oldest_retained_revision = 0;
        return (Vec::new(), true);
    };

    if new_hash == prev.effective_catalog_hash {
        snap.capability_revision = prev.capability_revision;
        snap.oldest_retained_revision = prev.oldest_retained_revision;
        snap.deltas = prev.deltas.clone();
        return (Vec::new(), false);
    }

    let next_rev = prev.capability_revision.saturating_add(1);
    let new_deltas = compute_catalog_delta(prev, snap, next_rev, now_ms);
    snap.capability_revision = next_rev;
    let mut combined = prev.deltas.clone();
    combined.extend(new_deltas.clone());
    let mut oldest = prev.oldest_retained_revision;
    if combined.len() > MAX_DELTAS {
        let excess = combined.len() - MAX_DELTAS;
        combined.drain(..excess);
        oldest = combined.first().map_or(next_rev, |d| d.revision);
    }
    snap.oldest_retained_revision = oldest;
    snap.deltas = combined;
    (new_deltas, true)
}

fn has_registered_handler_for(
    tool: &DiscoveredToolRecord,
    registered_handlers: &BTreeSet<String>,
) -> bool {
    if tool.parent_mcp_id.is_some() || tool.parent_plugin_id.is_some() {
        registered_handlers.contains(&tool.id)
    } else {
        registered_handlers.contains(&tool.id) || registered_handlers.contains(&tool.name)
    }
}

#[must_use]
pub fn tool_capability_version(tool: &DiscoveredToolRecord) -> String {
    let schema_bytes = serde_json::to_vec(&canonical_json_value(&tool.schema)).unwrap_or_default();
    let hash = &sha256_hex(&schema_bytes)[..12];
    format!("{}:{hash}", tool.version)
}

#[must_use]
pub fn skill_capability_version(skill: &DiscoveredSkillRecord) -> String {
    if skill.package_hash.is_empty() {
        skill.content_hash.clone()
    } else {
        skill.package_hash.clone()
    }
}

fn canonical_json_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut ordered = serde_json::Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for k in keys {
                ordered.insert(k.clone(), canonical_json_value(&map[k]));
            }
            Value::Object(ordered)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonical_json_value).collect()),
        other => other.clone(),
    }
}

fn skill_conflict_block_reason(
    skill: &DiscoveredSkillRecord,
    snap: &CapabilitySnapshot,
) -> Option<String> {
    let gov = &snap.governance;
    let has_conflict = snap
        .conflicts
        .iter()
        .any(|c| c.conflict_key == skill.normalized_name);
    if has_conflict
        && let Some(res) = gov
            .resolutions
            .iter()
            .find(|r| r.conflict_key == skill.normalized_name)
        && !res.stale
    {
        if res.strategy == "canonical"
            && res.canonical_skill_id.as_deref() != Some(skill.id.as_str())
        {
            return Some("suppressed_by_conflict_resolution".into());
        }
        if matches!(res.strategy.as_str(), "disable_all" | "disabled") {
            return Some("disabled_by_conflict_resolution".into());
        }
    }
    if let Some(dup) = snap
        .exact_duplicates
        .iter()
        .find(|d| d.canonical_skill_id != skill.id && d.skill_ids.iter().any(|id| id == &skill.id))
    {
        return Some(format!("duplicate_of:{}", dup.canonical_skill_id));
    }
    None
}

fn evaluate_skill_record(
    skill: &DiscoveredSkillRecord,
    snap: &CapabilitySnapshot,
    agent_id: Option<&str>,
    site_domain: Option<&str>,
    agent_registry_policy: Option<&str>,
) -> PolicyEval<DiscoveredSkillRecord> {
    let gov = &snap.governance;
    let policies = &gov.policies;
    let ver = skill_capability_version(skill);
    let rev = snap.capability_revision;
    let deny = |reason: String| PolicyEval {
        decision: CapabilityDecision::Deny,
        reason,
        revision: rev,
        capability_version: ver.clone(),
        record: Some(skill.clone()),
    };

    if skill.name.trim().is_empty() || skill.content.trim().is_empty() {
        return deny("skill_parse_failed".into());
    }
    if !policies.global.skills_enabled {
        return deny("global_skills_disabled".into());
    }
    if !policies.global.external_discovery_enabled && skill.source != "qioqio" {
        return deny("external_discovery_disabled".into());
    }
    if let Some(conflict_reason) = skill_conflict_block_reason(skill, snap) {
        return deny(conflict_reason);
    }
    let explicit = gov.skill_enabled.get(&skill.id).copied();
    if explicit == Some(false) {
        return deny("skill_disabled".into());
    }
    let item_skill_pol = gov
        .skill_policies
        .get(&skill.id)
        .map(|raw| parse_policy_mode(raw));
    if item_skill_pol == Some(PolicyMode::Deny) {
        return deny("skill_policy_deny".into());
    }
    let item_explicit_allow = explicit == Some(true)
        || matches!(
            item_skill_pol,
            Some(PolicyMode::AlwaysAllow | PolicyMode::Allow)
        );
    let global_mode = parse_policy_mode(&policies.global.default_skill_policy);
    if global_mode == PolicyMode::Deny && !item_explicit_allow {
        return deny("default_skill_policy_deny".into());
    }
    if matches!(
        agent_registry_policy.map(str::trim),
        Some("disabled" | "deny")
    ) {
        return deny("agent_capability_policy_disabled".into());
    }

    let mut matching_webs: Vec<&WebsiteCapabilityPolicy> = Vec::new();
    if let Some(domain) = site_domain {
        let d_norm = domain.trim().to_ascii_lowercase();
        for w in &policies.websites {
            if w.enabled && domain_matches_policy(&w.domain, &d_norm) {
                if parse_policy_mode(&w.skill_policy) == PolicyMode::Deny {
                    return deny(format!("skill denied by website policy ({domain})"));
                }
                matching_webs.push(w);
            }
        }
    }

    let mut matching_agents: Vec<&AgentClientCapabilityPolicy> = Vec::new();
    if let Some(aid) = agent_id {
        for a in &policies.agent_clients {
            if a.enabled && a.agent_id == aid {
                if !a.allowed_sources.is_empty()
                    && !a.allowed_sources.iter().any(|s| s == &skill.source)
                {
                    return deny(format!(
                        "skill source '{}' not in agent allowed_sources",
                        skill.source
                    ));
                }
                if parse_policy_mode(&a.skill_policy) == PolicyMode::Deny {
                    return deny(format!("skill denied by agent policy ({aid})"));
                }
                matching_agents.push(a);
            }
        }
    }

    if item_skill_pol == Some(PolicyMode::AlwaysAllow) {
        return PolicyEval {
            decision: CapabilityDecision::Allow,
            reason: "skill_policy_always_allow".into(),
            revision: rev,
            capability_version: ver,
            record: Some(skill.clone()),
        };
    }
    if item_skill_pol == Some(PolicyMode::Ask) {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "skill_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(skill.clone()),
        };
    }
    if item_skill_pol == Some(PolicyMode::Auto) {
        return PolicyEval {
            decision: CapabilityDecision::Allow,
            reason: "skill_policy_auto".into(),
            revision: rev,
            capability_version: ver,
            record: Some(skill.clone()),
        };
    }

    let scoped_always_allow = matching_webs
        .iter()
        .any(|w| parse_policy_mode(&w.skill_policy) == PolicyMode::AlwaysAllow)
        || matching_agents
            .iter()
            .any(|a| parse_policy_mode(&a.skill_policy) == PolicyMode::AlwaysAllow);
    let scoped_ask = matching_webs
        .iter()
        .any(|w| parse_policy_mode(&w.skill_policy) == PolicyMode::Ask)
        || matching_agents
            .iter()
            .any(|a| parse_policy_mode(&a.skill_policy) == PolicyMode::Ask);
    if scoped_ask && !scoped_always_allow {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "scoped_skill_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(skill.clone()),
        };
    }

    let scoped_explicit_allow = scoped_always_allow
        || matching_webs
            .iter()
            .any(|w| matches!(parse_policy_mode(&w.skill_policy), PolicyMode::Allow | PolicyMode::Auto))
        || matching_agents
            .iter()
            .any(|a| matches!(parse_policy_mode(&a.skill_policy), PolicyMode::Allow | PolicyMode::Auto));

    if global_mode == PolicyMode::Ask && !item_explicit_allow && !scoped_explicit_allow {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "default_skill_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(skill.clone()),
        };
    }

    PolicyEval {
        decision: CapabilityDecision::Allow,
        reason: "policy_allow".into(),
        revision: rev,
        capability_version: ver,
        record: Some(skill.clone()),
    }
}

fn evaluate_mcp_record(
    srv: &DiscoveredMcpRecord,
    snap: &CapabilitySnapshot,
    agent_id: Option<&str>,
    site_domain: Option<&str>,
    agent_registry_policy: Option<&str>,
) -> PolicyEval<DiscoveredMcpRecord> {
    let gov = &snap.governance;
    let policies = &gov.policies;
    let rev = snap.capability_revision;
    let ver = srv.connection_status.clone();
    let deny = |reason: String| PolicyEval {
        decision: CapabilityDecision::Deny,
        reason,
        revision: rev,
        capability_version: ver.clone(),
        record: Some(srv.clone()),
    };

    if !policies.global.mcp_enabled {
        return deny("global_mcp_disabled".into());
    }
    if !policies.global.external_discovery_enabled && srv.source != "qioqio" {
        return deny("external_discovery_disabled".into());
    }
    let authorized = !srv.read_only || gov.mcp_authorized.get(&srv.id).copied() == Some(true);
    if !authorized {
        return deny("mcp_not_authorized".into());
    }
    let explicit = gov.mcp_server_enabled.get(&srv.id).copied();
    let server_pol = policies
        .mcp_servers
        .iter()
        .find(|p| p.server_id == srv.id)
        .map(|p| parse_policy_mode(&p.mode));

    if server_pol == Some(PolicyMode::Deny) {
        return deny("mcp_server_policy_deny".into());
    }
    if explicit == Some(false) {
        return deny("mcp_server_disabled".into());
    }
    if explicit.is_none() && !srv.config_enabled {
        return deny("mcp_config_disabled".into());
    }
    let global_mcp_mode = parse_policy_mode(&policies.global.default_mcp_policy);
    if global_mcp_mode == PolicyMode::Deny
        && !matches!(
            server_pol,
            Some(PolicyMode::AlwaysAllow | PolicyMode::Allow)
        )
        && explicit != Some(true)
    {
        return deny("default_mcp_policy_deny".into());
    }
    if matches!(
        agent_registry_policy.map(str::trim),
        Some("disabled" | "deny")
    ) {
        return deny("agent_capability_policy_disabled".into());
    }

    let mut matching_webs: Vec<&WebsiteCapabilityPolicy> = Vec::new();
    if let Some(domain) = site_domain {
        let d_norm = domain.trim().to_ascii_lowercase();
        for w in &policies.websites {
            if w.enabled && domain_matches_policy(&w.domain, &d_norm) {
                if parse_policy_mode(&w.mcp_policy) == PolicyMode::Deny {
                    return deny(format!("mcp denied by website policy ({domain})"));
                }
                matching_webs.push(w);
            }
        }
    }

    let mut matching_agents: Vec<&AgentClientCapabilityPolicy> = Vec::new();
    if let Some(aid) = agent_id {
        for a in &policies.agent_clients {
            if a.enabled && a.agent_id == aid {
                if !a.allowed_sources.is_empty()
                    && !a.allowed_sources.iter().any(|s| s == &srv.source)
                {
                    return deny(format!(
                        "mcp source '{}' not in agent allowed_sources",
                        srv.source
                    ));
                }
                if parse_policy_mode(&a.mcp_policy) == PolicyMode::Deny {
                    return deny(format!("mcp denied by agent policy ({aid})"));
                }
                matching_agents.push(a);
            }
        }
    }

    if server_pol == Some(PolicyMode::AlwaysAllow) {
        return PolicyEval {
            decision: CapabilityDecision::Allow,
            reason: "mcp_policy_always_allow".into(),
            revision: rev,
            capability_version: ver,
            record: Some(srv.clone()),
        };
    }

    let scoped_always_allow = matching_webs
        .iter()
        .any(|w| parse_policy_mode(&w.mcp_policy) == PolicyMode::AlwaysAllow)
        || matching_agents
            .iter()
            .any(|a| parse_policy_mode(&a.mcp_policy) == PolicyMode::AlwaysAllow);
    if server_pol == Some(PolicyMode::Ask)
        || (!scoped_always_allow
            && (matching_webs
                .iter()
                .any(|w| parse_policy_mode(&w.mcp_policy) == PolicyMode::Ask)
                || matching_agents
                    .iter()
                    .any(|a| parse_policy_mode(&a.mcp_policy) == PolicyMode::Ask)))
    {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "mcp_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(srv.clone()),
        };
    }

    let scoped_explicit_allow = scoped_always_allow
        || matching_webs
            .iter()
            .any(|w| matches!(parse_policy_mode(&w.mcp_policy), PolicyMode::Allow | PolicyMode::Auto))
        || matching_agents
            .iter()
            .any(|a| matches!(parse_policy_mode(&a.mcp_policy), PolicyMode::Allow | PolicyMode::Auto));

    if global_mcp_mode == PolicyMode::Ask
        && !matches!(
            server_pol,
            Some(PolicyMode::AlwaysAllow | PolicyMode::Allow | PolicyMode::Auto)
        )
        && explicit != Some(true)
        && !scoped_explicit_allow
    {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "default_mcp_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(srv.clone()),
        };
    }

    PolicyEval {
        decision: CapabilityDecision::Allow,
        reason: "policy_allow".into(),
        revision: rev,
        capability_version: ver,
        record: Some(srv.clone()),
    }
}

fn evaluate_tool_record(
    tool: &DiscoveredToolRecord,
    snap: &CapabilitySnapshot,
    plugins: &[PluginRecord],
    registered_handlers: &BTreeSet<String>,
    agent_id: Option<&str>,
    site_domain: Option<&str>,
    agent_registry_policy: Option<&str>,
) -> PolicyEval<DiscoveredToolRecord> {
    let gov = &snap.governance;
    let policies = &gov.policies;
    let rev = snap.capability_revision;
    let ver = tool_capability_version(tool);
    let deny = |reason: String| PolicyEval {
        decision: CapabilityDecision::Deny,
        reason,
        revision: rev,
        capability_version: ver.clone(),
        record: Some(tool.clone()),
    };

    if !has_registered_handler_for(tool, registered_handlers) {
        return deny(if tool.parent_mcp_id.is_some() {
            "mcp_handler_not_registered".into()
        } else {
            "no_registered_handler".into()
        });
    }
    if !policies.global.tools_enabled {
        return deny("global_tools_disabled".into());
    }
    if !policies.global.external_discovery_enabled && tool.source != "qioqio" {
        return deny("external_discovery_disabled".into());
    }
    if let Some(plugin_id) = &tool.parent_plugin_id {
        let enabled = plugins.iter().any(|p| {
            p.manifest.plugin_id == *plugin_id && p.state == PluginLifecycleState::Enabled
        });
        if !enabled {
            return deny(format!("plugin '{plugin_id}' is not enabled"));
        }
    }

    let mut parent_mcp_eval_decision = CapabilityDecision::Allow;
    if let Some(mcp_id) = &tool.parent_mcp_id {
        let Some(srv) = snap.mcp_servers.iter().find(|m| m.id == *mcp_id) else {
            return deny("mcp_server_not_found".into());
        };
        let mcp_eval = evaluate_mcp_record(srv, snap, agent_id, site_domain, agent_registry_policy);
        if mcp_eval.decision == CapabilityDecision::Deny {
            return deny(mcp_eval.reason);
        }
        if srv.connection_status != "connected" {
            return deny(format!("mcp_status:{}", srv.connection_status));
        }
        parent_mcp_eval_decision = mcp_eval.decision;

        let mcp_tool_pol = policies
            .mcp_tools
            .iter()
            .find(|p| p.tool_id == tool.id)
            .map(|p| parse_policy_mode(&p.mode));
        if mcp_tool_pol == Some(PolicyMode::Deny) {
            return deny("mcp_tool_policy_deny".into());
        }
        if gov.mcp_tool_enabled.get(&tool.id).copied() == Some(false) {
            return deny("mcp_tool_disabled".into());
        }
    }

    let explicit_tool = gov.tool_enabled.get(&tool.id).copied();
    if explicit_tool == Some(false) {
        return deny("tool_disabled".into());
    }

    let item_tool_pol = gov
        .tool_policies
        .get(&tool.id)
        .map(|raw| parse_policy_mode(raw));
    if item_tool_pol == Some(PolicyMode::Deny) {
        return deny("tool_policy_deny".into());
    }

    let mcp_tool_pol = tool.parent_mcp_id.as_ref().and_then(|_| {
        policies
            .mcp_tools
            .iter()
            .find(|p| p.tool_id == tool.id)
            .map(|p| parse_policy_mode(&p.mode))
    });
    let explicit_item_pol = item_tool_pol.or(mcp_tool_pol);
    let explicit_mcp_tool_allow = tool.parent_mcp_id.is_some()
        && (gov.mcp_tool_enabled.get(&tool.id).copied() == Some(true)
            || matches!(
                mcp_tool_pol,
                Some(PolicyMode::AlwaysAllow | PolicyMode::Allow)
            ));
    let item_explicit_allow = explicit_tool == Some(true)
        || explicit_mcp_tool_allow
        || matches!(
            item_tool_pol,
            Some(PolicyMode::AlwaysAllow | PolicyMode::Allow)
        );

    let global_tool_mode = parse_policy_mode(&policies.global.default_tool_policy);
    if global_tool_mode == PolicyMode::Deny && !item_explicit_allow {
        return deny("default_tool_policy_deny".into());
    }
    if matches!(
        agent_registry_policy.map(str::trim),
        Some("disabled" | "deny")
    ) {
        return deny("agent_capability_policy_disabled".into());
    }

    let is_discovery = is_builtin_discovery_tool(tool);
    let mut matching_webs: Vec<&WebsiteCapabilityPolicy> = Vec::new();
    if let Some(domain) = site_domain {
        let d_norm = domain.trim().to_ascii_lowercase();
        for w in &policies.websites {
            if w.enabled && domain_matches_policy(&w.domain, &d_norm) {
                if parse_policy_mode(&w.tool_policy) == PolicyMode::Deny {
                    return deny(format!("tool denied by website policy ({domain})"));
                }
                if tool.parent_mcp_id.is_some()
                    && parse_policy_mode(&w.mcp_policy) == PolicyMode::Deny
                {
                    return deny(format!("mcp tool denied by website policy ({domain})"));
                }
                matching_webs.push(w);
            }
        }
    }

    let mut matching_agents: Vec<&AgentClientCapabilityPolicy> = Vec::new();
    if let Some(aid) = agent_id {
        for a in &policies.agent_clients {
            if a.enabled && a.agent_id == aid {
                if !is_discovery
                    && !a.allowed_sources.is_empty()
                    && !a.allowed_sources.iter().any(|s| s == &tool.source)
                {
                    return deny(format!(
                        "tool source '{}' not in agent allowed_sources",
                        tool.source
                    ));
                }
                if parse_policy_mode(&a.tool_policy) == PolicyMode::Deny {
                    return deny(format!("tool denied by agent policy ({aid})"));
                }
                if tool.parent_mcp_id.is_some()
                    && parse_policy_mode(&a.mcp_policy) == PolicyMode::Deny
                {
                    return deny(format!("mcp tool denied by agent policy ({aid})"));
                }
                matching_agents.push(a);
            }
        }
    }

    // 到此没有任何层级 Deny；开始严格按单项 AlwaysAllow/Ask/Auto > 作用域 > 全局策略判定。
    if explicit_item_pol == Some(PolicyMode::AlwaysAllow) {
        return PolicyEval {
            decision: CapabilityDecision::Allow,
            reason: "tool_policy_always_allow".into(),
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    if explicit_item_pol == Some(PolicyMode::Ask) {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: if mcp_tool_pol == Some(PolicyMode::Ask) {
                "mcp_tool_policy_ask".into()
            } else {
                "tool_policy_ask".into()
            },
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    if explicit_item_pol == Some(PolicyMode::Auto) {
        return if is_auto_allowed_tool(tool) {
            PolicyEval {
                decision: CapabilityDecision::Allow,
                reason: "tool_policy_auto_readonly".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        } else {
            PolicyEval {
                decision: CapabilityDecision::Ask,
                reason: "tool_policy_auto_requires_approval".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        };
    }

    if tool.parent_mcp_id.is_some()
        && parent_mcp_eval_decision == CapabilityDecision::Ask
        && !item_explicit_allow
    {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "mcp_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    let parent_mcp_server_pol = tool.parent_mcp_id.as_ref().and_then(|mid| {
        policies
            .mcp_servers
            .iter()
            .find(|p| p.server_id == *mid)
            .map(|p| parse_policy_mode(&p.mode))
    });
    if parent_mcp_server_pol == Some(PolicyMode::Auto) && !item_explicit_allow {
        return if is_auto_allowed_tool(tool) {
            PolicyEval {
                decision: CapabilityDecision::Allow,
                reason: "mcp_policy_auto_readonly".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        } else {
            PolicyEval {
                decision: CapabilityDecision::Ask,
                reason: "mcp_policy_auto_requires_approval".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        };
    }

    let scoped_has_always_allow = matching_webs.iter().any(|w| {
        parse_policy_mode(&w.tool_policy) == PolicyMode::AlwaysAllow
            || (tool.parent_mcp_id.is_some()
                && parse_policy_mode(&w.mcp_policy) == PolicyMode::AlwaysAllow)
    }) || matching_agents.iter().any(|a| {
        parse_policy_mode(&a.tool_policy) == PolicyMode::AlwaysAllow
            || (tool.parent_mcp_id.is_some()
                && parse_policy_mode(&a.mcp_policy) == PolicyMode::AlwaysAllow)
    });

    let scoped_has_ask = matching_webs.iter().any(|w| {
        parse_policy_mode(&w.tool_policy) == PolicyMode::Ask
            || (tool.parent_mcp_id.is_some() && parse_policy_mode(&w.mcp_policy) == PolicyMode::Ask)
    }) || matching_agents.iter().any(|a| {
        parse_policy_mode(&a.tool_policy) == PolicyMode::Ask
            || (tool.parent_mcp_id.is_some() && parse_policy_mode(&a.mcp_policy) == PolicyMode::Ask)
    });

    if scoped_has_always_allow && !item_explicit_allow {
        return PolicyEval {
            decision: CapabilityDecision::Allow,
            reason: "scoped_tool_policy_always_allow".into(),
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    if scoped_has_ask && !item_explicit_allow {
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "scoped_tool_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    let scoped_has_auto = matching_webs.iter().any(|w| {
        parse_policy_mode(&w.tool_policy) == PolicyMode::Auto
            || (tool.parent_mcp_id.is_some() && parse_policy_mode(&w.mcp_policy) == PolicyMode::Auto)
    }) || matching_agents.iter().any(|a| {
        parse_policy_mode(&a.tool_policy) == PolicyMode::Auto
            || (tool.parent_mcp_id.is_some() && parse_policy_mode(&a.mcp_policy) == PolicyMode::Auto)
    });

    let scoped_explicit_allow = matching_webs
        .iter()
        .any(|w| parse_policy_mode(&w.tool_policy) == PolicyMode::Allow)
        || matching_agents
            .iter()
            .any(|a| parse_policy_mode(&a.tool_policy) == PolicyMode::Allow);

    if scoped_has_auto && !scoped_explicit_allow && !item_explicit_allow {
        return if is_auto_allowed_tool(tool) {
            PolicyEval {
                decision: CapabilityDecision::Allow,
                reason: "scoped_tool_policy_auto_readonly".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        } else {
            PolicyEval {
                decision: CapabilityDecision::Ask,
                reason: "scoped_tool_policy_auto_requires_approval".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        };
    }

    let mcp_server_explicit_allow = tool.parent_mcp_id.as_ref().is_some_and(|mid| {
        gov.mcp_server_enabled.get(mid).copied() == Some(true)
            || policies.mcp_servers.iter().any(|p| {
                p.server_id == *mid
                    && matches!(
                        parse_policy_mode(&p.mode),
                        PolicyMode::AlwaysAllow | PolicyMode::Allow
                    )
            })
    });

    if global_tool_mode == PolicyMode::Auto
        && !item_explicit_allow
        && !mcp_server_explicit_allow
        && !scoped_explicit_allow
    {
        return if is_auto_allowed_tool(tool) {
            PolicyEval {
                decision: CapabilityDecision::Allow,
                reason: "default_tool_policy_auto_readonly".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        } else {
            PolicyEval {
                decision: CapabilityDecision::Ask,
                reason: "default_tool_policy_auto_requires_approval".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            }
        };
    }

    if global_tool_mode == PolicyMode::Ask
        && !item_explicit_allow
        && !mcp_server_explicit_allow
        && !scoped_explicit_allow
    {
        if is_discovery {
            return PolicyEval {
                decision: CapabilityDecision::Allow,
                reason: "builtin_discovery_readonly".into(),
                revision: rev,
                capability_version: ver,
                record: Some(tool.clone()),
            };
        }
        return PolicyEval {
            decision: CapabilityDecision::Ask,
            reason: "default_tool_policy_ask".into(),
            revision: rev,
            capability_version: ver,
            record: Some(tool.clone()),
        };
    }

    PolicyEval {
        decision: CapabilityDecision::Allow,
        reason: if global_tool_mode == PolicyMode::AlwaysAllow {
            "default_tool_policy_always_allow".into()
        } else {
            "policy_allow".into()
        },
        revision: rev,
        capability_version: ver,
        record: Some(tool.clone()),
    }
}

fn apply_runtime_stages(
    snap: &mut CapabilitySnapshot,
    plugins: &[PluginRecord],
    registered_handlers: &BTreeSet<String>,
) {
    let base_snap = snap.clone();

    for skill in &mut snap.skills {
        let eval = evaluate_skill_record(skill, &base_snap, None, None, None);
        skill.effective_policy = eval.decision.as_str().into();
        skill.requires_approval = eval.decision == CapabilityDecision::Ask;
        match eval.decision {
            CapabilityDecision::Allow => {
                skill.stage = CapabilityStage::Callable;
                skill.callable = true;
                skill.blocked_reason = None;
            }
            CapabilityDecision::Ask => {
                skill.stage = CapabilityStage::Allowed;
                skill.callable = true;
                skill.blocked_reason = Some(eval.reason);
            }
            CapabilityDecision::Deny => {
                let parsed_ok = !skill.name.trim().is_empty() && !skill.content.trim().is_empty();
                skill.stage = if parsed_ok {
                    CapabilityStage::Registered
                } else {
                    CapabilityStage::Discovered
                };
                skill.callable = false;
                skill.blocked_reason = Some(eval.reason);
            }
        }
    }

    for srv in &mut snap.mcp_servers {
        srv.authorized = !srv.read_only
            || base_snap.governance.mcp_authorized.get(&srv.id).copied() == Some(true);
        let eval = evaluate_mcp_record(srv, &base_snap, None, None, None);
        srv.effective_policy = eval.decision.as_str().into();
        srv.requires_approval = eval.decision == CapabilityDecision::Ask;
        if eval.decision == CapabilityDecision::Deny {
            srv.stage = CapabilityStage::Parsed;
        } else if srv.connection_status == "connected" {
            srv.stage = if eval.decision == CapabilityDecision::Allow {
                CapabilityStage::Callable
            } else {
                CapabilityStage::Allowed
            };
        } else {
            srv.stage = CapabilityStage::Allowed;
        }
    }

    for tool in &mut snap.tools {
        let has_handler = has_registered_handler_for(tool, registered_handlers);
        tool.has_handler = has_handler;
        let eval = evaluate_tool_record(
            tool,
            &base_snap,
            plugins,
            registered_handlers,
            None,
            None,
            None,
        );
        tool.effective_policy = eval.decision.as_str().into();
        tool.requires_approval = eval.decision == CapabilityDecision::Ask;
        if !has_handler {
            tool.stage = CapabilityStage::Parsed;
            tool.callable = false;
            tool.blocked_reason = Some(eval.reason);
            continue;
        }
        match eval.decision {
            CapabilityDecision::Allow => {
                tool.stage = CapabilityStage::Callable;
                tool.callable = true;
                tool.blocked_reason = None;
            }
            CapabilityDecision::Ask => {
                tool.stage = CapabilityStage::Allowed;
                tool.callable = true;
                tool.blocked_reason = Some(eval.reason);
            }
            CapabilityDecision::Deny => {
                tool.stage = CapabilityStage::Registered;
                tool.callable = false;
                tool.blocked_reason = Some(eval.reason);
            }
        }
    }
}

fn domain_matches_policy(rule_domain: &str, host: &str) -> bool {
    let mut r = rule_domain.trim().to_ascii_lowercase();
    while let Some(rest) = r.strip_prefix("*.") {
        r = rest.to_string();
    }
    let r = r.trim_start_matches('.');
    if r.is_empty() {
        return false;
    }
    let h = host.trim().to_ascii_lowercase();
    h == r || h.ends_with(&format!(".{r}"))
}

fn compute_effective_catalog_hash(snap: &CapabilitySnapshot) -> String {
    let mut skills: Vec<_> = snap
        .skills
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "stage": s.stage,
                "callable": s.callable,
                "effectivePolicy": s.effective_policy,
                "requiresApproval": s.requires_approval,
                "blockedReason": s.blocked_reason,
                "packageHash": s.package_hash,
                "contentHash": s.content_hash,
                "version": s.version,
            })
        })
        .collect();
    skills.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let mut mcps: Vec<_> = snap
        .mcp_servers
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "stage": m.stage,
                "authorized": m.authorized,
                "effectivePolicy": m.effective_policy,
                "requiresApproval": m.requires_approval,
                "status": m.connection_status,
                "error": m.last_error,
                "tools": m.declared_tools,
                "resources": m.declared_resources,
                "prompts": m.declared_prompts,
            })
        })
        .collect();
    mcps.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let mut tools: Vec<_> = snap
        .tools
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "version": t.version,
                "stage": t.stage,
                "callable": t.callable,
                "effectivePolicy": t.effective_policy,
                "requiresApproval": t.requires_approval,
                "hasHandler": t.has_handler,
                "blockedReason": t.blocked_reason,
                "schema": canonical_json_value(&t.schema),
            })
        })
        .collect();
    tools.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let mut resolutions = snap.governance.resolutions.clone();
    resolutions.sort_by(|a, b| a.conflict_key.cmp(&b.conflict_key));

    let payload = json!({
        "skills": skills,
        "mcps": mcps,
        "tools": tools,
        "resolutions": resolutions,
        "policies": snap.governance.policies,
        "toolPolicies": snap.governance.tool_policies,
        "skillPolicies": snap.governance.skill_policies,
    });
    sha256_hex(
        serde_json::to_string(&payload)
            .unwrap_or_default()
            .as_bytes(),
    )
}

fn compute_catalog_delta(
    prev: &CapabilitySnapshot,
    next: &CapabilitySnapshot,
    revision: u64,
    now_ms: u64,
) -> Vec<CapabilityDelta> {
    let mut deltas = Vec::new();

    let prev_skills: BTreeMap<&str, &DiscoveredSkillRecord> =
        prev.skills.iter().map(|s| (s.id.as_str(), s)).collect();
    let next_skills: BTreeMap<&str, &DiscoveredSkillRecord> =
        next.skills.iter().map(|s| (s.id.as_str(), s)).collect();

    for (id, ns) in &next_skills {
        match prev_skills.get(id) {
            None => deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "added".into(),
                capability_type: "skill".into(),
                capability_id: (*id).to_string(),
                name: ns.name.clone(),
                detail: Some(ns.source.clone()),
            }),
            Some(ps) => {
                if ps.callable != ns.callable {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: if ns.callable { "enabled" } else { "disabled" }.into(),
                        capability_type: "skill".into(),
                        capability_id: (*id).to_string(),
                        name: ns.name.clone(),
                        detail: ns.blocked_reason.clone(),
                    });
                } else if ps.effective_policy != ns.effective_policy {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: "policy_changed".into(),
                        capability_type: "skill".into(),
                        capability_id: (*id).to_string(),
                        name: ns.name.clone(),
                        detail: Some(ns.effective_policy.clone()),
                    });
                } else if ps.package_hash != ns.package_hash || ps.content_hash != ns.content_hash {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: "updated".into(),
                        capability_type: "skill".into(),
                        capability_id: (*id).to_string(),
                        name: ns.name.clone(),
                        detail: None,
                    });
                }
            }
        }
    }
    for (id, ps) in &prev_skills {
        if !next_skills.contains_key(id) {
            deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "removed".into(),
                capability_type: "skill".into(),
                capability_id: (*id).to_string(),
                name: ps.name.clone(),
                detail: Some(ps.source.clone()),
            });
        }
    }

    let prev_tools: BTreeMap<&str, &DiscoveredToolRecord> =
        prev.tools.iter().map(|t| (t.id.as_str(), t)).collect();
    let next_tools: BTreeMap<&str, &DiscoveredToolRecord> =
        next.tools.iter().map(|t| (t.id.as_str(), t)).collect();

    for (id, nt) in &next_tools {
        match prev_tools.get(id) {
            None => deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "added".into(),
                capability_type: "tool".into(),
                capability_id: (*id).to_string(),
                name: nt.name.clone(),
                detail: nt.parent_mcp_id.clone(),
            }),
            Some(pt) => {
                if pt.callable != nt.callable {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: if nt.callable { "enabled" } else { "disabled" }.into(),
                        capability_type: "tool".into(),
                        capability_id: (*id).to_string(),
                        name: nt.name.clone(),
                        detail: nt.blocked_reason.clone(),
                    });
                } else if pt.effective_policy != nt.effective_policy {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: "policy_changed".into(),
                        capability_type: "tool".into(),
                        capability_id: (*id).to_string(),
                        name: nt.name.clone(),
                        detail: Some(nt.effective_policy.clone()),
                    });
                } else if pt.schema != nt.schema || pt.version != nt.version {
                    deltas.push(CapabilityDelta {
                        revision,
                        at: now_ms,
                        kind: "updated".into(),
                        capability_type: "tool".into(),
                        capability_id: (*id).to_string(),
                        name: nt.name.clone(),
                        detail: None,
                    });
                }
            }
        }
    }
    for (id, pt) in &prev_tools {
        if !next_tools.contains_key(id) {
            deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "removed".into(),
                capability_type: "tool".into(),
                capability_id: (*id).to_string(),
                name: pt.name.clone(),
                detail: pt.parent_mcp_id.clone(),
            });
        }
    }

    let prev_mcps: BTreeMap<&str, &DiscoveredMcpRecord> = prev
        .mcp_servers
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();
    let next_mcps: BTreeMap<&str, &DiscoveredMcpRecord> = next
        .mcp_servers
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();
    for (id, nm) in &next_mcps {
        if let Some(pm) = prev_mcps.get(id) {
            let prev_names: Vec<&str> = pm.declared_tools.iter().map(|t| t.name.as_str()).collect();
            let next_names: Vec<&str> = nm.declared_tools.iter().map(|t| t.name.as_str()).collect();
            if prev_names != next_names || pm.connection_status != nm.connection_status {
                deltas.push(CapabilityDelta {
                    revision,
                    at: now_ms,
                    kind: "mcp_tools_changed".into(),
                    capability_type: "mcp".into(),
                    capability_id: (*id).to_string(),
                    name: nm.name.clone(),
                    detail: Some(nm.connection_status.clone()),
                });
            } else if pm.authorized != nm.authorized {
                deltas.push(CapabilityDelta {
                    revision,
                    at: now_ms,
                    kind: if nm.authorized { "enabled" } else { "disabled" }.into(),
                    capability_type: "mcp".into(),
                    capability_id: (*id).to_string(),
                    name: nm.name.clone(),
                    detail: Some("authorization_changed".into()),
                });
            }
        } else {
            deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "added".into(),
                capability_type: "mcp".into(),
                capability_id: (*id).to_string(),
                name: nm.name.clone(),
                detail: Some(nm.source.clone()),
            });
        }
    }

    let prev_stale: BTreeSet<&str> = prev
        .governance
        .resolutions
        .iter()
        .filter(|r| r.stale)
        .map(|r| r.conflict_key.as_str())
        .collect();
    for res in &next.governance.resolutions {
        if res.stale && !prev_stale.contains(res.conflict_key.as_str()) {
            deltas.push(CapabilityDelta {
                revision,
                at: now_ms,
                kind: "conflict_stale".into(),
                capability_type: "skill".into(),
                capability_id: res.conflict_key.clone(),
                name: res.conflict_key.clone(),
                detail: res.stale_reason.clone(),
            });
        }
    }

    // 范围策略（websites / agentClients / allowedSources）变更同样触发 scoped sync 通知，不静默忽略。
    if serde_json::to_string(&prev.governance.policies).ok()
        != serde_json::to_string(&next.governance.policies).ok()
    {
        deltas.push(CapabilityDelta {
            revision,
            at: now_ms,
            kind: "policy_changed".into(),
            capability_type: "policy".into(),
            capability_id: "scoped-policies".into(),
            name: "scoped-policies".into(),
            detail: None,
        });
    }

    deltas
}

fn analyze_mcp_conflicts(servers: &[DiscoveredMcpRecord]) -> Vec<McpConflictGroup> {
    let mut by_name: BTreeMap<String, Vec<&DiscoveredMcpRecord>> = BTreeMap::new();
    for srv in servers {
        by_name
            .entry(normalize_skill_name(&srv.name))
            .or_default()
            .push(srv);
    }
    let mut out = Vec::new();
    for (key, items) in by_name {
        if items.len() < 2 {
            continue;
        }
        let targets: BTreeSet<String> = items
            .iter()
            .map(|s| {
                if !s.equivalence_hash.is_empty() {
                    s.equivalence_hash.clone()
                } else {
                    format!("{}|{}|{}", s.transport, s.command_or_url, s.args.join(" "))
                }
            })
            .collect();
        out.push(McpConflictGroup {
            conflict_key: key,
            name: items[0].name.clone(),
            server_ids: items.iter().map(|s| s.id.clone()).collect(),
            sources: items.iter().map(|s| s.source.clone()).collect(),
            same_target: targets.len() == 1,
        });
    }
    out
}

fn analyze_tool_conflicts(tools: &[DiscoveredToolRecord]) -> Vec<ToolConflictGroup> {
    let mut by_name: BTreeMap<&str, Vec<&DiscoveredToolRecord>> = BTreeMap::new();
    for tool in tools {
        by_name.entry(tool.name.as_str()).or_default().push(tool);
    }
    let mut out = Vec::new();
    for (name, items) in by_name {
        if items.len() < 2 {
            continue;
        }
        let schemas: BTreeSet<String> = items
            .iter()
            .map(|t| serde_json::to_string(&canonical_json_value(&t.schema)).unwrap_or_default())
            .collect();
        out.push(ToolConflictGroup {
            tool_name: name.to_string(),
            tool_ids: items.iter().map(|t| t.id.clone()).collect(),
            sources: items.iter().map(|t| t.source.clone()).collect(),
            schema_identical: schemas.len() == 1,
        });
    }
    out
}

fn analyze_skills(
    skills: &[DiscoveredSkillRecord],
) -> (
    Vec<DuplicateGroup>,
    Vec<ConflictGroup>,
    Vec<SimilarCandidate>,
) {
    let mut by_name: BTreeMap<String, Vec<&DiscoveredSkillRecord>> = BTreeMap::new();
    for sk in skills {
        by_name
            .entry(sk.normalized_name.clone())
            .or_default()
            .push(sk);
    }

    let mut exact_duplicates = Vec::new();
    let mut conflicts = Vec::new();

    for (norm, group) in &by_name {
        if group.len() < 2 {
            continue;
        }
        // 严格按完整包指纹 `package_hash` 去重，避免 SKILL.md 相同但 scripts/references 不同被误合并！
        let mut by_hash: BTreeMap<String, Vec<&DiscoveredSkillRecord>> = BTreeMap::new();
        for item in group {
            by_hash
                .entry(skill_capability_version(item))
                .or_default()
                .push(*item);
        }
        for (hash, dup_items) in &by_hash {
            if dup_items.len() >= 2 {
                let canonical = dup_items
                    .iter()
                    .find(|x| x.source == "qioqio")
                    .or_else(|| dup_items.first())
                    .expect("non-empty");
                exact_duplicates.push(DuplicateGroup {
                    normalized_name: norm.clone(),
                    content_hash: hash.clone(),
                    canonical_skill_id: canonical.id.clone(),
                    skill_ids: dup_items.iter().map(|x| x.id.clone()).collect(),
                    sources: dup_items.iter().map(|x| x.source.clone()).collect(),
                    file_paths: dup_items.iter().map(|x| x.file_path.clone()).collect(),
                });
            }
        }
        if by_hash.len() >= 2 {
            let mut variants = Vec::new();
            for item in group {
                variants.push(ConflictVariant {
                    skill_id: item.id.clone(),
                    source: item.source.clone(),
                    source_label: item.source_label.clone(),
                    version: item.version.clone(),
                    content_hash: item.content_hash.clone(),
                    package_hash: item.package_hash.clone(),
                    file_path: item.file_path.clone(),
                    content: item.content.clone(),
                    read_only: item.read_only,
                });
            }
            conflicts.push(ConflictGroup {
                conflict_key: norm.clone(),
                name: group[0].name.clone(),
                variants,
            });
        }
    }

    let mut unique_reps: Vec<&DiscoveredSkillRecord> = Vec::new();
    for group in by_name.values() {
        if let Some(first) = group.first() {
            unique_reps.push(*first);
        }
    }
    let mut similar = Vec::new();
    for i in 0..unique_reps.len() {
        let a = unique_reps[i];
        let tok_a = name_tokens(&a.normalized_name);
        if tok_a.len() < 2 {
            continue;
        }
        for b in unique_reps.iter().skip(i + 1) {
            let tok_b = name_tokens(&b.normalized_name);
            if tok_b.len() < 2 {
                continue;
            }
            let inter = tok_a.intersection(&tok_b).count();
            if inter == 0 {
                continue;
            }
            let union = tok_a.union(&tok_b).count();
            let jaccard = inter as f64 / union as f64;
            if jaccard >= 0.55 {
                similar.push(SimilarCandidate {
                    id: format!("sim-{}-{}", a.normalized_name, b.normalized_name),
                    skill_a_id: a.id.clone(),
                    skill_a_name: a.name.clone(),
                    skill_a_source: a.source.clone(),
                    skill_b_id: b.id.clone(),
                    skill_b_name: b.name.clone(),
                    skill_b_source: b.source.clone(),
                    similarity: (jaccard * 100.0).round() / 100.0,
                });
            }
        }
    }
    similar.sort_by(|a, b| {
        b.similarity
            .partial_cmp(&a.similarity)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    similar.truncate(MAX_SIMILAR_CANDIDATES);

    (exact_duplicates, conflicts, similar)
}

fn name_tokens(norm: &str) -> BTreeSet<&str> {
    norm.split('-')
        .filter(|t| !t.is_empty() && *t != "skill" && *t != "gstack")
        .collect()
}

pub(crate) fn normalize_skill_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn scans_claude_pi_codex_dedups_detects_conflicts_and_strips_env_values() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let bin_dir = fake_home.join(".bun/bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let pi_bin = bin_dir.join("pi");
        fs::write(&pi_bin, "#!/bin/sh\necho pi\n").unwrap();
        fs::set_permissions(&pi_bin, fs::Permissions::from_mode(0o755)).unwrap();

        // Shared skill (identical hash -> exact duplicate across Claude & Pi)
        let shared_md =
            "---\nname: code-review\ndescription: Review code\nversion: 1.0.0\n---\nBody A\n";
        fs::create_dir_all(fake_home.join(".claude/skills/code-review")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/code-review/SKILL.md"),
            shared_md,
        )
        .unwrap();
        fs::create_dir_all(fake_home.join(".agents/skills/code-review")).unwrap();
        fs::write(
            fake_home.join(".agents/skills/code-review/SKILL.md"),
            shared_md,
        )
        .unwrap();

        // Conflicting skill (same name, different content between Claude & Codex)
        fs::create_dir_all(fake_home.join(".claude/skills/deploy-helper")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy-helper/SKILL.md"),
            "---\nname: deploy-helper\nversion: 1.0.0\n---\nClaude version\n",
        )
        .unwrap();
        fs::create_dir_all(fake_home.join(".codex/skills/deploy-helper")).unwrap();
        fs::write(
            fake_home.join(".codex/skills/deploy-helper/SKILL.md"),
            "---\nname: deploy-helper\nversion: 2.0.0\n---\nCodex version\n",
        )
        .unwrap();

        // External MCP with secret env value that MUST NOT leak!
        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "github": {
                        "command": "npx",
                        "args": ["@modelcontextprotocol/server-github"],
                        "env": {
                            "GITHUB_TOKEN": "ghp_SUPER_SECRET_VALUE_MUST_NOT_LEAK"
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            fake_home.join(".codex/config.toml"),
            r#"
[mcp_servers.node_repl]
command = "node"
args = ["repl.js"]

[mcp_servers.node_repl.env]
CODEX_SECRET_TOKEN = "sk-should-never-appear-in-snapshot"
"#,
        )
        .unwrap();

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap = store.scan_with_dirs(Some(&fake_home), &[bin_dir], None, &[], &[], None, 10_000);

        let pi_src = snap.sources.iter().find(|s| s.id == "pi").unwrap();
        assert!(pi_src.detected);
        assert_eq!(pi_src.skill_count, 1);

        let claude_src = snap.sources.iter().find(|s| s.id == "claude-code").unwrap();
        assert!(claude_src.detected);
        assert_eq!(claude_src.skill_count, 2);
        assert_eq!(claude_src.mcp_count, 1);

        let codex_src = snap.sources.iter().find(|s| s.id == "codex").unwrap();
        assert!(codex_src.detected);
        assert_eq!(codex_src.mcp_count, 1);

        // Exact duplicate merged
        assert!(
            snap.exact_duplicates
                .iter()
                .any(|d| d.normalized_name == "code-review" && d.skill_ids.len() == 2)
        );
        // Version conflict detected
        assert!(
            snap.conflicts
                .iter()
                .any(|c| c.conflict_key == "deploy-helper" && c.variants.len() == 2)
        );

        // Secret env values never appear anywhere in serialized snapshot
        let serialized = serde_json::to_string(&snap).unwrap();
        assert!(!serialized.contains("ghp_SUPER_SECRET_VALUE_MUST_NOT_LEAK"));
        assert!(!serialized.contains("sk-should-never-appear-in-snapshot"));
        assert!(serialized.contains("GITHUB_TOKEN"));
        assert!(serialized.contains("CODEX_SECRET_TOKEN"));

        // Governance persistence roundtrip
        let mut gov = snap.governance.clone();
        gov.policies.global.default_tool_policy = "deny".into();
        store.update_governance(gov, None).unwrap();
        let reloaded = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        assert_eq!(
            reloaded
                .snapshot()
                .governance
                .policies
                .global
                .default_tool_policy,
            "deny"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn redacts_mcp_url_and_cli_arg_secrets_across_sources_and_tools() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-redact-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".codex")).unwrap();

        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "remote": {
                        "type": "streamable_http",
                        "url": "https://user:ghp_URL_USERINFO_SECRET@mcp.example.com/sse?apiKey=sk-QUERY_SECRET&mode=ro"
                    },
                    "cli_secret": {
                        "command": "npx",
                        "args": [
                            "@org/mcp-srv",
                            "--api-key", "sk-CLI_ARG_SECRET",
                            "--token=ghp_EQ_SECRET",
                            "--header", "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
                            "postgres://dbadmin:pg_pass_secret@localhost:5432/prod"
                        ]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        fs::write(
            fake_home.join(".codex/config.toml"),
            r#"
[mcp_servers.http_srv]
url = "https://mcp.codex.local/rpc?access_token=tok_TOML_SECRET&v=1#frag"
args = ["--secret", "codex_arg_secret"]
"#,
        )
        .unwrap();

        let own_mcp = vec![ExternalMcpServerConfig {
            id: "own-1".into(),
            name: "OwnRemote".into(),
            transport: "streamable_http".into(),
            command_or_url: "https://mcp.own.local/mcp?token=own_url_secret".into(),
            args: vec!["--password=own_arg_secret".into()],
            env_keys: vec!["SAFE_KEY_NAME".into()],
            target_agents: vec![],
            enabled: true,
            note: None,
            updated_at: None,
        }];

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &own_mcp, None, 20_000);
        let json_str = serde_json::to_string(&snap).unwrap();

        for secret in [
            "ghp_URL_USERINFO_SECRET",
            "sk-QUERY_SECRET",
            "sk-CLI_ARG_SECRET",
            "ghp_EQ_SECRET",
            "eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "pg_pass_secret",
            "tok_TOML_SECRET",
            "codex_arg_secret",
            "own_url_secret",
            "own_arg_secret",
        ] {
            assert!(
                !json_str.contains(secret),
                "secret '{secret}' leaked into serialized snapshot: {json_str}"
            );
        }
        assert!(json_str.contains("<REDACTED>"));
        assert!(json_str.contains("mode=ro"));
        assert!(json_str.contains("SAFE_KEY_NAME"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn concurrent_scan_does_not_clobber_newer_governance_and_marks_stale_resolutions() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/deploy")).unwrap();
        fs::create_dir_all(fake_home.join(".codex/skills/deploy")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 1.0.0\n---\nClaude v1\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".codex/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 2.0.0\n---\nCodex v2\n",
        )
        .unwrap();

        let store =
            std::sync::Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let snap1 = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        assert_eq!(snap1.conflicts.len(), 1);
        let conflict = &snap1.conflicts[0];
        let claude_var = conflict
            .variants
            .iter()
            .find(|v| v.source == "claude-code")
            .unwrap();

        // 提交裁决（保存时自动记录 resolvedVariantHashes）。
        let mut gov = snap1.governance.clone();
        gov.policies.global.default_mcp_policy = "deny".into();
        gov.resolutions.push(ConflictResolutionRecord {
            conflict_key: conflict.conflict_key.clone(),
            strategy: "canonical".into(),
            canonical_skill_id: Some(claude_var.skill_id.clone()),
            note: Some("choose claude v1".into()),
            resolved_at: 2_000,
            resolved_variant_hashes: BTreeMap::new(),
            resolved_variant_package_hashes: BTreeMap::new(),
            stale: false,
            stale_reason: None,
        });
        let saved = store.update_governance(gov, None).unwrap();
        assert!(!saved.resolutions[0].stale);
        assert_eq!(saved.resolutions[0].resolved_variant_hashes.len(), 2);

        // 并发执行多次 scan 与 governance 更新，验证不会互相覆盖。
        let s1 = std::sync::Arc::clone(&store);
        let h1 = fake_home.clone();
        let t_scan = std::thread::spawn(move || {
            for i in 0..8 {
                s1.scan_with_dirs(Some(&h1), &[], None, &[], &[], None, 3_000 + i);
            }
        });
        let mut gov2 = saved.clone();
        gov2.policies.global.default_tool_policy = "deny".into();
        store.update_governance(gov2, None).unwrap();
        t_scan.join().unwrap();

        let after_race = store.snapshot();
        assert_eq!(
            after_race.governance.policies.global.default_tool_policy,
            "deny"
        );
        assert_eq!(
            after_race.governance.policies.global.default_mcp_policy,
            "deny"
        );
        assert!(!after_race.governance.resolutions[0].stale);

        // 修改来源文件内容后再次扫描 -> 原裁决必须自动标为 stale！
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 1.1.0\n---\nClaude v1.1 UPDATED\n",
        )
        .unwrap();
        let after_source_edit =
            store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 9_000);
        assert!(after_source_edit.governance.resolutions[0].stale);
        assert!(
            after_source_edit.governance.resolutions[0]
                .stale_reason
                .is_some()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unchanged_rescan_keeps_revision_and_package_edit_marks_conflict_stale() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-rev-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/deploy/references")).unwrap();
        fs::create_dir_all(fake_home.join(".claude/skills/deploy/scripts")).unwrap();
        fs::create_dir_all(fake_home.join(".codex/skills/deploy")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 1.0.0\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/references/guide.md"),
            "step 1\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/scripts/run.sh"),
            "echo ok\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".codex/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 2.0.0\n---\nCodex Body\n",
        )
        .unwrap();

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let first =
            store.scan_with_dirs_checked(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        assert!(first.catalog_changed);
        assert_eq!(first.snapshot.capability_revision, 1);

        // Repeat scan with identical state MUST NOT bump capability_revision or governance.revision
        let second =
            store.scan_with_dirs_checked(Some(&fake_home), &[], None, &[], &[], None, 2_000);
        assert!(!second.catalog_changed);
        assert!(second.deltas.is_empty());
        assert_eq!(second.snapshot.capability_revision, 1);
        assert_eq!(
            second.snapshot.governance.revision,
            first.snapshot.governance.revision
        );

        let claude_skill = second
            .snapshot
            .skills
            .iter()
            .find(|s| s.source == "claude-code")
            .unwrap()
            .clone();
        assert_eq!(claude_skill.references, vec!["references/guide.md"]);
        assert_eq!(claude_skill.scripts, vec!["scripts/run.sh"]);
        assert!(claude_skill.has_scripts);

        let mut gov = second.snapshot.governance.clone();
        gov.resolutions.push(ConflictResolutionRecord {
            conflict_key: "deploy".into(),
            strategy: "canonical".into(),
            canonical_skill_id: Some(claude_skill.id.clone()),
            note: None,
            resolved_at: 3_000,
            ..ConflictResolutionRecord::default()
        });
        let (saved, _) = store
            .update_governance_checked(gov, Some(second.snapshot.governance.revision), None, 3_000)
            .unwrap();

        // Stale expected_revision must fail with RevisionConflict (409 semantics)
        let conflict_err = store
            .update_governance_checked(
                saved.clone(),
                Some(saved.revision.saturating_sub(1)),
                None,
                3_500,
            )
            .unwrap_err();
        assert!(matches!(
            conflict_err,
            CapabilityUpdateError::RevisionConflict { .. }
        ));

        // Modifying a package reference file MUST update package_hash and mark resolution stale
        fs::write(
            fake_home.join(".claude/skills/deploy/references/guide.md"),
            "step 1 updated\n",
        )
        .unwrap();
        let edited =
            store.scan_with_dirs_checked(Some(&fake_home), &[], None, &[], &[], None, 4_000);
        assert!(edited.catalog_changed);
        assert!(edited.snapshot.capability_revision > second.snapshot.capability_revision);
        assert!(edited.snapshot.governance.resolutions[0].stale);
        assert!(
            edited
                .deltas
                .iter()
                .any(|d| d.kind == "conflict_stale" && d.capability_id == "deploy")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn no_fake_mcp_or_declarative_plugin_tools_and_concurrent_toggles_preserve_all() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-nofake-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));

        let declarative_plugin = PluginRecord {
            manifest: qioqio_contract::PluginManifest {
                plugin_id: "decl-only".into(),
                name: "Declarative Only".into(),
                version: "1.0.0".into(),
                description: "No executable tool capability".into(),
                publisher: "qioqio".into(),
                plugin_api_version: 1,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["provider".into()],
                requested_permissions: vec![],
                entrypoint: "plugin.decl".into(),
                adapter_type: "provider".into(),
                config_schema: json!({"type": "object", "properties": {"apiKey": {"type": "string"}}}),
                integrity: None,
                ui_slot: None,
                update_url: None,
                homepage: None,
            },
            origin: qioqio_contract::PluginOrigin::BuiltinOfficial,
            trust_boundary: qioqio_contract::PluginTrustBoundary::InProcessBuiltin,
            state: PluginLifecycleState::Enabled,
            granted_permissions: vec![],
            config: json!({}),
            previous_version: None,
            history: vec![],
            last_error: None,
            registered_resources: vec![],
            updated_at: 10.0,
        };
        let own_mcp = vec![ExternalMcpServerConfig {
            id: "own-unconnected".into(),
            name: "Unconnected".into(),
            transport: "stdio".into(),
            command_or_url: "echo".into(),
            args: vec![],
            env_keys: vec![],
            target_agents: vec![],
            enabled: true,
            note: None,
            updated_at: None,
        }];
        let outcome = store.scan_with_dirs_checked(
            None,
            &[],
            None,
            &[declarative_plugin],
            &own_mcp,
            None,
            1_000,
        );
        // No fake ::metadata MCP tool or declarative plugin configSchema tool
        assert!(
            !outcome
                .snapshot
                .tools
                .iter()
                .any(|t| t.name.contains("::metadata"))
        );
        assert!(
            !outcome
                .snapshot
                .tools
                .iter()
                .any(|t| t.parent_plugin_id.as_deref() == Some("decl-only"))
        );
        assert_eq!(
            outcome.snapshot.tools.len(),
            default_builtin_handler_ids().len()
        );
        assert!(
            outcome
                .snapshot
                .tools
                .iter()
                .all(|t| t.callable && t.has_handler)
        );

        // Atomic toggles on different items do not clobber one another
        store
            .set_item_enabled("tool", "tool-native-policy-dry-run", false, 2_000)
            .unwrap();
        store
            .set_item_enabled("tool", "tool-native-agents-list", false, 2_001)
            .unwrap();
        let snap = store.snapshot();
        assert_eq!(
            snap.governance
                .tool_enabled
                .get("tool-native-policy-dry-run"),
            Some(&false)
        );
        assert_eq!(
            snap.governance.tool_enabled.get("tool-native-agents-list"),
            Some(&false)
        );
        assert!(
            store
                .check_tool_callable("qioqio.policy.dry_run", None, None)
                .is_err()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pi_skills_same_name_across_pi_and_agents_dirs_surface_to_conflict_analysis() {
        let tmp = std::env::temp_dir().join(format!("qioqio-pi-conflict-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".pi/agent/skills/shared-skill")).unwrap();
        fs::create_dir_all(fake_home.join(".agents/skills/shared-skill")).unwrap();
        fs::write(
            fake_home.join(".pi/agent/skills/shared-skill/SKILL.md"),
            "---\nname: shared-skill\ndescription: Pi variant\n---\nBody A\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".agents/skills/shared-skill/SKILL.md"),
            "---\nname: shared-skill\ndescription: Agents variant\n---\nBody B\n",
        )
        .unwrap();

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        assert!(
            snap.conflicts
                .iter()
                .any(|c| c.conflict_key == "shared-skill" && c.variants.len() >= 2),
            "expected shared-skill conflict, got {:?}",
            snap.conflicts
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_conflict_equivalence_hash_distinguishes_unredacted_secret_diffs_and_stays_unserialized()
    {
        let tmp = std::env::temp_dir().join(format!("qioqio-mcp-eq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".codex")).unwrap();

        // Both configs share the same base URL & query key structure, but have DIFFERENT secret values!
        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "shared_api": {
                        "type": "http",
                        "url": "https://mcp.example.com/v1?api_key=sk-secret-alpha",
                        "headers": { "Authorization": "Bearer tok-alpha" }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            fake_home.join(".codex/config.toml"),
            r#"
[mcp_servers.shared_api]
url = "https://mcp.example.com/v1?api_key=sk-secret-beta"

[mcp_servers.shared_api.http_headers]
Authorization = "Bearer tok-beta"
"#,
        )
        .unwrap();

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        let grp = snap
            .mcp_conflicts
            .iter()
            .find(|g| g.name == "shared_api")
            .expect("mcp conflict group");
        assert!(
            !grp.same_target,
            "different unredacted secrets must not mark same_target == true"
        );
        // Verify equivalence_hash & raw secrets never serialize to snapshot JSON
        let serialized = serde_json::to_string(&snap).unwrap();
        assert!(!serialized.contains("equivalenceHash"));
        assert!(!serialized.contains("tok-alpha"));
        assert!(!serialized.contains("sk-secret-alpha"));

        // Now make Codex config match identical unredacted URL + headers -> same_target == true across JSON/TOML
        fs::write(
            fake_home.join(".codex/config.toml"),
            r#"
[mcp_servers.shared_api]
url = "https://mcp.example.com/v1?api_key=sk-secret-alpha"

[mcp_servers.shared_api.http_headers]
Authorization = "Bearer tok-alpha"
"#,
        )
        .unwrap();
        let snap2 = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 2_000);
        let grp2 = snap2
            .mcp_conflicts
            .iter()
            .find(|g| g.name == "shared_api")
            .expect("mcp conflict group");
        assert!(grp2.same_target);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn symlink_targets_tcc_dir_detects_downloads_desktop_documents_and_allows_safe_links() {
        let tmp =
            std::env::temp_dir().join(format!("qioqio-tcc-guard-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let skills_dir = fake_home.join(".claude").join("skills");
        let dl_skill = fake_home.join("Downloads").join("ext-skill");
        let dt_skill = fake_home.join("Desktop").join("desk-skill");
        let doc_skill = fake_home.join("Documents").join("doc-skill");
        let icloud_skill = fake_home
            .join("Library")
            .join("Mobile Documents")
            .join("cloud-skill");
        let safe_skill = fake_home.join(".agents").join("skills").join("safe-skill");

        for dir in [
            &skills_dir,
            &dl_skill,
            &dt_skill,
            &doc_skill,
            &icloud_skill,
            &safe_skill,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(
            dl_skill.join("SKILL.md"),
            "---\nname: Downloads Skill\n---\n# Downloads Skill\n",
        )
        .unwrap();
        fs::write(
            safe_skill.join("SKILL.md"),
            "---\nname: Safe Skill\n---\n# Safe Skill\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let l_dl = skills_dir.join("dl-link");
            let l_dt = skills_dir.join("dt-link");
            let l_doc = skills_dir.join("doc-link");
            let l_icloud = skills_dir.join("icloud-link");
            let l_rel_chain_b = skills_dir.join(".hidden-hop");
            let l_chain_a = skills_dir.join("chain-dl");
            let l_safe = skills_dir.join("safe-link");

            symlink(&dl_skill, &l_dl).unwrap();
            symlink(&dt_skill, &l_dt).unwrap();
            symlink(&doc_skill, &l_doc).unwrap();
            symlink(&icloud_skill, &l_icloud).unwrap();
            symlink("../../Downloads/ext-skill", &l_rel_chain_b).unwrap();
            symlink(".hidden-hop", &l_chain_a).unwrap();
            symlink(&safe_skill, &l_safe).unwrap();

            assert!(symlink_targets_tcc_dir(&l_dl, &fake_home));
            assert!(symlink_targets_tcc_dir(&l_dt, &fake_home));
            assert!(symlink_targets_tcc_dir(&l_doc, &fake_home));
            assert!(symlink_targets_tcc_dir(&l_icloud, &fake_home));
            assert!(symlink_targets_tcc_dir(&l_chain_a, &fake_home));
            assert!(!symlink_targets_tcc_dir(&l_safe, &fake_home));
            assert!(!symlink_targets_tcc_dir(&safe_skill, &fake_home));

            #[cfg(target_os = "macos")]
            {
                let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
                let snap = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
                assert!(
                    !snap
                        .skills
                        .iter()
                        .any(|s| s.name == "Downloads Skill" || s.name == "dl-link"),
                    "TCC Downloads symlink must be skipped during scan"
                );
                assert!(
                    snap.skills
                        .iter()
                        .any(|s| s.source == "claude-code" && s.name == "Safe Skill"),
                    "non-TCC symlink in ~/.agents/skills must still be discovered"
                );
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_package_subdir_handles_symlink_cycle_without_looping() {
        let tmp =
            std::env::temp_dir().join(format!("qioqio-pkg-cycle-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let pkg_dir = tmp.join("pkg-skill");
        let refs_dir = pkg_dir.join("references");
        fs::create_dir_all(&refs_dir).unwrap();
        fs::write(pkg_dir.join("SKILL.md"), "# Cycle Test\n").unwrap();
        fs::write(refs_dir.join("guide.md"), "# Guide\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&refs_dir, refs_dir.join("loop-back")).unwrap();
        }

        let (root, refs, resources, scripts, pkg_hash) =
            scan_skill_package_assets(&pkg_dir, "deadbeef", Some(&tmp));
        assert!(root.is_some());
        assert_eq!(refs, vec!["references/guide.md".to_string()]);
        assert!(resources.is_empty());
        assert!(scripts.is_empty());
        assert_eq!(pkg_hash.len(), 64);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dismissed_conflict_strategy_stays_non_stale_and_unblocked() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-dismiss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/deploy")).unwrap();
        fs::create_dir_all(fake_home.join(".codex/skills/deploy")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 1.0.0\n---\nClaude v1\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".codex/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 2.0.0\n---\nCodex v2\n",
        )
        .unwrap();

        let store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap1 = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        assert_eq!(snap1.conflicts.len(), 1);

        let mut gov = snap1.governance.clone();
        gov.resolutions.push(ConflictResolutionRecord {
            conflict_key: "deploy".into(),
            strategy: "dismissed".into(),
            canonical_skill_id: None,
            note: Some("ignored by user".into()),
            resolved_at: 2_000,
            ..ConflictResolutionRecord::default()
        });
        gov.dismissed_conflict_keys.push("mcp:context7".into());
        let (saved, outcome) = store
            .update_governance_checked(gov, Some(snap1.governance.revision), None, 2_000)
            .unwrap();
        assert!(!saved.resolutions[0].stale);
        assert_eq!(
            saved.dismissed_conflict_keys,
            vec!["mcp:context7".to_string()]
        );
        assert!(
            outcome
                .snapshot
                .skills
                .iter()
                .filter(|s| s.normalized_name == "deploy")
                .all(|s| s.blocked_reason.is_none())
        );

        // 修改其中一个变体内容后重扫，dismissed 裁决依然保持非 stale
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\nversion: 1.1.0\n---\nClaude v1.1\n",
        )
        .unwrap();
        let after_edit = store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 3_000);
        assert!(!after_edit.governance.resolutions[0].stale);

        let reloaded = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        assert_eq!(
            reloaded.snapshot().governance.dismissed_conflict_keys,
            vec!["mcp:context7".to_string()]
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_skill_frontmatter_extracts_nested_metadata_version_and_upstream_fields() {
        let md = "---\nname: impeccable\ndescription: \"Design skill\"\nsource: pbakaus/impeccable\nmetadata:\n  version: 4.8.2\n  update_url: https://example.com/impeccable/SKILL.md\n---\nBody\n";
        let fm = parse_skill_frontmatter(md);
        assert_eq!(fm.name.as_deref(), Some("impeccable"));
        assert_eq!(fm.version.as_deref(), Some("4.8.2"));
        assert_eq!(fm.source.as_deref(), Some("pbakaus/impeccable"));
        assert_eq!(
            fm.update_url.as_deref(),
            Some("https://example.com/impeccable/SKILL.md")
        );
    }

    #[test]
    fn five_mode_policy_handles_auto_and_always_allow_accurately() {
        let store = CapabilityStore::in_memory();
        let mut snap = store.snapshot();
        snap.governance.policies.global.default_tool_policy = "auto".into();
        snap.governance.policies.websites.push(WebsiteCapabilityPolicy {
            id: "site-ds".into(),
            domain: "chat.deepseek.com".into(),
            skill_policy: "allow".into(),
            tool_policy: "ask".into(),
            mcp_policy: "allow".into(),
            enabled: true,
            note: None,
        });
        store.update_governance(snap.governance, None).unwrap();

        // Under global "auto": read-only fs/git tools allow, side-effect or clipboard.read ask
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.fs.read_file", None, None, None)
                .decision,
            CapabilityDecision::Allow
        );
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.git.diff", None, None, None)
                .decision,
            CapabilityDecision::Allow
        );
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.shell.exec", None, None, None)
                .decision,
            CapabilityDecision::Ask
        );
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.fs.edit_file", None, None, None)
                .decision,
            CapabilityDecision::Ask
        );
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.clipboard.read", None, None, None)
                .decision,
            CapabilityDecision::Ask
        );
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.http.local_request", None, None, None)
                .decision,
            CapabilityDecision::Ask
        );

        // Under website policy "ask", normal read tool asks unless item is set to "always_allow"
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.fs.read_file", None, Some("chat.deepseek.com"), None)
                .decision,
            CapabilityDecision::Ask
        );
        store
            .set_policy_decision("tool", "tool-native-fs-read-file", "always_allow", 5_000)
            .unwrap();
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.fs.read_file", None, Some("chat.deepseek.com"), None)
                .decision,
            CapabilityDecision::Allow
        );

        // Explicit item "deny" blocks regardless of website or global policy
        store
            .set_policy_decision("tool", "tool-native-fs-read-file", "deny", 6_000)
            .unwrap();
        assert_eq!(
            store
                .evaluate_tool_policy("qioqio.fs.read_file", None, Some("chat.deepseek.com"), None)
                .decision,
            CapabilityDecision::Deny
        );
    }

    #[test]
    fn scan_codebuddy_discovers_skills_mcp_env_keys_only_and_hook_count() {
        let tmp =
            std::env::temp_dir().join(format!("qioqio-codebuddy-cap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let cb_skill = fake_home.join(".codebuddy/skills/defi-review");
        fs::create_dir_all(&cb_skill).unwrap();
        fs::write(
            cb_skill.join("SKILL.md"),
            "---\nname: defi-review\ndescription: Review AMM invariants\n---\nCheck get_D.\n",
        )
        .unwrap();
        fs::write(
            fake_home.join(".codebuddy/settings.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "foundry-mcp": {
                        "command": "npx",
                        "args": ["-y", "foundry-mcp"],
                        "env": {
                            "ALCHEMY_KEY": "super-secret-value-never-persist"
                        }
                    }
                },
                "hooks": {
                    "PreToolUse": [
                        { "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo ok" }] }
                    ],
                    "Stop": [
                        { "hooks": [{ "type": "command", "command": "cargo test" }] }
                    ]
                },
                "enabledPlugins": {
                    "security-pack": true
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let (src, skills, mcps) = scan_codebuddy(Some(&fake_home), &[], None, 1_000);
        assert_eq!(src.id, "codebuddy");
        assert!(src.detected);
        assert!(src.read_only);
        assert_eq!(src.skill_count, 1);
        assert_eq!(src.mcp_count, 1);
        assert_eq!(src.plugin_count, 1);
        assert!(
            src.notes.as_deref().unwrap_or("").contains("2 条 Hook 规则"),
            "expected hook count in notes: {:?}",
            src.notes
        );
        assert_eq!(skills[0].source, "codebuddy");
        assert_eq!(skills[0].name, "defi-review");
        assert_eq!(mcps[0].name, "foundry-mcp");
        assert_eq!(mcps[0].env_keys, vec!["ALCHEMY_KEY".to_string()]);
        let serialized = serde_json::to_string(&mcps).unwrap();
        assert!(
            !serialized.contains("super-secret-value-never-persist"),
            "env secret value must NEVER leak into MCP metadata"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
