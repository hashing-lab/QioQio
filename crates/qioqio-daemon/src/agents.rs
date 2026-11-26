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
    Agent, AgentInstance, AgentKind, AgentProfile, AgentTemplateRecord, Attribution,
    AttributionConfidence, AttributionSource, IngressMode, ObservedEndpoint, ObservedSiteCandidate,
    PathInspectResult, RuleAction, Strategy, StrategyKind, UnknownProcess, WebProtocolCapability,
};
use qioqio_gateway::flow::FlowRecord;
use qioqio_gateway::{PolicyPlane, RegisteredWebTarget};
use qioqio_platform::process::ProcessInfo;
use qioqio_policy::identity::{
    agent_rule_id, application_id_for, is_launch_source, sha1_hex, validate_rule_key,
};
use qioqio_policy::rules::{OrderedRuleStore, strategy_to_action};
use serde::{Deserialize, Serialize};

use crate::events::{EventBus, now_unix_ms};
use crate::paths::write_private_atomic;
use crate::requests::RequestStore;

const SCHEMA_VERSION: u32 = 1;
const MAX_AGENTS: usize = 512;
const MAX_UNKNOWN_ENTRIES: usize = 512;
const MAX_INSTANCES_PER_AGENT: usize = 64;
const MAX_OBSERVED_SITES: usize = 256;

/// 第一批 Builtin AI 网站模板（严格区分「支持注册」与「已具备协议增强能力」）。
#[derive(Debug, Clone, Copy)]
pub struct WebTemplateSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub canonical_host: &'static str,
    pub site_url: &'static str,
    pub site_domains: &'static [&'static str],
    pub favicon_url: &'static str,
    pub site_adapter_id: &'static str,
    pub protocol_capability: WebProtocolCapability,
    pub description: &'static str,
    pub access_note: &'static str,
}

pub const BUILTIN_WEB_TEMPLATES: &[WebTemplateSpec] = &[
    WebTemplateSpec {
        id: "deepseek-web",
        name: "DeepSeek Web",
        canonical_host: "chat.deepseek.com",
        site_url: "https://chat.deepseek.com",
        site_domains: &["chat.deepseek.com", "api.deepseek.com"],
        favicon_url: "https://chat.deepseek.com/favicon.ico",
        site_adapter_id: "deepseek_web",
        protocol_capability: WebProtocolCapability::SiteAdapterEnhanced,
        description: "DeepSeek 网页版；支持独立 Web Agent 归因，并在显式授权后适配 DeepSeek Web 对话协议与 PoW 诚实降级。",
        access_note: "Web Agent 注册不会自动开启 MITM 或内容改写；若站点启用一次性 PoW 反重放校验，Gateway 会如实降级并保留会话完整性。",
    },
    WebTemplateSpec {
        id: "doubao-web",
        name: "豆包 Web",
        canonical_host: "www.doubao.com",
        site_url: "https://www.doubao.com",
        site_domains: &["www.doubao.com", "doubao.com", "ark.cn-beijing.volces.com"],
        favicon_url: "https://www.doubao.com/favicon.ico",
        site_adapter_id: "doubao_web",
        protocol_capability: WebProtocolCapability::RegistrationOnly,
        description: "字节豆包网页版模板；支持稳定站点归因与域名映射，暂未启用站点协议增强。",
        access_note: "仅支持站点注册与流量归因（RegistrationOnly）；默认不开启 MITM 与内容改写，也不对未支持站点声明协议注入能力。",
    },
    WebTemplateSpec {
        id: "chatgpt-web",
        name: "ChatGPT Web",
        canonical_host: "chatgpt.com",
        site_url: "https://chatgpt.com",
        site_domains: &["chatgpt.com", "chat.openai.com", "ab.chatgpt.com"],
        favicon_url: "https://chatgpt.com/favicon.ico",
        site_adapter_id: "chatgpt_web",
        protocol_capability: WebProtocolCapability::RegistrationOnly,
        description: "OpenAI ChatGPT 网页版模板；跨浏览器统一归因到同一 Web Agent，暂未启用站点协议增强。",
        access_note: "仅支持站点注册与流量归因（RegistrationOnly）；默认不开启 MITM 与内容改写。",
    },
    WebTemplateSpec {
        id: "claude-web",
        name: "Claude Web",
        canonical_host: "claude.ai",
        site_url: "https://claude.ai",
        site_domains: &["claude.ai"],
        favicon_url: "https://claude.ai/favicon.ico",
        site_adapter_id: "claude_web",
        protocol_capability: WebProtocolCapability::RegistrationOnly,
        description: "Anthropic Claude 网页版模板；跨浏览器统一归因，默认不自动开启 MITM 或内容改写。",
        access_note: "仅支持站点注册与流量归因（RegistrationOnly）；与本机 Claude Code CLI 独立隔离。",
    },
    WebTemplateSpec {
        id: "gemini-web",
        name: "Gemini Web",
        canonical_host: "gemini.google.com",
        site_url: "https://gemini.google.com",
        site_domains: &["gemini.google.com", "aistudio.google.com"],
        favicon_url: "https://gemini.google.com/favicon.ico",
        site_adapter_id: "gemini_web",
        protocol_capability: WebProtocolCapability::RegistrationOnly,
        description: "Google Gemini 网页版模板；支持稳定站点归因，默认不自动开启 MITM 或内容改写。",
        access_note: "仅支持站点注册与流量归因（RegistrationOnly）；默认不开启 MITM 与内容改写。",
    },
];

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
        AttributionSource::SocketAttribution
        | AttributionSource::SiteAdapter
        | AttributionSource::Manual => AttributionConfidence::BestEffort,
        AttributionSource::Unknown => AttributionConfidence::Unknown,
    }
}

/// 持久化 Agent 定义（对应一个逻辑 Agent，可对应多个历史/活跃进程实例或站点身份）。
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_adapter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_capability: Option<WebProtocolCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mitm_authorized: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_policy: Option<String>,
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
    #[serde(default)]
    ignored_observed_sites: BTreeSet<String>,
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

/// Application PATCH 输入（Strategy + UI/Web/Capability 元数据）。
#[derive(Debug, Clone, Default)]
pub struct AgentPatchInput {
    pub name: Option<String>,
    pub pinned: Option<bool>,
    pub hidden_from_dock: Option<bool>,
    pub strategy: Option<Strategy>,
    pub capability_policy: Option<String>,
    pub mitm_authorized: Option<bool>,
    pub site_url: Option<String>,
    pub site_domains: Option<Vec<String>>,
}

/// 创建 Agent 的完整输入（支持 CLI / Desktop / Web）。
#[derive(Debug, Clone)]
pub struct ManualAgentInput {
    pub name: String,
    pub kind: AgentKind,
    pub path: String,
    pub bundle_id: Option<String>,
    pub endpoint: Option<String>,
    pub site_url: Option<String>,
    pub site_domains: Vec<String>,
    pub favicon_url: Option<String>,
    pub site_adapter_id: Option<String>,
    pub protocol_capability: Option<WebProtocolCapability>,
    pub mitm_authorized: bool,
    pub capability_policy: Option<String>,
    pub template_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ObservedSiteAccumulator {
    canonical_host: String,
    requests: u64,
    last_seen_at: f64,
    browsers: BTreeSet<String>,
    domains: BTreeSet<String>,
}

/// Registry 状态容器。
#[derive(Debug, Default)]
struct RegistryState {
    agents_doc: PersistedAgentsFile,
    profiles_doc: PersistedProfilesFile,
    instances: BTreeMap<(u32, Option<u64>), TrackedInstance>,
    observed_sites: BTreeMap<String, ObservedSiteAccumulator>,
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
                observed_sites: BTreeMap::new(),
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
                observed_sites: BTreeMap::new(),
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
        self.scan_local_installations_reconcile(
            path_env,
            shim_dir,
            applications_dir,
            home_dir,
            include_system_fallbacks,
            None,
            None,
            now_ms,
        );
    }

    /// 扫描并和解本机已安装的 CLI 与桌面应用（支持路径迁移规则同步、去重、卸载降级/清理）。
    #[allow(clippy::too_many_arguments)]
    pub fn scan_local_installations_reconcile(
        &self,
        path_env: Option<&str>,
        shim_dir: Option<&Path>,
        applications_dir: Option<&Path>,
        home_dir: Option<&Path>,
        include_system_fallbacks: bool,
        plane_and_rules: Option<(&PolicyPlane, &Path)>,
        process_info: Option<&dyn ProcessInfo>,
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
                if let Some(cand) = sys_cand
                    .filter(|p| p.is_dir())
                    .or_else(|| user_cand.filter(|p| p.is_dir()))
                {
                    discovered.push((spec, cand.display().to_string(), "builtin_adapter"));
                }
            }
        }

        let current_rules = plane_and_rules.map(|(plane, _)| plane.rules());
        let discovered_ids: BTreeSet<&'static str> =
            discovered.iter().map(|(spec, _, _)| spec.id).collect();
        let mut migrated_rules: Vec<(String, String)> = Vec::new();

        let doc_to_save = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pi) = process_info {
                reap_exited_instances_locked(&mut guard.instances, pi);
            }
            let mut dirty = false;

            for (spec, path, config_source) in discovered {
                let target_stable_key = if let Some(bundle) = spec.bundle_ids.first() {
                    format!("bundle:{bundle}")
                } else {
                    format!("exec:{path}")
                };

                let mut matched_ids: Vec<String> = guard
                    .agents_doc
                    .agents
                    .iter()
                    .filter(|(_, a)| {
                        a.stable_key == target_stable_key
                            || (a.adapter_id.as_deref() == Some(spec.id)
                                && a.config_source != "manual")
                            || (!path.is_empty() && a.path == path)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();

                if !matched_ids.is_empty() {
                    matched_ids.sort_by(|a_id, b_id| {
                        let a = &guard.agents_doc.agents[a_id];
                        let b = &guard.agents_doc.agents[b_id];
                        let a_rule = current_rules
                            .as_ref()
                            .is_some_and(|r| r.agent_rule(&a.stable_key).is_some());
                        let b_rule = current_rules
                            .as_ref()
                            .is_some_and(|r| r.agent_rule(&b.stable_key).is_some());
                        b.pinned
                            .cmp(&a.pinned)
                            .then_with(|| {
                                b.active_profile_id
                                    .is_some()
                                    .cmp(&a.active_profile_id.is_some())
                            })
                            .then_with(|| b_rule.cmp(&a_rule))
                            .then_with(|| {
                                (b.config_source != "config_dir_detected")
                                    .cmp(&(a.config_source != "config_dir_detected"))
                            })
                            .then_with(|| {
                                b.last_used_at
                                    .unwrap_or(0.0)
                                    .total_cmp(&a.last_used_at.unwrap_or(0.0))
                            })
                            .then_with(|| a_id.cmp(b_id))
                    });

                    let winner_id = matched_ids.remove(0);
                    for dup_id in matched_ids {
                        if let Some(dup) = guard.agents_doc.agents.remove(&dup_id) {
                            let dup_key = dup.stable_key.clone();
                            for inst in guard.instances.values_mut() {
                                if inst.agent_id == dup_id {
                                    inst.agent_id = winner_id.clone();
                                }
                            }
                            if let Some(winner) = guard.agents_doc.agents.get_mut(&winner_id) {
                                winner.pinned |= dup.pinned;
                                if winner.active_profile_id.is_none() {
                                    winner.active_profile_id = dup.active_profile_id;
                                }
                                if confidence_rank(dup.attribution.confidence)
                                    > confidence_rank(winner.attribution.confidence)
                                {
                                    winner.attribution = dup.attribution;
                                }
                                for src in dup.ingress_sources {
                                    if !winner.ingress_sources.contains(&src) {
                                        winner.ingress_sources.push(src);
                                    }
                                }
                                for (host, ep) in dup.observed_endpoints {
                                    winner.observed_endpoints.entry(host).or_insert(ep);
                                }
                                if winner.last_used_at.is_none() {
                                    winner.last_used_at = dup.last_used_at;
                                }
                                if dup_key != winner.stable_key {
                                    migrated_rules.push((dup_key, winner.stable_key.clone()));
                                }
                            }
                            dirty = true;
                        }
                    }

                    if let Some(existing) = guard.agents_doc.agents.get_mut(&winner_id) {
                        if existing.adapter_id.is_none() {
                            existing.adapter_id = Some(spec.id.to_string());
                            dirty = true;
                        }
                        if existing.path != path
                            || (existing.config_source == "config_dir_detected"
                                && config_source == "builtin_adapter")
                            || (existing.config_source == "builtin_adapter"
                                && config_source == "config_dir_detected")
                        {
                            let old_key = existing.stable_key.clone();
                            existing.path = path;
                            if config_source != "config_dir_detected"
                                || existing.config_source != "manual"
                            {
                                existing.config_source = config_source.to_string();
                            }
                            if spec.bundle_ids.is_empty() && old_key != target_stable_key {
                                existing.stable_key = target_stable_key.clone();
                                migrated_rules.push((old_key, target_stable_key));
                            }
                            dirty = true;
                        }
                        existing.last_seen_at = Some(now_ms);
                    }
                    continue;
                }

                if guard.agents_doc.agents.len() >= MAX_AGENTS {
                    break;
                }
                let id = application_id_for(&target_stable_key);
                let default_ingress = match spec.kind {
                    AgentKind::Cli => vec![IngressMode::CliWrapper],
                    AgentKind::App => vec![IngressMode::SystemProxy],
                    _ => vec![],
                };
                let def = StoredAgentDef {
                    id: id.clone(),
                    stable_key: target_stable_key,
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
                    site_url: None,
                    site_domains: None,
                    favicon_url: None,
                    site_adapter_id: None,
                    protocol_capability: None,
                    mitm_authorized: None,
                    capability_policy: None,
                };
                guard.agents_doc.agents.insert(id, def);
                dirty = true;
            }

            let stale_remove_ids: Vec<String> = guard
                .agents_doc
                .agents
                .iter()
                .filter_map(|(id, def)| {
                    let adapter_id = def.adapter_id.as_deref()?;
                    if !BUILTIN_ADAPTERS.iter().any(|s| s.id == adapter_id)
                        || discovered_ids.contains(adapter_id)
                    {
                        return None;
                    }
                    if !matches!(
                        def.config_source.as_str(),
                        "builtin_adapter" | "config_dir_detected" | "console_launch"
                    ) {
                        return None;
                    }
                    if def.path.is_empty() || Path::new(&def.path).exists() {
                        return None;
                    }
                    let is_running = guard
                        .instances
                        .values()
                        .any(|inst| inst.agent_id == *id && inst.alive);
                    let has_rule = current_rules
                        .as_ref()
                        .is_some_and(|r| r.agent_rule(&def.stable_key).is_some());
                    if !def.pinned
                        && def.active_profile_id.is_none()
                        && def.observed_endpoints.is_empty()
                        && !is_running
                        && !has_rule
                    {
                        Some(id.clone())
                    } else {
                        None
                    }
                })
                .collect();

            for id in stale_remove_ids {
                guard.agents_doc.agents.remove(&id);
                guard.instances.retain(|_, inst| inst.agent_id != id);
                dirty = true;
            }

            if dirty {
                Some(guard.agents_doc.clone())
            } else {
                None
            }
        };

        if !migrated_rules.is_empty()
            && let Some((plane, rules_path)) = plane_and_rules
        {
            let mut next_rules = (*plane.rules()).clone();
            let mut rules_dirty = false;
            for (old_key, new_key) in migrated_rules {
                if old_key != new_key
                    && let Some(old_rule) = next_rules.delete_agent_rule(&old_key)
                    && validate_rule_key(&new_key).is_ok()
                    && next_rules.agent_rule(&new_key).is_none()
                    && next_rules
                        .upsert_agent_rule(&new_key, old_rule.action, now_ms / 1000.0)
                        .is_ok()
                {
                    rules_dirty = true;
                }
            }
            if rules_dirty && persist_rules_strict(rules_path, &next_rules).is_ok() {
                plane.update_rules(next_rules);
            }
        }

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
            let existing_id = guard
                .agents_doc
                .agents
                .iter()
                .find(|(_, a)| {
                    a.stable_key == stable_key
                        || (!session.executable.is_empty() && a.path == session.executable)
                        || (adapter.is_some()
                            && a.adapter_id.as_deref() == adapter.map(|s| s.id)
                            && a.config_source != "manual")
                })
                .map(|(id, _)| id.clone());

            let agent_id = if let Some(id) = existing_id {
                if let Some(def) = guard.agents_doc.agents.get_mut(&id) {
                    if !def.ingress_sources.contains(&IngressMode::ConsoleLaunch) {
                        def.ingress_sources.push(IngressMode::ConsoleLaunch);
                    }
                    def.attribution = Attribution {
                        source: AttributionSource::ConsoleLaunch,
                        confidence: AttributionConfidence::Authoritative,
                    };
                    if !session.executable.is_empty()
                        && (def.path.is_empty() || def.config_source == "config_dir_detected")
                    {
                        def.path = session.executable.clone();
                        def.config_source = "console_launch".to_string();
                    }
                    def.last_seen_at = Some(now_ms);
                    def.last_used_at = Some(now_ms);
                }
                id
            } else {
                resolve_or_create_agent_id(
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
                )
            };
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
        reap_exited_instances_locked(&mut guard.instances, process_info);
    }

    /// 结合 OS 进程表实时刷新已登记 Agent 的运行中实例（仅标记 BestEffort，绝不冒充 Authoritative）。
    pub fn sync_running_processes(&self, process_info: &dyn ProcessInfo, now_ms: f64) {
        let procs = process_info.list_processes();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reap_exited_instances_locked(&mut guard.instances, process_info);

        if procs.is_empty() {
            return;
        }

        let agent_matchers: Vec<(String, AgentKind, String, Option<String>)> = guard
            .agents_doc
            .agents
            .iter()
            .map(|(id, def)| {
                (
                    id.clone(),
                    def.kind,
                    def.path.clone(),
                    def.adapter_id.clone(),
                )
            })
            .collect();

        for proc in procs {
            let exec = proc.executable.as_deref().unwrap_or("");
            if exec.contains("/Contents/Frameworks/") {
                continue;
            }
            let app_root = extract_top_app_bundle_root(exec);
            let script_path = extract_interpreter_script(exec, &proc.args);
            let matched_spec =
                match_adapter(exec, &proc.name, "", script_path.as_deref().unwrap_or(""));

            let matched_agent_id =
                agent_matchers
                    .iter()
                    .find_map(|(id, _kind, def_path, adapter_id)| {
                        if !def_path.is_empty()
                            && (def_path == exec
                                || app_root.as_deref() == Some(def_path.as_str())
                                || script_path.as_deref() == Some(def_path.as_str()))
                        {
                            return Some(id.clone());
                        }
                        if let (Some(aid), Some(spec)) = (adapter_id.as_deref(), matched_spec)
                            && aid == spec.id
                        {
                            return Some(id.clone());
                        }
                        None
                    });

            let Some(agent_id) = matched_agent_id else {
                continue;
            };

            let inst_key = (proc.pid, quantize_start_time(proc.start_time));
            match guard.instances.get_mut(&inst_key) {
                Some(inst) => {
                    inst.alive = true;
                    inst.last_seen_at = now_ms;
                    let tag = "process_table".to_string();
                    if !inst.evidence.contains(&tag) {
                        inst.evidence.push(tag);
                    }
                }
                None => {
                    let display_exec = script_path
                        .filter(|s| !s.is_empty())
                        .or_else(|| (!exec.is_empty()).then(|| exec.to_string()))
                        .unwrap_or_else(|| proc.name.clone());
                    guard.instances.insert(
                        inst_key,
                        TrackedInstance {
                            agent_id: agent_id.clone(),
                            pid: proc.pid,
                            process_start_time: proc.start_time,
                            parent_pid: proc.parent_pid,
                            executable: display_exec,
                            ingress: IngressMode::SystemProxy,
                            launch_session_id: None,
                            alive: true,
                            last_seen_at: now_ms,
                            evidence: vec!["process_table".to_string()],
                        },
                    );
                    trim_instances_if_needed(&mut guard.instances, &agent_id);
                }
            }
            if let Some(def) = guard.agents_doc.agents.get_mut(&agent_id) {
                def.last_seen_at = Some(now_ms);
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

            // 记录可作为 AI 网站候选的轻量站点观测（不记录 path/query/token；用于 Web Agent 发现）。
            let is_cli_like = !script_path.is_empty()
                || record.identity_source == AttributionSource::CliWrapper
                || is_launch_source(record.identity_source);
            let browser_label = if is_cli_like {
                None
            } else {
                infer_browser_label(record, &executable, parsed.bundle_id.as_deref())
            };
            if let Some(candidate_host) = pick_site_candidate_host(record, browser_label.is_some())
            {
                let canonical = canonicalize_site_host_for_observation(&candidate_host);
                if guard.observed_sites.len() >= MAX_OBSERVED_SITES
                    && !guard.observed_sites.contains_key(&canonical)
                    && let Some(oldest) = guard
                        .observed_sites
                        .iter()
                        .min_by(|(_, a), (_, b)| a.last_seen_at.total_cmp(&b.last_seen_at))
                        .map(|(k, _)| k.clone())
                {
                    guard.observed_sites.remove(&oldest);
                }
                let acc = guard
                    .observed_sites
                    .entry(canonical.clone())
                    .or_insert_with(|| ObservedSiteAccumulator {
                        canonical_host: canonical.clone(),
                        requests: 0,
                        last_seen_at: now_ms,
                        browsers: BTreeSet::new(),
                        domains: BTreeSet::new(),
                    });
                acc.requests += 1;
                acc.last_seen_at = now_ms;
                if let Some(ref br) = browser_label {
                    acc.browsers.insert(br.clone());
                }
                if !record.host.is_empty() {
                    acc.domains.insert(normalize_host_token(&record.host));
                }
                if let Some(ref oh) = record.origin_host {
                    acc.domains.insert(normalize_host_token(oh));
                }
            }

            // 1.5) Web Agent 网站级归因（同浏览器不同站点分开，不同浏览器同站点合并；绝不把 Chrome/Safari 当 Agent）。
            let by_web = if by_launch.is_none()
                && !is_cli_like
                && (browser_label.is_some()
                    || record.identity_source == AttributionSource::SiteAdapter
                    || record.identity_key.starts_with("web:")
                    || record.origin_host.is_some()
                    || record.referer_host.is_some())
            {
                find_matching_web_agent_id(&guard.agents_doc.agents, record)
            } else {
                None
            };

            if let Some(web_id) = by_web {
                if let Some(br) = browser_label {
                    evidence.push(format!("browser:{br}"));
                }
                if let Some(def) = guard.agents_doc.agents.get_mut(&web_id) {
                    update_agent_observation(
                        def,
                        IngressMode::SystemProxy,
                        Attribution {
                            source: AttributionSource::SiteAdapter,
                            confidence: AttributionConfidence::BestEffort,
                        },
                        record,
                        now_ms,
                    );
                }
                (Some(web_id), None, Some(guard.agents_doc.clone()))
            } else {
                // 2) 已登记非 Web Agent（按 stable_key / bundle / signing / executable）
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
                                    || process_info
                                        .matches_start_time(ppid, inst.process_start_time))
                        })
                        .map(|inst| (inst.agent_id.clone(), format!("child_of_pid:{ppid}")))
                } else {
                    None
                };

                if let Some((agent_id, child_ev)) = parent_link {
                    evidence.push(child_ev);
                    // 子进程归属最高只可能是 BestEffort（除非经 LaunchSession 直接认证）。
                    let child_confidence = match base_confidence {
                        AttributionConfidence::Authoritative => {
                            AttributionConfidence::Authoritative
                        }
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
                    // 未识别到已知 Agent：归入 UnknownProcess（浏览器流量按站点 host 区分，不把浏览器本身当成单个未知 Agent）
                    let unknown_id = record_unknown_flow(
                        &mut guard.agents_doc.unknown,
                        record,
                        &executable,
                        browser_label.as_deref(),
                        pid_start_time,
                        ctx.parent_pid,
                        base_confidence,
                        &evidence,
                        now_ms,
                    );
                    (None, Some(unknown_id), Some(guard.agents_doc.clone()))
                }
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

    /// 列出全部已知 Agent（先同步进程表并回收已退出/PID 复用实例，再融合当前规则策略覆盖）。
    #[must_use]
    pub fn list_agents(
        &self,
        rules: &OrderedRuleStore,
        process_info: &dyn ProcessInfo,
    ) -> Vec<Agent> {
        self.sync_running_processes(process_info, registry_now_ms());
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
        self.sync_running_processes(process_info, registry_now_ms());
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let def = guard.agents_doc.agents.get(id)?;
        Some(materialize_agent(def, &guard.instances, rules))
    }

    /// 查询持久化 Agent 的能力权限摘要（不触发进程扫描与规则锁），按 `id` 或 `stable_key` 匹配。
    #[must_use]
    pub fn get_stored_agent_policy(
        &self,
        id_or_key: &str,
    ) -> Option<(String, AgentKind, Option<bool>, Option<String>)> {
        if id_or_key.is_empty() {
            return None;
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let def = guard.agents_doc.agents.get(id_or_key).or_else(|| {
            guard
                .agents_doc
                .agents
                .values()
                .find(|d| d.stable_key == id_or_key)
        })?;
        Some((
            def.id.clone(),
            def.kind,
            def.mitm_authorized,
            def.capability_policy.clone(),
        ))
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
        self.create_manual_agent_ext(
            ManualAgentInput {
                name: name.to_string(),
                kind,
                path: executable_path.to_string(),
                bundle_id: bundle_id.map(ToOwned::to_owned),
                endpoint: endpoint.map(ToOwned::to_owned),
                site_url: (kind == AgentKind::Web).then(|| executable_path.to_string()),
                site_domains: Vec::new(),
                favicon_url: None,
                site_adapter_id: None,
                protocol_capability: None,
                mitm_authorized: false,
                capability_policy: None,
                template_id: None,
            },
            rules,
            process_info,
            now_ms,
        )
    }

    /// 创建或幂等复用 Agent（完整支持 CLI / Desktop / Web、URL 规范化、模板与去重）。
    ///
    /// # Errors
    /// 名称为空、Web URL 非法或持久化失败。
    pub fn create_manual_agent_ext(
        &self,
        input: ManualAgentInput,
        rules: &OrderedRuleStore,
        process_info: &dyn ProcessInfo,
        now_ms: f64,
    ) -> Result<Agent, String> {
        if input.kind == AgentKind::Web {
            let tpl = input
                .template_id
                .as_deref()
                .and_then(|tid| BUILTIN_WEB_TEMPLATES.iter().find(|t| t.id == tid));
            let raw_url = input
                .site_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let p = input.path.trim();
                    (!p.is_empty()).then_some(p)
                })
                .or_else(|| tpl.map(|t| t.site_url))
                .ok_or_else(|| "web agent requires a valid siteUrl".to_string())?;
            let (canonical_url, canonical_host) = canonicalize_web_url(raw_url)?;
            let matched_tpl = tpl.or_else(|| match_web_template_by_host(&canonical_host));
            let resolved_name = {
                let raw_name = input.name.trim();
                if !raw_name.is_empty() {
                    raw_name.to_string()
                } else if let Some(t) = matched_tpl {
                    t.name.to_string()
                } else {
                    canonical_host.clone()
                }
            };
            let stable_key = format!("web:{canonical_host}");
            let mut domains = BTreeSet::new();
            domains.insert(canonical_host.clone());
            if let Some(t) = matched_tpl {
                for d in t.site_domains {
                    domains.insert(normalize_host_token(d));
                }
            }
            for d in &input.site_domains {
                let norm = normalize_host_token(d);
                if !norm.is_empty() {
                    domains.insert(norm);
                }
            }
            let site_domains: Vec<String> = domains.into_iter().collect();
            let favicon_url = input
                .favicon_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| matched_tpl.map(|t| t.favicon_url.to_string()))
                .unwrap_or_else(|| format!("https://{canonical_host}/favicon.ico"));
            let site_adapter_id = input
                .site_adapter_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| matched_tpl.map(|t| t.site_adapter_id.to_string()));
            let protocol_capability = input.protocol_capability.unwrap_or_else(|| {
                matched_tpl.map_or(WebProtocolCapability::RegistrationOnly, |t| {
                    t.protocol_capability
                })
            });
            let capability_policy = input
                .capability_policy
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("inherit")
                .to_string();

            let (agent_id, doc) = {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let existing = find_existing_web_agent_id(
                    &guard.agents_doc.agents,
                    &stable_key,
                    &canonical_host,
                );
                if let Some(id) = existing {
                    if let Some(def) = guard.agents_doc.agents.get_mut(&id) {
                        let mut merged: BTreeSet<String> = def
                            .site_domains
                            .clone()
                            .unwrap_or_default()
                            .into_iter()
                            .collect();
                        for d in &site_domains {
                            merged.insert(d.clone());
                        }
                        def.site_domains = Some(merged.into_iter().collect());
                        def.last_seen_at = Some(now_ms);
                    }
                    (id, guard.agents_doc.clone())
                } else {
                    let id = application_id_for(&stable_key);
                    let access_note = matched_tpl
                        .map(|t| t.access_note.to_string())
                        .unwrap_or_else(|| {
                            "自定义站点 Web Agent（RegistrationOnly）；默认继承全局路由策略，不自动授权 MITM 或内容改写。".to_string()
                        });
                    let def = StoredAgentDef {
                        id: id.clone(),
                        stable_key: stable_key.clone(),
                        name: resolved_name,
                        kind: AgentKind::Web,
                        path: canonical_url.clone(),
                        bundle_id: None,
                        signing_identifier: None,
                        pinned: false,
                        hidden_from_dock: false,
                        ingress_sources: vec![IngressMode::SystemProxy],
                        attribution: Attribution {
                            source: AttributionSource::SiteAdapter,
                            confidence: AttributionConfidence::BestEffort,
                        },
                        last_seen_at: Some(now_ms),
                        last_used_at: None,
                        endpoint: input
                            .endpoint
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .or_else(|| Some(canonical_host.clone())),
                        api_path: None,
                        native_models: None,
                        adapter_id: site_adapter_id.clone(),
                        active_profile_id: None,
                        config_source: if matched_tpl.is_some() {
                            "web_template".to_string()
                        } else {
                            "manual_web".to_string()
                        },
                        access_note: Some(access_note),
                        observed_endpoints: BTreeMap::new(),
                        site_url: Some(canonical_url),
                        site_domains: Some(site_domains),
                        favicon_url: Some(favicon_url),
                        site_adapter_id,
                        protocol_capability: Some(protocol_capability),
                        // 注册 Web Agent 绝不自动放开 MITM 或内容改写
                        mitm_authorized: Some(input.mitm_authorized),
                        capability_policy: Some(capability_policy),
                    };
                    if guard.agents_doc.agents.len() >= MAX_AGENTS
                        && let Some(oldest_unpinned) = guard
                            .agents_doc
                            .agents
                            .iter()
                            .filter(|(_, a)| !a.pinned)
                            .min_by(|(_, a), (_, b)| {
                                a.last_seen_at
                                    .unwrap_or(0.0)
                                    .total_cmp(&b.last_seen_at.unwrap_or(0.0))
                            })
                            .map(|(k, _)| k.clone())
                    {
                        guard.agents_doc.agents.remove(&oldest_unpinned);
                    }
                    guard.agents_doc.agents.insert(id.clone(), def);
                    guard.agents_doc.ignored_observed_sites.remove(&canonical_host);
                    for domain in &guard.agents_doc.agents[&id].site_domains.clone().unwrap_or_default() {
                        guard.agents_doc.ignored_observed_sites.remove(&normalize_host_token(domain));
                    }
                    (id, guard.agents_doc.clone())
                }
            };
            if let Some(path) = self.agents_path.as_deref() {
                write_agents_strict(path, &doc)?;
            }
            return self
                .get_agent(&agent_id, rules, process_info)
                .ok_or_else(|| "created web agent disappeared".to_string());
        }

        let name = input.name.trim();
        let path_trim = expand_tilde_path(input.path.trim());
        let adapter = match_adapter(
            &path_trim,
            name,
            input.bundle_id.as_deref().unwrap_or(""),
            "",
        );
        let resolved_name = if !name.is_empty() {
            name.to_string()
        } else if let Some(spec) = adapter {
            spec.display_name.to_string()
        } else if !path_trim.is_empty() {
            path_basename(&path_trim)
                .trim_end_matches(".app")
                .to_string()
        } else {
            return Err("agent name cannot be empty".into());
        };
        let plist_bundle = (input.kind == AgentKind::App || path_trim.ends_with(".app"))
            .then(|| inspect_app_bundle_plist(Path::new(&path_trim)))
            .flatten()
            .and_then(|(bid, _)| bid);
        let eff_bundle = input
            .bundle_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or(plist_bundle);
        let stable_key = if let Some(ref bundle) = eff_bundle {
            format!("bundle:{bundle}")
        } else if !path_trim.is_empty() {
            format!("exec:{path_trim}")
        } else {
            format!("manual:{}", &sha1_hex(resolved_name.as_bytes())[..12])
        };

        let (agent_id, doc) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let duplicate_id = find_registered_agent_id(
                &guard.agents_doc.agents,
                &stable_key,
                &path_trim,
                eff_bundle.as_deref(),
                None,
            );
            let agent_id = if let Some(existing_id) = duplicate_id {
                existing_id
            } else {
                resolve_or_create_agent_id(
                    &mut guard.agents_doc.agents,
                    &stable_key,
                    &resolved_name,
                    &path_trim,
                    eff_bundle.as_deref(),
                    None,
                    input.kind,
                    adapter,
                    Attribution {
                        source: AttributionSource::Manual,
                        confidence: AttributionConfidence::BestEffort,
                    },
                    IngressMode::SystemProxy,
                    now_ms,
                    false,
                    "manual",
                )
            };
            if let Some(def) = guard.agents_doc.agents.get_mut(&agent_id) {
                if let Some(ep) = input
                    .endpoint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    def.endpoint = Some(ep.to_string());
                }
                if let Some(ref cap) = input.capability_policy {
                    def.capability_policy = Some(cap.clone());
                }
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
            if let Some(ref cap_pol) = patch.capability_policy {
                let clean = cap_pol.trim();
                if !clean.is_empty() {
                    def.capability_policy = Some(clean.to_string());
                }
            }
            if let Some(mitm_auth) = patch.mitm_authorized {
                def.mitm_authorized = Some(mitm_auth);
            }
            if let Some(ref site_url) = patch.site_url
                && def.kind == AgentKind::Web
                && let Ok((norm_url, norm_host)) = canonicalize_web_url(site_url)
            {
                def.site_url = Some(norm_url.clone());
                def.path = norm_url;
                let mut domains: BTreeSet<String> = def
                    .site_domains
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                domains.insert(norm_host);
                def.site_domains = Some(domains.into_iter().collect());
            }
            if let Some(ref domains) = patch.site_domains
                && def.kind == AgentKind::Web
            {
                let mut norm: BTreeSet<String> = domains
                    .iter()
                    .map(|d| normalize_host_token(d))
                    .filter(|d| !d.is_empty())
                    .collect();
                if let Some(ref su) = def.site_url
                    && let Ok((_, host)) = canonicalize_web_url(su)
                {
                    norm.insert(host);
                }
                def.site_domains = Some(norm.into_iter().collect());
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

    /// 导出当前已注册 Web Agent 的域名表（供 `PolicyPlane::update_web_targets` 同步使用）。
    #[must_use]
    pub fn registered_web_targets(&self) -> Vec<RegisteredWebTarget> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .agents_doc
            .agents
            .values()
            .filter(|def| def.kind == AgentKind::Web)
            .filter_map(|def| {
                let host = def
                    .stable_key
                    .strip_prefix("web:")
                    .map(normalize_host_token)
                    .or_else(|| {
                        def.site_url
                            .as_deref()
                            .and_then(|u| canonicalize_web_url(u).ok().map(|(_, h)| h))
                    })?;
                if host.is_empty() {
                    return None;
                }
                let mut domains = def.site_domains.clone().unwrap_or_default();
                if !domains.iter().any(|d| d == &host) {
                    domains.insert(0, host.clone());
                }
                Some(RegisteredWebTarget {
                    canonical_host: host,
                    name: def.name.clone(),
                    domains,
                    mitm_authorized: def.mitm_authorized.unwrap_or(false),
                    site_adapter_id: def.site_adapter_id.clone(),
                })
            })
            .collect()
    }

    /// 列出全部内置 Agent 模板（CLI / Desktop / 第一批 Web 站点模板）及已注册状态。
    #[must_use]
    pub fn list_templates(&self) -> Vec<AgentTemplateRecord> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::new();
        for spec in BUILTIN_ADAPTERS {
            let existing = guard.agents_doc.agents.iter().find_map(|(id, def)| {
                (def.adapter_id.as_deref() == Some(spec.id)
                    || spec
                        .bundle_ids
                        .iter()
                        .any(|b| def.bundle_id.as_deref() == Some(*b)))
                .then(|| id.clone())
            });
            let default_path = if spec.kind == AgentKind::App {
                spec.desktop_app_bundle
                    .map(|bundle| format!("/Applications/{bundle}"))
            } else {
                spec.executable_names
                    .first()
                    .map(|bin| format!("/opt/homebrew/bin/{bin}"))
            };
            out.push(AgentTemplateRecord {
                id: spec.id.to_string(),
                name: spec.display_name.to_string(),
                kind: spec.kind,
                description: spec.access_note.to_string(),
                default_path,
                bundle_id: spec.bundle_ids.first().map(|s| (*s).to_string()),
                site_url: None,
                site_domains: Vec::new(),
                favicon_url: None,
                site_adapter_id: None,
                protocol_capability: None,
                already_registered: existing.is_some(),
                existing_agent_id: existing,
            });
        }
        for tpl in BUILTIN_WEB_TEMPLATES {
            let web_key = format!("web:{}", tpl.canonical_host);
            let existing =
                find_existing_web_agent_id(&guard.agents_doc.agents, &web_key, tpl.canonical_host);
            out.push(AgentTemplateRecord {
                id: tpl.id.to_string(),
                name: tpl.name.to_string(),
                kind: AgentKind::Web,
                description: tpl.description.to_string(),
                default_path: None,
                bundle_id: None,
                site_url: Some(tpl.site_url.to_string()),
                site_domains: tpl.site_domains.iter().map(|s| (*s).to_string()).collect(),
                favicon_url: Some(tpl.favicon_url.to_string()),
                site_adapter_id: Some(tpl.site_adapter_id.to_string()),
                protocol_capability: Some(tpl.protocol_capability),
                already_registered: existing.is_some(),
                existing_agent_id: existing,
            });
        }
        out
    }

    /// 校验并识别本机 CLI 可执行文件或 macOS `.app` 路径，返回规范名称、Bundle ID、Adapter 与去重状态。
    #[must_use]
    pub fn inspect_agent_path(&self, raw_path: &str) -> PathInspectResult {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return PathInspectResult {
                valid: false,
                exists: false,
                kind: AgentKind::Custom,
                name: String::new(),
                normalized_path: String::new(),
                bundle_id: None,
                adapter_id: None,
                already_registered: false,
                existing_agent_id: None,
                error: Some("路径不能为空".into()),
            };
        }
        let expanded = expand_tilde_path(trimmed);
        let p = Path::new(&expanded);
        let exists = p.exists();
        let is_app = expanded.to_ascii_lowercase().ends_with(".app") && p.is_dir();
        let kind = if is_app {
            AgentKind::App
        } else {
            AgentKind::Cli
        };
        let (plist_bundle, plist_name) = if is_app {
            inspect_app_bundle_plist(p).unwrap_or((None, None))
        } else {
            (None, None)
        };
        let adapter = match_adapter(
            &expanded,
            plist_name.as_deref().unwrap_or(""),
            plist_bundle.as_deref().unwrap_or(""),
            "",
        );
        let kind = adapter.map_or(kind, |s| s.kind);
        let bundle_id = plist_bundle
            .or_else(|| adapter.and_then(|s| s.bundle_ids.first().map(|b| (*b).to_string())));
        let name = adapter
            .map(|s| s.display_name.to_string())
            .or(plist_name)
            .unwrap_or_else(|| {
                path_basename(&expanded)
                    .trim_end_matches(".app")
                    .to_string()
            });

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stable_cand = bundle_id
            .as_deref()
            .map(|b| format!("bundle:{b}"))
            .unwrap_or_else(|| format!("exec:{expanded}"));
        let existing = find_registered_agent_id(
            &guard.agents_doc.agents,
            &stable_cand,
            &expanded,
            bundle_id.as_deref(),
            None,
        )
        .or_else(|| {
            adapter.and_then(|spec| {
                guard
                    .agents_doc
                    .agents
                    .iter()
                    .find(|(_, d)| d.adapter_id.as_deref() == Some(spec.id))
                    .map(|(id, _)| id.clone())
            })
        });
        let error =
            (!exists).then(|| "未在本机找到该路径；仍可作为手动路径保留或改选真实文件".into());

        PathInspectResult {
            valid: exists && !name.is_empty(),
            exists,
            kind,
            name,
            normalized_path: expanded,
            bundle_id,
            adapter_id: adapter.map(|s| s.id.to_string()),
            already_registered: existing.is_some(),
            existing_agent_id: existing,
            error,
        }
    }

    /// 从已观察到的 HTTP/HTTPS 流量与未知浏览器会话中聚合候选 AI 网站。
    #[must_use]
    pub fn list_observed_sites(&self, requests: &RequestStore) -> Vec<ObservedSiteCandidate> {
        let mut agg: BTreeMap<String, ObservedSiteAccumulator> = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.observed_sites.clone()
        };

        // 补齐 Unknown 进程中携带 host 的条目（如纯 CONNECT 隧道或跨重启持久化的 Unknown）。
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for unk in guard.agents_doc.unknown.values() {
                if unk.ignored {
                    continue;
                }
                let browser = unk
                    .group_key
                    .starts_with("web-unk:")
                    .then(|| {
                        unk.process
                            .split(" · ")
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string()
                    })
                    .filter(|s| !s.is_empty());
                for host in &unk.hosts {
                    let h = normalize_host_token(host);
                    if h.is_empty() {
                        continue;
                    }
                    let tpl = match_web_template_by_host(&h);
                    if tpl.is_none() && browser.is_none() {
                        continue;
                    }
                    let canonical = tpl
                        .map(|t| t.canonical_host.to_string())
                        .unwrap_or_else(|| canonicalize_site_host_for_observation(&h));
                    let entry =
                        agg.entry(canonical.clone())
                            .or_insert_with(|| ObservedSiteAccumulator {
                                canonical_host: canonical.clone(),
                                requests: 0,
                                last_seen_at: unk.last_seen_at as f64,
                                browsers: BTreeSet::new(),
                                domains: BTreeSet::new(),
                            });
                    entry.requests = entry.requests.max(unk.requests);
                    entry.last_seen_at = entry.last_seen_at.max(unk.last_seen_at as f64);
                    entry.domains.insert(h);
                    if let Some(ref b) = browser {
                        entry.browsers.insert(b.clone());
                    }
                }
            }
        }

        // 补齐 RequestStore 中的已知 AI 网站 host 或未归因浏览器 host。
        for (_, log) in requests.collect_all_metadata() {
            let h = normalize_host_token(&log.host);
            if h.is_empty() {
                continue;
            }
            let tpl = match_web_template_by_host(&h);
            let looks_web_candidate = tpl.is_some()
                || log.endpoint_id.is_some()
                || h.starts_with("chat.")
                || h.contains("deepseek")
                || h.contains("chatgpt")
                || h.contains("claude.ai")
                || h.contains("gemini")
                || h.contains("doubao")
                || h.contains("kimi")
                || h.contains("perplexity");
            if !looks_web_candidate {
                continue;
            }
            let canonical = tpl
                .map(|t| t.canonical_host.to_string())
                .unwrap_or_else(|| canonicalize_site_host_for_observation(&h));
            let entry = agg
                .entry(canonical.clone())
                .or_insert_with(|| ObservedSiteAccumulator {
                    canonical_host: canonical.clone(),
                    requests: 0,
                    last_seen_at: log.ts as f64,
                    browsers: BTreeSet::new(),
                    domains: BTreeSet::new(),
                });
            if entry.requests == 0 {
                entry.requests = 1;
            }
            entry.last_seen_at = entry.last_seen_at.max(log.ts as f64);
            entry.domains.insert(h);
        }

        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<ObservedSiteCandidate> = agg
            .into_values()
            .map(|acc| {
                let tpl = match_web_template_by_host(&acc.canonical_host);
                let canonical_host = tpl
                    .map(|t| t.canonical_host.to_string())
                    .unwrap_or(acc.canonical_host.clone());
                let web_key = format!("web:{canonical_host}");
                let existing =
                    find_existing_web_agent_id(&guard.agents_doc.agents, &web_key, &canonical_host);
                let is_ignored = guard
                    .agents_doc
                    .ignored_observed_sites
                    .contains(&canonical_host);
                let mut domains: BTreeSet<String> = acc.domains;
                domains.insert(canonical_host.clone());
                if let Some(t) = tpl {
                    for d in t.site_domains {
                        domains.insert(normalize_host_token(d));
                    }
                }
                ObservedSiteCandidate {
                    host: canonical_host.clone(),
                    canonical_host: canonical_host.clone(),
                    name: tpl
                        .map(|t| t.name.to_string())
                        .unwrap_or_else(|| canonical_host.clone()),
                    site_url: tpl
                        .map(|t| t.site_url.to_string())
                        .unwrap_or_else(|| format!("https://{canonical_host}")),
                    site_domains: domains.into_iter().collect(),
                    favicon_url: Some(
                        tpl.map(|t| t.favicon_url.to_string())
                            .unwrap_or_else(|| format!("https://{canonical_host}/favicon.ico")),
                    ),
                    site_adapter_id: tpl.map(|t| t.site_adapter_id.to_string()),
                    protocol_capability: tpl
                        .map(|t| t.protocol_capability)
                        .unwrap_or(WebProtocolCapability::ObservedTrafficOnly),
                    requests: acc.requests.max(1),
                    last_seen_at: acc.last_seen_at,
                    browsers: acc.browsers.into_iter().collect(),
                    already_registered: existing.is_some(),
                    existing_agent_id: existing,
                    ignored: Some(is_ignored),
                }
            })
            .collect();
        out.sort_by(|a, b| {
            a.ignored
                .unwrap_or(false)
                .cmp(&b.ignored.unwrap_or(false))
                .then_with(|| b.last_seen_at.total_cmp(&a.last_seen_at))
                .then_with(|| b.requests.cmp(&a.requests))
        });
        out
    }

    /// 忽略 / 取消忽略已观察候选站点（持久化至 `<home>/config/agents.json`）。
    ///
    /// # Errors
    /// host 非法或持久化失败。
    pub fn set_observed_site_ignored(
        &self,
        raw_host: &str,
        ignored: bool,
    ) -> Result<String, String> {
        let normalized = normalize_host_token(raw_host);
        if normalized.is_empty() {
            return Err("invalid site host".to_string());
        }
        let canonical_host = match_web_template_by_host(&normalized)
            .map(|t| t.canonical_host.to_string())
            .unwrap_or_else(|| canonicalize_site_host_for_observation(&normalized));
        let doc = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if ignored {
                guard
                    .agents_doc
                    .ignored_observed_sites
                    .insert(canonical_host.clone());
            } else {
                guard
                    .agents_doc
                    .ignored_observed_sites
                    .remove(&canonical_host);
            }
            guard.agents_doc.clone()
        };
        if let Some(path) = self.agents_path.as_deref() {
            write_agents_strict(path, &doc)?;
        }
        Ok(canonical_host)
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
        site_url: None,
        site_domains: None,
        favicon_url: None,
        site_adapter_id: None,
        protocol_capability: None,
        mitm_authorized: None,
        capability_policy: None,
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
        if let Some(pos) = list.iter().position(|m| m == model) {
            list.remove(pos);
        }
        list.push(model.to_string());
        if list.len() > 32 {
            let overflow = list.len() - 32;
            list.drain(0..overflow);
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
            .find(|(_, a)| a.kind != AgentKind::Web && a.bundle_id.as_deref() == Some(bundle))
    {
        return Some(id.clone());
    }
    if let Some(signing) = signing_identifier.filter(|s| !s.is_empty())
        && let Some((id, _)) = agents.iter().find(|(_, a)| {
            a.kind != AgentKind::Web && a.signing_identifier.as_deref() == Some(signing)
        })
    {
        return Some(id.clone());
    }
    if !executable.is_empty()
        && let Some((id, _)) = agents
            .iter()
            .find(|(_, a)| a.kind != AgentKind::Web && !a.path.is_empty() && a.path == executable)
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
    browser_label: Option<&str>,
    process_start_time: Option<f64>,
    parent_pid: Option<u32>,
    verification_level: AttributionConfidence,
    evidence: &[String],
    now_ms: f64,
) -> String {
    let process_name = if let Some(br) = browser_label
        && let Some(site_host) = pick_site_candidate_host(record, true)
    {
        format!("{br} · {site_host}")
    } else if !record.app.is_empty() && record.app != "unknown" {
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

    // 合理归并：浏览器流量按站点域分组（避免把浏览器本身当成一个巨大未知 Agent），其余按稳定身份/路径/进程名归并。
    let group_key = if let Some(ref key) = stable_candidate {
        format!("key:{key}")
    } else if browser_label.is_some()
        && let Some(site_host) = pick_site_candidate_host(record, true)
    {
        format!(
            "web-unk:{}",
            canonicalize_site_host_for_observation(&site_host)
        )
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

fn file_mtime_ms(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs_f64() * 1000.0)
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn strip_jsonc_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < len {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn strip_hash_or_quote_comment(raw: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut end = raw.len();
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => {
                end = idx;
                break;
            }
            _ => {}
        }
    }
    let trimmed = raw[..end].trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn read_json_value(path: &Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .or_else(|| serde_json::from_str::<serde_json::Value>(&strip_jsonc_comments(&raw)).ok())
}

fn extract_claude_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".claude/settings.json");
    let json = read_json_value(&path)?;
    let env = json.get("env").and_then(|v| v.as_object());
    let model = non_empty_trimmed(json.get("model").and_then(|v| v.as_str()))
        .or_else(|| {
            env.and_then(|e| non_empty_trimmed(e.get("ANTHROPIC_MODEL").and_then(|v| v.as_str())))
        })
        .or_else(|| {
            env.and_then(|e| {
                non_empty_trimmed(
                    e.get("ANTHROPIC_DEFAULT_SONNET_MODEL")
                        .and_then(|v| v.as_str()),
                )
            })
        })
        .or_else(|| {
            env.and_then(|e| {
                non_empty_trimmed(
                    e.get("ANTHROPIC_DEFAULT_OPUS_MODEL")
                        .and_then(|v| v.as_str()),
                )
            })
        })
        .or_else(|| {
            env.and_then(|e| {
                non_empty_trimmed(
                    e.get("ANTHROPIC_DEFAULT_HAIKU_MODEL")
                        .and_then(|v| v.as_str()),
                )
            })
        })?;
    Some((model, file_mtime_ms(&path)))
}

fn extract_codex_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".codex/config.toml");
    let raw = std::fs::read_to_string(&path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            break;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k.trim() == "model" {
            let val = strip_hash_or_quote_comment(v);
            if !val.is_empty() {
                return Some((val, file_mtime_ms(&path)));
            }
        }
    }
    None
}

fn extract_pi_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".pi/agent/settings.json");
    let json = read_json_value(&path)?;
    let model = non_empty_trimmed(json.get("defaultModel").and_then(|v| v.as_str()))
        .or_else(|| non_empty_trimmed(json.get("model").and_then(|v| v.as_str())))?;
    Some((model, file_mtime_ms(&path)))
}

fn strip_provider_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, rest)) = trimmed.split_once('/')
        && !rest.trim().is_empty()
    {
        return rest.trim().to_string();
    }
    trimmed.to_string()
}

fn extract_opencode_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let cfg_path = home.join(".config/opencode/opencode.json");
    let cfg = read_json_value(&cfg_path);
    if let Some(model) = cfg
        .as_ref()
        .and_then(|j| non_empty_trimmed(j.get("model").and_then(|v| v.as_str())))
    {
        return Some((strip_provider_prefix(&model), file_mtime_ms(&cfg_path)));
    }
    let state_path = home.join(".local/state/opencode/model.json");
    if let Some(state) = read_json_value(&state_path)
        && let Some(first) = state
            .get("recent")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
        && let Some(model) = non_empty_trimmed(
            first
                .get("modelID")
                .or_else(|| first.get("model"))
                .and_then(|v| v.as_str()),
        )
    {
        return Some((strip_provider_prefix(&model), file_mtime_ms(&state_path)));
    }
    if let Some(providers) = cfg
        .as_ref()
        .and_then(|j| j.get("provider"))
        .and_then(|v| v.as_object())
    {
        for p in providers.values() {
            if let Some(models) = p.get("models").and_then(|v| v.as_object())
                && let Some(first_key) = models.keys().find(|k| !k.trim().is_empty())
            {
                return Some((first_key.trim().to_string(), file_mtime_ms(&cfg_path)));
            }
        }
    }
    None
}

fn extract_gemini_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".gemini/settings.json");
    let json = read_json_value(&path)?;
    let model = json
        .get("model")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| {
                    v.get("name")
                        .and_then(|n| n.as_str())
                        .map(str::to_string)
                })
        })
        .and_then(|s| non_empty_trimmed(Some(s.as_str())))
        .or_else(|| non_empty_trimmed(json.get("selectedModel").and_then(|v| v.as_str())))?;
    Some((model, file_mtime_ms(&path)))
}

fn extract_aider_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".aider.conf.yml");
    let raw = std::fs::read_to_string(&path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t']) {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("model:") {
            let val = strip_hash_or_quote_comment(rest);
            if !val.is_empty() {
                return Some((val, file_mtime_ms(&path)));
            }
        }
    }
    None
}

fn extract_zed_local_model(home: &Path) -> Option<(String, Option<f64>)> {
    let path = home.join(".config/zed/settings.json");
    let json = read_json_value(&path)?;
    let model = json
        .get("agent")
        .and_then(|a| a.get("default_model"))
        .and_then(|m| m.get("model"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            json.get("assistant")
                .and_then(|a| a.get("default_model"))
                .and_then(|m| m.get("model"))
                .and_then(|v| v.as_str())
        })
        .and_then(|s| non_empty_trimmed(Some(s)))?;
    Some((model, file_mtime_ms(&path)))
}

fn detect_local_configured_model_in_home(
    adapter_id: &str,
    home: &Path,
) -> Option<(String, Option<f64>)> {
    match adapter_id {
        "claude" | "claude-desktop" => extract_claude_local_model(home),
        "codex" => extract_codex_local_model(home),
        "pi" => extract_pi_local_model(home),
        "opencode" => extract_opencode_local_model(home),
        "gemini" => extract_gemini_local_model(home),
        "aider" => extract_aider_local_model(home),
        "zed" => extract_zed_local_model(home),
        _ => None,
    }
}

fn resolve_agent_current_model(
    def: &StoredAgentDef,
    rules: &OrderedRuleStore,
    home: Option<&Path>,
) -> (Option<String>, Option<String>) {
    let rule_id = agent_rule_id(&def.stable_key);
    if let Some(rule) = rules.rule(&rule_id).filter(|r| r.enabled) {
        if let RuleAction::Route { model, .. } = &rule.action
            && !model.trim().is_empty()
        {
            return (Some(model.clone()), Some("route_rule".to_string()));
        }
    } else if let RuleAction::Route { model, .. } = rules.default_action()
        && !model.trim().is_empty()
    {
        return (Some(model.clone()), Some("default_rule".to_string()));
    }

    let adapter_id = def.adapter_id.as_deref().or_else(|| {
        match_adapter(
            &def.path,
            &def.name,
            def.bundle_id.as_deref().unwrap_or(""),
            "",
        )
        .map(|s| s.id)
    });
    let observed = def
        .native_models
        .as_ref()
        .and_then(|v| v.last())
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let local = home.and_then(|h| {
        adapter_id.and_then(|aid| detect_local_configured_model_in_home(aid, h))
    });

    match (observed, local) {
        (Some(obs), Some((loc, loc_mtime))) => {
            if loc_mtime.is_some_and(|mt| mt > def.last_used_at.unwrap_or(0.0)) {
                (Some(loc), Some("local_config".to_string()))
            } else {
                (Some(obs), Some("observed".to_string()))
            }
        }
        (Some(obs), None) => (Some(obs), Some("observed".to_string())),
        (None, Some((loc, _))) => (Some(loc), Some("local_config".to_string())),
        (None, None) => (None, None),
    }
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

    let (config_health, executable_exists, install_state) = evaluate_install_state(def);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let (current_model, current_model_source) =
        resolve_agent_current_model(def, rules, home.as_deref());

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
        current_model,
        current_model_source,
        active_profile_id: def.active_profile_id.clone(),
        config_source: Some(def.config_source.clone()),
        config_health: Some(config_health),
        executable_exists,
        install_state: Some(install_state),
        access_note: def.access_note.clone(),
        instances: (!agent_instances.is_empty()).then_some(agent_instances),
        observed_endpoints: (!observed_endpoints.is_empty()).then_some(observed_endpoints),
        site_url: def.site_url.clone(),
        site_domains: def.site_domains.clone(),
        favicon_url: def.favicon_url.clone(),
        site_adapter_id: def.site_adapter_id.clone(),
        protocol_capability: def.protocol_capability,
        mitm_authorized: def.mitm_authorized,
        capability_policy: def.capability_policy.clone(),
    }
}

fn evaluate_install_state(def: &StoredAgentDef) -> (String, Option<bool>, String) {
    if def.kind == AgentKind::Web {
        return ("ok".to_string(), None, "web".to_string());
    }
    if def.path.trim().is_empty() {
        let install = if def.config_source == "manual" {
            "manual"
        } else {
            "missing"
        };
        return ("unconfigured".to_string(), None, install.to_string());
    }
    let p = Path::new(&def.path);
    if def.config_source == "config_dir_detected" {
        if p.exists() {
            return (
                "config_only".to_string(),
                Some(false),
                "config_only".to_string(),
            );
        }
        return ("missing".to_string(), Some(false), "missing".to_string());
    }
    if !p.is_absolute() {
        return ("ok".to_string(), None, "manual".to_string());
    }
    let is_app_bundle = p
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    if is_app_bundle {
        if p.is_dir() {
            let install = if def.config_source == "manual" {
                "manual"
            } else {
                "installed"
            };
            return ("ok".to_string(), Some(true), install.to_string());
        }
        return ("missing".to_string(), Some(false), "missing".to_string());
    }
    if p.is_file() {
        let install = if def.config_source == "manual" {
            "manual"
        } else {
            "installed"
        };
        return ("ok".to_string(), Some(true), install.to_string());
    }
    if p.is_dir() {
        return (
            "config_only".to_string(),
            Some(false),
            "config_only".to_string(),
        );
    }
    ("missing".to_string(), Some(false), "missing".to_string())
}

fn reap_exited_instances_locked(
    instances: &mut BTreeMap<(u32, Option<u64>), TrackedInstance>,
    process_info: &dyn ProcessInfo,
) {
    for inst in instances.values_mut() {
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

fn extract_top_app_bundle_root(exec: &str) -> Option<String> {
    if exec.is_empty() || exec.contains("/Contents/Frameworks/") {
        return None;
    }
    let idx = exec.find(".app/Contents/")?;
    Some(exec[..idx + 4].to_string())
}

fn extract_interpreter_script(exec: &str, args: &[String]) -> Option<String> {
    let base = path_basename(exec).to_ascii_lowercase();
    let is_interpreter = matches!(
        base.as_str(),
        "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "python"
            | "python3"
            | "tsx"
            | "uv"
            | "sh"
            | "bash"
            | "zsh"
            | "env"
    );
    if !is_interpreter {
        return None;
    }
    for arg in args.iter().skip(1).take(5) {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        return Some(trimmed.to_string());
    }
    None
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

fn parse_semver_tuple(name: &str) -> (u64, u64, u64) {
    let trimmed = name.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|p| p.split('-').next())
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    (major, minor, patch)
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
        for sys in [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ] {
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
            ".local/share/pnpm",
            ".npm-global/bin",
            ".volta/bin",
            ".codebuddy/bin",
            ".yarn/bin",
            ".local/share/mise/shims",
            ".asdf/shims",
            ".pyenv/shims",
            "Library/Application Support/fnm/aliases/default/bin",
        ] {
            push_unique(home.join(rel));
        }
        let nvm_dir = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_dir) {
            let mut nvm_bins: Vec<((u64, u64, u64), PathBuf)> = entries
                .filter_map(std::result::Result::ok)
                .filter_map(|e| {
                    let bin = e.path().join("bin");
                    bin.is_dir()
                        .then(|| (parse_semver_tuple(&e.file_name().to_string_lossy()), bin))
                })
                .collect();
            nvm_bins.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            for (_, bin_dir) in nvm_bins {
                push_unique(bin_dir);
            }
        }
        let fnm_dir = home.join(".local/share/fnm/node-versions");
        if let Ok(entries) = std::fs::read_dir(&fnm_dir) {
            let mut fnm_bins: Vec<((u64, u64, u64), PathBuf)> = entries
                .filter_map(std::result::Result::ok)
                .filter_map(|e| {
                    let bin = e.path().join("installation/bin");
                    bin.is_dir()
                        .then(|| (parse_semver_tuple(&e.file_name().to_string_lossy()), bin))
                })
                .collect();
            fnm_bins.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            for (_, bin_dir) in fnm_bins {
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

fn normalize_host_token(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn web_host_matches(candidate: &str, domain: &str) -> bool {
    let c = normalize_host_token(candidate);
    let d = normalize_host_token(domain);
    if c.is_empty() || d.is_empty() {
        return false;
    }
    c == d || c.ends_with(&format!(".{d}"))
}

fn canonicalize_web_url(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("web url cannot be empty".into());
    }
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else if trimmed.contains("://") {
        return Err("web agent URL only supports http or https".into());
    } else {
        ("https", trimmed)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid web agent host".into());
    }
    let host_only = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|s| format!("{s}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    let canonical_host = normalize_host_token(&host_only);
    if canonical_host.is_empty()
        || !canonical_host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    {
        return Err("invalid web agent hostname".into());
    }
    Ok((format!("{scheme}://{authority}"), canonical_host))
}

fn match_web_template_by_host(host: &str) -> Option<&'static WebTemplateSpec> {
    let h = normalize_host_token(host);
    if h.is_empty() {
        return None;
    }
    BUILTIN_WEB_TEMPLATES.iter().find(|tpl| {
        web_host_matches(&h, tpl.canonical_host)
            || tpl.site_domains.iter().any(|d| web_host_matches(&h, d))
    })
}

fn canonicalize_site_host_for_observation(host: &str) -> String {
    let h = normalize_host_token(host);
    match h.as_str() {
        "chat.openai.com" | "ab.chatgpt.com" => "chatgpt.com".to_string(),
        "doubao.com" | "ark.cn-beijing.volces.com" => "www.doubao.com".to_string(),
        "aistudio.google.com" => "gemini.google.com".to_string(),
        _ => h,
    }
}

fn find_existing_web_agent_id(
    agents: &BTreeMap<String, StoredAgentDef>,
    stable_key: &str,
    canonical_host: &str,
) -> Option<String> {
    if let Some((id, _)) = agents.iter().find(|(_, a)| a.stable_key == stable_key) {
        return Some(id.clone());
    }
    agents
        .iter()
        .find(|(_, a)| {
            a.kind == AgentKind::Web
                && (a
                    .site_url
                    .as_deref()
                    .and_then(|u| canonicalize_web_url(u).ok())
                    .is_some_and(|(_, h)| h == canonical_host)
                    || a.site_domains.as_deref().is_some_and(|ds| {
                        ds.iter().any(|d| normalize_host_token(d) == canonical_host)
                    }))
        })
        .map(|(id, _)| id.clone())
}

fn find_matching_web_agent_id(
    agents: &BTreeMap<String, StoredAgentDef>,
    record: &FlowRecord,
) -> Option<String> {
    if record.identity_key.starts_with("web:")
        && let Some((id, _)) = agents
            .iter()
            .find(|(_, def)| def.kind == AgentKind::Web && def.stable_key == record.identity_key)
    {
        return Some(id.clone());
    }
    let candidates = [
        record.origin_host.as_deref(),
        record.referer_host.as_deref(),
        (!record.host.is_empty()).then_some(record.host.as_str()),
    ];
    for candidate in candidates.into_iter().flatten() {
        for (id, def) in agents {
            if def.kind != AgentKind::Web {
                continue;
            }
            if let Some(canon) = def.stable_key.strip_prefix("web:")
                && web_host_matches(candidate, canon)
            {
                return Some(id.clone());
            }
            if def
                .site_domains
                .as_deref()
                .is_some_and(|ds| ds.iter().any(|d| web_host_matches(candidate, d)))
            {
                return Some(id.clone());
            }
        }
    }
    None
}

fn infer_browser_label(
    record: &FlowRecord,
    executable: &str,
    bundle_id: Option<&str>,
) -> Option<String> {
    if let Some(ref fam) = record.user_agent_family {
        let label = match fam.as_str() {
            "chrome" => Some("Chrome"),
            "safari" => Some("Safari"),
            "arc" => Some("Arc"),
            "edge" => Some("Edge"),
            "brave" => Some("Brave"),
            "firefox" => Some("Firefox"),
            "opera" => Some("Opera"),
            "vivaldi" => Some("Vivaldi"),
            "browser" => Some("Browser"),
            _ => None,
        };
        if let Some(l) = label {
            return Some(l.to_string());
        }
    }
    let hay =
        format!("{} {} {}", record.app, executable, bundle_id.unwrap_or("")).to_ascii_lowercase();
    if hay.contains("chrome") {
        Some("Chrome".to_string())
    } else if hay.contains("safari") || hay.contains("webkit") {
        Some("Safari".to_string())
    } else if hay.contains("arc") || hay.contains("thebrowser") {
        Some("Arc".to_string())
    } else if hay.contains("edge") {
        Some("Edge".to_string())
    } else if hay.contains("brave") {
        Some("Brave".to_string())
    } else if hay.contains("firefox") {
        Some("Firefox".to_string())
    } else if hay.contains("comet") {
        Some("Comet".to_string())
    } else if hay.contains("/dia.app") {
        Some("Dia".to_string())
    } else {
        None
    }
}

fn pick_site_candidate_host(record: &FlowRecord, is_browser: bool) -> Option<String> {
    if let Some(ref origin) = record.origin_host {
        let h = normalize_host_token(origin);
        if !h.is_empty() {
            return Some(h);
        }
    }
    if let Some(ref referer) = record.referer_host {
        let h = normalize_host_token(referer);
        if !h.is_empty() {
            return Some(h);
        }
    }
    let h = normalize_host_token(&record.host);
    if h.is_empty() {
        return None;
    }
    if is_browser || match_web_template_by_host(&h).is_some() {
        return Some(h);
    }
    None
}

fn expand_tilde_path(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest).display().to_string();
    }
    raw.to_string()
}

fn inspect_app_bundle_plist(app_dir: &Path) -> Option<(Option<String>, Option<String>)> {
    let plist = app_dir.join("Contents").join("Info.plist");
    if !plist.is_file() {
        return None;
    }
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let bundle_id = val
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = val
        .get("CFBundleDisplayName")
        .or_else(|| val.get("CFBundleName"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((bundle_id, name))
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
            apps.iter().any(|a| a.name == "Codex CLI"
                && a.config_source.as_deref() == Some("config_dir_detected")),
            "Codex CLI should fall back to ~/.codex config dir when binary missing: {apps:?}"
        );

        let codex = apps.iter().find(|a| a.name == "Codex CLI").unwrap();
        assert_eq!(codex.install_state.as_deref(), Some("config_only"));
        assert_eq!(codex.executable_exists, Some(false));
        assert_eq!(codex.config_health.as_deref(), Some("config_only"));

        let claude = apps.iter().find(|a| a.name == "Claude Code").unwrap();
        assert_eq!(claude.install_state.as_deref(), Some("installed"));
        assert_eq!(claude.executable_exists, Some(true));
        assert_eq!(claude.config_health.as_deref(), Some("ok"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reconcile_handles_nvm_semver_moved_binary_uninstalled_and_running_processes() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("qioqio-reconcile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let nvm_v8 = fake_home.join(".nvm/versions/node/v8.17.0/bin");
        let nvm_v22 = fake_home.join(".nvm/versions/node/v22.11.0/bin");
        let local_bin = fake_home.join(".local/bin");
        let apps_dir = tmp.join("Applications");
        std::fs::create_dir_all(&nvm_v8).unwrap();
        std::fs::create_dir_all(&nvm_v22).unwrap();
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(apps_dir.join("ChatGPT.app/Contents/MacOS")).unwrap();
        std::fs::create_dir_all(fake_home.join(".claude")).unwrap();

        let write_exec = |p: &Path| {
            std::fs::write(p, "#!/bin/sh\necho ok\n").unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let old_claude = nvm_v8.join("claude");
        let new_claude = nvm_v22.join("claude");
        let moved_claude = local_bin.join("claude");
        write_exec(&old_claude);
        write_exec(&new_claude);

        let rules_path = tmp.join("rules.json");
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        );
        let reg = AgentRegistry::load_or_init(tmp.join("agents.json"), tmp.join("profiles.json"));

        // 1. Semver sorting picks v22.11.0 over v8.17.0 even though "v8" > "v22" lexicographically.
        let proc_info = FakeProcessInfo::new();
        reg.scan_local_installations_reconcile(
            Some("/usr/bin:/bin"),
            None,
            Some(&apps_dir),
            Some(&fake_home),
            false,
            Some((&plane, &rules_path)),
            Some(&proc_info),
            1_000.0,
        );
        let initial = reg.list_agents(&plane.rules(), &proc_info);
        let claude_v22 = initial.iter().find(|a| a.name == "Claude Code").unwrap();
        assert_eq!(claude_v22.path, new_claude.display().to_string());
        assert!(
            initial
                .iter()
                .any(|a| a.name == "ChatGPT" && a.install_state.as_deref() == Some("installed"))
        );

        // Apply a Keep rule on Claude Code so we can verify rule migration when binary moves.
        reg.patch_agent(
            &claude_v22.id,
            AgentPatchInput {
                strategy: Some(Strategy::Keep),
                ..AgentPatchInput::default()
            },
            &plane,
            &rules_path,
            &proc_info,
            1_500.0,
        )
        .unwrap();

        // 2. Move binary to ~/.local/bin and remove ~/.nvm binaries; ChatGPT.app stays.
        std::fs::remove_file(&old_claude).unwrap();
        std::fs::remove_file(&new_claude).unwrap();
        write_exec(&moved_claude);
        reg.scan_local_installations_reconcile(
            Some("/usr/bin:/bin"),
            None,
            Some(&apps_dir),
            Some(&fake_home),
            false,
            Some((&plane, &rules_path)),
            Some(&proc_info),
            2_000.0,
        );
        let after_move = reg.list_agents(&plane.rules(), &proc_info);
        let claude_moved = after_move.iter().find(|a| a.name == "Claude Code").unwrap();
        assert_eq!(claude_moved.path, moved_claude.display().to_string());
        assert_eq!(
            claude_moved.stable_key,
            format!("exec:{}", moved_claude.display())
        );
        assert_eq!(claude_moved.strategy_override, StrategyKind::Keep);

        // 3. Console Launch dedup reuses the existing Claude Code agent instead of creating a duplicate.
        let session = qioqio_contract::LaunchSession {
            id: "launch-1".into(),
            name: "Claude Code".into(),
            executable: moved_claude.display().to_string(),
            args: None,
            cwd: None,
            root_pid: 4100,
            process_start_time: Some(500.0),
            descendants: vec![],
            source: qioqio_contract::LaunchSource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            proxy_port: 18100,
            port_source: Some(qioqio_contract::LaunchPortSource::Pool),
            started_at: "2026-11-24T00:00:00Z".into(),
            stopped_at: None,
            status: qioqio_contract::LaunchSessionStatus::Running,
        };
        proc_info.alive(4100, 500.0);
        let launch_agent_id = reg.register_launch_session(&session, 2_500.0, None);
        assert_eq!(launch_agent_id, claude_moved.id);

        // 4. Process table matching detects running ChatGPT.app while keeping BestEffort honesty.
        proc_info.spawn_entry(qioqio_platform::process::ProcessEntry {
            pid: 8888,
            parent_pid: Some(1),
            name: "ChatGPT".into(),
            executable: Some(
                apps_dir
                    .join("ChatGPT.app/Contents/MacOS/ChatGPT")
                    .display()
                    .to_string(),
            ),
            args: vec![],
            start_time: Some(700.0),
        });
        let with_procs = reg.list_agents(&plane.rules(), &proc_info);
        let chatgpt = with_procs.iter().find(|a| a.name == "ChatGPT").unwrap();
        assert!(chatgpt.running);
        assert_eq!(chatgpt.pids, vec![8888]);
        assert_ne!(
            chatgpt.attribution.confidence,
            AttributionConfidence::Authoritative
        );

        // 5. Uninstall claude binary while ~/.claude still exists -> downgrades to config_only;
        // remove ~/.claude + kill 4100 -> retains missing if rule exists; remove ChatGPT.app -> prunes uncustomized ghost.
        proc_info.kill(4100);
        std::fs::remove_file(&moved_claude).unwrap();
        reg.scan_local_installations_reconcile(
            Some("/usr/bin:/bin"),
            None,
            Some(&apps_dir),
            Some(&fake_home),
            false,
            Some((&plane, &rules_path)),
            Some(&proc_info),
            3_000.0,
        );
        let downgraded = reg.list_agents(&plane.rules(), &proc_info);
        let claude_cfg = downgraded.iter().find(|a| a.name == "Claude Code").unwrap();
        assert_eq!(claude_cfg.install_state.as_deref(), Some("config_only"));
        assert_eq!(claude_cfg.executable_exists, Some(false));

        proc_info.kill(8888);
        std::fs::remove_dir_all(apps_dir.join("ChatGPT.app")).unwrap();
        reg.scan_local_installations_reconcile(
            Some("/usr/bin:/bin"),
            None,
            Some(&apps_dir),
            Some(&fake_home),
            false,
            Some((&plane, &rules_path)),
            Some(&proc_info),
            4_000.0,
        );
        let after_uninstall = reg.list_agents(&plane.rules(), &proc_info);
        assert!(!after_uninstall.iter().any(|a| a.name == "ChatGPT"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn web_agent_lifecycle_cross_browser_attribution_dedup_and_legacy_migration() {
        let tmp = std::env::temp_dir().join(format!("qioqio-web-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 1. 旧格式 agents.json 无 web 字段也能兼容迁移加载
        let legacy_json = serde_json::json!({
            "version": 1,
            "agents": {
                "app-legacy1": {
                    "id": "app-legacy1",
                    "stableKey": "exec:/usr/bin/legacy-cli",
                    "name": "Legacy CLI",
                    "kind": "cli",
                    "path": "/usr/bin/legacy-cli",
                    "ingressSources": ["cli_wrapper"],
                    "attribution": { "source": "cli_wrapper", "confidence": "authoritative" },
                    "configSource": "manual"
                }
            }
        });
        let agents_path = tmp.join("agents.json");
        std::fs::write(
            &agents_path,
            serde_json::to_vec_pretty(&legacy_json).unwrap(),
        )
        .unwrap();
        let reg = AgentRegistry::load_or_init(agents_path, tmp.join("profiles.json"));
        let rules = OrderedRuleStore::new();
        let procs = FakeProcessInfo::default();
        assert!(reg.get_agent("app-legacy1", &rules, &procs).is_some());

        // 2. 第一批 5 个 Web 模板具备诚实协议支持级别区分
        let tpls = reg.list_templates();
        let web_tpls: Vec<_> = tpls.iter().filter(|t| t.kind == AgentKind::Web).collect();
        assert_eq!(web_tpls.len(), 5);
        assert_eq!(
            web_tpls
                .iter()
                .find(|t| t.id == "deepseek-web")
                .unwrap()
                .protocol_capability,
            Some(WebProtocolCapability::SiteAdapterEnhanced)
        );
        assert_eq!(
            web_tpls
                .iter()
                .find(|t| t.id == "chatgpt-web")
                .unwrap()
                .protocol_capability,
            Some(WebProtocolCapability::RegistrationOnly)
        );

        // 3. 注册 DeepSeek Web 与 Claude Web：不自动授权 MITM，重复域名自动去重
        let ds = reg
            .create_manual_agent_ext(
                ManualAgentInput {
                    name: String::new(),
                    kind: AgentKind::Web,
                    path: "https://chat.deepseek.com/a/chat/s/123".into(),
                    bundle_id: None,
                    endpoint: None,
                    site_url: None,
                    site_domains: vec![],
                    favicon_url: None,
                    site_adapter_id: None,
                    protocol_capability: None,
                    mitm_authorized: false,
                    capability_policy: None,
                    template_id: Some("deepseek-web".into()),
                },
                &rules,
                &procs,
                1_000.0,
            )
            .unwrap();
        assert_eq!(ds.stable_key, "web:chat.deepseek.com");
        assert_eq!(ds.mitm_authorized, Some(false));
        assert_eq!(ds.install_state.as_deref(), Some("web"));

        let ds_dup = reg
            .create_manual_agent(
                "DeepSeek Dup",
                AgentKind::Web,
                "chat.deepseek.com",
                None,
                None,
                &rules,
                &procs,
                1_100.0,
            )
            .unwrap();
        assert_eq!(ds_dup.id, ds.id);

        let claude_web = reg
            .create_manual_agent_ext(
                ManualAgentInput {
                    name: "Claude Web".into(),
                    kind: AgentKind::Web,
                    path: "https://claude.ai".into(),
                    bundle_id: None,
                    endpoint: None,
                    site_url: None,
                    site_domains: vec![],
                    favicon_url: None,
                    site_adapter_id: None,
                    protocol_capability: None,
                    mitm_authorized: false,
                    capability_policy: None,
                    template_id: Some("claude-web".into()),
                },
                &rules,
                &procs,
                1_200.0,
            )
            .unwrap();
        assert_ne!(claude_web.id, ds.id);

        // 4. 同浏览器（Chrome）访问不同 AI 网站分别归因；不同浏览器（Safari）访问同一网站归于同一 Web Agent
        let chrome_ds = FlowRecord {
            host: "api.deepseek.com".into(),
            origin_host: Some("chat.deepseek.com".into()),
            user_agent_family: Some("chrome".into()),
            app: "Google Chrome".into(),
            identity_key: "bundle:com.google.Chrome".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            client_pid: Some(4100),
            ..FlowRecord::default()
        };
        assert_eq!(
            reg.observe_flow(
                &chrome_ds,
                &FlowObservationContext {
                    executable: Some(
                        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                    ),
                    ..FlowObservationContext::default()
                },
                &procs,
                2_000.0,
                None,
            ),
            Some(ds.id.clone())
        );

        let chrome_claude = FlowRecord {
            host: "claude.ai".into(),
            user_agent_family: Some("chrome".into()),
            app: "Google Chrome".into(),
            identity_key: "bundle:com.google.Chrome".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            client_pid: Some(4100),
            ..FlowRecord::default()
        };
        assert_eq!(
            reg.observe_flow(
                &chrome_claude,
                &FlowObservationContext {
                    executable: Some(
                        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                    ),
                    ..FlowObservationContext::default()
                },
                &procs,
                2_100.0,
                None,
            ),
            Some(claude_web.id.clone())
        );

        let safari_ds = FlowRecord {
            host: "chat.deepseek.com".into(),
            user_agent_family: Some("safari".into()),
            app: "Safari".into(),
            identity_key: "bundle:com.apple.Safari".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            client_pid: Some(4200),
            ..FlowRecord::default()
        };
        assert_eq!(
            reg.observe_flow(
                &safari_ds,
                &FlowObservationContext {
                    executable: Some("/Applications/Safari.app/Contents/MacOS/Safari".into()),
                    ..FlowObservationContext::default()
                },
                &procs,
                2_200.0,
                None,
            ),
            Some(ds.id.clone())
        );

        // 5. 未注册网站流量留在 Unknown 并进入 observed_sites，绝不把浏览器变成 Agent
        let chrome_unreg = FlowRecord {
            host: "chatgpt.com".into(),
            user_agent_family: Some("chrome".into()),
            app: "Google Chrome".into(),
            identity_key: "bundle:com.google.Chrome".into(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            client_pid: Some(4100),
            ..FlowRecord::default()
        };
        assert_eq!(
            reg.observe_flow(
                &chrome_unreg,
                &FlowObservationContext {
                    executable: Some(
                        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                    ),
                    ..FlowObservationContext::default()
                },
                &procs,
                2_300.0,
                None,
            ),
            None
        );
        let req_store = RequestStore::new();
        let observed = reg.list_observed_sites(&req_store);
        assert!(observed.iter().any(|s| {
            s.canonical_host == "chatgpt.com"
                && !s.already_registered
                && s.browsers.contains(&"Chrome".to_string())
        }));

        // 6. 路径校验（存在的真实文件 vs 不存在路径）
        let missing = reg.inspect_agent_path("/nonexistent/path/to/my-agent");
        assert!(!missing.exists);
        let fake_cli = tmp.join("my-custom-cli");
        std::fs::write(&fake_cli, b"#!/bin/sh\necho ok\n").unwrap();
        let found = reg.inspect_agent_path(fake_cli.to_str().unwrap());
        assert!(found.exists);
        assert_eq!(found.kind, AgentKind::Cli);
        assert!(!found.already_registered);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detect_local_configured_model_reads_agent_configs_safely() {
        let tmp = std::env::temp_dir().join(format!(
            "qioqio-agent-models-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(tmp.join(".claude")).unwrap();
        std::fs::create_dir_all(tmp.join(".codex")).unwrap();
        std::fs::create_dir_all(tmp.join(".pi/agent")).unwrap();
        std::fs::create_dir_all(tmp.join(".config/opencode")).unwrap();
        std::fs::create_dir_all(tmp.join(".local/state/opencode")).unwrap();
        std::fs::create_dir_all(tmp.join(".gemini")).unwrap();
        std::fs::create_dir_all(tmp.join(".config/zed")).unwrap();

        // 1. Claude: top-level model takes precedence; fallback to env.ANTHROPIC_MODEL
        std::fs::write(
            tmp.join(".claude/settings.json"),
            r#"{"model":"glm-5.3[1m]","env":{"ANTHROPIC_MODEL":"glm-5.3-flash","ANTHROPIC_AUTH_TOKEN":"sk-secret"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("claude", &tmp).map(|(m, _)| m),
            Some("glm-5.3[1m]".to_string())
        );
        std::fs::write(
            tmp.join(".claude/settings.json"),
            r#"{"env":{"ANTHROPIC_MODEL":"glm-5.3-flash"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("claude", &tmp).map(|(m, _)| m),
            Some("glm-5.3-flash".to_string())
        );

        // 2. Codex: top-level model only (stops before [section])
        std::fs::write(
            tmp.join(".codex/config.toml"),
            "model = \"gpt-6.1-terra\" # comment\nmodel_provider = \"custom\"\n[model_providers.custom]\nmodel = \"wrong\"\n",
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("codex", &tmp).map(|(m, _)| m),
            Some("gpt-6.1-terra".to_string())
        );

        // 3. Pi: defaultModel
        std::fs::write(
            tmp.join(".pi/agent/settings.json"),
            r#"{"defaultProvider":"zai-coding-cn","defaultModel":"glm-5.3"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("pi", &tmp).map(|(m, _)| m),
            Some("glm-5.3".to_string())
        );

        // 4. OpenCode: fallback from recent model state, then explicit top-level model
        std::fs::write(tmp.join(".config/opencode/opencode.json"), r#"{"provider":{}}"#).unwrap();
        std::fs::write(
            tmp.join(".local/state/opencode/model.json"),
            r#"{"recent":[{"providerID":"opencode-go","modelID":"claude-haiku-5-5"}]}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("opencode", &tmp).map(|(m, _)| m),
            Some("claude-haiku-5-5".to_string())
        );
        std::fs::write(
            tmp.join(".config/opencode/opencode.json"),
            r#"{"model":"zai/glm-5.2"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("opencode", &tmp).map(|(m, _)| m),
            Some("glm-5.2".to_string())
        );

        // 5. Gemini
        std::fs::write(
            tmp.join(".gemini/settings.json"),
            r#"{"model":{"name":"gemini-2.5-pro"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("gemini", &tmp).map(|(m, _)| m),
            Some("gemini-2.5-pro".to_string())
        );

        // 6. Zed JSONC (preserves URLs inside string literals)
        std::fs::write(
            tmp.join(".config/zed/settings.json"),
            "// Zed config\n{\n  /* block comment */\n  \"base_url\": \"https://api.example.com/v1\",\n  \"agent\": { \"default_model\": { \"model\": \"claude-3-7-sonnet\" } }\n}\n",
        )
        .unwrap();
        assert_eq!(
            detect_local_configured_model_in_home("zed", &tmp).map(|(m, _)| m),
            Some("claude-3-7-sonnet".to_string())
        );

        // 7. resolve_agent_current_model priority: route_rule > default_rule > observed/local_config > None
        let mut def = StoredAgentDef {
            id: "app-codex".into(),
            stable_key: "exec:/opt/homebrew/bin/codex".into(),
            name: "Codex CLI".into(),
            kind: AgentKind::Cli,
            path: "/opt/homebrew/bin/codex".into(),
            bundle_id: None,
            signing_identifier: None,
            pinned: false,
            hidden_from_dock: false,
            ingress_sources: vec![IngressMode::CliWrapper],
            attribution: Attribution {
                source: AttributionSource::CliWrapper,
                confidence: AttributionConfidence::Authoritative,
            },
            last_seen_at: None,
            last_used_at: Some(9_999_999_999_999.0),
            endpoint: None,
            api_path: None,
            native_models: Some(vec!["older-model".into(), "gpt-6.0-observed".into()]),
            adapter_id: Some("codex".into()),
            active_profile_id: None,
            config_source: "builtin_adapter".into(),
            access_note: None,
            observed_endpoints: BTreeMap::new(),
            site_url: None,
            site_domains: None,
            favicon_url: None,
            site_adapter_id: None,
            protocol_capability: None,
            mitm_authorized: None,
            capability_policy: None,
        };

        let keep_rules = OrderedRuleStore::default();
        // last_used_at > local mtime => prefers latest observed
        assert_eq!(
            resolve_agent_current_model(&def, &keep_rules, Some(&tmp)),
            (Some("gpt-6.0-observed".into()), Some("observed".into()))
        );
        // local_config newer than last_used_at => prefers local_config
        def.last_used_at = Some(1.0);
        assert_eq!(
            resolve_agent_current_model(&def, &keep_rules, Some(&tmp)),
            (Some("gpt-6.1-terra".into()), Some("local_config".into()))
        );
        // No observed & no local_config => None
        let empty_tmp = tmp.join("empty-home");
        std::fs::create_dir_all(&empty_tmp).unwrap();
        let no_model_def = StoredAgentDef {
            native_models: None,
            last_used_at: None,
            ..def.clone()
        };
        assert_eq!(
            resolve_agent_current_model(&no_model_def, &keep_rules, Some(&empty_tmp)),
            (None, None)
        );

        // default_rule Route overrides observed/local_config
        let mut default_route_rules = OrderedRuleStore::default();
        default_route_rules
            .set_default_action(RuleAction::Route {
                model: "claude-sonnet-4-5".into(),
                provider: "anthropic".into(),
                fallback_provider: None,
            })
            .unwrap();
        assert_eq!(
            resolve_agent_current_model(&def, &default_route_rules, Some(&tmp)),
            (Some("claude-sonnet-4-5".into()), Some("default_rule".into()))
        );

        // Agent-specific Route rule overrides default_rule
        default_route_rules
            .upsert_agent_rule(
                &def.stable_key,
                RuleAction::Route {
                    model: "deepseek-reasoner".into(),
                    provider: "deepseek".into(),
                    fallback_provider: None,
                },
                1_000.0,
            )
            .unwrap();
        assert_eq!(
            resolve_agent_current_model(&def, &default_route_rules, Some(&tmp)),
            (Some("deepseek-reasoner".into()), Some("route_rule".into()))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn observed_site_ignore_persists_and_can_be_restored() {
        let tmp = std::env::temp_dir().join(format!(
            "qioqio-observed-site-ignore-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let agents_path = tmp.join("agents.json");
        let profiles_path = tmp.join("agent-profiles.json");
        let reg = AgentRegistry::load_or_init(agents_path.clone(), profiles_path.clone());
        let req_store = RequestStore::new();
        let procs = FakeProcessInfo::default();

        reg.observe_flow(
            &FlowRecord {
                host: "chatgpt.com".into(),
                user_agent_family: Some("chrome".into()),
                app: "Google Chrome".into(),
                identity_key: "bundle:com.google.Chrome".into(),
                identity_source: AttributionSource::SocketAttribution,
                identity_confidence: AttributionConfidence::BestEffort,
                client_pid: Some(4100),
                ..FlowRecord::default()
            },
            &FlowObservationContext {
                executable: Some(
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                ),
                ..FlowObservationContext::default()
            },
            &procs,
            2_000.0,
            None,
        );

        assert_eq!(
            reg.set_observed_site_ignored("chatgpt.com", true).unwrap(),
            "chatgpt.com"
        );
        let after_ignore = reg.list_observed_sites(&req_store);
        assert_eq!(after_ignore[0].ignored, Some(true));

        // 模拟重启后从磁盘重新加载并收到新请求，仍保持 ignored = Some(true)
        let reloaded = AgentRegistry::load_or_init(agents_path, profiles_path);
        reloaded.observe_flow(
            &FlowRecord {
                host: "chatgpt.com".into(),
                user_agent_family: Some("chrome".into()),
                app: "Google Chrome".into(),
                identity_key: "bundle:com.google.Chrome".into(),
                identity_source: AttributionSource::SocketAttribution,
                identity_confidence: AttributionConfidence::BestEffort,
                client_pid: Some(4100),
                ..FlowRecord::default()
            },
            &FlowObservationContext {
                executable: Some(
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
                ),
                ..FlowObservationContext::default()
            },
            &procs,
            3_000.0,
            None,
        );
        assert_eq!(
            reloaded.list_observed_sites(&req_store)[0].ignored,
            Some(true)
        );

        assert_eq!(
            reloaded
                .set_observed_site_ignored("chatgpt.com", false)
                .unwrap(),
            "chatgpt.com"
        );
        assert_eq!(
            reloaded.list_observed_sites(&req_store)[0].ignored,
            Some(false)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
