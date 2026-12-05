//! Skill 与 Plugin 上游版本检测、可信数据源管理及自动更新服务。
//!
//! 安全与边界原则：
//! - 外部 Agent 目录（Claude Code / Codex / Pi / `~/.agents/skills`）严格只读，绝不原地修改；
//!   外部 Skill 应用更新时仅安装最新副本至 QioQio 自有 `<home>/skills/<slug>/`。
//! - 仅允许 `https://` 上游地址（本地测试显式注入 `allow_local_http_for_test` 除外）。
//! - Plugin 更新复用 `PluginHost::update`（保留权限白名单校验、Schema 校验与失败自动回滚）。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_contract::{PluginManifest, PluginOrigin};
use qioqio_gateway::UpstreamRoute;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::capabilities::{
    CapabilitySnapshot, DiscoveredSkillRecord, normalize_skill_name, parse_skill_frontmatter,
    sha256_hex,
};
use crate::extensions::ExtensionStore;
use crate::paths::write_private_atomic;
use crate::plugins::{PluginHost, PluginUpdateOutcome};
use crate::skill_runtime::{QioqioSkillWriteInput, SkillRuntime, sanitize_qioqio_slug};

const MAX_SKILL_BYTES: usize = 512 * 1024;
const MAX_REGISTRY_BYTES: usize = 2 * 1024 * 1024;
const CHECK_CONCURRENCY: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KnownSkillMapping {
    pub slug: String,
    pub skill_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSourceSpec {
    pub id: String,
    pub name: String,
    /// `"github_repo"` | `"https_registry"` | `"plugin_registry"`
    pub kind: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_prefix: Option<String>,
    #[serde(default)]
    pub known_skills: Vec<KnownSkillMapping>,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub trusted: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub description: String,
}

fn default_branch() -> String {
    "main".to_string()
}

const fn default_true() -> bool {
    true
}

const fn default_check_interval_hours() -> u32 {
    6
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CapabilityUpdateConfig {
    pub auto_check_enabled: bool,
    pub auto_update_managed_skills: bool,
    pub auto_update_plugins: bool,
    pub check_interval_hours: u32,
    #[serde(default)]
    pub disabled_builtin_source_ids: Vec<String>,
    #[serde(default)]
    pub custom_sources: Vec<UpstreamSourceSpec>,
}

impl Default for CapabilityUpdateConfig {
    fn default() -> Self {
        Self {
            auto_check_enabled: true,
            auto_update_managed_skills: false,
            auto_update_plugins: false,
            check_interval_hours: default_check_interval_hours(),
            disabled_builtin_source_ids: Vec::new(),
            custom_sources: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QioqioSkillSourceSidecar {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    pub raw_url: String,
    #[serde(default)]
    pub installed_version: String,
    #[serde(default)]
    pub installed_content_hash: String,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityUpdateItem {
    pub target_kind: String,
    pub target_id: String,
    pub name: String,
    pub read_only: bool,
    pub managed_by_qioqio: bool,
    pub provenance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub local_version: String,
    pub local_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_hash: Option<String>,
    /// `"up_to_date"` | `"update_available"` | `"untracked"` | `"builtin_managed"` | `"error"` | `"unchecked"`
    pub status: String,
    pub checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CapabilityUpdatesSnapshot {
    pub config: CapabilityUpdateConfig,
    pub sources: Vec<UpstreamSourceSpec>,
    pub items: Vec<CapabilityUpdateItem>,
    pub last_checked_at: u64,
    pub checking: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyCapabilityUpdateResult {
    pub ok: bool,
    pub target_kind: String,
    pub target_id: String,
    pub installed_as_qioqio_copy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_outcome: Option<PluginUpdateOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindSkillUpstreamInput {
    pub skill_id: Option<String>,
    pub slug: Option<String>,
    pub repo: Option<String>,
    pub skill_path: Option<String>,
    pub branch: Option<String>,
    pub raw_url: Option<String>,
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RegistryIndexDoc {
    skills: Vec<RegistrySkillEntry>,
    plugins: Vec<PluginManifest>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RegistrySkillEntry {
    slug: String,
    name: Option<String>,
    version: Option<String>,
    raw_url: String,
    homepage: Option<String>,
    sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PersistedUpdateState {
    last_checked_at: u64,
    items: Vec<CapabilityUpdateItem>,
}

#[derive(Debug, Clone)]
struct ResolvedUpstream {
    provenance: String,
    source_id: Option<String>,
    source_label: Option<String>,
    repo: Option<String>,
    skill_path: Option<String>,
    branch: Option<String>,
    upstream_url: Option<String>,
    raw_url: Option<String>,
    registry_url: Option<String>,
}

impl ResolvedUpstream {
    fn untracked() -> Self {
        Self {
            provenance: "untracked".into(),
            source_id: None,
            source_label: None,
            repo: None,
            skill_path: None,
            branch: None,
            upstream_url: None,
            raw_url: None,
            registry_url: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct SkillLockEntry {
    source: Option<String>,
    source_url: Option<String>,
    skill_path: Option<String>,
    plugin_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillLockFile {
    #[serde(default)]
    skills: BTreeMap<String, RawSkillLockEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSkillLockEntry {
    source: Option<String>,
    source_url: Option<String>,
    skill_path: Option<String>,
    plugin_name: Option<String>,
}

/// 官方预置可信 Skill 仓库目录（静态元信息，可启用/禁用，不自动联网写入外部目录）。
#[must_use]
pub fn builtin_upstream_sources() -> Vec<UpstreamSourceSpec> {
    fn known(slugs: &[&str], prefix: &str) -> Vec<KnownSkillMapping> {
        slugs
            .iter()
            .map(|slug| KnownSkillMapping {
                slug: (*slug).to_string(),
                skill_path: if prefix.is_empty() {
                    format!("{slug}/SKILL.md")
                } else {
                    format!("{prefix}/{slug}/SKILL.md")
                },
                description: None,
            })
            .collect()
    }

    vec![
        UpstreamSourceSpec {
            id: "official-anthropics-skills".into(),
            name: "Anthropic Official Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/anthropics/skills".into(),
            repo: Some("anthropics/skills".into()),
            branch: "main".into(),
            skills_prefix: Some("skills".into()),
            known_skills: known(
                &[
                    "frontend-design",
                    "mcp-builder",
                    "skill-creator",
                    "webapp-testing",
                    "pdf",
                    "docx",
                    "xlsx",
                    "pptx",
                    "doc-coauthoring",
                    "canvas-design",
                    "algorithmic-art",
                    "brand-guidelines",
                    "internal-comms",
                    "slack-gif-creator",
                    "theme-factory",
                ],
                "skills",
            ),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "Anthropic 官方 Agent Skills 仓库（含文档、前端与 MCP 构建技能）".into(),
        },
        UpstreamSourceSpec {
            id: "official-vercel-skills".into(),
            name: "Vercel Skills CLI Catalog".into(),
            kind: "github_repo".into(),
            url: "https://github.com/vercel-labs/skills".into(),
            repo: Some("vercel-labs/skills".into()),
            branch: "main".into(),
            skills_prefix: Some("skills".into()),
            known_skills: known(&["find-skills"], "skills"),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "Vercel Labs 开放 Skill 生态工具与 find-skills".into(),
        },
        UpstreamSourceSpec {
            id: "official-vercel-agent-skills".into(),
            name: "Vercel Agent Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/vercel-labs/agent-skills".into(),
            repo: Some("vercel-labs/agent-skills".into()),
            branch: "main".into(),
            skills_prefix: Some("skills".into()),
            known_skills: known(
                &[
                    "vercel-react-best-practices",
                    "web-design-guidelines",
                    "vercel-composition-patterns",
                ],
                "skills",
            ),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "Vercel Web / React 工程最佳实践 Skill 集合".into(),
        },
        UpstreamSourceSpec {
            id: "official-openai-skills".into(),
            name: "OpenAI Codex Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/openai/skills".into(),
            repo: Some("openai/skills".into()),
            branch: "main".into(),
            skills_prefix: Some("skills/.curated".into()),
            known_skills: Vec::new(),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "OpenAI Codex 官方精选 Skills 仓库".into(),
        },
        UpstreamSourceSpec {
            id: "official-mattpocock-skills".into(),
            name: "Matt Pocock Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/mattpocock/skills".into(),
            repo: Some("mattpocock/skills".into()),
            branch: "main".into(),
            skills_prefix: Some(String::new()),
            known_skills: known(
                &[
                    "grill-me",
                    "grilling",
                    "tdd",
                    "to-spec",
                    "to-tickets",
                    "diagnosing-bugs",
                    "code-review",
                    "codebase-design",
                    "design-an-interface",
                    "domain-modeling",
                    "implement",
                    "improve-codebase-architecture",
                    "prototype",
                    "research",
                    "resolving-merge-conflicts",
                    "triage",
                    "wayfinder",
                    "writing-great-skills",
                    "handoff",
                    "claude-handoff",
                    "ask-matt",
                    "batch-grill-me",
                    "grill-with-docs",
                    "loop-me",
                    "teach",
                ],
                "",
            ),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "开发设计、TDD、架构演进与需求梳理常用 Skill 合集".into(),
        },
        UpstreamSourceSpec {
            id: "official-impeccable".into(),
            name: "Impeccable UI Design".into(),
            kind: "github_repo".into(),
            url: "https://github.com/pbakaus/impeccable".into(),
            repo: Some("pbakaus/impeccable".into()),
            branch: "main".into(),
            skills_prefix: Some("source/skills".into()),
            known_skills: known(&["impeccable"], "source/skills"),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "前端界面设计与审校 Skill".into(),
        },
        UpstreamSourceSpec {
            id: "official-assistant-ui".into(),
            name: "Assistant UI Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/assistant-ui/skills".into(),
            repo: Some("assistant-ui/skills".into()),
            branch: "main".into(),
            skills_prefix: Some("assistant-ui/skills".into()),
            known_skills: known(
                &[
                    "assistant-ui",
                    "primitives",
                    "runtime",
                    "setup",
                    "streaming",
                    "thread-list",
                    "tools",
                    "update",
                ],
                "assistant-ui/skills",
            ),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "assistant-ui 组件、运行时与流式界面开发技能包".into(),
        },
        UpstreamSourceSpec {
            id: "official-shadcn-skills".into(),
            name: "shadcn/ui Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/shadcn-ui/ui".into(),
            repo: Some("shadcn-ui/ui".into()),
            branch: "main".into(),
            skills_prefix: Some("skills".into()),
            known_skills: known(&["shadcn"], "skills"),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "shadcn/ui 组件与主题规范 Skill".into(),
        },
        UpstreamSourceSpec {
            id: "official-gstack".into(),
            name: "gstack Workflow Skills".into(),
            kind: "github_repo".into(),
            url: "https://github.com/garrytan/gstack".into(),
            repo: Some("garrytan/gstack".into()),
            branch: "main".into(),
            skills_prefix: Some(".agents/skills".into()),
            known_skills: Vec::new(),
            builtin: true,
            trusted: true,
            enabled: true,
            description: "gstack 工程与产品工作流 Skill 集合".into(),
        },
    ]
}

#[derive(Debug, Default)]
struct ServiceInner {
    config: CapabilityUpdateConfig,
    state: PersistedUpdateState,
}

/// 负责维护上游源配置、本地溯源映射与联网版本检查状态。
pub struct CapabilityUpdateService {
    config_path: Option<PathBuf>,
    state_path: Option<PathBuf>,
    qioqio_skills_dir: PathBuf,
    home_override: Option<PathBuf>,
    allow_local_http_for_test: bool,
    checking: AtomicBool,
    inner: Mutex<ServiceInner>,
}

impl CapabilityUpdateService {
    #[must_use]
    pub fn load_or_init(
        config_path: Option<PathBuf>,
        state_path: Option<PathBuf>,
        qioqio_skills_dir: PathBuf,
        home_override: Option<PathBuf>,
    ) -> Arc<Self> {
        let mut config = config_path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<CapabilityUpdateConfig>(&raw).ok())
            .unwrap_or_default();
        config.check_interval_hours = config.check_interval_hours.clamp(1, 168);

        let state = state_path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<PersistedUpdateState>(&raw).ok())
            .unwrap_or_default();

        Arc::new(Self {
            config_path,
            state_path,
            qioqio_skills_dir,
            home_override,
            allow_local_http_for_test: false,
            checking: AtomicBool::new(false),
            inner: Mutex::new(ServiceInner { config, state }),
        })
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn for_test(
        config_path: Option<PathBuf>,
        state_path: Option<PathBuf>,
        qioqio_skills_dir: PathBuf,
        home_override: Option<PathBuf>,
    ) -> Arc<Self> {
        let svc = Self::load_or_init(config_path, state_path, qioqio_skills_dir, home_override);
        let mut cloned = svc.inner.lock().unwrap().config.clone();
        cloned.check_interval_hours = cloned.check_interval_hours.clamp(1, 168);
        Arc::new(Self {
            config_path: svc.config_path.clone(),
            state_path: svc.state_path.clone(),
            qioqio_skills_dir: svc.qioqio_skills_dir.clone(),
            home_override: svc.home_override.clone(),
            allow_local_http_for_test: true,
            checking: AtomicBool::new(false),
            inner: Mutex::new(ServiceInner {
                config: cloned,
                state: PersistedUpdateState::default(),
            }),
        })
    }

    fn resolve_home_dir(&self) -> Option<PathBuf> {
        if let Some(h) = &self.home_override {
            return Some(h.clone());
        }
        if let Ok(ov) = std::env::var("QIOQIO_CAPABILITIES_HOME")
            && !ov.trim().is_empty()
        {
            return Some(PathBuf::from(ov));
        }
        std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
    }

    #[must_use]
    pub fn config_snapshot(&self) -> CapabilityUpdateConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    #[must_use]
    pub fn last_checked_at(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            .last_checked_at
    }

    #[must_use]
    pub fn snapshot(
        &self,
        cap_snap: &CapabilitySnapshot,
        plugins: &[qioqio_contract::PluginRecord],
    ) -> CapabilityUpdatesSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = guard.config.clone();
        let sources = merged_sources(&config);
        let prev_by_key: BTreeMap<(String, String), &CapabilityUpdateItem> = guard
            .state
            .items
            .iter()
            .map(|it| ((it.target_kind.clone(), it.target_id.clone()), it))
            .collect();
        let home = self.resolve_home_dir();
        let skill_lock = load_skill_lock(home.as_deref());
        let mut items = Vec::new();

        for skill in &cap_snap.skills {
            if skill.file_path.starts_with("plugin://") {
                continue;
            }
            let prev = prev_by_key.get(&("skill".to_string(), skill.id.clone())).copied();
            items.push(build_skill_update_item(
                skill,
                &sources,
                &skill_lock,
                prev,
                self.allow_local_http_for_test,
            ));
        }

        for plugin in plugins {
            let prev = prev_by_key
                .get(&("plugin".to_string(), plugin.manifest.plugin_id.clone()))
                .copied();
            items.push(build_plugin_update_item(
                plugin,
                &sources,
                prev,
                self.allow_local_http_for_test,
            ));
        }

        CapabilityUpdatesSnapshot {
            config,
            sources,
            items,
            last_checked_at: guard.state.last_checked_at,
            checking: self.checking.load(Ordering::SeqCst),
        }
    }

    /// 更新自动检查/自动更新配置与禁用的内置源。
    ///
    /// # Errors
    /// 配置持久化写盘失败。
    pub fn update_config(
        &self,
        mut next: CapabilityUpdateConfig,
    ) -> Result<CapabilityUpdateConfig, String> {
        next.check_interval_hours = next.check_interval_hours.clamp(1, 168);
        let mut custom_valid = Vec::new();
        for src in next.custom_sources {
            custom_valid.push(normalize_custom_source(src, self.allow_local_http_for_test)?);
        }
        next.custom_sources = custom_valid;
        next.disabled_builtin_source_ids
            .sort();
        next.disabled_builtin_source_ids.dedup();

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config = next.clone();
        self.persist_config_locked(&guard.config)?;
        Ok(next)
    }

    /// 新增或更新自定义上游数据源。
    ///
    /// # Errors
    /// 源参数不合法（如非 HTTPS）或写盘失败。
    pub fn upsert_custom_source(
        &self,
        spec: UpstreamSourceSpec,
    ) -> Result<UpstreamSourceSpec, String> {
        let normalized = normalize_custom_source(spec, self.allow_local_http_for_test)?;
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard
            .config
            .custom_sources
            .iter_mut()
            .find(|s| s.id == normalized.id)
        {
            *existing = normalized.clone();
        } else {
            guard.config.custom_sources.push(normalized.clone());
        }
        self.persist_config_locked(&guard.config)?;
        Ok(normalized)
    }

    /// 删除自定义上游数据源。
    ///
    /// # Errors
    /// 目标为内置源、不存在或写盘失败。
    pub fn delete_custom_source(&self, id: &str) -> Result<(), String> {
        if builtin_upstream_sources().iter().any(|b| b.id == id) {
            return Err("builtin sources cannot be deleted; disable them instead".into());
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.config.custom_sources.len();
        guard.config.custom_sources.retain(|s| s.id != id);
        if guard.config.custom_sources.len() == before {
            return Err(format!("custom source '{id}' not found"));
        }
        self.persist_config_locked(&guard.config)
    }

    /// 为 QioQio 托管 Skill 绑定上游来源并写入 `.qioqio-source.json`。
    ///
    /// # Errors
    /// 目标不是 QioQio 托管目录内 Skill、URL 非 HTTPS、或写盘失败。
    pub fn bind_qioqio_skill_upstream(
        &self,
        input: BindSkillUpstreamInput,
        cap_snap: &CapabilitySnapshot,
        now_ms: u64,
    ) -> Result<QioqioSkillSourceSidecar, String> {
        let matched_skill = input
            .skill_id
            .as_deref()
            .and_then(|sid| cap_snap.skills.iter().find(|s| s.id == sid));
        if let Some(sk) = matched_skill
            && (sk.source != "qioqio" || sk.read_only || sk.file_path.starts_with("plugin://"))
        {
            return Err("only QioQio-managed directory skills can bind custom upstream".into());
        }

        let slug_raw = input
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                matched_skill
                    .and_then(|sk| sk.package_root.as_deref())
                    .and_then(|root| Path::new(root).file_name())
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .or_else(|| matched_skill.map(|sk| sk.normalized_name.clone()))
            .ok_or_else(|| "missing skill slug or skillId".to_string())?;
        let slug = sanitize_qioqio_slug(&slug_raw)?;

        let pkg_dir = self.qioqio_skills_dir.join(&slug);
        if !pkg_dir.is_dir() {
            return Err(format!("QioQio skill directory '{slug}' not found"));
        }
        let base_canon = fs::canonicalize(&self.qioqio_skills_dir)
            .map_err(|e| format!("canonicalize qioqio skills dir failed: {e}"))?;
        let pkg_canon = fs::canonicalize(&pkg_dir)
            .map_err(|e| format!("canonicalize skill dir failed: {e}"))?;
        if !pkg_canon.starts_with(&base_canon) {
            return Err("skill package directory escaped qioqio skills root".into());
        }

        let branch = input
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main")
            .to_string();

        let (repo, skill_path, raw_url) = if let Some(raw) = input
            .raw_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_fetch_url(raw, self.allow_local_http_for_test)?;
            (
                input
                    .repo
                    .as_deref()
                    .and_then(parse_github_owner_repo),
                input.skill_path.clone(),
                raw.to_string(),
            )
        } else {
            let repo_raw = input
                .repo
                .as_deref()
                .ok_or_else(|| "either rawUrl or repo is required".to_string())?;
            let repo = parse_github_owner_repo(repo_raw)
                .ok_or_else(|| format!("invalid GitHub repository '{repo_raw}'"))?;
            let rel_path = input
                .skill_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| p.trim_start_matches('/').to_string())
                .unwrap_or_else(|| format!("skills/{slug}/SKILL.md"));
            let raw = github_raw_url(&repo, &branch, &rel_path);
            (Some(repo), Some(rel_path), raw)
        };

        let sidecar = QioqioSkillSourceSidecar {
            source_id: input.source_id,
            repo,
            branch: Some(branch),
            skill_path,
            raw_url,
            installed_version: matched_skill.map_or_else(|| "local".into(), |s| s.version.clone()),
            installed_content_hash: matched_skill
                .map_or_else(String::new, |s| s.content_hash.clone()),
            updated_at: now_ms,
        };
        write_source_sidecar(&pkg_canon, &sidecar)?;
        Ok(sidecar)
    }

    /// 联网检查全量或指定目标的最新版本（使用当前代理路线与并发限流）。
    ///
    /// # Errors
    /// HTTP 客户端构建失败。
    pub async fn check_updates(
        &self,
        cap_snap: &CapabilitySnapshot,
        plugins: &[qioqio_contract::PluginRecord],
        upstream_route: &UpstreamRoute,
        target_filter: Option<(&str, &str)>,
        now_ms: u64,
    ) -> Result<CapabilityUpdatesSnapshot, String> {
        let client = build_http_client(upstream_route)?;
        let initial = self.snapshot(cap_snap, plugins);
        let sources = initial.sources.clone();

        self.checking.store(true, Ordering::SeqCst);
        let result = self
            .execute_check_pass(
                &client,
                &sources,
                initial.items,
                target_filter,
                now_ms,
            )
            .await;
        self.checking.store(false, Ordering::SeqCst);

        let updated_items = result;
        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.state.last_checked_at = now_ms;
            guard.state.items = updated_items;
            let _ = self.persist_state_locked(&guard.state);
        }
        Ok(self.snapshot(cap_snap, plugins))
    }

    async fn execute_check_pass(
        &self,
        client: &wreq::Client,
        sources: &[UpstreamSourceSpec],
        items: Vec<CapabilityUpdateItem>,
        target_filter: Option<(&str, &str)>,
        now_ms: u64,
    ) -> Vec<CapabilityUpdateItem> {
        // 先抓取启用的 https_registry / plugin_registry 索引（按 URL 去重缓存）
        let mut registry_urls: BTreeSet<String> = BTreeSet::new();
        for src in sources.iter().filter(|s| s.enabled && s.kind != "github_repo") {
            if validate_fetch_url(&src.url, self.allow_local_http_for_test).is_ok() {
                registry_urls.insert(src.url.clone());
            }
        }
        let mut registry_cache: BTreeMap<String, Result<RegistryIndexDoc, String>> =
            BTreeMap::new();
        for url in registry_urls {
            let fetched = fetch_registry_index(client, &url, self.allow_local_http_for_test).await;
            registry_cache.insert(url, fetched);
        }
        let registry_cache = Arc::new(registry_cache);
        let sources_arc = Arc::new(sources.to_vec());
        let sem = Arc::new(Semaphore::new(CHECK_CONCURRENCY));
        let allow_local = self.allow_local_http_for_test;

        let mut handles = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            let should_check = match target_filter {
                Some((kind, id)) => item.target_kind == kind && item.target_id == id,
                None => true,
            };
            if !should_check {
                handles.push(tokio::spawn(async move { (idx, item) }));
                continue;
            }
            let client = client.clone();
            let sem = Arc::clone(&sem);
            let reg_cache = Arc::clone(&registry_cache);
            let srcs = Arc::clone(&sources_arc);
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await;
                let checked = check_single_item(
                    &client,
                    &srcs,
                    &reg_cache,
                    item,
                    allow_local,
                    now_ms,
                )
                .await;
                (idx, checked)
            }));
        }

        let mut out: Vec<Option<CapabilityUpdateItem>> = vec![None; handles.len()];
        for h in handles {
            if let Ok((idx, item)) = h.await
                && idx < out.len()
            {
                out[idx] = Some(item);
            }
        }
        out.into_iter().flatten().collect()
    }

    /// 应用单个 Skill 或 Plugin 的上游更新（外部只读 Skill 将安装最新副本到 `<home>/skills/`）。
    ///
    /// # Errors
    /// 目标不存在、无可信更新地址、远端拉取或校验失败、或本地写盘失败。
    #[allow(clippy::too_many_arguments)]
    pub async fn apply_update(
        &self,
        target_kind: &str,
        target_id: &str,
        cap_snap: &CapabilitySnapshot,
        plugins: &PluginHost,
        extensions: &ExtensionStore,
        skill_runtime: &SkillRuntime,
        upstream_route: &UpstreamRoute,
        now_ms: u64,
    ) -> Result<ApplyCapabilityUpdateResult, String> {
        let plugin_list = plugins.list_plugins();
        let snap = self.snapshot(cap_snap, &plugin_list);
        let item = snap
            .items
            .into_iter()
            .find(|it| it.target_kind == target_kind && it.target_id == target_id)
            .ok_or_else(|| format!("target '{target_kind}:{target_id}' not found"))?;

        let client = build_http_client(upstream_route)?;
        match target_kind {
            "skill" => {
                let mut check_item = item.clone();
                if check_item.raw_url.is_none() {
                    let mut reg_cache = BTreeMap::new();
                    for src in snap.sources.iter().filter(|s| s.enabled && s.kind != "github_repo") {
                        if let Ok(doc) =
                            fetch_registry_index(&client, &src.url, self.allow_local_http_for_test).await
                        {
                            reg_cache.insert(src.url.clone(), Ok(doc));
                        }
                    }
                    check_item = check_single_item(
                        &client,
                        &snap.sources,
                        &reg_cache,
                        check_item,
                        self.allow_local_http_for_test,
                        now_ms,
                    )
                    .await;
                }

                let raw_url = check_item.raw_url.clone().ok_or_else(|| {
                    check_item
                        .error
                        .clone()
                        .unwrap_or_else(|| "skill has no traceable upstream URL".into())
                })?;

                let (body_bytes, effective_raw_url, effective_branch) = fetch_skill_markdown(
                    &client,
                    &raw_url,
                    check_item.upstream_repo.as_deref(),
                    check_item.branch.as_deref(),
                    check_item.upstream_path.as_deref(),
                    self.allow_local_http_for_test,
                )
                .await?;
                let markdown = String::from_utf8(body_bytes)
                    .map_err(|_| "upstream SKILL.md is not valid UTF-8".to_string())?;
                if markdown.trim().is_empty() {
                    return Err("upstream SKILL.md is empty".into());
                }

                let local_skill = cap_snap
                    .skills
                    .iter()
                    .find(|s| s.id == target_id)
                    .ok_or_else(|| format!("skill '{target_id}' not found in snapshot"))?;
                let slug = derive_qioqio_slug(local_skill)?;
                let has_frontmatter = markdown.trim_start_matches('\u{feff}').starts_with("---\n")
                    || markdown.trim_start_matches('\u{feff}').starts_with("---\r\n");

                let written_path = if has_frontmatter {
                    skill_runtime.write_raw_qioqio_skill(&slug, &markdown)?
                } else {
                    skill_runtime.create_or_update_qioqio_skill(QioqioSkillWriteInput {
                        slug: slug.clone(),
                        name: local_skill.name.clone(),
                        description: local_skill.description.clone(),
                        version: parse_skill_frontmatter(&markdown)
                            .version
                            .unwrap_or_else(|| local_skill.version.clone()),
                        body: markdown.clone(),
                        references: BTreeMap::new(),
                    })?
                };

                let installed_hash = sha256_hex(
                    fs::read(&written_path)
                        .unwrap_or_else(|_| markdown.as_bytes().to_vec())
                        .as_slice(),
                );
                let parsed_fm = parse_skill_frontmatter(&markdown);
                let pkg_dir = written_path
                    .parent()
                    .ok_or_else(|| "invalid written skill path".to_string())?;
                let sidecar = QioqioSkillSourceSidecar {
                    source_id: check_item.source_id.clone(),
                    repo: check_item.upstream_repo.clone(),
                    branch: effective_branch.or_else(|| check_item.branch.clone()),
                    skill_path: check_item.upstream_path.clone(),
                    raw_url: effective_raw_url,
                    installed_version: parsed_fm.version.unwrap_or_else(|| "upstream".into()),
                    installed_content_hash: installed_hash.clone(),
                    updated_at: now_ms,
                };
                write_source_sidecar(pkg_dir, &sidecar)?;

                self.mark_item_updated(
                    "skill",
                    target_id,
                    &installed_hash,
                    &sidecar.installed_version,
                    now_ms,
                );

                Ok(ApplyCapabilityUpdateResult {
                    ok: true,
                    target_kind: "skill".into(),
                    target_id: target_id.into(),
                    installed_as_qioqio_copy: local_skill.read_only || local_skill.source != "qioqio",
                    path: Some(written_path.display().to_string()),
                    plugin_outcome: None,
                    error: None,
                })
            }
            "plugin" => {
                let target_plugin = plugin_list
                    .iter()
                    .find(|p| p.manifest.plugin_id == target_id)
                    .ok_or_else(|| format!("plugin '{target_id}' not found"))?;
                if target_plugin.origin == PluginOrigin::BuiltinOfficial {
                    return Err("builtin official plugins are updated with QioQio releases".into());
                }
                let remote_manifest = resolve_remote_plugin_manifest(
                    &client,
                    target_plugin,
                    &snap.sources,
                    self.allow_local_http_for_test,
                )
                .await?;
                if remote_manifest.plugin_id != target_id {
                    return Err(format!(
                        "remote pluginId '{}' does not match '{}'",
                        remote_manifest.plugin_id, target_id
                    ));
                }
                let remote_ver = remote_manifest.version.clone();
                let outcome = plugins.update(
                    target_id,
                    remote_manifest,
                    None,
                    false,
                    extensions,
                    now_ms as f64 / 1000.0,
                )?;
                if outcome.updated {
                    self.mark_item_updated("plugin", target_id, &remote_ver, &remote_ver, now_ms);
                }
                Ok(ApplyCapabilityUpdateResult {
                    ok: outcome.updated,
                    target_kind: "plugin".into(),
                    target_id: target_id.into(),
                    installed_as_qioqio_copy: false,
                    path: None,
                    error: outcome.error.clone(),
                    plugin_outcome: Some(outcome),
                })
            }
            other => Err(format!("unsupported targetKind '{other}'")),
        }
    }

    fn mark_item_updated(
        &self,
        kind: &str,
        id: &str,
        new_hash: &str,
        new_version: &str,
        now_ms: u64,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(it) = guard
            .state
            .items
            .iter_mut()
            .find(|x| x.target_kind == kind && x.target_id == id)
        {
            it.local_hash = new_hash.to_string();
            it.local_version = new_version.to_string();
            it.remote_hash = Some(new_hash.to_string());
            it.remote_version = Some(new_version.to_string());
            it.status = "up_to_date".into();
            it.checked_at = now_ms;
            it.error = None;
        }
        let _ = self.persist_state_locked(&guard.state);
    }

    fn persist_config_locked(&self, cfg: &CapabilityUpdateConfig) -> Result<(), String> {
        let Some(path) = self.config_path.as_deref() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(cfg)
            .map_err(|e| format!("serialize capability sources config failed: {e}"))?;
        write_private_atomic(path, &bytes)
            .map_err(|e| format!("persist capability sources config failed: {e}"))
    }

    fn persist_state_locked(&self, st: &PersistedUpdateState) -> Result<(), String> {
        let Some(path) = self.state_path.as_deref() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(st)
            .map_err(|e| format!("serialize capability updates state failed: {e}"))?;
        write_private_atomic(path, &bytes)
            .map_err(|e| format!("persist capability updates state failed: {e}"))
    }
}

fn merged_sources(config: &CapabilityUpdateConfig) -> Vec<UpstreamSourceSpec> {
    let disabled: BTreeSet<&str> = config
        .disabled_builtin_source_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut out: Vec<UpstreamSourceSpec> = builtin_upstream_sources()
        .into_iter()
        .map(|mut src| {
            src.enabled = !disabled.contains(src.id.as_str());
            src
        })
        .collect();
    out.extend(config.custom_sources.iter().cloned());
    out
}

fn normalize_custom_source(
    mut src: UpstreamSourceSpec,
    allow_local_http: bool,
) -> Result<UpstreamSourceSpec, String> {
    src.builtin = false;
    let name = src.name.trim().to_string();
    if name.is_empty() {
        return Err("source name must not be empty".into());
    }
    src.name = name;
    if src.branch.trim().is_empty() {
        src.branch = "main".into();
    } else {
        src.branch = src.branch.trim().to_string();
    }

    match src.kind.trim() {
        "github_repo" => {
            let repo = src
                .repo
                .as_deref()
                .and_then(parse_github_owner_repo)
                .or_else(|| parse_github_owner_repo(&src.url))
                .ok_or_else(|| "GitHub source requires valid owner/repo or GitHub URL".to_string())?;
            src.kind = "github_repo".into();
            src.repo = Some(repo.clone());
            if src.url.trim().is_empty() {
                src.url = format!("https://github.com/{repo}");
            } else {
                validate_fetch_url(&src.url, allow_local_http)?;
            }
            if src.id.trim().is_empty() {
                src.id = format!("custom-gh-{}", normalize_skill_name(&repo));
            }
        }
        "https_registry" | "plugin_registry" => {
            let kind = src.kind.trim().to_string();
            validate_fetch_url(&src.url, allow_local_http)?;
            src.kind = kind;
            src.repo = None;
            if src.id.trim().is_empty() {
                src.id = format!("custom-reg-{}", &sha256_hex(src.url.as_bytes())[..8]);
            }
        }
        other => {
            return Err(format!(
                "unsupported source kind '{other}'; expected github_repo, https_registry, or plugin_registry"
            ));
        }
    }
    Ok(src)
}

fn validate_fetch_url(raw: &str, allow_local_http: bool) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") && trimmed.len() > "https://".len() {
        return Ok(());
    }
    if allow_local_http
        && (trimmed.starts_with("http://127.0.0.1") || trimmed.starts_with("http://localhost"))
    {
        return Ok(());
    }
    Err(format!("upstream URL must use https:// (got '{trimmed}')"))
}

fn load_skill_lock(home_dir: Option<&Path>) -> BTreeMap<String, SkillLockEntry> {
    let mut out = BTreeMap::new();
    let Some(home) = home_dir else {
        return out;
    };
    let lock_path = home.join(".agents").join(".skill-lock.json");
    let Ok(raw) = fs::read_to_string(lock_path) else {
        return out;
    };
    let Ok(parsed) = serde_json::from_str::<SkillLockFile>(&raw) else {
        return out;
    };
    for (k, v) in parsed.skills {
        out.insert(
            normalize_skill_name(&k),
            SkillLockEntry {
                source: v.source,
                source_url: v.source_url,
                skill_path: v.skill_path,
                plugin_name: v.plugin_name,
            },
        );
    }
    out
}

fn build_skill_update_item(
    skill: &DiscoveredSkillRecord,
    sources: &[UpstreamSourceSpec],
    skill_lock: &BTreeMap<String, SkillLockEntry>,
    prev: Option<&CapabilityUpdateItem>,
    allow_local_http: bool,
) -> CapabilityUpdateItem {
    let resolved = resolve_skill_upstream(skill, sources, skill_lock, allow_local_http);
    let managed_by_qioqio = skill.source == "qioqio" && !skill.read_only;

    let effective_raw = resolved.raw_url.clone().or_else(|| resolved.registry_url.clone());

    // 仅当本地版本/内容仍一致且上游归属一致才沿用上次缓存状态（兼容 registry 解析出的具体 rawUrl 与 main->master 回退）
    let same_hash_and_source = prev.is_some_and(|p| {
        let branch_fallback_match =
            resolved.branch.as_deref() == Some("main") && p.branch.as_deref() == Some("master");
        let raw_match = match (&resolved.raw_url, &resolved.registry_url) {
            (Some(exp_raw), _) => p.raw_url.as_deref() == Some(exp_raw.as_str()) || branch_fallback_match,
            (None, Some(_)) => p.source_id == resolved.source_id,
            (None, None) => p.raw_url.is_none(),
        };
        p.local_hash == skill.content_hash
            && p.provenance == resolved.provenance
            && p.source_id == resolved.source_id
            && raw_match
    });

    let (status, remote_version, remote_hash, checked_at, error, cached_raw, cached_upstream, cached_branch) =
        if resolved.provenance == "untracked" {
            ("untracked".into(), None, None, 0, None, None, None, None)
        } else if same_hash_and_source {
            let p = prev.unwrap();
            (
                p.status.clone(),
                p.remote_version.clone(),
                p.remote_hash.clone(),
                p.checked_at,
                p.error.clone(),
                p.raw_url.clone(),
                p.upstream_url.clone(),
                p.branch.clone(),
            )
        } else {
            ("unchecked".into(), None, None, 0, None, None, None, None)
        };

    CapabilityUpdateItem {
        target_kind: "skill".into(),
        target_id: skill.id.clone(),
        name: skill.name.clone(),
        read_only: skill.read_only,
        managed_by_qioqio,
        provenance: resolved.provenance,
        source_id: resolved.source_id,
        source_label: resolved.source_label,
        upstream_repo: resolved.repo,
        upstream_path: resolved.skill_path,
        upstream_url: cached_upstream.or(resolved.upstream_url),
        raw_url: cached_raw.or(effective_raw),
        branch: cached_branch.or(resolved.branch),
        local_version: skill.version.clone(),
        local_hash: skill.content_hash.clone(),
        remote_version,
        remote_hash,
        status,
        checked_at,
        error,
    }
}

fn build_plugin_update_item(
    plugin: &qioqio_contract::PluginRecord,
    sources: &[UpstreamSourceSpec],
    prev: Option<&CapabilityUpdateItem>,
    allow_local_http: bool,
) -> CapabilityUpdateItem {
    let is_builtin = plugin.origin == PluginOrigin::BuiltinOfficial;
    let reg_source = sources
        .iter()
        .find(|s| s.enabled && s.kind == "plugin_registry");
    let has_manifest_url = plugin
        .manifest
        .update_url
        .as_deref()
        .is_some_and(|u| validate_fetch_url(u, allow_local_http).is_ok());

    let (provenance, raw_url, upstream_url, source_id, source_label, default_status) =
        if is_builtin {
            (
                "builtin".to_string(),
                None,
                None,
                Some("qioqio-builtin".to_string()),
                Some("QioQio 官方内置".to_string()),
                "builtin_managed".to_string(),
            )
        } else if has_manifest_url {
            let url = plugin.manifest.update_url.clone();
            (
                "plugin_manifest".to_string(),
                url.clone(),
                plugin.manifest.homepage.clone().or(url),
                None,
                Some("Manifest updateUrl".to_string()),
                "unchecked".to_string(),
            )
        } else if let Some(src) = reg_source {
            (
                "curated_catalog".to_string(),
                Some(src.url.clone()),
                Some(src.url.clone()),
                Some(src.id.clone()),
                Some(src.name.clone()),
                "unchecked".to_string(),
            )
        } else {
            ("untracked".to_string(), None, None, None, None, "untracked".to_string())
        };

    let reuse = prev.is_some_and(|p| {
        p.local_version == plugin.manifest.version && p.raw_url == raw_url && default_status != "builtin_managed"
    });
    let (status, remote_version, remote_hash, checked_at, error) = if default_status == "builtin_managed"
        || default_status == "untracked"
    {
        (default_status, None, None, 0, None)
    } else if reuse {
        let p = prev.unwrap();
        (
            p.status.clone(),
            p.remote_version.clone(),
            p.remote_hash.clone(),
            p.checked_at,
            p.error.clone(),
        )
    } else {
        (default_status, None, None, 0, None)
    };

    CapabilityUpdateItem {
        target_kind: "plugin".into(),
        target_id: plugin.manifest.plugin_id.clone(),
        name: plugin.manifest.name.clone(),
        read_only: is_builtin,
        managed_by_qioqio: !is_builtin,
        provenance,
        source_id,
        source_label,
        upstream_repo: None,
        upstream_path: None,
        upstream_url,
        raw_url,
        branch: None,
        local_version: plugin.manifest.version.clone(),
        local_hash: plugin.manifest.version.clone(),
        remote_version,
        remote_hash,
        status,
        checked_at,
        error,
    }
}

fn resolve_skill_upstream(
    skill: &DiscoveredSkillRecord,
    sources: &[UpstreamSourceSpec],
    skill_lock: &BTreeMap<String, SkillLockEntry>,
    allow_local_http: bool,
) -> ResolvedUpstream {
    // 1. QioQio sidecar `.qioqio-source.json`
    if let Some(pkg_root) = skill.package_root.as_deref()
        && let Ok(raw) = fs::read_to_string(Path::new(pkg_root).join(".qioqio-source.json"))
        && let Ok(sidecar) = serde_json::from_str::<QioqioSkillSourceSidecar>(&raw)
        && validate_fetch_url(&sidecar.raw_url, allow_local_http).is_ok()
    {
        let matched_src = sidecar
            .source_id
            .as_deref()
            .and_then(|sid| sources.iter().find(|s| s.id == sid));
        return ResolvedUpstream {
            provenance: "qioqio_source".into(),
            source_id: sidecar.source_id.clone(),
            source_label: matched_src
                .map(|s| s.name.clone())
                .or_else(|| sidecar.repo.clone()),
            repo: sidecar.repo.clone(),
            skill_path: sidecar.skill_path,
            branch: sidecar.branch,
            upstream_url: sidecar
                .repo
                .as_ref()
                .map(|r| format!("https://github.com/{r}"))
                .or_else(|| Some(sidecar.raw_url.clone())),
            raw_url: Some(sidecar.raw_url),
            registry_url: None,
        };
    }

    let slug = skill_dir_slug(skill);

    // 2. SKILL.md frontmatter
    let fm = parse_skill_frontmatter(&skill.content);
    if let Some(raw) = fm
        .update_url
        .as_deref()
        .filter(|u| validate_fetch_url(u, allow_local_http).is_ok())
    {
        let repo = fm
            .repository
            .as_deref()
            .or(fm.source.as_deref())
            .or(fm.upstream.as_deref())
            .and_then(parse_github_owner_repo);
        return ResolvedUpstream {
            provenance: "frontmatter".into(),
            source_id: None,
            source_label: repo.clone().or_else(|| Some("Frontmatter URL".into())),
            repo,
            skill_path: None,
            branch: Some("main".into()),
            upstream_url: Some(raw.to_string()),
            raw_url: Some(raw.to_string()),
            registry_url: None,
        };
    }
    if let Some(repo) = fm
        .upstream
        .as_deref()
        .or(fm.repository.as_deref())
        .or(fm.source.as_deref())
        .and_then(parse_github_owner_repo)
    {
        let matched_src = sources.iter().find(|s| s.repo.as_deref() == Some(repo.as_str()));
        let rel_path = matched_src
            .and_then(|s| skill_path_in_source(s, &slug, &skill.normalized_name))
            .unwrap_or_else(|| format!("skills/{slug}/SKILL.md"));
        let branch = matched_src.map_or_else(|| "main".to_string(), |s| s.branch.clone());
        return ResolvedUpstream {
            provenance: "frontmatter".into(),
            source_id: matched_src.map(|s| s.id.clone()),
            source_label: Some(matched_src.map_or_else(|| repo.clone(), |s| s.name.clone())),
            raw_url: Some(github_raw_url(&repo, &branch, &rel_path)),
            upstream_url: Some(format!("https://github.com/{repo}")),
            repo: Some(repo),
            skill_path: Some(rel_path),
            branch: Some(branch),
            registry_url: None,
        };
    }

    // 3. ~/.agents/.skill-lock.json
    let lock_match = skill_lock
        .get(&normalize_skill_name(&slug))
        .or_else(|| skill_lock.get(&skill.normalized_name));
    if let Some(lock) = lock_match
        && let Some(repo) = lock
            .source
            .as_deref()
            .and_then(parse_github_owner_repo)
            .or_else(|| lock.source_url.as_deref().and_then(parse_github_owner_repo))
    {
        let matched_src = sources
            .iter()
            .find(|s| s.repo.as_deref() == Some(repo.as_str()) && s.enabled);
        let rel_path = lock
            .skill_path
            .as_deref()
            .map(|p| p.trim_start_matches('/').to_string())
            .filter(|p| !p.is_empty())
            .or_else(|| matched_src.and_then(|s| skill_path_in_source(s, &slug, &skill.normalized_name)))
            .unwrap_or_else(|| format!("skills/{slug}/SKILL.md"));
        let branch = matched_src.map_or_else(|| "main".to_string(), |s| s.branch.clone());
        let label = matched_src
            .map(|s| s.name.clone())
            .or_else(|| lock.plugin_name.clone())
            .unwrap_or_else(|| repo.clone());
        return ResolvedUpstream {
            provenance: "skill_lock".into(),
            source_id: matched_src.map(|s| s.id.clone()),
            source_label: Some(label),
            raw_url: Some(github_raw_url(&repo, &branch, &rel_path)),
            upstream_url: Some(format!("https://github.com/{repo}")),
            repo: Some(repo),
            skill_path: Some(rel_path),
            branch: Some(branch),
            registry_url: None,
        };
    }

    // 4. Local git checkout remote origin (via canonical_path)
    if let Some((repo, rel_path)) = discover_git_remote_for_skill(Path::new(&skill.canonical_path)) {
        let matched_src = sources.iter().find(|s| s.repo.as_deref() == Some(repo.as_str()));
        let branch = matched_src.map_or_else(|| "main".to_string(), |s| s.branch.clone());
        return ResolvedUpstream {
            provenance: "git_remote".into(),
            source_id: matched_src.map(|s| s.id.clone()),
            source_label: Some(matched_src.map_or_else(|| repo.clone(), |s| s.name.clone())),
            raw_url: Some(github_raw_url(&repo, &branch, &rel_path)),
            upstream_url: Some(format!("https://github.com/{repo}")),
            repo: Some(repo),
            skill_path: Some(rel_path),
            branch: Some(branch),
            registry_url: None,
        };
    }

    // 5. Curated builtin or custom github_repo sources (`known_skills` exact match)
    for src in sources.iter().filter(|s| s.enabled && s.kind == "github_repo") {
        if let Some(repo) = src.repo.as_deref()
            && let Some(known) = src.known_skills.iter().find(|k| {
                let k_norm = normalize_skill_name(&k.slug);
                k_norm == normalize_skill_name(&slug) || k_norm == skill.normalized_name
            })
        {
            return ResolvedUpstream {
                provenance: "curated_catalog".into(),
                source_id: Some(src.id.clone()),
                source_label: Some(src.name.clone()),
                raw_url: Some(github_raw_url(repo, &src.branch, &known.skill_path)),
                upstream_url: Some(src.url.clone()),
                repo: Some(repo.to_string()),
                skill_path: Some(known.skill_path.clone()),
                branch: Some(src.branch.clone()),
                registry_url: None,
            };
        }
    }

    // 6. Custom https_registry fallback (checked at runtime during `check_updates`)
    if let Some(reg) = sources
        .iter()
        .find(|s| s.enabled && s.kind == "https_registry")
    {
        return ResolvedUpstream {
            provenance: "curated_catalog".into(),
            source_id: Some(reg.id.clone()),
            source_label: Some(reg.name.clone()),
            repo: None,
            skill_path: None,
            branch: None,
            upstream_url: Some(reg.url.clone()),
            raw_url: None,
            registry_url: Some(reg.url.clone()),
        };
    }

    ResolvedUpstream::untracked()
}

fn skill_dir_slug(skill: &DiscoveredSkillRecord) -> String {
    if let Some(root) = skill.package_root.as_deref()
        && let Some(name) = Path::new(root).file_name().and_then(|s| s.to_str())
        && !name.is_empty()
    {
        return name.to_string();
    }
    skill.normalized_name.clone()
}

fn skill_path_in_source(src: &UpstreamSourceSpec, slug: &str, norm_name: &str) -> Option<String> {
    if let Some(known) = src.known_skills.iter().find(|k| {
        let kn = normalize_skill_name(&k.slug);
        kn == normalize_skill_name(slug) || kn == norm_name
    }) {
        return Some(known.skill_path.clone());
    }
    src.skills_prefix.as_deref().map(|prefix| {
        if prefix.is_empty() {
            format!("{slug}/SKILL.md")
        } else {
            format!("{prefix}/{slug}/SKILL.md")
        }
    })
}

fn derive_qioqio_slug(skill: &DiscoveredSkillRecord) -> Result<String, String> {
    let raw = skill_dir_slug(skill);
    let lowered: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = lowered.trim_matches('-').to_string();
    sanitize_qioqio_slug(if trimmed.is_empty() {
        &skill.normalized_name
    } else {
        &trimmed
    })
}

fn write_source_sidecar(pkg_dir: &Path, sidecar: &QioqioSkillSourceSidecar) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(sidecar)
        .map_err(|e| format!("serialize source sidecar failed: {e}"))?;
    write_private_atomic(&pkg_dir.join(".qioqio-source.json"), &bytes)
        .map_err(|e| format!("write source sidecar failed: {e}"))
}

pub(crate) fn parse_github_owner_repo(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches('/');
    let rest = s
        .strip_prefix("https://github.com/")
        .or_else(|| s.strip_prefix("http://github.com/"))
        .or_else(|| s.strip_prefix("git@github.com:"))
        .or_else(|| s.strip_prefix("ssh://git@github.com/"))
        .unwrap_or(s);
    let clean = rest.strip_suffix(".git").unwrap_or(rest);
    let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[0];
    let repo = parts[1];
    let valid_part = |p: &str| {
        !p.is_empty()
            && !p.contains('.')
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let valid_repo = !repo.is_empty()
        && repo != ".."
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    if valid_part(owner) && valid_repo {
        Some(format!("{owner}/{repo}"))
    } else {
        None
    }
}

fn github_raw_url(repo: &str, branch: &str, rel_path: &str) -> String {
    let clean_path = rel_path.trim_start_matches('/');
    format!("https://raw.githubusercontent.com/{repo}/{branch}/{clean_path}")
}

fn discover_git_remote_for_skill(canonical_skill_file: &Path) -> Option<(String, String)> {
    let mut cursor = canonical_skill_file.parent();
    for _ in 0..8 {
        let dir = cursor?;
        let git_config = dir.join(".git").join("config");
        if git_config.is_file()
            && let Ok(cfg_text) = fs::read_to_string(&git_config)
            && let Some(repo) = extract_origin_github_repo(&cfg_text)
            && let Ok(rel) = canonical_skill_file.strip_prefix(dir)
        {
            let rel_str = rel.display().to_string().replace('\\', "/");
            if !rel_str.is_empty() {
                return Some((repo, rel_str));
            }
        }
        cursor = dir.parent();
    }
    None
}

fn extract_origin_github_repo(git_config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in git_config.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_origin = t.eq_ignore_ascii_case("[remote \"origin\"]");
            continue;
        }
        if in_origin
            && let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
            && let Some(repo) = parse_github_owner_repo(v.trim())
        {
            return Some(repo);
        }
    }
    None
}

fn build_http_client(route: &UpstreamRoute) -> Result<wreq::Client, String> {
    let builder = wreq::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15));

    let builder = match route {
        UpstreamRoute::Direct => builder,
        UpstreamRoute::Http { host, port } => {
            let formatted = if host.contains(':') && !host.starts_with('[') {
                format!("http://[{host}]:{port}")
            } else {
                format!("http://{host}:{port}")
            };
            let proxy = wreq::Proxy::all(&formatted)
                .map_err(|e| format!("invalid upstream HTTP proxy '{formatted}': {e}"))?;
            builder.proxy(proxy)
        }
        UpstreamRoute::Socks5 { host, port, .. } => {
            let formatted = if host.contains(':') && !host.starts_with('[') {
                format!("socks5h://[{host}]:{port}")
            } else {
                format!("socks5h://{host}:{port}")
            };
            if let Ok(proxy) = wreq::Proxy::all(&formatted) {
                builder.proxy(proxy)
            } else {
                builder
            }
        }
    };

    builder
        .build()
        .map_err(|e| format!("build capability updates HTTP client failed: {e}"))
}

async fn fetch_bounded_bytes(
    client: &wreq::Client,
    url: &str,
    max_bytes: usize,
    allow_local_http: bool,
) -> Result<Vec<u8>, (Option<u16>, String)> {
    validate_fetch_url(url, allow_local_http).map_err(|e| (None, e))?;
    let resp = client
        .get(url)
        .header("User-Agent", format!("QioQio/{}", crate::VERSION))
        .send()
        .await
        .map_err(|e| (None, format!("request failed: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err((Some(status), format!("HTTP {status}")));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| (Some(status), format!("read body failed: {e}")))?;
    if bytes.len() > max_bytes {
        return Err((
            Some(status),
            format!("response exceeded max allowed size ({max_bytes} bytes)"),
        ));
    }
    Ok(bytes.to_vec())
}

async fn fetch_registry_index(
    client: &wreq::Client,
    url: &str,
    allow_local_http: bool,
) -> Result<RegistryIndexDoc, String> {
    let bytes = fetch_bounded_bytes(client, url, MAX_REGISTRY_BYTES, allow_local_http)
        .await
        .map_err(|(_, msg)| msg)?;
    serde_json::from_slice::<RegistryIndexDoc>(&bytes)
        .map_err(|e| format!("invalid registry JSON from '{url}': {e}"))
}

async fn fetch_skill_markdown(
    client: &wreq::Client,
    raw_url: &str,
    repo: Option<&str>,
    branch: Option<&str>,
    rel_path: Option<&str>,
    allow_local_http: bool,
) -> Result<(Vec<u8>, String, Option<String>), String> {
    match fetch_bounded_bytes(client, raw_url, MAX_SKILL_BYTES, allow_local_http).await {
        Ok(bytes) => Ok((bytes, raw_url.to_string(), branch.map(str::to_string))),
        Err((Some(404), _))
            if branch == Some("main") && repo.is_some() && rel_path.is_some() =>
        {
            let fallback_url = github_raw_url(repo.unwrap(), "master", rel_path.unwrap());
            let bytes =
                fetch_bounded_bytes(client, &fallback_url, MAX_SKILL_BYTES, allow_local_http)
                    .await
                    .map_err(|(_, msg)| msg)?;
            Ok((bytes, fallback_url, Some("master".into())))
        }
        Err((_, msg)) => Err(msg),
    }
}

async fn check_single_item(
    client: &wreq::Client,
    sources: &[UpstreamSourceSpec],
    registry_cache: &BTreeMap<String, Result<RegistryIndexDoc, String>>,
    mut item: CapabilityUpdateItem,
    allow_local_http: bool,
    now_ms: u64,
) -> CapabilityUpdateItem {
    if item.status == "builtin_managed" || item.provenance == "untracked" {
        return item;
    }

    if item.target_kind == "skill" {
        // 如果 raw_url 是 GitHub 或直接 SKILL.md，则直接拉取 Markdown；否则查 registry_cache
        let maybe_reg_entry = item.raw_url.as_deref().and_then(|u| {
            registry_cache.get(u).and_then(|res| {
                res.as_ref().ok().and_then(|doc| {
                    doc.skills.iter().find(|entry| {
                        let en = normalize_skill_name(&entry.slug);
                        en == normalize_skill_name(&item.name)
                            || entry
                                .name
                                .as_deref()
                                .is_some_and(|n| normalize_skill_name(n) == normalize_skill_name(&item.name))
                    })
                })
            })
        });

        let fetch_target = if let Some(entry) = maybe_reg_entry {
            item.raw_url = Some(entry.raw_url.clone());
            if let Some(hp) = &entry.homepage {
                item.upstream_url = Some(hp.clone());
            }
            Some(entry.raw_url.clone())
        } else if item
            .raw_url
            .as_deref()
            .is_some_and(|u| registry_cache.contains_key(u))
        {
            item.status = "untracked".into();
            item.error = None;
            return item;
        } else {
            item.raw_url.clone()
        };

        let Some(url) = fetch_target else {
            item.status = "untracked".into();
            return item;
        };

        match fetch_skill_markdown(
            client,
            &url,
            item.upstream_repo.as_deref(),
            item.branch.as_deref(),
            item.upstream_path.as_deref(),
            allow_local_http,
        )
        .await
        {
            Ok((bytes, final_url, final_branch)) => {
                let text = String::from_utf8_lossy(&bytes);
                let fm = parse_skill_frontmatter(&text);
                let remote_hash = sha256_hex(&bytes);
                item.raw_url = Some(final_url);
                if final_branch.is_some() {
                    item.branch = final_branch;
                }
                item.remote_hash = Some(remote_hash.clone());
                item.remote_version = fm.version.or_else(|| Some("latest".into()));
                item.status = if remote_hash == item.local_hash {
                    "up_to_date".into()
                } else {
                    "update_available".into()
                };
                item.checked_at = now_ms;
                item.error = None;
            }
            Err(err) => {
                item.status = "error".into();
                item.checked_at = now_ms;
                item.error = Some(err);
            }
        }
        return item;
    }

    // Plugin 检查
    if let Some(url) = item.raw_url.clone() {
        let manifest_res = if let Some(cached) = registry_cache.get(&url) {
            match cached {
                Ok(doc) => doc
                    .plugins
                    .iter()
                    .find(|p| p.plugin_id == item.target_id)
                    .cloned()
                    .ok_or_else(|| "plugin not listed in registry".to_string()),
                Err(e) => Err(e.clone()),
            }
        } else if sources
            .iter()
            .any(|s| s.kind == "plugin_registry" && s.url == url)
        {
            fetch_registry_index(client, &url, allow_local_http)
                .await
                .and_then(|doc| {
                    doc.plugins
                        .into_iter()
                        .find(|p| p.plugin_id == item.target_id)
                        .ok_or_else(|| "plugin not listed in registry".to_string())
                })
        } else {
            fetch_bounded_bytes(client, &url, MAX_REGISTRY_BYTES, allow_local_http)
                .await
                .map_err(|(_, msg)| msg)
                .and_then(|bytes| {
                    serde_json::from_slice::<PluginManifest>(&bytes)
                        .map_err(|e| format!("invalid remote plugin manifest: {e}"))
                })
        };

        match manifest_res {
            Ok(remote_manifest) => {
                let remote_ver = remote_manifest.version.clone();
                item.remote_version = Some(remote_ver.clone());
                item.remote_hash = Some(remote_ver.clone());
                item.status = if remote_ver == item.local_version {
                    "up_to_date".into()
                } else {
                    "update_available".into()
                };
                item.checked_at = now_ms;
                item.error = None;
            }
            Err(err) => {
                if err == "plugin not listed in registry" {
                    item.status = "untracked".into();
                    item.error = None;
                } else {
                    item.status = "error".into();
                    item.checked_at = now_ms;
                    item.error = Some(err);
                }
            }
        }
    }

    item
}

async fn resolve_remote_plugin_manifest(
    client: &wreq::Client,
    plugin: &qioqio_contract::PluginRecord,
    sources: &[UpstreamSourceSpec],
    allow_local_http: bool,
) -> Result<PluginManifest, String> {
    if let Some(url) = plugin.manifest.update_url.as_deref() {
        let bytes = fetch_bounded_bytes(client, url, MAX_REGISTRY_BYTES, allow_local_http)
            .await
            .map_err(|(_, msg)| msg)?;
        return serde_json::from_slice::<PluginManifest>(&bytes)
            .map_err(|e| format!("invalid plugin manifest JSON: {e}"));
    }

    for src in sources.iter().filter(|s| s.enabled && s.kind == "plugin_registry") {
        if let Ok(doc) = fetch_registry_index(client, &src.url, allow_local_http).await
            && let Some(found) = doc
                .plugins
                .into_iter()
                .find(|p| p.plugin_id == plugin.manifest.plugin_id)
        {
            return Ok(found);
        }
    }
    Err("plugin has no updateUrl or matching plugin registry entry".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::CapabilityStore;
    use qioqio_contract::PLUGIN_API_VERSION;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_http(
        routes: Arc<Mutex<BTreeMap<String, (u16, String)>>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body) = routes
                        .lock()
                        .unwrap()
                        .get(path)
                        .cloned()
                        .unwrap_or((404, "not found".to_string()));
                    let status_text = if status == 200 { "OK" } else { "Not Found" };
                    let resp = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn resolves_provenance_from_skill_lock_git_remote_and_curated_catalog() {
        let tmp = std::env::temp_dir().join(format!("qioqio-upd-prov-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".agents")).unwrap();
        fs::write(
            fake_home.join(".agents/.skill-lock.json"),
            r#"{
              "version": 3,
              "skills": {
                "assistant-ui": {
                  "source": "assistant-ui/skills",
                  "sourceType": "github",
                  "sourceUrl": "https://github.com/assistant-ui/skills.git",
                  "skillPath": "assistant-ui/skills/assistant-ui/SKILL.md"
                }
              }
            }"#,
        )
        .unwrap();

        fs::create_dir_all(fake_home.join(".claude/skills/assistant-ui")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/assistant-ui/SKILL.md"),
            "---\nname: assistant-ui\ndescription: AUI\n---\nBody\n",
        )
        .unwrap();

        // Git checkout skill
        let repo_root = tmp.join("checkout-gstack");
        fs::create_dir_all(repo_root.join(".git")).unwrap();
        fs::write(
            repo_root.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:garrytan/gstack.git\n",
        )
        .unwrap();
        fs::create_dir_all(repo_root.join("review")).unwrap();
        fs::write(
            repo_root.join("review/SKILL.md"),
            "---\nname: gstack-review\nversion: 1.0.0\n---\nReview\n",
        )
        .unwrap();

        // Curated-only skill (grill-me in codex without lock entry)
        fs::create_dir_all(fake_home.join(".codex/skills/grill-me")).unwrap();
        fs::write(
            fake_home.join(".codex/skills/grill-me/SKILL.md"),
            "---\nname: grill-me\ndescription: Grill\n---\nGrill body\n",
        )
        .unwrap();

        let cap_store = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let mut snap = cap_store.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        // Inject git skill record directly with canonical_path inside checkout repo
        let git_md = repo_root.join("review/SKILL.md");
        snap.skills.push(DiscoveredSkillRecord {
            id: "skill-git-1".into(),
            name: "gstack-review".into(),
            normalized_name: "gstack-review".into(),
            description: "Review".into(),
            source: "claude-code".into(),
            source_label: "Claude Code".into(),
            read_only: true,
            version: "1.0.0".into(),
            content_hash: sha256_hex(fs::read(&git_md).unwrap().as_slice()),
            file_path: "~/.claude/skills/gstack-review/SKILL.md".into(),
            canonical_path: fs::canonicalize(&git_md).unwrap().display().to_string(),
            content: fs::read_to_string(&git_md).unwrap(),
            truncated: false,
            updated_at: 1_000,
            tags: Vec::new(),
            stage: crate::capabilities::CapabilityStage::Callable,
            callable: true,
            blocked_reason: None,
            package_hash: String::new(),
            package_root: None,
            references: Vec::new(),
            resources: Vec::new(),
            scripts: Vec::new(),
            has_scripts: false,
            effective_policy: "allow".into(),
            requires_approval: false,
        });

        let svc = CapabilityUpdateService::for_test(
            Some(tmp.join("sources.json")),
            Some(tmp.join("updates.json")),
            tmp.join("qioqio-skills"),
            Some(fake_home),
        );
        let upd = svc.snapshot(&snap, &[]);

        let aui = upd
            .items
            .iter()
            .find(|i| i.name == "assistant-ui")
            .expect("assistant-ui update item");
        assert_eq!(aui.provenance, "skill_lock");
        assert_eq!(aui.upstream_repo.as_deref(), Some("assistant-ui/skills"));
        assert_eq!(
            aui.upstream_path.as_deref(),
            Some("assistant-ui/skills/assistant-ui/SKILL.md")
        );

        let git_item = upd
            .items
            .iter()
            .find(|i| i.target_id == "skill-git-1")
            .expect("git skill item");
        assert_eq!(git_item.provenance, "git_remote");
        assert_eq!(git_item.upstream_repo.as_deref(), Some("garrytan/gstack"));
        assert_eq!(git_item.upstream_path.as_deref(), Some("review/SKILL.md"));

        let grill = upd
            .items
            .iter()
            .find(|i| i.name == "grill-me")
            .expect("grill-me item");
        assert_eq!(grill.provenance, "curated_catalog");
        assert_eq!(grill.upstream_repo.as_deref(), Some("mattpocock/skills"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn check_and_apply_skill_and_plugin_updates_respect_readonly_external_dirs() {
        let tmp = std::env::temp_dir().join(format!("qioqio-upd-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let ext_dir = fake_home.join(".claude/skills/ext-helper");
        let qio_skills = tmp.join("qioqio-skills");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::create_dir_all(&qio_skills).unwrap();

        let ext_original = "---\nname: ext-helper\nversion: 1.0.0\n---\nOld external body\n";
        fs::write(ext_dir.join("SKILL.md"), ext_original).unwrap();

        let routes = Arc::new(Mutex::new(BTreeMap::new()));
        let (base_url, server_handle) = spawn_mock_http(Arc::clone(&routes)).await;

        let ext_v2 = "---\nname: ext-helper\nversion: 2.0.0\n---\nUpdated from upstream v2\n";
        let reg_doc = serde_json::json!({
            "skills": [{
                "slug": "ext-helper",
                "name": "ext-helper",
                "version": "2.0.0",
                "rawUrl": format!("{base_url}/skills/ext-helper/SKILL.md"),
            }]
        })
        .to_string();

        let mut updated_manifest = PluginManifest {
            plugin_id: "com.test.up".into(),
            name: "Updatable Plugin".into(),
            version: "1.1.0".into(),
            description: "Updated".into(),
            publisher: "Test".into(),
            plugin_api_version: PLUGIN_API_VERSION,
            supported_qioqio_versions: ">=0.1.0".into(),
            capabilities: vec!["gateway_middleware".into()],
            requested_permissions: vec!["contribute_middleware".into()],
            entrypoint: "decl::header".into(),
            adapter_type: "middleware".into(),
            config_schema: json!({
                "type": "object",
                "properties": { "headerName": { "type": "string" }, "headerValue": { "type": "string" } },
                "required": ["headerName", "headerValue"]
            }),
            integrity: None,
            ui_slot: None,
            update_url: Some(format!("{base_url}/plugins/up.json")),
            homepage: None,
        };
        {
            let mut r = routes.lock().unwrap();
            r.insert("/registry.json".into(), (200, reg_doc));
            r.insert("/skills/ext-helper/SKILL.md".into(), (200, ext_v2.into()));
            r.insert(
                "/plugins/up.json".into(),
                (200, serde_json::to_string(&updated_manifest).unwrap()),
            );
        }

        let svc = CapabilityUpdateService::for_test(
            Some(tmp.join("sources.json")),
            Some(tmp.join("updates.json")),
            qio_skills.clone(),
            Some(fake_home.clone()),
        );
        svc.upsert_custom_source(UpstreamSourceSpec {
            id: "test-reg".into(),
            name: "Test Registry".into(),
            kind: "https_registry".into(),
            url: format!("{base_url}/registry.json"),
            repo: None,
            branch: "main".into(),
            skills_prefix: None,
            known_skills: Vec::new(),
            builtin: false,
            trusted: true,
            enabled: true,
            description: "Local test".into(),
        })
        .unwrap();

        let plugins = PluginHost::load_or_init(tmp.join("plugins.json"), tmp.join("ext-mcp.json"));
        let extensions = ExtensionStore::load_or_init(
            tmp.join("mw.json"),
            tmp.join("hooks.json"),
            None,
        );
        let v1_manifest = PluginManifest {
            version: "1.0.0".into(),
            ..updated_manifest.clone()
        };
        plugins
            .install(
                v1_manifest,
                json!({ "headerName": "x-test", "headerValue": "v1" }),
                1.0,
            )
            .unwrap();
        plugins.enable("com.test.up", &extensions, 2.0).unwrap();

        let cap_store = Arc::new(CapabilityStore::load_or_init(tmp.join("caps.json")));
        let skill_runtime = SkillRuntime::new(Arc::clone(&cap_store), qio_skills.clone());

        let snap = cap_store.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &plugins.list_plugins(),
            &[],
            Some(&qio_skills),
            1_000,
        );
        let checked = svc
            .check_updates(&snap, &plugins.list_plugins(), &UpstreamRoute::Direct, None, 2_000)
            .await
            .unwrap();

        let ext_item = checked
            .items
            .iter()
            .find(|i| i.target_kind == "skill" && i.name == "ext-helper")
            .unwrap();
        assert_eq!(ext_item.status, "update_available");
        assert_eq!(ext_item.remote_version.as_deref(), Some("2.0.0"));

        let plug_item = checked
            .items
            .iter()
            .find(|i| i.target_kind == "plugin" && i.target_id == "com.test.up")
            .unwrap();
        assert_eq!(plug_item.status, "update_available");
        assert_eq!(plug_item.remote_version.as_deref(), Some("1.1.0"));

        // Apply external skill update -> MUST write copy into qioqio_skills_dir and NOT alter ~/.claude
        let apply_skill = svc
            .apply_update(
                "skill",
                &ext_item.target_id,
                &snap,
                &plugins,
                &extensions,
                &skill_runtime,
                &UpstreamRoute::Direct,
                3_000,
            )
            .await
            .unwrap();
        assert!(apply_skill.ok);
        assert!(apply_skill.installed_as_qioqio_copy);
        assert_eq!(fs::read_to_string(ext_dir.join("SKILL.md")).unwrap(), ext_original);
        let qio_copy = qio_skills.join("ext-helper/SKILL.md");
        assert_eq!(fs::read_to_string(&qio_copy).unwrap(), ext_v2);
        assert!(qio_skills.join("ext-helper/.qioqio-source.json").is_file());

        // Apply plugin update
        let apply_plug = svc
            .apply_update(
                "plugin",
                "com.test.up",
                &snap,
                &plugins,
                &extensions,
                &skill_runtime,
                &UpstreamRoute::Direct,
                3_500,
            )
            .await
            .unwrap();
        assert!(apply_plug.ok);
        assert_eq!(
            plugins
                .list_plugins()
                .iter()
                .find(|p| p.manifest.plugin_id == "com.test.up")
                .unwrap()
                .manifest
                .version,
            "1.1.0"
        );

        // Mismatched pluginId MUST be rejected
        updated_manifest.plugin_id = "com.evil.other".into();
        routes.lock().unwrap().insert(
            "/plugins/up.json".into(),
            (200, serde_json::to_string(&updated_manifest).unwrap()),
        );
        let mismatch_err = svc
            .apply_update(
                "plugin",
                "com.test.up",
                &snap,
                &plugins,
                &extensions,
                &skill_runtime,
                &UpstreamRoute::Direct,
                4_000,
            )
            .await
            .unwrap_err();
        assert!(mismatch_err.contains("does not match"), "{mismatch_err}");

        server_handle.abort();
        let _ = fs::remove_dir_all(&tmp);
    }
}
