//! Agent 注册表、适配器匹配、进程发现、未知应用归因与 Profile 管理。
//!
//! 职责与红线：
//! - 明确区分 [`StoredAgentDef`]（长期稳定 `stable_key` / `id = "app-" + sha1(stable_key)[:16]`）、
//!   [`TrackedInstance`]（按 `(pid, quantized_start_time_ms)` 建键，防止 PID 复用串号）、
//!   Process Identity 与 [`ObservedEndpoint`]；
//! - 严格诚实标识归因验证等级：只有 `ConsoleLaunch` / `CliWrapper` / `NetworkExtension`
//!   可标为 [`AttributionConfidence::Authoritative`]；Socket 归因、子进程推断、启发式名称匹配
//!   绝不伪装为 `Authoritative`（保持 [`AttributionConfidence::BestEffort`] 或 `Unknown`）；
//! - Agent Profiles 仅覆盖模型/路由策略与 `active_profile_id`，绝不修改用户未授权的 Provider
//!   凭据（Keychain）或 macOS 系统代理配置；
//! - 绝不在此处或 Gateway 主流程散落特例或实现任何 Tool Calling Runtime。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qioqio_contract::{
    Agent, AgentInstance, AgentKind, AgentProfile, Attribution, AttributionConfidence,
    AttributionSource, IngressMode, ObservedEndpoint, Strategy, StrategyKind, UnknownProcess,
};
use qioqio_gateway::PolicyPlane;
use qioqio_gateway::flow::FlowRecord;
use qioqio_platform::process::ProcessInfo;
use qioqio_policy::identity::{
    agent_rule_id, application_id_for, is_launch_source, sha1_hex, validate_rule_key,
};
use qioqio_policy::rules::{OrderedRuleStore, strategy_to_action};
use serde::{Deserialize, Serialize};

use crate::events::{EventBus, now_unix_ms};
use crate::paths::write_private_atomic;

const SCHEMA_VERSION: u32 = 1;
const MAX_AGENTS: usize = 512;
const MAX_UNKNOWN_ENTRIES: usize = 512;
const MAX_INSTANCES_PER_AGENT: usize = 64;

/// Agent Adapter 规格声明（将常用 CLI / Desktop 适配收敛在注册表元数据中，不散落进 Gateway 主流程）。
#[derive(Debug, Clone, Copy)]
pub struct AgentAdapterSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub kind: AgentKind,
    pub executable_names: &'static [&'static str],
    pub bundle_ids: &'static [&'static str],
    pub default_endpoint: &'static str,
    pub default_api_path: &'static str,
    pub desktop_app_bundle: Option<&'static str>,
    pub access_note: &'static str,
}

/// 内置标准 CLI / Desktop Agent 适配器表。
pub const BUILTIN_ADAPTERS: &[AgentAdapterSpec] = &[
    AgentAdapterSpec {
        id: "claude",
        display_name: "Claude Code",
        kind: AgentKind::Cli,
        executable_names: &["claude"],
        bundle_ids: &[],
        default_endpoint: "api.anthropic.com",
        default_api_path: "/v1/messages",
        desktop_app_bundle: None,
        access_note: "推荐通过 CLI Wrapper / Console Launch 接入以获得 Authoritative 身份与进程级 Bypass。",
    },
    AgentAdapterSpec {
        id: "codex",
        display_name: "Codex CLI",
        kind: AgentKind::Cli,
        executable_names: &["codex"],
        bundle_ids: &[],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/responses",
        desktop_app_bundle: None,
        access_note: "推荐通过 CLI Wrapper / Console Launch 接入以获得 Authoritative 身份与进程级 Bypass。",
    },
    AgentAdapterSpec {
        id: "gemini",
        display_name: "Gemini CLI",
        kind: AgentKind::Cli,
        executable_names: &["gemini"],
        bundle_ids: &[],
        default_endpoint: "generativelanguage.googleapis.com",
        default_api_path: "/v1beta/models",
        desktop_app_bundle: None,
        access_note: "推荐通过 CLI Wrapper / Console Launch 接入；在系统代理模式下按 Socket 尽力归因。",
    },
    AgentAdapterSpec {
        id: "aider",
        display_name: "Aider",
        kind: AgentKind::Cli,
        executable_names: &["aider"],
        bundle_ids: &[],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/chat/completions",
        desktop_app_bundle: None,
        access_note: "Python CLI 建议经 CLI Wrapper / Console Launch 运行以保留参数与精确归因。",
    },
    AgentAdapterSpec {
        id: "opencode",
        display_name: "OpenCode",
        kind: AgentKind::Cli,
        executable_names: &["opencode"],
        bundle_ids: &[],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/chat/completions",
        desktop_app_bundle: None,
        access_note: "推荐通过 CLI Wrapper / Console Launch 接入以区分同解释器脚本进程。",
    },
    AgentAdapterSpec {
        id: "pi",
        display_name: "Pi CLI",
        kind: AgentKind::Cli,
        executable_names: &["pi"],
        bundle_ids: &[],
        default_endpoint: "api.anthropic.com",
        default_api_path: "/v1/messages",
        desktop_app_bundle: None,
        access_note: "Node/Bun 运行时在系统代理下易共享 TLS 指纹，强烈建议经 CLI Wrapper / Console Launch 接入。",
    },
    AgentAdapterSpec {
        id: "cursor",
        display_name: "Cursor",
        kind: AgentKind::App,
        executable_names: &["Cursor", "cursor"],
        bundle_ids: &["com.todesktop.230313mzl4w4u92"],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/chat/completions",
        desktop_app_bundle: Some("Cursor.app"),
        access_note: "桌面应用经系统代理接入时以 Socket 尽力归因（BestEffort）；Electron Helper 多进程并发连接与证书 Pinning 流量可能表现为 Passthrough 或需按 Endpoint 治理。",
    },
    AgentAdapterSpec {
        id: "claude-desktop",
        display_name: "Claude Desktop",
        kind: AgentKind::App,
        executable_names: &["Claude", "Claude Helper"],
        bundle_ids: &["com.anthropic.claudefordesktop"],
        default_endpoint: "api.anthropic.com",
        default_api_path: "/v1/messages",
        desktop_app_bundle: Some("Claude.app"),
        access_note: "桌面应用经系统代理接入时仅能按本机 Socket 尽力归因；若应用启用 TLS Pinning 或直连云端 MCP，将保持 Passthrough 而无法 MITM 改写。",
    },
    AgentAdapterSpec {
        id: "windsurf",
        display_name: "Windsurf",
        kind: AgentKind::App,
        executable_names: &["Windsurf", "windsurf"],
        bundle_ids: &["com.exafunction.windsurf"],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/chat/completions",
        desktop_app_bundle: Some("Windsurf.app"),
        access_note: "桌面应用经系统代理接入时以 Socket 尽力归因（BestEffort）；无法在系统代理入口单进程免检（Bypass 自动降级为 Passthrough）。",
    },
    AgentAdapterSpec {
        id: "zed",
        display_name: "Zed",
        kind: AgentKind::App,
        executable_names: &["zed", "Zed"],
        bundle_ids: &["dev.zed.Zed"],
        default_endpoint: "api.anthropic.com",
        default_api_path: "/v1/messages",
        desktop_app_bundle: Some("Zed.app"),
        access_note: "桌面应用经系统代理接入时按本机 Socket 尽力归因（BestEffort）；不支持环境级 Bypass。",
    },
    AgentAdapterSpec {
        id: "chatgpt",
        display_name: "ChatGPT",
        kind: AgentKind::App,
        executable_names: &["ChatGPT"],
        bundle_ids: &["com.openai.chat"],
        default_endpoint: "api.openai.com",
        default_api_path: "/v1/responses",
        desktop_app_bundle: Some("ChatGPT.app"),
        access_note: "桌面应用经系统代理接入时按 Socket 尽力归因；若上游启用证书 Pinning，连接将安全 Passthrough 而不强制解密。",
    },
];

/// 按可执行路径/应用名/Bundle ID/脚本路径匹配内置 Adapter。
#[must_use]
pub fn match_adapter(
    executable: &str,
    app_name: &str,
    bundle_id: &str,
    script_path: &str,
) -> Option<&'static AgentAdapterSpec> {
    if !bundle_id.trim().is_empty()
        && let Some(spec) = BUILTIN_ADAPTERS.iter().find(|spec| {
            spec.bundle_ids
                .iter()
                .any(|id| id.eq_ignore_ascii_case(bundle_id.trim()))
        })
    {
        return Some(spec);
    }

    let exec_base = path_basename(executable);
    let script_base = path_basename(script_path);
    let app_trim = app_name.trim();

    for spec in BUILTIN_ADAPTERS {
        for cand in spec.executable_names {
            if (!exec_base.is_empty() && exec_base.eq_ignore_ascii_case(cand))
                || (!script_base.is_empty() && script_base.eq_ignore_ascii_case(cand))
                || (!app_trim.is_empty() && app_trim.eq_ignore_ascii_case(cand))
            {
                return Some(spec);
            }
        }
        if !app_trim.is_empty() && app_trim.eq_ignore_ascii_case(spec.display_name) {
            return Some(spec);
        }
    }
    None
}

fn path_basename(path: &str) -> &str {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "";
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed)
}

fn quantize_start_time(start_time: Option<f64>) -> Option<u64> {
    start_time.map(|t| (t.max(0.0) * 1000.0).round() as u64)
}

fn confidence_rank(confidence: AttributionConfidence) -> u8 {
    match confidence {
        AttributionConfidence::Unknown => 0,
        AttributionConfidence::BestEffort => 1,
        AttributionConfidence::Authoritative => 2,
    }
}

/// 诚实计算身份验证等级：绝不把启发式/Socket 归因提升为 `Authoritative`。
#[must_use]
pub fn honest_verification_level(
    source: AttributionSource,
    reported_confidence: AttributionConfidence,
) -> AttributionConfidence {
    match source {
        AttributionSource::ConsoleLaunch
        | AttributionSource::CliWrapper
        | AttributionSource::NetworkExtension => {
            if reported_confidence == AttributionConfidence::Authoritative {
                AttributionConfidence::Authoritative
            } else {
                AttributionConfidence::BestEffort
            }
        }
        AttributionSource::SocketAttribution | AttributionSource::Manual => {
            AttributionConfidence::BestEffort
        }
        AttributionSource::Unknown => AttributionConfidence::Unknown,
    }
}

/// 持久化 Agent 定义（对应一个逻辑 Agent，可对应多个历史/活跃进程实例）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentDef {
    pub id: String,
    pub stable_key: String,
    pub name: String,
    pub kind: AgentKind,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_identifier: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub hidden_from_dock: bool,
    #[serde(default)]
    pub ingress_sources: Vec<IngressMode>,
    pub attribution: Attribution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default)]
    pub config_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_note: Option<String>,
    #[serde(default)]
    pub observed_endpoints: BTreeMap<String, ObservedEndpoint>,
}

/// 进程级观测实例（按 `(pid, quantized_start_time_ms)` 索引）。
#[derive(Debug, Clone)]
struct TrackedInstance {
    agent_id: String,
    pid: u32,
    process_start_time: Option<f64>,
    parent_pid: Option<u32>,
    executable: String,
    ingress: IngressMode,
    launch_session_id: Option<String>,
    alive: bool,
    last_seen_at: f64,
    evidence: Vec<String>,
}

/// 未归因/未知候选进程聚合条。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredUnknownEntry {
    pub id: String,
    pub group_key: String,
    pub process: String,
    pub latest_pid: u32,
    pub path: String,
    pub requests: u64,
    pub hosts: BTreeSet<String>,
    pub last_seen_at: u64,
    pub ignored: bool,
    pub verification_level: AttributionConfidence,
    pub attribution_source: AttributionSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_key: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub seen_pids: BTreeSet<u32>,
}

impl StoredUnknownEntry {
    fn to_contract(&self) -> UnknownProcess {
        UnknownProcess {
            id: self.id.clone(),
            process: self.process.clone(),
            pid: self.latest_pid,
            path: self.path.clone(),
            requests: self.requests,
            hosts: self.hosts.iter().cloned().collect(),
            last_seen_at: self.last_seen_at,
            ignored: Some(self.ignored),
            verification_level: Some(self.verification_level),
            attribution_source: Some(self.attribution_source),
            process_start_time: self.process_start_time,
            parent_pid: self.parent_pid,
            stable_key: self.stable_key.clone(),
            evidence: Some(self.evidence.clone()),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAgentsFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    agents: BTreeMap<String, StoredAgentDef>,
    #[serde(default)]
    unknown: BTreeMap<String, StoredUnknownEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedProfilesFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    profiles: BTreeMap<String, AgentProfile>,
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

/// 手工或未知进程流观测附加上下文（由 caller / test 提供，不触碰外部状态）。
#[derive(Debug, Clone, Default)]
pub struct FlowObservationContext {
    pub process_start_time: Option<f64>,
    pub parent_pid: Option<u32>,
    pub executable: Option<String>,
    pub script_path: Option<String>,
    pub ingress_mode: Option<IngressMode>,
    pub evidence: Vec<String>,
}

/// Application PATCH 输入（Strategy + UI 元数据）。
#[derive(Debug, Clone, Default)]
pub struct AgentPatchInput {
    pub name: Option<String>,
    pub pinned: Option<bool>,
    pub hidden_from_dock: Option<bool>,
    pub strategy: Option<Strategy>,
}

/// Registry 状态容器。
#[derive(Debug, Default)]
struct RegistryState {
    agents_doc: PersistedAgentsFile,
    profiles_doc: PersistedProfilesFile,
    instances: BTreeMap<(u32, Option<u64>), TrackedInstance>,
}

/// 线程安全且原子持久化到 `<home>/config/agents.json` 与 `agent-profiles.json` 的 Agent 注册表。
#[derive(Debug)]
pub struct AgentRegistry {
    agents_path: Option<PathBuf>,
    profiles_path: Option<PathBuf>,
    state: Mutex<RegistryState>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl AgentRegistry {
    /// 纯内存实例（单测用）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            agents_path: None,
            profiles_path: None,
            state: Mutex::new(RegistryState {
                agents_doc: PersistedAgentsFile {
                    version: SCHEMA_VERSION,
                    ..PersistedAgentsFile::default()
                },
                profiles_doc: PersistedProfilesFile {
                    version: SCHEMA_VERSION,
                    ..PersistedProfilesFile::default()
                },
                instances: BTreeMap::new(),
            }),
        }
    }

    /// 从 `<home>/config/{agents,agent-profiles}.json` 装载（缺失 → 空注册表）。
    #[must_use]
    pub fn load_or_init(agents_path: PathBuf, profiles_path: PathBuf) -> Self {
        let agents_doc = std::fs::read_to_string(&agents_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedAgentsFile>(&raw).ok())
            .unwrap_or_else(|| PersistedAgentsFile {
                version: SCHEMA_VERSION,
                ..PersistedAgentsFile::default()
            });
        let profiles_doc = std::fs::read_to_string(&profiles_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedProfilesFile>(&raw).ok())
            .unwrap_or_else(|| PersistedProfilesFile {
                version: SCHEMA_VERSION,
                ..PersistedProfilesFile::default()
            });
        Self {
            agents_path: Some(agents_path),
            profiles_path: Some(profiles_path),
            state: Mutex::new(RegistryState {
                agents_doc,
                profiles_doc,
                instances: BTreeMap::new(),
            }),
        }
    }

    /// 扫描本机已安装的常见 CLI（PATH，自动跳过 QioQio shim）与 macOS `/Applications/*.app`（仅只读 stat）。
    pub fn scan_local_installations(
        &self,
        path_env: Option<&str>,
        shim_dir: Option<&Path>,
        applications_dir: Option<&Path>,
        now_ms: f64,
    ) {
        self.scan_local_installations_with_home(
            path_env,
            shim_dir,
            applications_dir,
            None,
            false,
            now_ms,
        );
    }

    /// 扫描本机已安装的 CLI（扩展 macOS 常见安装路径 + 用户家目录工具链 + 配置目录兜底）与桌面应用。
    pub fn scan_local_installations_with_home(
        &self,
        path_env: Option<&str>,
        shim_dir: Option<&Path>,
        applications_dir: Option<&Path>,
        home_dir: Option<&Path>,
        include_system_fallbacks: bool,
        now_ms: f64,
    ) {
        let search_dirs =
            build_augmented_search_paths(path_env, home_dir, include_system_fallbacks);
        let user_apps_dir = home_dir.map(|h| h.join("Applications"));
        let mut discovered: Vec<(&'static AgentAdapterSpec, String, &'static str)> = Vec::new();
        for spec in BUILTIN_ADAPTERS {
            if spec.kind == AgentKind::Cli {
                if let Some(real_bin) =
                    find_real_binary_in_dirs(spec.executable_names, &search_dirs, shim_dir)
                {
                    discovered.push((spec, real_bin, "builtin_adapter"));
                } else if let Some(home) = home_dir
                    && let Some(cfg_dir) = detect_cli_config_dir(spec.id, home)
                {
                    discovered.push((spec, cfg_dir.display().to_string(), "config_dir_detected"));
                }
            } else if spec.kind == AgentKind::App
                && let Some(bundle_name) = spec.desktop_app_bundle
            {
                let sys_cand = applications_dir.map(|d| d.join(bundle_name));
                let user_cand = user_apps_dir.as_ref().map(|d| d.join(bundle_name));
                if let Some(cand) = sys_cand.filter(|p| p.exists()).or_else(|| user_cand.filter(|p| p.exists())) {
                    discovered.push((spec, cand.display().to_string(), "builtin_adapter"));
                }
            }
        }
        if discovered.is_empty() {
            return;
        }
        let doc_to_save = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty = false;
            for (spec, path, config_source) in discovered {
                let stable_key = if let Some(bundle) = spec.bundle_ids.first() {
                    format!("bundle:{bundle}")
                } else {
                    format!("exec:{path}")
                };
                // 若同 adapter 或同 stable_key 已登记，保留用户自定义名称与持久化偏好；
                // 若原先仅靠 config_dir_detected 发现而现已找到真实可执行文件，升级 path。
                if let Some(existing) = guard.agents_doc.agents.values_mut().find(|a| {
                    a.stable_key == stable_key
                        || a.adapter_id.as_deref() == Some(spec.id)
                        || (!path.is_empty() && a.path == path)
                }) {
                    if existing.config_source == "config_dir_detected"
                        && config_source == "builtin_adapter"
                        && existing.path != path
                    {
                        existing.path = path;
                        existing.config_source = config_source.to_string();
                        dirty = true;
                    }
                    continue;
                }
                if guard.agents_doc.agents.len() >= MAX_AGENTS {
                    break;
                }
                let id = application_id_for(&stable_key);
                let default_ingress = match spec.kind {
                    AgentKind::Cli => vec![IngressMode::CliWrapper],
                    AgentKind::App => vec![IngressMode::SystemProxy],
                    _ => vec![],
                };
                let def = StoredAgentDef {
                    id: id.clone(),
                    stable_key,
                    name: spec.display_name.to_string(),
                    kind: spec.kind,
                    path,
                    bundle_id: spec.bundle_ids.first().map(|s| (*s).to_string()),
                    signing_identifier: None,
                    pinned: false,
                    hidden_from_dock: false,
                    ingress_sources: default_ingress,
                    attribution: Attribution {
                        source: match spec.kind {
                            AgentKind::Cli => AttributionSource::CliWrapper,
                            AgentKind::App => AttributionSource::SocketAttribution,
                            _ => AttributionSource::Unknown,
                        },
                        confidence: match spec.kind {
                            AgentKind::Cli => AttributionConfidence::BestEffort,
                            _ => AttributionConfidence::Unknown,
                        },
                    },
                    last_seen_at: Some(now_ms),
                    last_used_at: None,
                    endpoint: Some(spec.default_endpoint.to_string()),
                    api_path: Some(spec.default_api_path.to_string()),
                    native_models: None,
                    adapter_id: Some(spec.id.to_string()),
                    active_profile_id: None,
                    config_source: config_source.to_string(),
                    access_note: Some(spec.access_note.to_string()),
                    observed_endpoints: BTreeMap::new(),
                };
                guard.agents_doc.agents.insert(id, def);
                dirty = true;
            }
            if dirty {
                Some(guard.agents_doc.clone())
            } else {
                None
            }
        };
        if let (Some(path), Some(doc)) = (self.agents_path.as_deref(), doc_to_save) {
            persist_agents_quiet(path, &doc);
        }
    }

    /// 注册或更新 LaunchSession 对应的 Authoritative 进程实例。
    pub fn register_launch_session(
        &self,
        session: &qioqio_contract::LaunchSession,
        now_ms: f64,
        bus: Option<&EventBus>,
    ) -> String {
        let stable_key = if !session.executable.is_empty() {
            format!("launch:{}:{}", session.executable, session.name)
        } else {
            format!("launch:{}", session.id)
        };
        let adapter = match_adapter(&session.executable, &session.name, "", "");
        let kind = adapter.map_or(AgentKind::Cli, |spec| spec.kind);

        let (agent_id, doc_to_save) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let agent_id = resolve_or_create_agent_id(
                &mut guard.agents_doc.agents,
                &stable_key,
                &session.name,
                &session.executable,
                None,
                None,
                kind,
                adapter,
                Attribution {
                    source: AttributionSource::ConsoleLaunch,
                    confidence: AttributionConfidence::Authoritative,
                },
                IngressMode::ConsoleLaunch,
                now_ms,
                true,
                "console_launch",
            );
            let inst_key = (
                session.root_pid,
                quantize_start_time(session.process_start_time),
            );
            guard.instances.insert(
                inst_key,
                TrackedInstance {
                    agent_id: agent_id.clone(),
                    pid: session.root_pid,
                    process_start_time: session.process_start_time,
                    parent_pid: None,
                    executable: session.executable.clone(),
                    ingress: IngressMode::ConsoleLaunch,
                    launch_session_id: Some(session.id.clone()),
                    alive: session.status == qioqio_contract::LaunchSessionStatus::Running,
                    last_seen_at: now_ms,
                    evidence: vec![format!("launch_session:{}", session.id)],
                },
            );
            trim_instances_if_needed(&mut guard.instances, &agent_id);
            (agent_id, Some(guard.agents_doc.clone()))
        };

        if let (Some(path), Some(doc)) = (self.agents_path.as_deref(), doc_to_save) {
            persist_agents_quiet(path, &doc);
        }
        if let Some(bus) = bus {
            bus.publish(
                "agent.seen",
                qioqio_contract::RuntimeEventSource::Launch,
                qioqio_contract::RuntimeEventScope::Session,
                serde_json::json!({
                    "agentId": agent_id,
                    "launchSessionId": session.id,
                    "pid": session.root_pid,
                }),
            );
        }
        agent_id
    }

    /// Launch 会话停止或自然退出时清理活跃进程实例状态。
    pub fn mark_launch_session_stopped(&self, session_id: &str, now_ms: f64) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for inst in guard.instances.values_mut() {
            if inst.launch_session_id.as_deref() == Some(session_id) {
                inst.alive = false;
                inst.last_seen_at = now_ms;
            }
        }
    }

    /// 清理已退出或 PID 已复用的旧进程实例（防 PID 复用错误沿用历史身份）。
    pub fn reap_exited_instances(&self, process_info: &dyn ProcessInfo) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for inst in guard.instances.values_mut() {
            if !inst.alive {
                continue;
            }
            if !process_info.is_alive(inst.pid) {
                inst.alive = false;
                continue;
            }
            if let Some(recorded) = inst.process_start_time
                && !process_info.matches_start_time(inst.pid, Some(recorded))
            {
                // PID 已被另一个新进程复用：必须终止旧实例并加上明确证据标记。
                inst.alive = false;
                let tag = "pid_reused_mismatch".to_string();
                if !inst.evidence.contains(&tag) {
                    inst.evidence.push(tag);
                }
            }
        }
    }

    /// 观测一条流量记录并归属到已知 Agent 或未知候选进程；返回匹配到的 `agentId`（未知则返回 None）。
    pub fn observe_flow(
        &self,
        record: &FlowRecord,
        ctx: &FlowObservationContext,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
        bus: Option<&EventBus>,
    ) -> Option<String> {
        let ingress = ctx.ingress_mode.unwrap_or(match record.identity_source {
            AttributionSource::ConsoleLaunch => IngressMode::ConsoleLaunch,
            AttributionSource::CliWrapper => IngressMode::CliWrapper,
            _ => IngressMode::SystemProxy,
        });

        let parsed = parse_identity_key(&record.identity_key);
        let executable = ctx
            .executable
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(parsed.executable.as_deref())
            .unwrap_or("")
            .to_string();
        let script_path = ctx
            .script_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("");

        let pid_start_time = ctx
            .process_start_time
            .or(parsed.pid_start_time)
            .or_else(|| {
                record
                    .client_pid
                    .and_then(|pid| process_info.start_time(pid))
            });

        let base_confidence =
            honest_verification_level(record.identity_source, record.identity_confidence);

        let mut evidence = ctx.evidence.clone();
        if let Some(pid) = record.client_pid {
            evidence.push(format!("pid:{pid}"));
        }
        if let Some(st) = pid_start_time {
            evidence.push(format!("start_time:{st:.0}"));
        }
        if !executable.is_empty() {
            evidence.push(format!("exec:{}", path_basename(&executable)));
        }
        if !record.host.is_empty() {
            evidence.push(format!("endpoint:{}", record.host));
        }

        let (matched_agent_id, unknown_snapshot_id, doc_to_save) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            // 先按活跃/已退出进程状态刷新（防止归并进已退出或 PID 复用冲突的父实例）。
            for inst in guard.instances.values_mut() {
                if inst.alive
                    && (!process_info.is_alive(inst.pid)
                        || (inst.process_start_time.is_some()
                            && !process_info.matches_start_time(inst.pid, inst.process_start_time)))
                {
                    inst.alive = false;
                }
            }

            // 1) Launch 会话精确归属
            let by_launch = if !record.session_id.is_empty() {
                guard
                    .instances
                    .values()
                    .find(|inst| {
                        inst.launch_session_id.as_deref() == Some(record.session_id.as_str())
                    })
                    .map(|inst| inst.agent_id.clone())
            } else {
                None
            };

            // 2) 已登记 Agent（按 stable_key / bundle / signing / executable）
            let by_registered = by_launch.or_else(|| {
                find_registered_agent_id(
                    &guard.agents_doc.agents,
                    &record.identity_key,
                    &executable,
                    parsed.bundle_id.as_deref(),
                    parsed.signing_identifier.as_deref(),
                )
            });

            // 3) 内置已知 Agent 适配器（如 claude / codex / cursor）
            let matched_adapter = match_adapter(
                &executable,
                &record.app,
                parsed.bundle_id.as_deref().unwrap_or(""),
                script_path,
            );

            // 4) 若进程未直接匹配已知 Agent，检查父进程是否属于某个受控/已知活跃实例（标注 BestEffort）
            let parent_link = if by_registered.is_none()
                && matched_adapter.is_none()
                && let Some(ppid) = ctx.parent_pid
            {
                guard
                    .instances
                    .values()
                    .find(|inst| {
                        inst.pid == ppid
                            && inst.alive
                            && process_info.is_alive(ppid)
                            && (inst.process_start_time.is_none()
                                || process_info.matches_start_time(ppid, inst.process_start_time))
                    })
                    .map(|inst| (inst.agent_id.clone(), format!("child_of_pid:{ppid}")))
            } else {
                None
            };

            if let Some((agent_id, child_ev)) = parent_link {
                evidence.push(child_ev);
                // 子进程归属最高只可能是 BestEffort（除非经 LaunchSession 直接认证）。
                let child_confidence = match base_confidence {
                    AttributionConfidence::Authoritative => AttributionConfidence::Authoritative,
                    _ => AttributionConfidence::BestEffort,
                };
                if let Some(def) = guard.agents_doc.agents.get_mut(&agent_id) {
                    update_agent_observation(
                        def,
                        ingress,
                        Attribution {
                            source: record.identity_source,
                            confidence: child_confidence,
                        },
                        record,
                        now_ms,
                    );
                }
                if let Some(pid) = record.client_pid {
                    let inst_key = (pid, quantize_start_time(pid_start_time));
                    guard.instances.insert(
                        inst_key,
                        TrackedInstance {
                            agent_id: agent_id.clone(),
                            pid,
                            process_start_time: pid_start_time,
                            parent_pid: ctx.parent_pid,
                            executable: executable.clone(),
                            ingress,
                            launch_session_id: (!record.session_id.is_empty())
                                .then(|| record.session_id.clone()),
                            alive: true,
                            last_seen_at: now_ms,
                            evidence: evidence.clone(),
                        },
                    );
                    trim_instances_if_needed(&mut guard.instances, &agent_id);
                }
                (Some(agent_id), None, Some(guard.agents_doc.clone()))
            } else if by_registered.is_some()
                || matched_adapter.is_some()
                || is_launch_source(record.identity_source)
            {
                let target_stable_key = if !record.identity_key.is_empty()
                    && !record.identity_key.starts_with("pid:")
                    && record.identity_key != "unknown"
                {
                    record.identity_key.clone()
                } else if let Some(spec) = matched_adapter {
                    if let Some(bundle) = spec.bundle_ids.first() {
                        format!("bundle:{bundle}")
                    } else if !executable.is_empty() {
                        format!("exec:{executable}")
                    } else {
                        format!("exec:{}", spec.id)
                    }
                } else if !executable.is_empty() {
                    format!("exec:{executable}")
                } else {
                    format!("launch:{}", record.session_id)
                };

                let agent_id = if let Some(existing_id) = by_registered {
                    if let Some(def) = guard.agents_doc.agents.get_mut(&existing_id) {
                        update_agent_observation(
                            def,
                            ingress,
                            Attribution {
                                source: record.identity_source,
                                confidence: base_confidence,
                            },
                            record,
                            now_ms,
                        );
                    }
                    existing_id
                } else {
                    let display_name = matched_adapter
                        .map(|s| s.display_name.to_string())
                        .unwrap_or_else(|| {
                            if !record.app.is_empty() && record.app != "unknown" {
                                record.app.clone()
                            } else if !executable.is_empty() {
                                path_basename(&executable).to_string()
                            } else {
                                "Agent".to_string()
                            }
                        });
                    let kind = matched_adapter.map_or_else(
                        || {
                            if is_launch_source(record.identity_source) {
                                AgentKind::Cli
                            } else {
                                AgentKind::Custom
                            }
                        },
                        |spec| spec.kind,
                    );
                    resolve_or_create_agent_id(
                        &mut guard.agents_doc.agents,
                        &target_stable_key,
                        &display_name,
                        &executable,
                        parsed.bundle_id.as_deref(),
                        parsed.signing_identifier.as_deref(),
                        kind,
                        matched_adapter,
                        Attribution {
                            source: record.identity_source,
                            confidence: base_confidence,
                        },
                        ingress,
                        now_ms,
                        true,
                        "discovered_flow",
                    )
                };

                if let Some(pid) = record.client_pid {
                    let inst_key = (pid, quantize_start_time(pid_start_time));
                    guard.instances.insert(
                        inst_key,
                        TrackedInstance {
                            agent_id: agent_id.clone(),
                            pid,
                            process_start_time: pid_start_time,
                            parent_pid: ctx.parent_pid,
                            executable: executable.clone(),
                            ingress,
                            launch_session_id: (!record.session_id.is_empty())
                                .then(|| record.session_id.clone()),
                            alive: true,
                            last_seen_at: now_ms,
                            evidence: evidence.clone(),
                        },
                    );
                    trim_instances_if_needed(&mut guard.instances, &agent_id);
                }
                (Some(agent_id), None, Some(guard.agents_doc.clone()))
            } else {
                // 未识别到已知 Agent：归入 UnknownProcess（按应用合理归并，保留进程实例证据与核验等级）
                let unknown_id = record_unknown_flow(
                    &mut guard.agents_doc.unknown,
                    record,
                    &executable,
                    pid_start_time,
                    ctx.parent_pid,
                    base_confidence,
                    &evidence,
                    now_ms,
                );
                (None, Some(unknown_id), Some(guard.agents_doc.clone()))
            }
        };

        if let (Some(path), Some(doc)) = (self.agents_path.as_deref(), doc_to_save) {
            persist_agents_quiet(path, &doc);
        }
        if let Some(bus) = bus {
            if let Some(ref aid) = matched_agent_id {
                bus.publish(
                    "agent.seen",
                    qioqio_contract::RuntimeEventSource::Mitm,
                    qioqio_contract::RuntimeEventScope::System,
                    serde_json::json!({
                        "agentId": aid,
                        "host": record.host,
                    }),
                );
            } else if let Some(ref uid) = unknown_snapshot_id {
                bus.publish(
                    "agent.seen",
                    qioqio_contract::RuntimeEventSource::Mitm,
                    qioqio_contract::RuntimeEventScope::System,
                    serde_json::json!({
                        "unknownId": uid,
                        "host": record.host,
                    }),
                );
            }
        }
        matched_agent_id
    }

    /// 列出全部已知 Agent（先回收已退出/PID 复用实例，再融合当前规则策略覆盖）。
    #[must_use]
    pub fn list_agents(
        &self,
        rules: &OrderedRuleStore,
        process_info: &dyn ProcessInfo,
    ) -> Vec<Agent> {
        self.reap_exited_instances(process_info);
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<Agent> = guard
            .agents_doc
            .agents
            .values()
            .map(|def| materialize_agent(def, &guard.instances, rules))
            .collect();
        out.sort_by(|a, b| {
            b.running
                .cmp(&a.running)
                .then_with(|| b.pinned.cmp(&a.pinned))
                .then_with(|| {
                    b.last_used_at
                        .unwrap_or(0.0)
                        .total_cmp(&a.last_used_at.unwrap_or(0.0))
                })
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out
    }

    /// 查询单个 Agent。
    #[must_use]
    pub fn get_agent(
        &self,
        id: &str,
        rules: &OrderedRuleStore,
        process_info: &dyn ProcessInfo,
    ) -> Option<Agent> {
        self.reap_exited_instances(process_info);
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let def = guard.agents_doc.agents.get(id)?;
        Some(materialize_agent(def, &guard.instances, rules))
    }

    /// 手动添加自定义 Agent。
    ///
    /// # Errors
    /// 名称为空或持久化失败。
    #[allow(clippy::too_many_arguments)]
    pub fn create_manual_agent(
        &self,
        name: &str,
        kind: AgentKind,
        executable_path: &str,
        bundle_id: Option<&str>,
        endpoint: Option<&str>,
        rules: &OrderedRuleStore,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
    ) -> Result<Agent, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("agent name cannot be empty".into());
        }
        let path_trim = executable_path.trim();
        let stable_key = if let Some(bundle) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) {
            format!("bundle:{bundle}")
        } else if !path_trim.is_empty() {
            format!("exec:{path_trim}")
        } else {
            let slug = format!("manual:{}", &sha1_hex(name.as_bytes())[..12]);
            slug
        };
        let adapter = match_adapter(path_trim, name, bundle_id.unwrap_or(""), "");

        let (agent_id, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let agent_id = resolve_or_create_agent_id(
                &mut guard.agents_doc.agents,
                &stable_key,
                name,
                path_trim,
                bundle_id,
                None,
                kind,
                adapter,
                Attribution {
                    source: AttributionSource::Manual,
                    confidence: AttributionConfidence::BestEffort,
                },
                IngressMode::SystemProxy,
                now_ms,
                false,
                "manual",
            );
            if let Some(ep) = endpoint.map(str::trim).filter(|s| !s.is_empty())
                && let Some(def) = guard.agents_doc.agents.get_mut(&agent_id)
            {
                def.endpoint = Some(ep.to_string());
            }
            (agent_id, guard.agents_doc.clone())
        };
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        self.get_agent(&agent_id, rules, process_info)
            .ok_or_else(|| "created agent disappeared".to_string())
    }

    /// 更新 Agent 元数据与路由策略覆盖（同步写 rules.json 与 PolicyPlane）。
    ///
    /// # Errors
    /// 策略校验或持久化失败。
    pub fn patch_agent(
        &self,
        id: &str,
        patch: AgentPatchInput,
        plane: &PolicyPlane,
        rules_path: &Path,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
    ) -> Result<Option<Agent>, String> {
        let stable_key = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(def) = guard.agents_doc.agents.get_mut(id) else {
                return Ok(None);
            };
            if let Some(ref name) = patch.name {
                let clean = name.trim();
                if clean.is_empty() {
                    return Err("agent name cannot be empty".into());
                }
                def.name = clean.to_string();
            }
            if let Some(pinned) = patch.pinned {
                def.pinned = pinned;
            }
            if let Some(hidden) = patch.hidden_from_dock {
                def.hidden_from_dock = hidden;
            }
            if patch.strategy.is_some() {
                // 手工修改策略时清除旧的 Profile 绑定标签，避免展示与实际策略漂移。
                def.active_profile_id = None;
            }
            def.stable_key.clone()
        };

        if let Some(ref strategy) = patch.strategy {
            apply_agent_strategy_to_plane(
                &stable_key,
                strategy,
                plane,
                rules_path,
                now_ms / 1000.0,
            )?;
        }

        let doc = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.agents_doc.clone()
        };
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        let rules = plane.rules();
        Ok(self.get_agent(id, &rules, process_info))
    }

    /// 删除自定义 Agent 及其专属规则（内置/手动以外仍允许删除用户登记项）。
    ///
    /// # Errors
    /// 持久化失败。
    pub fn delete_agent(
        &self,
        id: &str,
        plane: &PolicyPlane,
        rules_path: &Path,
    ) -> Result<bool, String> {
        let (removed_key, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(def) = guard.agents_doc.agents.remove(id) else {
                return Ok(false);
            };
            guard.instances.retain(|_, inst| inst.agent_id != id);
            (def.stable_key, guard.agents_doc.clone())
        };
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        if validate_rule_key(&removed_key).is_ok() {
            let mut next_rules = (*plane.rules()).clone();
            if next_rules.delete_agent_rule(&removed_key).is_some() {
                persist_rules_strict(rules_path, &next_rules)?;
                plane.update_rules(next_rules);
            }
        }
        Ok(true)
    }

    /// 列出未知候选应用。
    #[must_use]
    pub fn list_unknown(&self) -> Vec<UnknownProcess> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<UnknownProcess> = guard
            .agents_doc
            .unknown
            .values()
            .map(StoredUnknownEntry::to_contract)
            .collect();
        out.sort_by(|a, b| {
            a.ignored
                .unwrap_or(false)
                .cmp(&b.ignored.unwrap_or(false))
                .then_with(|| b.last_seen_at.cmp(&a.last_seen_at))
        });
        out
    }

    /// 忽略 / 取消忽略未知应用。
    ///
    /// # Errors
    /// 持久化失败。
    pub fn set_unknown_ignored(&self, uid: &str, ignored: bool) -> Result<bool, String> {
        let doc = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.agents_doc.unknown.get_mut(uid) else {
                return Ok(false);
            };
            entry.ignored = ignored;
            guard.agents_doc.clone()
        };
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        Ok(true)
    }

    /// 将未知应用转为正式 Agent（可选直接设为 Bypass 策略）。
    ///
    /// # Errors
    /// 规则或持久化失败。
    #[allow(clippy::too_many_arguments)]
    pub fn convert_unknown(
        &self,
        uid: &str,
        name: Option<&str>,
        kind: Option<AgentKind>,
        set_bypass: bool,
        plane: &PolicyPlane,
        rules_path: &Path,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
    ) -> Result<Option<Agent>, String> {
        let (agent_id, stable_key, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.agents_doc.unknown.remove(uid) else {
                return Ok(None);
            };
            let resolved_name = name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| entry.process.clone());
            let stable_key = entry
                .stable_key
                .clone()
                .filter(|k| validate_rule_key(k).is_ok())
                .unwrap_or_else(|| {
                    if !entry.path.is_empty() && entry.path != "unknown" {
                        format!("exec:{}", entry.path)
                    } else {
                        format!("exec:{}", entry.process)
                    }
                });
            let resolved_kind = kind.unwrap_or(AgentKind::Custom);
            let adapter = match_adapter(&entry.path, &resolved_name, "", "");
            let agent_id = resolve_or_create_agent_id(
                &mut guard.agents_doc.agents,
                &stable_key,
                &resolved_name,
                &entry.path,
                None,
                None,
                resolved_kind,
                adapter,
                Attribution {
                    source: entry.attribution_source,
                    confidence: honest_verification_level(
                        entry.attribution_source,
                        entry.verification_level,
                    ),
                },
                IngressMode::SystemProxy,
                now_ms,
                true,
                "converted_unknown",
            );
            if let Some(def) = guard.agents_doc.agents.get_mut(&agent_id) {
                if let Some(first_host) = entry.hosts.iter().next() {
                    def.endpoint.get_or_insert_with(|| first_host.clone());
                }
                for host in &entry.hosts {
                    def.observed_endpoints.insert(
                        host.clone(),
                        ObservedEndpoint {
                            host: host.clone(),
                            endpoint_id: None,
                            requests: entry.requests,
                            last_seen_at: entry.last_seen_at as f64,
                        },
                    );
                }
            }
            for inst in guard.instances.values_mut() {
                if entry.seen_pids.contains(&inst.pid) && inst.agent_id == uid {
                    inst.agent_id = agent_id.clone();
                }
            }
            (agent_id, stable_key, guard.agents_doc.clone())
        };

        if set_bypass {
            apply_agent_strategy_to_plane(
                &stable_key,
                &Strategy::Bypass,
                plane,
                rules_path,
                now_ms / 1000.0,
            )?;
        }

        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        let rules = plane.rules();
        Ok(self.get_agent(&agent_id, &rules, process_info))
    }

    /// 列出全部保存的 Agent Profiles。
    #[must_use]
    pub fn list_profiles(&self) -> Vec<AgentProfile> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<AgentProfile> = guard.profiles_doc.profiles.values().cloned().collect();
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }

    /// 创建或更新 Agent Profile（仅存储模型/路由策略预设，绝不触及凭据或系统代理）。
    ///
    /// # Errors
    /// 名称为空或路由动作非法。
    pub fn upsert_profile(
        &self,
        id: Option<&str>,
        name: &str,
        agent_id: Option<&str>,
        strategy: Strategy,
        description: Option<&str>,
        now_ms: f64,
    ) -> Result<AgentProfile, String> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err("profile name cannot be empty".into());
        }
        if let Strategy::Route { ref model, .. } = strategy
            && model.trim().is_empty()
        {
            return Err("route profile requires a non-empty model".into());
        }
        let profile_id = id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "prof-{}",
                    &sha1_hex(format!("{clean_name}|{}", now_ms as u64).as_bytes())[..12]
                )
            });

        let (profile, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let created_at = guard
                .profiles_doc
                .profiles
                .get(&profile_id)
                .map_or(now_ms, |p| p.created_at);
            let profile = AgentProfile {
                id: profile_id.clone(),
                name: clean_name.to_string(),
                agent_id: agent_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                strategy,
                description: description
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                created_at,
                updated_at: now_ms,
            };
            guard
                .profiles_doc
                .profiles
                .insert(profile_id, profile.clone());
            (profile, guard.profiles_doc.clone())
        };
        if let Some(path) = self.profiles_path.as_deref() {
            write_profiles_strict(path, &doc)?;
        }
        Ok(profile)
    }

    /// 删除 Profile。
    ///
    /// # Errors
    /// 持久化失败。
    pub fn delete_profile(&self, profile_id: &str) -> Result<bool, String> {
        let (removed, agents_doc, profiles_doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = guard.profiles_doc.profiles.remove(profile_id).is_some();
            if !removed {
                return Ok(false);
            }
            for def in guard.agents_doc.agents.values_mut() {
                if def.active_profile_id.as_deref() == Some(profile_id) {
                    def.active_profile_id = None;
                }
            }
            (true, guard.agents_doc.clone(), guard.profiles_doc.clone())
        };
        if let Some(path) = self.profiles_path.as_deref() {
            write_profiles_strict(path, &profiles_doc)?;
        }
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &agents_doc)?;
        }
        Ok(removed)
    }

    /// 为指定 Agent 应用（或清除）Profile：仅修改该 Agent 的模型/路由规则与 `active_profile_id`，
    /// 绝不改写任何 Provider 凭据或系统代理状态。
    ///
    /// # Errors
    /// Profile 不存在、或路由规则持久化失败。
    pub fn apply_profile(
        &self,
        agent_id: &str,
        profile_id: Option<&str>,
        plane: &PolicyPlane,
        rules_path: &Path,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
    ) -> Result<Option<Agent>, String> {
        let (stable_key, strategy, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let strategy = match profile_id {
                Some(pid) => {
                    let Some(prof) = guard.profiles_doc.profiles.get(pid) else {
                        return Err(format!("agent profile '{pid}' not found"));
                    };
                    Some(prof.strategy.clone())
                }
                None => None,
            };
            let Some(def) = guard.agents_doc.agents.get_mut(agent_id) else {
                return Ok(None);
            };
            def.active_profile_id = profile_id.map(ToOwned::to_owned);
            (def.stable_key.clone(), strategy, guard.agents_doc.clone())
        };

        if let Some(strategy) = strategy {
            apply_agent_strategy_to_plane(
                &stable_key,
                &strategy,
                plane,
                rules_path,
                now_ms / 1000.0,
            )?;
        }
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        let rules = plane.rules();
        Ok(self.get_agent(agent_id, &rules, process_info))
    }
}

fn apply_agent_strategy_to_plane(
    stable_key: &str,
    strategy: &Strategy,
    plane: &PolicyPlane,
    rules_path: &Path,
    now_secs: f64,
) -> Result<(), String> {
    validate_rule_key(stable_key).map_err(|err| err.to_string())?;
    let mut next_rules = (*plane.rules()).clone();
    match strategy {
        Strategy::Inherit => {
            next_rules.delete_agent_rule(stable_key);
        }
        other => {
            let action = strategy_to_action(other).map_err(|err| err.to_string())?;
            next_rules
                .upsert_agent_rule(stable_key, action, now_secs)
                .map_err(|err| err.to_string())?;
        }
    }
    persist_rules_strict(rules_path, &next_rules)?;
    plane.update_rules(next_rules);
    Ok(())
}

fn persist_rules_strict(rules_path: &Path, rules: &OrderedRuleStore) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&rules.to_document())
        .map_err(|err| format!("serialize rules failed: {err}"))?;
    write_private_atomic(rules_path, &bytes).map_err(|err| format!("persist rules failed: {err}"))
}

#[allow(clippy::too_many_arguments)]
fn resolve_or_create_agent_id(
    agents: &mut BTreeMap<String, StoredAgentDef>,
    stable_key: &str,
    name: &str,
    executable: &str,
    bundle_id: Option<&str>,
    signing_identifier: Option<&str>,
    kind: AgentKind,
    adapter: Option<&'static AgentAdapterSpec>,
    attribution: Attribution,
    ingress: IngressMode,
    now_ms: f64,
    used_now: bool,
    config_source: &str,
) -> String {
    if let Some(existing_id) = agents
        .iter()
        .find(|(_, a)| a.stable_key == stable_key)
        .map(|(id, _)| id.clone())
    {
        if let Some(def) = agents.get_mut(&existing_id) {
            if !def.ingress_sources.contains(&ingress) {
                def.ingress_sources.push(ingress);
            }
            if confidence_rank(attribution.confidence) > confidence_rank(def.attribution.confidence)
            {
                def.attribution = attribution;
            }
            if def.path.is_empty() && !executable.is_empty() {
                def.path = executable.to_string();
            }
            def.last_seen_at = Some(now_ms);
            if used_now {
                def.last_used_at = Some(now_ms);
            }
        }
        return existing_id;
    }

    let id = application_id_for(stable_key);
    if agents.len() >= MAX_AGENTS
        && let Some(oldest_unpinned) = agents
            .iter()
            .filter(|(_, a)| !a.pinned)
            .min_by(|(_, a), (_, b)| {
                a.last_seen_at
                    .unwrap_or(0.0)
                    .total_cmp(&b.last_seen_at.unwrap_or(0.0))
            })
            .map(|(k, _)| k.clone())
    {
        agents.remove(&oldest_unpinned);
    }
    let def = StoredAgentDef {
        id: id.clone(),
        stable_key: stable_key.to_string(),
        name: name.to_string(),
        kind,
        path: executable.to_string(),
        bundle_id: bundle_id
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| adapter.and_then(|s| s.bundle_ids.first().map(|b| (*b).to_string()))),
        signing_identifier: signing_identifier
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        pinned: false,
        hidden_from_dock: false,
        ingress_sources: vec![ingress],
        attribution,
        last_seen_at: Some(now_ms),
        last_used_at: used_now.then_some(now_ms),
        endpoint: adapter.map(|s| s.default_endpoint.to_string()),
        api_path: adapter.map(|s| s.default_api_path.to_string()),
        native_models: None,
        adapter_id: adapter.map(|s| s.id.to_string()),
        active_profile_id: None,
        config_source: config_source.to_string(),
        access_note: adapter.map(|s| s.access_note.to_string()),
        observed_endpoints: BTreeMap::new(),
    };
    agents.insert(id.clone(), def);
    id
}

fn update_agent_observation(
    def: &mut StoredAgentDef,
    ingress: IngressMode,
    attribution: Attribution,
    record: &FlowRecord,
    now_ms: f64,
) {
    if !def.ingress_sources.contains(&ingress) {
        def.ingress_sources.push(ingress);
    }
    if confidence_rank(attribution.confidence) >= confidence_rank(def.attribution.confidence)
        && attribution.source != AttributionSource::Unknown
    {
        def.attribution = attribution;
    }
    def.last_seen_at = Some(now_ms);
    def.last_used_at = Some(now_ms);
    if !record.host.is_empty() {
        let entry = def
            .observed_endpoints
            .entry(record.host.clone())
            .or_insert_with(|| ObservedEndpoint {
                host: record.host.clone(),
                endpoint_id: (!record.endpoint_id.is_empty()).then(|| record.endpoint_id.clone()),
                requests: 0,
                last_seen_at: now_ms,
            });
        entry.requests += 1;
        entry.last_seen_at = now_ms;
        if entry.endpoint_id.is_none() && !record.endpoint_id.is_empty() {
            entry.endpoint_id = Some(record.endpoint_id.clone());
        }
        if def.endpoint.is_none() {
            def.endpoint = Some(record.host.clone());
        }
    }
    if !record.path.is_empty() && def.api_path.is_none() {
        def.api_path = Some(record.path.clone());
    }
    let observed_model = if !record.actual_model.is_empty() {
        Some(record.actual_model.as_str())
    } else if !record.original_model.is_empty() {
        Some(record.original_model.as_str())
    } else {
        None
    };
    if let Some(model) = observed_model {
        let list = def.native_models.get_or_insert_with(Vec::new);
        if !list.iter().any(|m| m == model) && list.len() < 32 {
            list.push(model.to_string());
        }
    }
}

fn find_registered_agent_id(
    agents: &BTreeMap<String, StoredAgentDef>,
    identity_key: &str,
    executable: &str,
    bundle_id: Option<&str>,
    signing_identifier: Option<&str>,
) -> Option<String> {
    if !identity_key.is_empty()
        && let Some((id, _)) = agents.iter().find(|(_, a)| a.stable_key == identity_key)
    {
        return Some(id.clone());
    }
    if let Some(bundle) = bundle_id.filter(|s| !s.is_empty())
        && let Some((id, _)) = agents
            .iter()
            .find(|(_, a)| a.bundle_id.as_deref() == Some(bundle))
    {
        return Some(id.clone());
    }
    if let Some(signing) = signing_identifier.filter(|s| !s.is_empty())
        && let Some((id, _)) = agents
            .iter()
            .find(|(_, a)| a.signing_identifier.as_deref() == Some(signing))
    {
        return Some(id.clone());
    }
    if !executable.is_empty()
        && let Some((id, _)) = agents
            .iter()
            .find(|(_, a)| !a.path.is_empty() && a.path == executable)
    {
        return Some(id.clone());
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn record_unknown_flow(
    unknown: &mut BTreeMap<String, StoredUnknownEntry>,
    record: &FlowRecord,
    executable: &str,
    process_start_time: Option<f64>,
    parent_pid: Option<u32>,
    verification_level: AttributionConfidence,
    evidence: &[String],
    now_ms: f64,
) -> String {
    let process_name = if !record.app.is_empty() && record.app != "unknown" {
        record.app.clone()
    } else if !executable.is_empty() {
        path_basename(executable).to_string()
    } else {
        "unknown".to_string()
    };
    let path_display = if !executable.is_empty() {
        executable.to_string()
    } else {
        process_name.clone()
    };
    let stable_candidate = (!record.identity_key.is_empty()
        && !record.identity_key.starts_with("pid:")
        && record.identity_key != "unknown")
        .then(|| record.identity_key.clone());

    // 合理归并：按稳定身份 / 可执行路径 / 进程名归并同应用，避免同一个未知 CLI 因多次连接刷屏，
    // 同时保留实例 PID 集合与验证证据。
    let group_key = if let Some(ref key) = stable_candidate {
        format!("key:{key}")
    } else if !executable.is_empty() {
        format!("exec:{executable}")
    } else {
        format!("proc:{process_name}")
    };
    let uid = format!("unk-{}", &sha1_hex(group_key.as_bytes())[..12]);

    if !unknown.contains_key(&uid)
        && unknown.len() >= MAX_UNKNOWN_ENTRIES
        && let Some(oldest) = unknown
            .iter()
            .min_by_key(|(_, e)| e.last_seen_at)
            .map(|(k, _)| k.clone())
    {
        unknown.remove(&oldest);
    }

    let entry = unknown
        .entry(uid.clone())
        .or_insert_with(|| StoredUnknownEntry {
            id: uid.clone(),
            group_key,
            process: process_name.clone(),
            latest_pid: record.client_pid.unwrap_or(0),
            path: path_display.clone(),
            requests: 0,
            hosts: BTreeSet::new(),
            last_seen_at: now_ms as u64,
            ignored: false,
            verification_level,
            attribution_source: record.identity_source,
            process_start_time,
            parent_pid,
            stable_key: stable_candidate.clone(),
            evidence: Vec::new(),
            seen_pids: BTreeSet::new(),
        });
    entry.requests += 1;
    entry.last_seen_at = now_ms as u64;
    if let Some(pid) = record.client_pid {
        entry.latest_pid = pid;
        entry.seen_pids.insert(pid);
    }
    if process_start_time.is_some() {
        entry.process_start_time = process_start_time;
    }
    if parent_pid.is_some() {
        entry.parent_pid = parent_pid;
    }
    if !record.host.is_empty() {
        entry.hosts.insert(record.host.clone());
    }
    if confidence_rank(verification_level) > confidence_rank(entry.verification_level) {
        entry.verification_level = verification_level;
        entry.attribution_source = record.identity_source;
    }
    for ev in evidence {
        if !entry.evidence.contains(ev) && entry.evidence.len() < 16 {
            entry.evidence.push(ev.clone());
        }
    }
    uid
}

fn materialize_agent(
    def: &StoredAgentDef,
    instances: &BTreeMap<(u32, Option<u64>), TrackedInstance>,
    rules: &OrderedRuleStore,
) -> Agent {
    let mut agent_instances: Vec<AgentInstance> = instances
        .values()
        .filter(|inst| inst.agent_id == def.id)
        .map(|inst| AgentInstance {
            pid: inst.pid,
            process_start_time: inst.process_start_time,
            parent_pid: inst.parent_pid,
            executable: inst.executable.clone(),
            ingress: inst.ingress,
            launch_session_id: inst.launch_session_id.clone(),
            alive: inst.alive,
            last_seen_at: inst.last_seen_at,
            evidence: inst.evidence.clone(),
        })
        .collect();
    agent_instances.sort_by(|a, b| {
        b.alive
            .cmp(&a.alive)
            .then_with(|| b.last_seen_at.total_cmp(&a.last_seen_at))
    });

    let mut pids = Vec::new();
    for inst in &agent_instances {
        if inst.alive && !pids.contains(&inst.pid) {
            pids.push(inst.pid);
        }
    }
    let running = !pids.is_empty();

    let rule_id = agent_rule_id(&def.stable_key);
    let strategy_override = rules
        .rule(&rule_id)
        .filter(|rule| rule.enabled)
        .map_or(StrategyKind::Inherit, |rule| rule.action.kind());

    let observed_endpoints: Vec<ObservedEndpoint> =
        def.observed_endpoints.values().cloned().collect();

    let config_health = evaluate_config_health(def);

    Agent {
        id: def.id.clone(),
        stable_key: def.stable_key.clone(),
        name: def.name.clone(),
        kind: def.kind,
        path: def.path.clone(),
        bundle_id: def.bundle_id.clone(),
        signing_identifier: def.signing_identifier.clone(),
        running,
        pids,
        ingress_sources: def.ingress_sources.clone(),
        attribution: def.attribution.clone(),
        pinned: def.pinned,
        hidden_from_dock: def.hidden_from_dock,
        last_seen_at: def.last_seen_at,
        last_used_at: def.last_used_at,
        strategy_override,
        endpoint: def.endpoint.clone(),
        api_path: def.api_path.clone(),
        native_models: def.native_models.clone(),
        active_profile_id: def.active_profile_id.clone(),
        config_source: Some(def.config_source.clone()),
        config_health: Some(config_health),
        access_note: def.access_note.clone(),
        instances: (!agent_instances.is_empty()).then_some(agent_instances),
        observed_endpoints: (!observed_endpoints.is_empty()).then_some(observed_endpoints),
    }
}

fn evaluate_config_health(def: &StoredAgentDef) -> String {
    if def.path.is_empty() {
        return "unconfigured".to_string();
    }
    let p = Path::new(&def.path);
    if p.is_absolute() {
        if p.exists() {
            "ok".to_string()
        } else {
            "degraded".to_string()
        }
    } else {
        "ok".to_string()
    }
}

fn trim_instances_if_needed(
    instances: &mut BTreeMap<(u32, Option<u64>), TrackedInstance>,
    agent_id: &str,
) {
    let matching: Vec<(u32, Option<u64>)> = instances
        .iter()
        .filter(|(_, v)| v.agent_id == agent_id && !v.alive)
        .map(|(k, _)| *k)
        .collect();
    if matching.len() > MAX_INSTANCES_PER_AGENT {
        let remove_count = matching.len() - MAX_INSTANCES_PER_AGENT;
        let mut to_sort: Vec<((u32, Option<u64>), f64)> = matching
            .into_iter()
            .filter_map(|k| instances.get(&k).map(|v| (k, v.last_seen_at)))
            .collect();
        to_sort.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in to_sort.into_iter().take(remove_count) {
            instances.remove(&k);
        }
    }
}

#[derive(Default)]
struct ParsedKey {
    executable: Option<String>,
    bundle_id: Option<String>,
    signing_identifier: Option<String>,
    pid_start_time: Option<f64>,
}

fn parse_identity_key(key: &str) -> ParsedKey {
    let mut out = ParsedKey::default();
    if let Some(rest) = key.strip_prefix("launch:") {
        if let Some((exec, _name)) = rest.split_once(':')
            && !exec.is_empty()
        {
            out.executable = Some(exec.to_string());
        }
    } else if let Some(rest) = key.strip_prefix("exec:") {
        if !rest.is_empty() {
            out.executable = Some(rest.to_string());
        }
    } else if let Some(rest) = key.strip_prefix("bundle:") {
        if !rest.is_empty() {
            out.bundle_id = Some(rest.to_string());
        }
    } else if let Some(rest) = key.strip_prefix("signing:") {
        if !rest.is_empty() {
            out.signing_identifier = Some(rest.to_string());
        }
    } else if let Some(rest) = key.strip_prefix("pid:")
        && let Some((_pid_str, start_str)) = rest.split_once(':')
    {
        out.pid_start_time = start_str.parse::<f64>().ok();
    }
    out
}

/// 汇总 `PATH` 与 macOS / 家目录常见 CLI 安装目录（去重保序），解决 GUI / launchd 最小 PATH 问题。
#[must_use]
pub fn build_augmented_search_paths(
    path_env: Option<&str>,
    home_dir: Option<&Path>,
    include_system_fallbacks: bool,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(path_str) = path_env {
        for d in std::env::split_paths(path_str) {
            push_unique(d);
        }
    }
    if include_system_fallbacks {
        for sys in ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"] {
            push_unique(PathBuf::from(sys));
        }
    }
    if let Some(home) = home_dir {
        for rel in [
            ".bun/bin",
            ".local/bin",
            ".cargo/bin",
            ".opencode/bin",
            "Library/pnpm",
            ".npm-global/bin",
            ".volta/bin",
            ".codebuddy/bin",
        ] {
            push_unique(home.join(rel));
        }
        let nvm_dir = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_dir) {
            let mut nvm_bins: Vec<PathBuf> = entries
                .filter_map(std::result::Result::ok)
                .map(|e| e.path().join("bin"))
                .filter(|p| p.is_dir())
                .collect();
            nvm_bins.sort();
            nvm_bins.reverse();
            for bin_dir in nvm_bins {
                push_unique(bin_dir);
            }
        }
    }
    dirs
}

/// 在给定目录列表中查找真实可执行文件（跳过 QioQio CLI shim）。
#[must_use]
pub fn find_real_binary_in_dirs(
    names: &[&str],
    dirs: &[PathBuf],
    shim_dir: Option<&Path>,
) -> Option<String> {
    let canon_shim = shim_dir.and_then(|d| std::fs::canonicalize(d).ok());
    for dir in dirs {
        if let Some(ref cshim) = canon_shim
            && std::fs::canonicalize(dir).ok().as_ref() == Some(cshim)
        {
            continue;
        }
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() && is_non_shim_executable(&cand) {
                return Some(cand.display().to_string());
            }
        }
    }
    None
}

fn detect_cli_config_dir(adapter_id: &str, home: &Path) -> Option<PathBuf> {
    let candidates: &[&str] = match adapter_id {
        "claude" => &[".claude"],
        "pi" => &[".pi"],
        "codex" => &[".codex"],
        "gemini" => &[".gemini"],
        "opencode" => &[".config/opencode", ".opencode"],
        "aider" => &[".aider"],
        _ => &[],
    };
    candidates
        .iter()
        .map(|rel| home.join(rel))
        .find(|p| p.is_dir())
}

fn is_non_shim_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || (meta.permissions().mode() & 0o111 == 0) {
        return false;
    }
    // 跳过 QioQio 自身 shim 包装脚本。
    if let Ok(head) = std::fs::read(path) {
        let preview = String::from_utf8_lossy(&head[..head.len().min(512)]);
        if preview.contains("# qioqio cli-integration shim") {
            return false;
        }
    }
    true
}

fn persist_agents_quiet(path: &Path, doc: &PersistedAgentsFile) {
    let _ = write_agents_strict(path, doc);
}

fn write_agents_strict(path: &Path, doc: &PersistedAgentsFile) -> Result<(), String> {
    let raw =
        serde_json::to_vec_pretty(doc).map_err(|err| format!("serialize agents failed: {err}"))?;
    write_private_atomic(path, &raw).map_err(|err| format!("persist agents failed: {err}"))
}

fn write_profiles_strict(path: &Path, doc: &PersistedProfilesFile) -> Result<(), String> {
    let raw = serde_json::to_vec_pretty(doc)
        .map_err(|err| format!("serialize agent profiles failed: {err}"))?;
    write_private_atomic(path, &raw).map_err(|err| format!("persist agent profiles failed: {err}"))
}

/// 生成当前时间戳毫秒（代理 [`now_unix_ms`] 便于测试对齐）。
#[must_use]
pub fn registry_now_ms() -> f64 {
    now_unix_ms() as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::process::FakeProcessInfo;
    use qioqio_policy::{BypassConfig, EndpointRegistry};

    fn flow(
        app: &str,
        key: &str,
        pid: Option<u32>,
        host: &str,
        src: AttributionSource,
        conf: AttributionConfidence,
    ) -> FlowRecord {
        FlowRecord {
            app: app.to_string(),
            identity_key: key.to_string(),
            client_pid: pid,
            host: host.to_string(),
            endpoint_id: "anthropic".to_string(),
            identity_source: src,
            identity_confidence: conf,
            ..FlowRecord::default()
        }
    }

    #[test]
    fn pid_reuse_never_merges_into_old_process_instance() {
        let reg = AgentRegistry::in_memory();
        let proc_info = FakeProcessInfo::new();
        proc_info.alive(4242, 1_000.0);

        let f1 = flow(
            "claude",
            "exec:/usr/local/bin/claude",
            Some(4242),
            "api.anthropic.com",
            AttributionSource::SocketAttribution,
            AttributionConfidence::BestEffort,
        );
        let id1 = reg
            .observe_flow(
                &f1,
                &FlowObservationContext {
                    process_start_time: Some(1_000.0),
                    ..FlowObservationContext::default()
                },
                &proc_info,
                10_000.0,
                None,
            )
            .expect("claude matched");

        // 模拟操作系统回收后将 PID 4242 复用给了一个全新启动时间的新进程（start_time = 9_999.0）。
        proc_info.reuse_pid(4242, 9_999.0);
        let rules = OrderedRuleStore::new();
        let listed_before = reg.list_agents(&rules, &proc_info);
        assert_eq!(listed_before.len(), 1);
        assert!(
            !listed_before[0].running,
            "stale reused PID must be marked offline"
        );
        assert!(listed_before[0].pids.is_empty());

        // 若新 PID=4242 实际对应另一个未知程序，绝不能因为同 PID 而合并进旧实例，且旧实例保持 alive=false。
        let f2 = flow(
            "mystery",
            "exec:/tmp/mystery",
            Some(4242),
            "api.openai.com",
            AttributionSource::SocketAttribution,
            AttributionConfidence::BestEffort,
        );
        let id2 = reg.observe_flow(
            &f2,
            &FlowObservationContext {
                process_start_time: Some(9_999.0),
                ..FlowObservationContext::default()
            },
            &proc_info,
            20_000.0,
            None,
        );
        assert!(id2.is_none());
        let old_agent = reg.get_agent(&id1, &rules, &proc_info).unwrap();
        assert!(!old_agent.running);
        let insts = old_agent.instances.unwrap();
        assert_eq!(insts.len(), 1);
        assert!(!insts[0].alive);
        assert_eq!(insts[0].process_start_time, Some(1_000.0));
    }

    #[test]
    fn child_process_inherits_agent_with_explicit_evidence_and_best_effort_only() {
        let reg = AgentRegistry::in_memory();
        let proc_info = FakeProcessInfo::new();
        proc_info.alive(500, 100.0);
        proc_info.alive(501, 105.0);

        let session = qioqio_contract::LaunchSession {
            id: "sess-1".into(),
            root_pid: 500,
            process_start_time: Some(100.0),
            executable: "/usr/local/bin/codex".into(),
            name: "Codex CLI".into(),
            cwd: None,
            args: None,
            proxy_port: 18100,
            port_source: Some(qioqio_contract::LaunchPortSource::Pool),
            status: qioqio_contract::LaunchSessionStatus::Running,
            descendants: vec![501],
            source: qioqio_contract::LaunchSource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            started_at: "2026-11-24T00:00:00Z".into(),
            stopped_at: None,
        };
        let parent_agent_id = reg.register_launch_session(&session, 1_000.0, None);

        // 子进程经 Socket 发起请求：名称未知但 parent_pid = 500 存活且 start_time 匹配。
        let child_flow = FlowRecord {
            app: "node".into(),
            identity_key: "exec:/usr/bin/node".into(),
            client_pid: Some(501),
            host: "api.openai.com".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::Authoritative, // 测试恶意传入 Authoritative 也会被降为 BestEffort
            ..FlowRecord::default()
        };
        let resolved = reg.observe_flow(
            &child_flow,
            &FlowObservationContext {
                process_start_time: Some(105.0),
                parent_pid: Some(500),
                ..FlowObservationContext::default()
            },
            &proc_info,
            2_000.0,
            None,
        );
        assert_eq!(resolved.as_deref(), Some(parent_agent_id.as_str()));

        let agent = reg
            .get_agent(&parent_agent_id, &OrderedRuleStore::new(), &proc_info)
            .unwrap();
        assert_eq!(agent.pids.len(), 2);
        let child_inst = agent
            .instances
            .unwrap()
            .into_iter()
            .find(|i| i.pid == 501)
            .expect("child instance recorded");
        assert!(child_inst.evidence.iter().any(|e| e == "child_of_pid:500"));
        assert!(child_inst.alive);
    }

    #[test]
    fn process_exit_clears_running_and_pids() {
        let reg = AgentRegistry::in_memory();
        let proc_info = FakeProcessInfo::new();
        proc_info.alive(777, 50.0);
        let f = flow(
            "claude",
            "exec:/usr/local/bin/claude",
            Some(777),
            "api.anthropic.com",
            AttributionSource::CliWrapper,
            AttributionConfidence::Authoritative,
        );
        let aid = reg
            .observe_flow(
                &f,
                &FlowObservationContext {
                    process_start_time: Some(50.0),
                    ..FlowObservationContext::default()
                },
                &proc_info,
                1_000.0,
                None,
            )
            .unwrap();
        let rules = OrderedRuleStore::new();
        assert!(reg.get_agent(&aid, &rules, &proc_info).unwrap().running);

        proc_info.kill(777);
        let after = reg.get_agent(&aid, &rules, &proc_info).unwrap();
        assert!(!after.running);
        assert!(after.pids.is_empty());
        assert!(!after.instances.unwrap()[0].alive);
    }

    #[test]
    fn unknown_verification_levels_triage_and_profile_isolation() {
        let tmp = std::env::temp_dir().join(format!("qioqio-agents-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let reg = AgentRegistry::load_or_init(tmp.join("agents.json"), tmp.join("profiles.json"));
        let proc_info = FakeProcessInfo::new();
        proc_info.alive(808, 200.0);

        // 传入 SocketAttribution 且即使误填 Authoritative，也必须诚实降级为 BestEffort。
        let unk_flow = FlowRecord {
            app: "custom-runner".into(),
            identity_key: "exec:/opt/custom-runner".into(),
            client_pid: Some(808),
            host: "api.openai.com".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::Authoritative,
            ..FlowRecord::default()
        };
        assert!(
            reg.observe_flow(
                &unk_flow,
                &FlowObservationContext {
                    process_start_time: Some(200.0),
                    ..FlowObservationContext::default()
                },
                &proc_info,
                5_000.0,
                None,
            )
            .is_none()
        );

        let unknown_list = reg.list_unknown();
        assert_eq!(unknown_list.len(), 1);
        assert_eq!(
            unknown_list[0].verification_level,
            Some(AttributionConfidence::BestEffort)
        );
        let uid = unknown_list[0].id.clone();

        // 转正并设为 Bypass
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        );
        let rules_path = tmp.join("rules.json");
        let converted = reg
            .convert_unknown(
                &uid,
                Some("My Runner"),
                Some(AgentKind::Custom),
                true,
                &plane,
                &rules_path,
                &proc_info,
                6_000.0,
            )
            .unwrap()
            .unwrap();
        assert_eq!(converted.strategy_override, StrategyKind::Bypass);
        assert!(reg.list_unknown().is_empty());

        // Profile 保存与切换：仅变更策略规则，绝不改变 provider 数量/配置。
        let profile = reg
            .upsert_profile(
                None,
                "Force Keep",
                Some(&converted.id),
                Strategy::Keep,
                Some("Keep traffic intact"),
                7_000.0,
            )
            .unwrap();
        let applied = reg
            .apply_profile(
                &converted.id,
                Some(&profile.id),
                &plane,
                &rules_path,
                &proc_info,
                8_000.0,
            )
            .unwrap()
            .unwrap();
        assert_eq!(applied.strategy_override, StrategyKind::Keep);
        assert_eq!(
            applied.active_profile_id.as_deref(),
            Some(profile.id.as_str())
        );
        assert!(plane.providers().is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_discovers_claude_and_pi_even_with_minimal_launchd_path() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("qioqio-scan-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let bun_bin = fake_home.join(".bun/bin");
        let local_bin = fake_home.join(".local/bin");
        std::fs::create_dir_all(&bun_bin).unwrap();
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(fake_home.join(".codex")).unwrap();

        let write_exec = |p: &Path, body: &str| {
            std::fs::write(p, body).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let pi_bin = bun_bin.join("pi");
        write_exec(&pi_bin, "#!/bin/sh\necho pi\n");
        let claude_bin = local_bin.join("claude");
        write_exec(&claude_bin, "#!/bin/sh\necho claude\n");

        let reg = AgentRegistry::in_memory();
        reg.scan_local_installations_with_home(
            Some("/usr/bin:/bin"),
            None,
            None,
            Some(&fake_home),
            false,
            1234.0,
        );
        let apps = reg.list_agents(&OrderedRuleStore::new(), &FakeProcessInfo::new());
        assert!(
            apps.iter()
                .any(|a| a.name == "Claude Code" && a.path == claude_bin.display().to_string()),
            "Claude Code must be discovered from ~/.local/bin even with minimal PATH: {apps:?}"
        );
        assert!(
            apps.iter()
                .any(|a| a.name == "Pi CLI" && a.path == pi_bin.display().to_string()),
            "Pi CLI must be discovered from ~/.bun/bin even with minimal PATH: {apps:?}"
        );
        assert!(
            apps.iter()
                .any(|a| a.name == "Codex CLI" && a.config_source.as_deref() == Some("config_dir_detected")),
            "Codex CLI should fall back to ~/.codex config dir when binary missing: {apps:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
