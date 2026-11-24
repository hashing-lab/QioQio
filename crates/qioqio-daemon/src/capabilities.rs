//! Capability Center 只读外部扫描与治理状态持久化。
//!
//! 职责与边界：
//! - 严格只读扫描本机 Claude Code (`~/.claude`, `~/.claude.json`)、Pi (`~/.pi`, `~/.agents`)
//!   与 Codex (`~/.codex`) 的 Skills 与 MCP 元数据配置，绝不修改任何外部 Agent 文件；
//! - 绝不暴露或持久化任何环境变量密钥值（仅提取 `envKeys` 键名）；
//! - 不内置 MCP Tool Server 或工具执行引擎（`runtimeStatus = "metadata_only"`）；
//! - 持久化用户侧启停开关、冲突裁决、策略规则与活动日志到 `<home>/config/capabilities.json` (0600)。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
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
}

/// 统一 Tools 视图（Native / Plugin / MCP / External 发现元信息）。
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
}

impl Default for GlobalCapabilityPolicy {
    fn default() -> Self {
        Self {
            skills_enabled: true,
            tools_enabled: true,
            mcp_enabled: true,
            external_discovery_enabled: true,
            default_skill_policy: "allow".into(),
            default_tool_policy: "ask".into(),
            default_mcp_policy: "allow".into(),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictResolutionRecord {
    pub conflict_key: String,
    pub strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_skill_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub resolved_at: u64,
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
    pub skill_enabled: BTreeMap<String, bool>,
    pub tool_enabled: BTreeMap<String, bool>,
    pub mcp_server_enabled: BTreeMap<String, bool>,
    pub mcp_tool_enabled: BTreeMap<String, bool>,
    pub policies: CapabilityPolicies,
    pub resolutions: Vec<ConflictResolutionRecord>,
    pub dismissed_similar_ids: Vec<String>,
    pub activity: Vec<CapabilityActivityEvent>,
}

impl Default for CapabilityGovernanceState {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            skill_enabled: BTreeMap::new(),
            tool_enabled: BTreeMap::new(),
            mcp_server_enabled: BTreeMap::new(),
            mcp_tool_enabled: BTreeMap::new(),
            policies: CapabilityPolicies::default(),
            resolutions: Vec::new(),
            dismissed_similar_ids: Vec::new(),
            activity: Vec::new(),
        }
    }
}

/// 完整 Capability Center 快照（API `GET /api/capabilities/snapshot` 返回形状）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySnapshot {
    pub last_scanned_at: u64,
    pub sources: Vec<AgentSourceRecord>,
    pub skills: Vec<DiscoveredSkillRecord>,
    pub mcp_servers: Vec<DiscoveredMcpRecord>,
    pub tools: Vec<DiscoveredToolRecord>,
    pub exact_duplicates: Vec<DuplicateGroup>,
    pub conflicts: Vec<ConflictGroup>,
    pub similar_candidates: Vec<SimilarCandidate>,
    pub governance: CapabilityGovernanceState,
}

#[derive(Debug, Default)]
struct CapabilityStateInner {
    snapshot: CapabilitySnapshot,
}

/// 线程安全 Capability Center 存储与只读外部扫描器。
pub struct CapabilityStore {
    governance_path: Option<PathBuf>,
    inner: Mutex<CapabilityStateInner>,
}

impl CapabilityStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            governance_path: None,
            inner: Mutex::new(CapabilityStateInner::default()),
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
            inner: Mutex::new(CapabilityStateInner {
                snapshot: CapabilitySnapshot {
                    governance,
                    ..CapabilitySnapshot::default()
                },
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
        let existing_gov = {
            self.inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot
                .governance
                .clone()
        };
        let mut next = build_capability_snapshot(
            home_dir,
            search_dirs,
            shim_dir,
            plugins,
            own_mcp,
            qioqio_skills_dir,
            existing_gov,
            now_ms,
        );
        push_activity(
            &mut next.governance.activity,
            CapabilityActivityEvent {
                id: format!("cap-scan-{now_ms}"),
                at: now_ms,
                kind: "discovery".into(),
                title: "完成本机 Agent 与能力扫描".into(),
                detail: Some(format!(
                    "{} 个来源 · {} Skills · {} MCP · {} 冲突",
                    next.sources.iter().filter(|s| s.detected).count(),
                    next.skills.len(),
                    next.mcp_servers.len(),
                    next.conflicts.len(),
                )),
                source: Some("qioqio".into()),
                level: if next.conflicts.is_empty() {
                    "ok".into()
                } else {
                    "warn".into()
                },
            },
        );
        self.persist_governance(&next.governance);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.snapshot = next.clone();
        next
    }

    /// 更新并持久化治理配置（启停开关、冲突裁决、策略规则、活动记录）。
    ///
    /// # Errors
    /// 序列化或原子写盘失败。
    pub fn update_governance(
        &self,
        mut next_gov: CapabilityGovernanceState,
        event: Option<CapabilityActivityEvent>,
    ) -> Result<CapabilityGovernanceState, String> {
        next_gov.version = SCHEMA_VERSION;
        if let Some(ev) = event {
            push_activity(&mut next_gov.activity, ev);
        }
        if next_gov.activity.len() > MAX_ACTIVITY_EVENTS {
            next_gov.activity.truncate(MAX_ACTIVITY_EVENTS);
        }
        self.persist_governance_strict(&next_gov)?;
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.snapshot.governance = next_gov.clone();
        Ok(next_gov)
    }

    fn persist_governance(&self, gov: &CapabilityGovernanceState) {
        let _ = self.persist_governance_strict(gov);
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
        && dir.is_dir()
    {
        qioqio_skills.extend(scan_skills_dir(dir, "qioqio", "QioQio", false, now_ms));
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
                content_hash: hash,
                file_path: format!("plugin://{}", p.manifest.plugin_id),
                canonical_path: format!("plugin://{}", p.manifest.plugin_id),
                content,
                truncated: false,
                updated_at: (p.updated_at * 1000.0) as u64,
                tags: vec!["plugin-skill-pack".into()],
            });
        }
    }
    for m in own_mcp {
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
            command_or_url: m.command_or_url.clone(),
            args: m.args.clone(),
            env_keys: m.env_keys.clone(),
            connection_status: "config_only".into(),
            config_enabled: m.enabled,
            declared_tools: vec![],
            declared_resources: vec![],
            declared_prompts: vec![],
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
        notes: Some("QioQio 自有声明式扩展与纯配置 MCP 元数据".into()),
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

    // 5. Tools 聚合：Native + Plugins + MCP
    let tools = build_tools_catalog(plugins, &mcp_servers);

    // 6. 去重、冲突与相似能力分析
    let (exact_duplicates, conflicts, similar_candidates) = analyze_skills(&skills);

    CapabilitySnapshot {
        last_scanned_at: now_ms,
        sources,
        skills,
        mcp_servers,
        tools,
        exact_duplicates,
        conflicts,
        similar_candidates,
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
    let (skill_status, skills) = if skills_dir.is_dir() {
        let items = scan_skills_dir(&skills_dir, "claude-code", "Claude Code", true, now_ms);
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
        config_dir: claude_dir.is_dir().then(|| claude_dir.display().to_string()),
        skill_scan_status: skill_status,
        mcp_scan_status: mcp_status,
        skill_count: skills.len(),
        mcp_count: mcps.len(),
        plugin_count,
        last_scanned_at: now_ms,
        notes: Some(
            "只读扫描 ~/.claude/skills、~/.claude/settings.json 与 ~/.claude.json".into(),
        ),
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
    let mut seen_skill_names = BTreeSet::new();
    let mut any_skill_dir_found = false;

    for cand_dir in [
        pi_agent_dir.join("skills"),
        pi_dir.join("skills"),
        agents_skills_dir.clone(),
    ] {
        if cand_dir.is_dir() {
            any_skill_dir_found = true;
            for item in scan_skills_dir(&cand_dir, "pi", "Pi", true, now_ms) {
                if seen_skill_names.insert(item.normalized_name.clone()) {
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
                                    name,
                                    val,
                                    "pi",
                                    "Pi",
                                    "global",
                                    None,
                                    &mcp_file,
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
        notes: settings_note.or_else(|| {
            Some("只读扫描 ~/.pi/agent/settings.json 与 ~/.agents/skills".into())
        }),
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
    let (skill_status, skills) = if skills_dir.is_dir() {
        let mut items = scan_skills_dir(&skills_dir, "codex", "Codex", true, now_ms);
        let sys_dir = skills_dir.join(".system");
        if sys_dir.is_dir() {
            for mut item in scan_skills_dir(&sys_dir, "codex", "Codex", true, now_ms) {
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

fn scan_skills_dir(
    dir: &Path,
    source: &str,
    source_label: &str,
    read_only: bool,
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
        // 使用 metadata（follow symlinks safely）；坏软链跳过不 panic。
        let Ok(meta) = fs::metadata(&entry_path) else {
            continue;
        };
        let (skill_file, fallback_name) = if meta.is_dir() {
            let md = entry_path.join("SKILL.md");
            if md.is_file() {
                (md, file_name.to_string())
            } else {
                let readme = entry_path.join("README.md");
                if readme.is_file() {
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
        });
    }
    out
}

#[derive(Default)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    tags: Vec<String>,
}

fn parse_skill_frontmatter(content: &str) -> SkillFrontmatter {
    let mut fm = SkillFrontmatter::default();
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---\n").or_else(|| trimmed.strip_prefix("---\r\n")) else {
        return fm;
    };
    let Some((yaml_block, _)) = rest.split_once("\n---").or_else(|| rest.split_once("\r\n---")) else {
        return fm;
    };
    for line in yaml_block.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
        if val.is_empty() {
            continue;
        }
        match key {
            "name" => fm.name = Some(val),
            "description" => fm.description = Some(val),
            "version" => fm.version = Some(val),
            "license" => fm.tags.push(format!("license:{val}")),
            _ => {}
        }
    }
    fm
}

fn extract_first_prose_line(content: &str) -> String {
    let body = if let Some(rest) = content.trim_start().strip_prefix("---") {
        rest.split_once("\n---")
            .map_or(content, |(_, after)| after)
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
    } else if raw_type == "http" || raw_type == "streamable_http" || (!url.is_empty() && cmd.is_empty()) {
        "streamable_http"
    } else {
        "stdio"
    };
    let command_or_url = if !cmd.is_empty() {
        cmd.to_string()
    } else if !url.is_empty() {
        url.to_string()
    } else {
        return None;
    };
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    // 严格只提取键名，绝不读取值。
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
    })
}

fn parse_codex_config_toml(raw: &str, config_path: &Path) -> (Vec<DiscoveredMcpRecord>, usize) {
    #[derive(Default)]
    struct RawCodexMcp {
        command: String,
        url: String,
        args: Vec<String>,
        env_keys: BTreeSet<String>,
        enabled: bool,
    }

    let mut servers: BTreeMap<String, RawCodexMcp> = BTreeMap::new();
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
                    servers.entry(server_name.to_string()).or_insert_with(|| RawCodexMcp {
                        enabled: true,
                        ..RawCodexMcp::default()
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
        let sub = parts.next();
        let Some(entry) = servers.get_mut(server_name) else {
            continue;
        };
        if sub == Some("env") {
            // 绝不记录 env 值，仅记录键名！
            entry.env_keys.insert(key.trim_matches('"').to_string());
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
            _ => {}
        }
    }

    let mut out = Vec::new();
    for (name, item) in servers {
        let transport = if !item.url.is_empty() && item.command.is_empty() {
            "streamable_http"
        } else {
            "stdio"
        };
        let command_or_url = if !item.command.is_empty() {
            item.command
        } else {
            item.url
        };
        if command_or_url.is_empty() {
            continue;
        }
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
            args: item.args,
            env_keys: item.env_keys.into_iter().collect(),
            connection_status: "external_readonly".into(),
            config_enabled: item.enabled,
            declared_tools: vec![],
            declared_resources: vec![],
            declared_prompts: vec![],
        });
    }
    (out, plugins_count)
}

fn strip_toml_string(raw: &str) -> String {
    let s = raw.split('#').next().unwrap_or(raw).trim();
    s.trim_matches('"').trim_matches('\'').to_string()
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.rsplit_once(']').map(|(a, _)| a))
        .unwrap_or(trimmed);
    inner
        .split(',')
        .map(strip_toml_string)
        .filter(|s| !s.is_empty())
        .collect()
}

fn build_tools_catalog(
    plugins: &[PluginRecord],
    mcp_servers: &[DiscoveredMcpRecord],
) -> Vec<DiscoveredToolRecord> {
    let mut tools = vec![
        DiscoveredToolRecord {
            id: "tool-native-policy-dry-run".into(),
            name: "policy.dry_run".into(),
            description: "QioQio 内置路由策略模拟与决策解释工具".into(),
            origin: "native".into(),
            source: "qioqio".into(),
            source_label: "QioQio Native".into(),
            execution_source: "qioqio-daemon::PolicyEvaluator".into(),
            runtime_status: "gateway_builtin".into(),
            parent_mcp_id: None,
            parent_plugin_id: None,
            read_only: false,
            schema: json!({
                "type": "object",
                "properties": {
                    "host": { "type": "string" },
                    "port": { "type": "integer" },
                    "ingressMode": { "type": "string" }
                },
                "required": ["host", "port"]
            }),
        },
        DiscoveredToolRecord {
            id: "tool-native-provider-probe".into(),
            name: "provider.health_probe".into(),
            description: "探测上游 LLM Provider 连通性与可用模型列表".into(),
            origin: "native".into(),
            source: "qioqio".into(),
            source_label: "QioQio Native".into(),
            execution_source: "qioqio-daemon::ProviderRegistry".into(),
            runtime_status: "gateway_builtin".into(),
            parent_mcp_id: None,
            parent_plugin_id: None,
            read_only: false,
            schema: json!({
                "type": "object",
                "properties": {
                    "providerId": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["providerId"]
            }),
        },
        DiscoveredToolRecord {
            id: "tool-native-diagnostics-check".into(),
            name: "diagnostics.network_check".into(),
            description: "执行本机端口监听、CA 状态、配置文件与上游可达性自检".into(),
            origin: "native".into(),
            source: "qioqio".into(),
            source_label: "QioQio Native".into(),
            execution_source: "qioqio-daemon::Diagnostics".into(),
            runtime_status: "gateway_builtin".into(),
            parent_mcp_id: None,
            parent_plugin_id: None,
            read_only: false,
            schema: json!({
                "type": "object",
                "properties": {
                    "checks": { "type": "array", "items": { "type": "string" } }
                }
            }),
        },
    ];

    for p in plugins {
        let enabled = p.state == PluginLifecycleState::Enabled;
        tools.push(DiscoveredToolRecord {
            id: format!("tool-plugin-{}", p.manifest.plugin_id),
            name: p.manifest.entrypoint.clone(),
            description: format!(
                "{}（{}）",
                p.manifest.description,
                if enabled { "插件已启用" } else { "插件未启用" }
            ),
            origin: "plugin".into(),
            source: p.manifest.plugin_id.clone(),
            source_label: p.manifest.name.clone(),
            execution_source: format!("plugin::{}", p.manifest.adapter_type),
            runtime_status: "declarative_plugin".into(),
            parent_mcp_id: None,
            parent_plugin_id: Some(p.manifest.plugin_id.clone()),
            read_only: false,
            schema: p.manifest.config_schema.clone(),
        });
    }

    for srv in mcp_servers {
        if srv.declared_tools.is_empty() {
            tools.push(DiscoveredToolRecord {
                id: format!("tool-mcp-{}-endpoint", srv.id),
                name: format!("{}::metadata", srv.name),
                description: format!(
                    "外部 MCP Server 元数据条目（{} {}；QioQio 不执行远程工具发现）",
                    srv.transport, srv.command_or_url
                ),
                origin: if srv.read_only {
                    "external".into()
                } else {
                    "mcp".into()
                },
                source: srv.source.clone(),
                source_label: format!("{} · {}", srv.source_label, srv.name),
                execution_source: format!("mcp::{} ({})", srv.transport, srv.command_or_url),
                runtime_status: "metadata_only".into(),
                parent_mcp_id: Some(srv.id.clone()),
                parent_plugin_id: None,
                read_only: srv.read_only,
                schema: json!({
                    "type": "object",
                    "description": "纯配置元数据，未连接 MCP Server 拉取工具 Schema",
                    "properties": {
                        "envKeys": { "type": "array", "items": { "type": "string" }, "default": srv.env_keys }
                    }
                }),
            });
        } else {
            for t in &srv.declared_tools {
                tools.push(DiscoveredToolRecord {
                    id: format!("tool-mcp-{}-{}", srv.id, normalize_skill_name(&t.name)),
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
                    runtime_status: "metadata_only".into(),
                    parent_mcp_id: Some(srv.id.clone()),
                    parent_plugin_id: None,
                    read_only: srv.read_only,
                    schema: t
                        .input_schema
                        .clone()
                        .unwrap_or_else(|| json!({ "type": "object" })),
                });
            }
        }
    }

    tools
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
        let mut by_hash: BTreeMap<&str, Vec<&DiscoveredSkillRecord>> = BTreeMap::new();
        for item in group {
            by_hash
                .entry(item.content_hash.as_str())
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
                    content_hash: (*hash).to_string(),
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

fn normalize_skill_name(raw: &str) -> String {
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

fn sha256_hex(bytes: &[u8]) -> String {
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
        let shared_md = "---\nname: code-review\ndescription: Review code\nversion: 1.0.0\n---\nBody A\n";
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
        let snap = store.scan_with_dirs(
            Some(&fake_home),
            &[bin_dir],
            None,
            &[],
            &[],
            None,
            10_000,
        );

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
            reloaded.snapshot().governance.policies.global.default_tool_policy,
            "deny"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
