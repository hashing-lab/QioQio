//! Dynamic Capability Sync Service：有界会话跟踪、增量 Diff 推送与级联撤销。
//!
//! 设计约束（Phase 3 / Phase 4 / Phase 8）：
//! - 不为每个网页 Tab/Session 建立独立后台定时器或后台调度器；
//! - 维护单份有界会话表（上限 512，LRU 淘汰），按全局单调 `capability_revision` 计算增量变更；
//! - 当能力被禁用/撤销时，立即级联：
//!   1. 淘汰 `SkillRuntime` 包缓存；
//!   2. 取消 `ToolRuntime` 中进行中的工具执行；
//!   3. 断开失去授权/被禁用的 `McpClientManager` 连接；
//!   4. 仅在 `catalog_changed == true` 时通过 `EventBus` 发布 `"capabilities.delta"` SSE 事件。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use qioqio_contract::{RuntimeEventScope, RuntimeEventSource};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::capabilities::{
    CapabilityDecision, CapabilityDelta, CapabilityScanOutcome, CapabilityStore,
};
use crate::events::{EventBus, now_unix_ms};
use crate::mcp_client::McpClientManager;
use crate::skill_runtime::SkillRuntime;
use crate::tool_runtime::ToolRuntime;

pub const MAX_SYNC_SESSIONS: usize = 512;
const MAX_EVICTED_HISTORY: usize = 2048;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilityDelta {
    pub session_id: String,
    pub previous_revision: u64,
    pub current_revision: u64,
    #[serde(default)]
    pub full_resync_required: bool,
    pub deltas: Vec<CapabilityDelta>,
    pub revoked_loaded_skills: Vec<String>,
    pub compact_notice: String,
}

#[derive(Debug, Clone)]
struct SyncSessionEntry {
    agent_id: Option<String>,
    site_domain: Option<String>,
    seen_revision: u64,
    resync_required: bool,
    loaded_skills: BTreeSet<String>,
    last_seen_at: u64,
}

#[derive(Debug, Default)]
struct SyncSessionsInner {
    order: VecDeque<String>,
    entries: BTreeMap<String, SyncSessionEntry>,
    evicted_order: VecDeque<String>,
    evicted_set: BTreeSet<String>,
}

impl SyncSessionsInner {
    fn touch_or_insert(
        &mut self,
        session_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        current_revision: u64,
        now_ms: u64,
    ) -> &mut SyncSessionEntry {
        if self.entries.contains_key(session_id) {
            self.order.retain(|s| s != session_id);
            self.order.push_back(session_id.to_string());
            let entry = self
                .entries
                .get_mut(session_id)
                .expect("checked contains_key");
            if let Some(a) = agent_id {
                entry.agent_id = Some(a.to_string());
            }
            if let Some(d) = site_domain {
                entry.site_domain = Some(d.to_string());
            }
            entry.last_seen_at = now_ms;
            return entry;
        }
        while self.entries.len() >= MAX_SYNC_SESSIONS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
            if self.evicted_set.insert(oldest.clone()) {
                self.evicted_order.push_back(oldest);
                while self.evicted_order.len() > MAX_EVICTED_HISTORY {
                    if let Some(dropped) = self.evicted_order.pop_front() {
                        self.evicted_set.remove(&dropped);
                    }
                }
            }
        }
        let was_evicted = self.evicted_set.remove(session_id);
        if was_evicted {
            self.evicted_order.retain(|s| s != session_id);
        }
        self.order.push_back(session_id.to_string());
        self.entries.insert(
            session_id.to_string(),
            SyncSessionEntry {
                agent_id: agent_id.map(str::to_string),
                site_domain: site_domain.map(str::to_string),
                seen_revision: current_revision,
                resync_required: was_evicted,
                loaded_skills: BTreeSet::new(),
                last_seen_at: now_ms,
            },
        );
        self.entries.get_mut(session_id).expect("just inserted")
    }
}

/// 统一动态能力同步与级联撤销协调器。
pub struct CapabilitySyncService {
    capabilities: Arc<CapabilityStore>,
    skill_runtime: Arc<SkillRuntime>,
    tool_runtime: Arc<ToolRuntime>,
    bus: Arc<EventBus>,
    mcp_client: OnceLock<Weak<McpClientManager>>,
    sessions: Mutex<SyncSessionsInner>,
}

impl CapabilitySyncService {
    #[must_use]
    pub fn new(
        capabilities: Arc<CapabilityStore>,
        skill_runtime: Arc<SkillRuntime>,
        tool_runtime: Arc<ToolRuntime>,
        bus: Arc<EventBus>,
    ) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            skill_runtime,
            tool_runtime,
            bus,
            mcp_client: OnceLock::new(),
            sessions: Mutex::new(SyncSessionsInner::default()),
        })
    }

    pub fn attach_mcp_client(&self, mcp: Weak<McpClientManager>) {
        let _ = self.mcp_client.set(mcp);
    }

    /// 创建或续期会话；返回当前 `capability_revision`。
    #[must_use]
    pub fn register_or_touch_session(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
    ) -> u64 {
        let rev = self.capabilities.snapshot().capability_revision;
        let now = now_unix_ms();
        let mut inner = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.touch_or_insert(session_id, agent_id, site_domain, rev, now);
        rev
    }

    pub fn mark_session_synced(&self, session_id: &str, revision: u64) {
        let now = now_unix_ms();
        let mut inner = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner.touch_or_insert(session_id, None, None, revision, now);
        entry.seen_revision = revision;
        entry.resync_required = false;
        entry.last_seen_at = now;
    }

    pub fn record_loaded_skill(&self, session_id: &str, skill_id: &str) {
        let rev = self.capabilities.snapshot().capability_revision;
        let now = now_unix_ms();
        let mut inner = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = inner.touch_or_insert(session_id, None, None, rev, now);
        entry.loaded_skills.insert(skill_id.to_string());
    }

    pub fn remove_session(&self, session_id: &str) {
        let mut inner = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.order.retain(|s| s != session_id);
        inner.entries.remove(session_id);
        inner.evicted_order.retain(|s| s != session_id);
        inner.evicted_set.remove(session_id);
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// 按需读取某会话自上次观察以来的真实增量变化（作用域过滤、撤销优先、断档/淘汰显式提示全量重同步）。
    #[must_use]
    pub fn sync_delta_for_session(&self, session_id: &str) -> Option<SessionCapabilityDelta> {
        let (previous_revision, was_resync_required, agent_id, site_domain) = {
            let mut inner = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cur_rev = self.capabilities.snapshot().capability_revision;
            let entry = inner.touch_or_insert(session_id, None, None, cur_rev, now_unix_ms());
            (
                entry.seen_revision,
                entry.resync_required,
                entry.agent_id.clone(),
                entry.site_domain.clone(),
            )
        };

        let (current_revision, oldest_retained, raw_deltas) = self
            .capabilities
            .deltas_since_with_oldest(previous_revision);
        let history_truncated = oldest_retained > 0 && previous_revision < oldest_retained;
        let full_resync_required = was_resync_required || history_truncated;

        if !full_resync_required && (current_revision <= previous_revision || raw_deltas.is_empty())
        {
            return None;
        }

        let agent_pol = self
            .tool_runtime
            .agent_registry_policy_for(agent_id.as_deref());
        let mut deltas: Vec<CapabilityDelta> = raw_deltas
            .into_iter()
            .filter(|d| {
                delta_visible_to_scope(
                    &self.capabilities,
                    d,
                    agent_id.as_deref(),
                    site_domain.as_deref(),
                    agent_pol.as_deref(),
                )
            })
            .collect();
        deltas.sort_by(|a, b| {
            delta_sort_priority(&a.kind)
                .cmp(&delta_sort_priority(&b.kind))
                .then_with(|| a.revision.cmp(&b.revision))
        });

        let mut revoked_loaded_skills = Vec::new();
        {
            let mut inner = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = inner.entries.get_mut(session_id) {
                for d in &deltas {
                    if d.capability_type == "skill"
                        && matches!(d.kind.as_str(), "disabled" | "removed")
                        && entry.loaded_skills.remove(&d.capability_id)
                    {
                        revoked_loaded_skills.push(d.capability_id.clone());
                    }
                }
                entry.seen_revision = current_revision;
                entry.resync_required = false;
                entry.last_seen_at = now_unix_ms();
            }
        }

        if !full_resync_required && deltas.is_empty() && revoked_loaded_skills.is_empty() {
            return None;
        }

        let compact_notice = format_compact_delta_notice(
            previous_revision,
            current_revision,
            full_resync_required,
            &deltas,
            &revoked_loaded_skills,
        );
        Some(SessionCapabilityDelta {
            session_id: session_id.to_string(),
            previous_revision,
            current_revision,
            full_resync_required,
            deltas,
            revoked_loaded_skills,
            compact_notice,
        })
    }

    /// 每次能力治理或连接变化后级联淘汰缓存、取消不再允许的执行/审批、断开失权 MCP 并广播 SSE Delta。
    pub async fn on_capability_outcome(&self, outcome: &CapabilityScanOutcome) {
        for d in &outcome.deltas {
            if matches!(d.kind.as_str(), "disabled" | "removed" | "policy_changed") {
                if d.capability_type == "skill" {
                    self.skill_runtime.invalidate_skill(&d.capability_id);
                } else if matches!(d.kind.as_str(), "disabled" | "removed")
                    && matches!(d.capability_type.as_str(), "tool" | "mcp")
                {
                    let _ = self.tool_runtime.cancel_for_capability(&d.capability_id);
                }
            }
        }
        if outcome.catalog_changed || !outcome.deltas.is_empty() {
            let _ = self.tool_runtime.cancel_disallowed_by_current_policy();
        }
        if outcome.catalog_changed {
            self.skill_runtime.invalidate_all();
        }
        if let Some(mcp) = self.mcp_client.get().and_then(Weak::upgrade) {
            mcp.disconnect_blocked_servers().await;
        }
        if outcome.catalog_changed && !outcome.deltas.is_empty() {
            self.bus.publish(
                "capabilities.delta",
                RuntimeEventSource::Control,
                RuntimeEventScope::System,
                json!({
                    "capabilityRevision": outcome.snapshot.capability_revision,
                    "deltas": outcome.deltas,
                }),
            );
        }
    }
}

fn delta_sort_priority(kind: &str) -> u8 {
    match kind {
        "disabled" | "removed" => 0,
        "policy_changed" => 1,
        "updated" => 2,
        _ => 3,
    }
}

fn delta_visible_to_scope(
    capabilities: &CapabilityStore,
    d: &CapabilityDelta,
    agent_id: Option<&str>,
    site_domain: Option<&str>,
    agent_pol: Option<&str>,
) -> bool {
    if matches!(d.kind.as_str(), "disabled" | "removed" | "policy_changed") {
        return true;
    }
    match d.capability_type.as_str() {
        "skill" => {
            capabilities
                .evaluate_skill_policy(&d.capability_id, agent_id, site_domain, agent_pol)
                .decision
                != CapabilityDecision::Deny
        }
        "tool" => {
            capabilities
                .evaluate_tool_policy(&d.capability_id, agent_id, site_domain, agent_pol)
                .decision
                != CapabilityDecision::Deny
        }
        "mcp" => {
            capabilities
                .evaluate_mcp_policy(&d.capability_id, agent_id, site_domain, agent_pol)
                .decision
                != CapabilityDecision::Deny
        }
        _ => true,
    }
}

fn format_compact_delta_notice(
    prev_rev: u64,
    cur_rev: u64,
    full_resync_required: bool,
    deltas: &[CapabilityDelta],
    revoked_loaded_skills: &[String],
) -> String {
    let mut parts = Vec::new();
    for d in deltas.iter().take(12) {
        parts.push(format!(
            "[{}:{} {} ({})]",
            d.capability_type, d.kind, d.name, d.capability_id
        ));
    }
    let truncated_count = deltas.len().saturating_sub(12);
    let mut msg = if parts.is_empty() {
        format!("QioQio Capability Revision updated ({prev_rev} -> {cur_rev}).")
    } else {
        format!(
            "QioQio Capability Revision updated ({prev_rev} -> {cur_rev}): {}.",
            parts.join(", ")
        )
    };
    if truncated_count > 0 {
        msg.push_str(&format!(
            " (+{truncated_count} more changes truncated; call qioqio.capabilities.list for full catalog)"
        ));
    }
    if full_resync_required {
        msg.push_str(
            " FULL RESYNC REQUIRED: session was LRU-evicted or delta history compacted since last sync; call qioqio.capabilities.list before relying on cached catalog.",
        );
    }
    if !revoked_loaded_skills.is_empty() {
        msg.push_str(&format!(
            " Previously loaded skills revoked from active use: {} (already emitted historical assistant/context text cannot be physically erased, but future tool/skill calls are strictly blocked).",
            revoked_loaded_skills.join(", ")
        ));
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::CapabilityStore;
    use std::fs;
    use std::path::PathBuf;

    #[tokio::test]
    async fn bounds_512_sessions_computes_deltas_and_cascades_revocation() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-sync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/helper")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/helper/SKILL.md"),
            "---\nname: helper\n---\nHelper instructions\n",
        )
        .unwrap();

        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(SkillRuntime::new(Arc::clone(&caps), skills_dir.clone()));
        let plane = Arc::new(qioqio_gateway::PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(crate::requests::RequestStore::new());
        let process: Arc<dyn qioqio_platform::process::ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(EventBus::new(128));
        let tool_rt = ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: Arc::clone(&skill_rt),
            plane,
            agents,
            requests,
            process,
            bus: Arc::clone(&bus),
        });
        let sync = CapabilitySyncService::new(
            Arc::clone(&caps),
            Arc::clone(&skill_rt),
            Arc::clone(&tool_rt),
            Arc::clone(&bus),
        );

        caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            1_000,
        );
        let sid = caps.snapshot().skills[0].id.clone();

        // Register 600 sessions -> bounded to 512!
        for i in 0..600 {
            let _ = sync.register_or_touch_session(&format!("sess-{i}"), None, None);
        }
        assert_eq!(sync.active_session_count(), MAX_SYNC_SESSIONS);

        // Active session loads skill, initially zero delta
        let _ = sync.register_or_touch_session("active-1", None, None);
        let _loaded = skill_rt.load_skill(&sid, None, None, None).unwrap();
        sync.record_loaded_skill("active-1", &sid);
        assert!(sync.sync_delta_for_session("active-1").is_none());

        // Disable skill -> on_capability_outcome cascades cache eviction + delta notice
        let (_gov, outcome) = caps.set_item_enabled("skill", &sid, false, 2_000).unwrap();
        sync.on_capability_outcome(&outcome).await;

        let delta = sync.sync_delta_for_session("active-1").unwrap();
        assert_eq!(delta.revoked_loaded_skills, vec![sid.clone()]);
        assert!(delta.compact_notice.contains("revoked"));
        assert!(skill_rt.load_skill(&sid, None, None, None).is_err());

        // Reading again yields None until another real catalog change occurs
        assert!(sync.sync_delta_for_session("active-1").is_none());

        // Single-session dynamic enable -> disable -> re-enable lifecycle!
        caps.set_item_enabled("skill", &sid, true, 3_000).unwrap();
        let (_gov2, outcome2) = caps.set_item_enabled("skill", &sid, false, 3_100).unwrap();
        sync.on_capability_outcome(&outcome2).await;
        let (_gov3, outcome3) = caps.set_item_enabled("skill", &sid, true, 3_200).unwrap();
        sync.on_capability_outcome(&outcome3).await;
        let d_re = sync.sync_delta_for_session("active-1").unwrap();
        assert!(!d_re.full_resync_required);
        assert!(d_re.deltas.iter().any(|d| d.capability_id == sid));
        assert!(skill_rt.load_skill(&sid, None, None, None).is_ok());

        // Evicted session (sess-0 was pushed out by 600 sessions > MAX_SYNC_SESSIONS)
        // must explicitly get full_resync_required = true when re-entering!
        let evicted = sync.sync_delta_for_session("sess-0").unwrap();
        assert!(evicted.full_resync_required);
        assert!(evicted.compact_notice.contains("FULL RESYNC REQUIRED"));

        let _: PathBuf = tmp.clone();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn scopes_deltas_orders_revocations_first_and_flags_truncation_and_gap() {
        let tmp = std::env::temp_dir().join(format!("qioqio-cap-sync-edge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/alpha")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/alpha/SKILL.md"),
            "---\nname: alpha\n---\nAlpha\n",
        )
        .unwrap();

        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(SkillRuntime::new(Arc::clone(&caps), skills_dir.clone()));
        let plane = Arc::new(qioqio_gateway::PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(crate::requests::RequestStore::new());
        let process: Arc<dyn qioqio_platform::process::ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(EventBus::new(128));
        let tool_rt = ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: Arc::clone(&skill_rt),
            plane: Arc::clone(&plane),
            agents: Arc::clone(&agents),
            requests,
            process,
            bus: Arc::clone(&bus),
        });
        let sync = CapabilitySyncService::new(
            Arc::clone(&caps),
            Arc::clone(&skill_rt),
            Arc::clone(&tool_rt),
            Arc::clone(&bus),
        );

        caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            1_000,
        );
        let alpha_id = caps.snapshot().skills[0].id.clone();

        // Scope session on blocked.example.com (websites sets skill_policy = deny)
        let mut gov = caps.snapshot().governance;
        gov.policies.websites = vec![crate::capabilities::WebsiteCapabilityPolicy {
            id: "w-blocked".into(),
            domain: "blocked.example.com".into(),
            skill_policy: "deny".into(),
            tool_policy: "allow".into(),
            mcp_policy: "allow".into(),
            enabled: true,
            note: None,
        }];
        caps.update_governance(gov, None).unwrap();

        let _ = sync.register_or_touch_session("scoped-site", None, Some("blocked.example.com"));
        let _ = sync.register_or_touch_session("open-site", None, Some("open.example.com"));

        // Add 15 new skills so delta history > 12 (tests truncation notice + revocation-first!)
        for i in 0..15 {
            let dir = skills_dir.join(format!("extra-{i:02}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: extra-{i:02}\n---\nExtra {i}\n"),
            )
            .unwrap();
        }
        caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            2_000,
        );
        // Then revoke alpha right after additions
        let (_gov, _) = caps
            .set_item_enabled("skill", &alpha_id, false, 3_000)
            .unwrap();

        // open-site sees revocations BEFORE additions + explicit (+N more changes truncated)
        let d_open = sync.sync_delta_for_session("open-site").unwrap();
        assert!(matches!(
            d_open.deltas[0].kind.as_str(),
            "disabled" | "removed"
        ));
        assert!(d_open.compact_notice.contains("more changes truncated"));

        // blocked.example.com filters out `added` skills it cannot access, yet STILL receives revocations!
        let d_scoped = sync.sync_delta_for_session("scoped-site").unwrap();
        assert!(
            !d_scoped
                .deltas
                .iter()
                .any(|d| d.kind == "added" && d.capability_type == "skill")
        );
        assert!(d_scoped.deltas.iter().any(|d| d.capability_id == alpha_id));

        let _ = fs::remove_dir_all(&tmp);
    }
}
