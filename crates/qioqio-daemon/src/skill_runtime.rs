//! Skill Runtime：按需发现、目录搜索、包资产安全加载与缓存撤销。
//!
//! 职责与安全边界：
//! - Skill 按需加载（`search -> describe -> load`），绝不把所有本地 Skill 正文一次性塞入上下文；
//! - 每次加载前实时向 `CapabilityStore::check_skill_callable` 校验当前权限，禁用立即拒绝并淘汰缓存；
//! - 包内 `references/` / `resources/` / `scripts/` 读取严格限制在规范化 `package_root` 内，
//!   拒绝 `..`、绝对路径与 symlink 逃逸，单次读取上限 256 KiB；
//! - Skill 包中的 `scripts/*` 仅作只读文本检查展示，`scripts_executable` 恒为 `false`，绝不自动执行；
//! - 外部 Agent 目录（Claude Code / Codex / Pi）严格只读，QioQio 自有 Skill 增删改仅写入 `<home>/skills/`。

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::agents::AgentRegistry;
use crate::approvals::{ApprovalDecisionKind, ApprovalManager, ApprovalMode, ApprovalRequest};
use crate::capabilities::{
    CapabilityDecision, CapabilityStage, CapabilityStore, DiscoveredSkillRecord,
    skill_capability_version,
};
use crate::paths::write_private_atomic;

const MAX_SKILL_CACHE_ENTRIES: usize = 64;
const MAX_LOAD_FILE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCatalogEntry {
    pub id: String,
    pub name: String,
    pub normalized_name: String,
    pub description: String,
    pub source: String,
    pub source_label: String,
    pub read_only: bool,
    pub version: String,
    pub stage: CapabilityStage,
    pub callable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    pub has_scripts: bool,
    pub scripts_executable: bool,
    pub reference_count: usize,
    pub resource_count: usize,
    pub script_count: usize,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillDescription {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub source_label: String,
    pub read_only: bool,
    pub version: String,
    pub stage: CapabilityStage,
    pub callable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    pub package_hash: String,
    pub content_hash: String,
    pub references: Vec<String>,
    pub resources: Vec<String>,
    pub scripts: Vec<String>,
    pub has_scripts: bool,
    pub scripts_executable: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedSkillResult {
    pub skill_id: String,
    pub name: String,
    pub source: String,
    pub version: String,
    pub package_hash: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_content: Option<String>,
    pub truncated: bool,
    pub scripts: Vec<String>,
    pub scripts_executable: bool,
    pub from_cache: bool,
    pub historical_context_notice: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QioqioSkillWriteInput {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_skill_version")]
    pub version: String,
    pub body: String,
    #[serde(default)]
    pub references: BTreeMap<String, String>,
}

fn default_skill_version() -> String {
    "1.0.0".to_string()
}

#[derive(Debug, Clone)]
struct CachedSkillPayload {
    package_hash: String,
    content: String,
    reference_content: Option<String>,
    truncated: bool,
}

#[derive(Debug, Default)]
struct SkillCacheInner {
    order: VecDeque<String>,
    entries: BTreeMap<String, CachedSkillPayload>,
}

impl SkillCacheInner {
    fn get(&mut self, cache_key: &str, expected_pkg_hash: &str) -> Option<CachedSkillPayload> {
        let entry = self.entries.get(cache_key)?.clone();
        if entry.package_hash != expected_pkg_hash {
            self.remove(cache_key);
            return None;
        }
        self.order.retain(|k| k != cache_key);
        self.order.push_back(cache_key.to_string());
        Some(entry)
    }

    fn insert(&mut self, cache_key: String, payload: CachedSkillPayload) {
        self.order.retain(|k| k != &cache_key);
        while self.entries.len() >= MAX_SKILL_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(cache_key.clone());
        self.entries.insert(cache_key, payload);
    }

    fn invalidate_skill(&mut self, skill_id: &str) {
        let prefix = format!("{skill_id}::");
        self.order
            .retain(|k| k != skill_id && !k.starts_with(&prefix));
        self.entries
            .retain(|k, _| k != skill_id && !k.starts_with(&prefix));
    }

    fn remove(&mut self, cache_key: &str) {
        self.order.retain(|k| k != cache_key);
        self.entries.remove(cache_key);
    }

    fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

/// 真实按需 Skill Runtime：轻量发现、受限包资产读取与即时缓存撤销。
pub struct SkillRuntime {
    capabilities: Arc<CapabilityStore>,
    qioqio_skills_dir: PathBuf,
    cache: Mutex<SkillCacheInner>,
    approvals: OnceLock<Arc<ApprovalManager>>,
    agents: OnceLock<Arc<AgentRegistry>>,
}

impl SkillRuntime {
    #[must_use]
    pub fn new(capabilities: Arc<CapabilityStore>, qioqio_skills_dir: PathBuf) -> Self {
        Self {
            capabilities,
            qioqio_skills_dir,
            cache: Mutex::new(SkillCacheInner::default()),
            approvals: OnceLock::new(),
            agents: OnceLock::new(),
        }
    }

    pub fn attach_runtime_deps(&self, approvals: Arc<ApprovalManager>, agents: Arc<AgentRegistry>) {
        let _ = self.approvals.set(approvals);
        let _ = self.agents.set(agents);
    }

    fn agent_registry_policy_for(&self, agent_id: Option<&str>) -> Option<String> {
        let aid = agent_id?;
        let agents = self.agents.get()?;
        agents
            .get_stored_agent_policy(aid)
            .and_then(|(_, _, _, pol)| pol)
    }

    #[must_use]
    pub fn qioqio_skills_dir(&self) -> &Path {
        &self.qioqio_skills_dir
    }

    /// 列出轻量 Skill 目录（不返回长正文，仅元数据与资产计数）。
    #[must_use]
    pub fn list_catalog(&self, callable_only: bool) -> Vec<SkillCatalogEntry> {
        let snap = self.capabilities.snapshot();
        snap.skills
            .into_iter()
            .filter(|s| !callable_only || s.callable)
            .map(skill_to_catalog_entry)
            .collect()
    }

    /// 按关键词搜索 Skill 目录；匹配 name、normalized_name、description 与 tags。
    #[must_use]
    pub fn search_skills(
        &self,
        query: &str,
        limit: usize,
        callable_only: bool,
    ) -> Vec<SkillCatalogEntry> {
        self.search_skills_scoped(query, limit, callable_only, None, None)
    }

    /// 按作用域权限过滤搜索 Skill 目录（确保模型仅看见当前 Agent/Site 被允许或可请求审批的 Skill）。
    #[must_use]
    pub fn search_skills_scoped(
        &self,
        query: &str,
        limit: usize,
        callable_only: bool,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> Vec<SkillCatalogEntry> {
        let q = query.trim().to_ascii_lowercase();
        let cap = limit.clamp(1, 50);
        let snap = self.capabilities.snapshot();
        let agent_pol = self.agent_registry_policy_for(agent_id);

        let mut scored: Vec<(i32, SkillCatalogEntry)> = snap
            .skills
            .into_iter()
            .filter(|s| !callable_only || s.callable)
            .filter(|s| {
                if !callable_only && agent_id.is_none() && site_domain.is_none() {
                    return true;
                }
                self.capabilities
                    .evaluate_skill_policy(&s.id, agent_id, site_domain, agent_pol.as_deref())
                    .decision
                    != CapabilityDecision::Deny
            })
            .filter_map(|sk| {
                if q.is_empty() {
                    return Some((0, skill_to_catalog_entry(sk)));
                }
                let name_l = sk.name.to_ascii_lowercase();
                let desc_l = sk.description.to_ascii_lowercase();
                let tags_l = sk.tags.join(" ").to_ascii_lowercase();
                let score = if name_l == q || sk.normalized_name == q {
                    100
                } else if name_l.contains(&q) || sk.normalized_name.contains(&q) {
                    60
                } else if desc_l.contains(&q) || tags_l.contains(&q) {
                    25
                } else {
                    return None;
                };
                Some((score, skill_to_catalog_entry(sk)))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        scored.into_iter().take(cap).map(|(_, e)| e).collect()
    }

    /// 查询单个 Skill 的描述与包内可用 `references`/`resources`/`scripts` 清单（Control UI 浏览用）。
    ///
    /// # Errors
    /// Skill 不存在时返回错误。
    pub fn describe_skill(&self, skill_id: &str) -> Result<SkillDescription, String> {
        let snap = self.capabilities.snapshot();
        let sk = snap
            .skills
            .into_iter()
            .find(|s| s.id == skill_id)
            .ok_or_else(|| format!("skill '{skill_id}' not found"))?;
        Ok(skill_to_description(sk))
    }

    /// 模型侧按作用域查询 Skill 描述；若已被禁用或无权访问则严格拒绝。
    ///
    /// # Errors
    /// Skill 不存在或无权限时返回错误。
    pub fn describe_skill_scoped(
        &self,
        skill_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> Result<SkillDescription, String> {
        let agent_pol = self.agent_registry_policy_for(agent_id);
        let eval = self.capabilities.evaluate_skill_policy(
            skill_id,
            agent_id,
            site_domain,
            agent_pol.as_deref(),
        );
        if eval.decision == CapabilityDecision::Deny {
            return Err(eval.reason);
        }
        let sk = eval
            .record
            .ok_or_else(|| format!("skill '{skill_id}' not found"))?;
        Ok(skill_to_description(sk))
    }

    /// 异步受控加载 Skill（支持 `Ask` 交互式审批与无审批安全拒绝 + 审批后二次版本复核）。
    ///
    /// # Errors
    /// 权限拒绝、未批准、审批超时/失效、Skill 不存在或路径越界。
    pub async fn load_skill_checked(
        &self,
        skill_id: &str,
        reference_path: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        session_id: Option<&str>,
        mode: ApprovalMode,
    ) -> Result<LoadedSkillResult, String> {
        let agent_pol = self.agent_registry_policy_for(agent_id);
        let eval = self.capabilities.evaluate_skill_policy(
            skill_id,
            agent_id,
            site_domain,
            agent_pol.as_deref(),
        );
        if eval.decision == CapabilityDecision::Deny {
            self.invalidate_skill(skill_id);
            return Err(eval.reason);
        }
        let mut skill = eval
            .record
            .clone()
            .ok_or_else(|| format!("skill '{skill_id}' not found"))?;

        if eval.decision == CapabilityDecision::Ask {
            let Some(approvals) = self.approvals.get() else {
                self.invalidate_skill(skill_id);
                return Err(format!("approval_required: {}", eval.reason));
            };
            let req = ApprovalRequest {
                capability_kind: "skill".into(),
                capability_id: skill.id.clone(),
                capability_name: skill.name.clone(),
                source: skill.source.clone(),
                parent_mcp_id: None,
                capability_version: eval.capability_version.clone(),
                revision_at_request: eval.revision,
                agent_id: agent_id.map(str::to_string),
                site_domain: site_domain.map(str::to_string),
                session_id: session_id.map(str::to_string),
                arguments_summary: serde_json::json!({
                    "skillId": skill.id,
                    "referencePath": reference_path,
                })
                .to_string(),
                side_effects_hint: if skill.has_scripts {
                    "Skill contains read-only scripts (scriptsExecutable=false) and instructions injected into context".into()
                } else {
                    "Skill instructions loaded into active context".into()
                },
            };
            let approved = approvals
                .request_approval(req, None, mode)
                .await
                .map_err(|rej| {
                    self.invalidate_skill(skill_id);
                    rej.message
                })?;

            // 审批通过后必须再次校验策略未变为 Deny 且 Skill 版本未在等待期间被篡改。
            let recheck = self.capabilities.evaluate_skill_policy(
                &skill.id,
                agent_id,
                site_domain,
                agent_pol.as_deref(),
            );
            if recheck.decision == CapabilityDecision::Deny
                || (recheck.decision == CapabilityDecision::Ask
                    && !matches!(
                        approved.decision,
                        ApprovalDecisionKind::AllowOnce
                            | ApprovalDecisionKind::AllowSession
                            | ApprovalDecisionKind::AllowPersist
                    ))
            {
                approvals.mark_post_approval_invalidated(
                    &approved.approval_id,
                    &format!("post-approval policy invalidated: {}", recheck.reason),
                );
                self.invalidate_skill(skill_id);
                return Err(format!(
                    "approval invalidated after change: {}",
                    recheck.reason
                ));
            }
            if recheck.capability_version != approved.requested_version {
                approvals.mark_post_approval_invalidated(
                    &approved.approval_id,
                    "skill version/content changed while awaiting approval",
                );
                self.invalidate_skill(skill_id);
                return Err("approval invalidated: skill content changed during wait".into());
            }
            if let Some(updated) = recheck.record {
                skill = updated;
            }
        }

        self.load_admitted_skill(
            &skill,
            reference_path,
            agent_id,
            site_domain,
            agent_pol.as_deref(),
        )
    }

    /// 按需加载 Skill 正文（同步无审批路径：`Ask` 严格拒绝，不隐式放行）。
    ///
    /// # Errors
    /// 权限拒绝、需 `Ask` 审批、Skill 不存在、或 `reference_path` 试图越界/经由软链逃逸包根目录。
    pub fn load_skill(
        &self,
        skill_id: &str,
        reference_path: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> Result<LoadedSkillResult, String> {
        let agent_pol = self.agent_registry_policy_for(agent_id);
        let eval = self.capabilities.evaluate_skill_policy(
            skill_id,
            agent_id,
            site_domain,
            agent_pol.as_deref(),
        );
        match eval.decision {
            CapabilityDecision::Allow => {}
            CapabilityDecision::Ask => {
                self.invalidate_skill(skill_id);
                return Err(format!("approval_required: {}", eval.reason));
            }
            CapabilityDecision::Deny => {
                self.invalidate_skill(skill_id);
                return Err(eval.reason);
            }
        }
        let skill = eval
            .record
            .ok_or_else(|| format!("skill '{skill_id}' not found"))?;
        self.load_admitted_skill(
            &skill,
            reference_path,
            agent_id,
            site_domain,
            agent_pol.as_deref(),
        )
    }

    fn load_admitted_skill(
        &self,
        skill: &DiscoveredSkillRecord,
        reference_path: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        agent_pol: Option<&str>,
    ) -> Result<LoadedSkillResult, String> {
        let ref_rel = reference_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cache_key = match &ref_rel {
            Some(rel) => format!("{}::{rel}", skill.id),
            None => skill.id.clone(),
        };

        let effective_hash = skill_capability_version(skill);

        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&cache_key, &effective_hash)
        {
            return Ok(build_loaded_result(
                skill,
                effective_hash,
                hit,
                ref_rel,
                true,
            ));
        }

        let (content, md_truncated) = read_skill_primary_content(skill)?;
        let (ref_content, ref_truncated) = match &ref_rel {
            Some(rel) => {
                let (txt, trunc) = read_package_reference_confined(skill, rel)?;
                (Some(txt), trunc)
            }
            None => (None, false),
        };

        // 写回缓存前再次检查权限与哈希未在读盘间隙被禁用/替换，防止缓存被污染重新填充。
        let post_read =
            self.capabilities
                .evaluate_skill_policy(&skill.id, agent_id, site_domain, agent_pol);
        if post_read.decision == CapabilityDecision::Deny
            || post_read.capability_version != effective_hash
        {
            self.invalidate_skill(&skill.id);
            return Err("skill revoked or updated during load".into());
        }

        let payload = CachedSkillPayload {
            package_hash: effective_hash.clone(),
            content,
            reference_content: ref_content,
            truncated: md_truncated || ref_truncated,
        };
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(cache_key, payload.clone());

        Ok(build_loaded_result(
            skill,
            effective_hash,
            payload,
            ref_rel,
            false,
        ))
    }

    pub fn invalidate_skill(&self, skill_id: &str) {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .invalidate_skill(skill_id);
    }

    pub fn invalidate_all(&self) {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// 仅在 QioQio 自有 `<home>/skills/<slug>/` 中创建或更新 Skill（绝不写入任何外部 Agent 目录）。
    ///
    /// # Errors
    /// slug 非法、路径越界或写入失败。
    pub fn create_or_update_qioqio_skill(
        &self,
        input: QioqioSkillWriteInput,
    ) -> Result<PathBuf, String> {
        let slug = sanitize_qioqio_slug(&input.slug)?;
        let name = input.name.trim();
        if name.is_empty() {
            return Err("skill name must not be empty".into());
        }
        fs::create_dir_all(&self.qioqio_skills_dir)
            .map_err(|e| format!("create qioqio skills dir failed: {e}"))?;
        let base_canon = fs::canonicalize(&self.qioqio_skills_dir)
            .map_err(|e| format!("canonicalize qioqio skills dir failed: {e}"))?;
        let pkg_dir = self.qioqio_skills_dir.join(&slug);
        fs::create_dir_all(&pkg_dir).map_err(|e| format!("create skill dir failed: {e}"))?;
        let pkg_canon = fs::canonicalize(&pkg_dir)
            .map_err(|e| format!("canonicalize skill dir failed: {e}"))?;
        if !pkg_canon.starts_with(&base_canon) {
            return Err("skill package directory escaped qioqio skills root".into());
        }

        let safe_name = name.replace(['\r', '\n'], " ");
        let safe_desc = input.description.trim().replace(['\r', '\n'], " ");
        let safe_ver = if input.version.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            input.version.trim().replace(['\r', '\n'], " ")
        };
        let markdown = format!(
            "---\nname: {safe_name}\ndescription: {safe_desc}\nversion: {safe_ver}\n---\n{}",
            input.body
        );
        let skill_md = pkg_canon.join("SKILL.md");
        write_private_atomic(&skill_md, markdown.as_bytes())
            .map_err(|e| format!("write skill failed: {e}"))?;

        for (rel, body) in input.references {
            let safe_rel = validate_relative_package_subpath(&rel)?;
            let target = pkg_canon.join(&safe_rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create reference dir failed: {e}"))?;
                let parent_canon = fs::canonicalize(parent)
                    .map_err(|e| format!("canonicalize reference dir failed: {e}"))?;
                if !parent_canon.starts_with(&pkg_canon) {
                    return Err("reference parent dir escapes skill package root".into());
                }
            }
            if target.exists() {
                let target_canon = fs::canonicalize(&target)
                    .map_err(|e| format!("canonicalize reference target failed: {e}"))?;
                if !target_canon.starts_with(&pkg_canon) {
                    return Err("reference target symlink escapes skill package root".into());
                }
            }
            write_private_atomic(&target, body.as_bytes())
                .map_err(|e| format!("write skill reference failed: {e}"))?;
        }
        self.invalidate_all();
        Ok(skill_md)
    }

    /// 直接将完整的 `SKILL.md` Markdown 内容写入 QioQio 自有 `<home>/skills/<slug>/SKILL.md`（用于上游同步更新，绝不写入外部 Agent 目录）。
    ///
    /// # Errors
    /// slug 非法、路径越界或写入失败。
    pub fn write_raw_qioqio_skill(&self, raw_slug: &str, raw_markdown: &str) -> Result<PathBuf, String> {
        let slug = sanitize_qioqio_slug(raw_slug)?;
        fs::create_dir_all(&self.qioqio_skills_dir)
            .map_err(|e| format!("create qioqio skills dir failed: {e}"))?;
        let base_canon = fs::canonicalize(&self.qioqio_skills_dir)
            .map_err(|e| format!("canonicalize qioqio skills dir failed: {e}"))?;
        let pkg_dir = self.qioqio_skills_dir.join(&slug);
        fs::create_dir_all(&pkg_dir).map_err(|e| format!("create skill dir failed: {e}"))?;
        let pkg_canon = fs::canonicalize(&pkg_dir)
            .map_err(|e| format!("canonicalize skill dir failed: {e}"))?;
        if !pkg_canon.starts_with(&base_canon) {
            return Err("skill package directory escaped qioqio skills root".into());
        }
        let skill_md = pkg_canon.join("SKILL.md");
        write_private_atomic(&skill_md, raw_markdown.as_bytes())
            .map_err(|e| format!("write skill failed: {e}"))?;
        self.invalidate_all();
        Ok(skill_md)
    }

    /// 仅从 `<home>/skills/` 删除 QioQio 自有 Skill。
    ///
    /// # Errors
    /// slug 非法、目录不存在或路径越界。
    pub fn delete_qioqio_skill(&self, slug: &str) -> Result<(), String> {
        let safe = sanitize_qioqio_slug(slug)?;
        let base_canon = fs::canonicalize(&self.qioqio_skills_dir)
            .map_err(|e| format!("qioqio skills dir unavailable: {e}"))?;
        let target = self.qioqio_skills_dir.join(safe);
        let target_canon = fs::canonicalize(&target)
            .map_err(|e| format!("qioqio skill '{slug}' not found: {e}"))?;
        if !target_canon.starts_with(&base_canon) || target_canon == base_canon {
            return Err("refusing to delete path outside qioqio skills dir".into());
        }
        fs::remove_dir_all(&target_canon)
            .map_err(|e| format!("delete qioqio skill failed: {e}"))?;
        self.invalidate_all();
        Ok(())
    }
}

fn skill_to_description(sk: DiscoveredSkillRecord) -> SkillDescription {
    SkillDescription {
        id: sk.id,
        name: sk.name,
        description: sk.description,
        source: sk.source,
        source_label: sk.source_label,
        read_only: sk.read_only,
        version: sk.version,
        stage: sk.stage,
        callable: sk.callable,
        blocked_reason: sk.blocked_reason,
        package_hash: sk.package_hash,
        content_hash: sk.content_hash,
        references: sk.references,
        resources: sk.resources,
        scripts: sk.scripts,
        has_scripts: sk.has_scripts,
        scripts_executable: false,
        tags: sk.tags,
    }
}

fn build_loaded_result(
    skill: &DiscoveredSkillRecord,
    package_hash: String,
    payload: CachedSkillPayload,
    reference_path: Option<String>,
    from_cache: bool,
) -> LoadedSkillResult {
    LoadedSkillResult {
        skill_id: skill.id.clone(),
        name: skill.name.clone(),
        source: skill.source.clone(),
        version: skill.version.clone(),
        package_hash,
        content: payload.content,
        reference_path,
        reference_content: payload.reference_content,
        truncated: payload.truncated,
        scripts: skill.scripts.clone(),
        scripts_executable: false,
        from_cache,
        historical_context_notice: "若后续禁用此 Skill，QioQio 会立即失效本地缓存并阻断后续加载，但已发送进第三方模型历史上下文的文本无法被物理撤回；当前仍可通过工具权限边界阻止任何未授权操作。".into(),
    }
}

fn read_skill_primary_content(skill: &DiscoveredSkillRecord) -> Result<(String, bool), String> {
    if skill.file_path.starts_with("plugin://") {
        return Ok((skill.content.clone(), skill.truncated));
    }
    let path = Path::new(&skill.canonical_path);
    if path.is_file() {
        return read_bounded_utf8(path);
    }
    Ok((skill.content.clone(), skill.truncated))
}

fn read_package_reference_confined(
    skill: &DiscoveredSkillRecord,
    rel_path: &str,
) -> Result<(String, bool), String> {
    let valid_rel = validate_relative_package_subpath(rel_path)?;
    let root_str = skill
        .package_root
        .as_deref()
        .ok_or_else(|| format!("skill '{}' has no directory package root", skill.id))?;
    let canonical_root = fs::canonicalize(root_str)
        .map_err(|e| format!("package root unavailable for '{}': {e}", skill.id))?;
    let joined = canonical_root.join(&valid_rel);
    let canonical_target = fs::canonicalize(&joined).map_err(|e| {
        format!(
            "reference file '{}' not accessible: {e}",
            valid_rel.display()
        )
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(format!(
            "refusing reference '{}': symlink or path escapes package root",
            valid_rel.display()
        ));
    }
    let meta = fs::metadata(&canonical_target)
        .map_err(|e| format!("stat reference '{}' failed: {e}", valid_rel.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "reference '{}' is not a regular file",
            valid_rel.display()
        ));
    }
    read_bounded_utf8(&canonical_target)
}

fn read_bounded_utf8(path: &Path) -> Result<(String, bool), String> {
    let file =
        fs::File::open(path).map_err(|e| format!("open '{}' failed: {e}", path.display()))?;
    let mut bytes = Vec::with_capacity(MAX_LOAD_FILE_BYTES.min(64 * 1024));
    file.take((MAX_LOAD_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read '{}' failed: {e}", path.display()))?;
    let truncated = bytes.len() > MAX_LOAD_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_LOAD_FILE_BYTES);
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn validate_relative_package_subpath(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err("invalid reference path".into());
    }
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return Err("reference path must be relative to package root".into());
    }
    let mut clean = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("reference path traversal is forbidden".into());
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("empty reference path".into());
    }
    Ok(clean)
}

pub(crate) fn sanitize_qioqio_slug(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 64 {
        return Err("skill slug must be 1..=64 characters".into());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(
            "skill slug may only contain lowercase ASCII letters, digits, '-' or '_'".into(),
        );
    }
    Ok(s.to_string())
}

fn skill_to_catalog_entry(s: DiscoveredSkillRecord) -> SkillCatalogEntry {
    SkillCatalogEntry {
        id: s.id,
        name: s.name,
        normalized_name: s.normalized_name,
        description: s.description,
        source: s.source,
        source_label: s.source_label,
        read_only: s.read_only,
        version: s.version,
        stage: s.stage,
        callable: s.callable,
        blocked_reason: s.blocked_reason,
        has_scripts: s.has_scripts,
        scripts_executable: false,
        reference_count: s.references.len(),
        resource_count: s.resources.len(),
        script_count: s.scripts.len(),
        tags: s.tags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn search_describe_load_cache_eviction_and_path_confinement() {
        let tmp = std::env::temp_dir().join(format!("qioqio-skill-rt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        let claude_pkg = fake_home.join(".claude/skills/security-audit");
        fs::create_dir_all(claude_pkg.join("references")).unwrap();
        fs::create_dir_all(claude_pkg.join("scripts")).unwrap();
        fs::write(
            claude_pkg.join("SKILL.md"),
            "---\nname: security-audit\ndescription: Audit Rust workspaces\nversion: 1.2.0\n---\nAlways inspect dependencies carefully.\n",
        )
        .unwrap();
        fs::write(
            claude_pkg.join("references/checklist.md"),
            "1. Check unsafe_code = forbid\n",
        )
        .unwrap();
        fs::write(
            claude_pkg.join("scripts/scan.sh"),
            "#!/bin/sh\necho never-auto-run\n",
        )
        .unwrap();
        // Host secret outside package root + symlink pointing to it
        let outside_secret = tmp.join("secret.txt");
        fs::write(&outside_secret, "TOP_SECRET_OUTSIDE_PACKAGE").unwrap();
        symlink(&outside_secret, claude_pkg.join("references/escape.md")).unwrap();

        let store = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let qioqio_skills_dir = tmp.join("qioqio-skills");
        let rt = SkillRuntime::new(Arc::clone(&store), qioqio_skills_dir.clone());

        store.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&qioqio_skills_dir),
            1_000,
        );

        let catalog = rt.list_catalog(true);
        assert_eq!(catalog.len(), 1);
        assert!(!catalog[0].scripts_executable);
        assert_eq!(catalog[0].reference_count, 1);
        assert_eq!(catalog[0].script_count, 1);

        let matches = rt.search_skills("audit", 10, true);
        assert_eq!(matches.len(), 1);
        let sid = matches[0].id.clone();

        let desc = rt.describe_skill(&sid).unwrap();
        assert!(!desc.scripts_executable);
        assert_eq!(desc.scripts, vec!["scripts/scan.sh"]);

        // First load populates cache; second load hits cache
        let first = rt
            .load_skill(&sid, Some("references/checklist.md"), None, None)
            .unwrap();
        assert!(!first.from_cache);
        assert!(!first.scripts_executable);
        assert!(first.content.contains("Always inspect dependencies"));
        assert_eq!(
            first.reference_content.as_deref(),
            Some("1. Check unsafe_code = forbid\n")
        );

        let second = rt
            .load_skill(&sid, Some("references/checklist.md"), None, None)
            .unwrap();
        assert!(second.from_cache);

        // Traversal and symlink escape MUST fail
        assert!(
            rt.load_skill(&sid, Some("../secret.txt"), None, None)
                .is_err()
        );
        assert!(
            rt.load_skill(&sid, Some("/etc/passwd"), None, None)
                .is_err()
        );
        let escape_err = rt
            .load_skill(&sid, Some("references/escape.md"), None, None)
            .unwrap_err();
        assert!(escape_err.contains("escapes package root"), "{escape_err}");

        // Disabling skill immediately rejects new load & evicts cache
        store.set_item_enabled("skill", &sid, false, 2_000).unwrap();
        assert!(rt.load_skill(&sid, None, None, None).is_err());

        // Creating QioQio own skill writes strictly inside qioqio_skills_dir, never claude_pkg
        rt.create_or_update_qioqio_skill(QioqioSkillWriteInput {
            slug: "my-local-helper".into(),
            name: "My Local Helper".into(),
            description: "Own skill".into(),
            version: "0.1.0".into(),
            body: "Local body\n".into(),
            references: BTreeMap::new(),
        })
        .unwrap();
        assert!(qioqio_skills_dir.join("my-local-helper/SKILL.md").is_file());
        assert!(
            fs::read_to_string(claude_pkg.join("SKILL.md"))
                .unwrap()
                .contains("Audit Rust workspaces")
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
