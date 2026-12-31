//! `DesktopStore` and `AppState` orchestration for Dual-Tier Deep Research (`research-fast` &
//! `deep-research`), non-destructive mid-run leader steering, live channel readiness, and
//! `RightDockTab::Research` state.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::Context;
use uuid::Uuid;

use crate::domain::{
    DEFAULT_DESKTOP_SCENARIO_ID, ResearchTier, RightDockTab, ThreadId, TimelineItem, ToastLevel,
    ToolKind, ToolStatus, WorkLogEntry, normalize_desktop_scenario_id,
};
use crate::i18n::{Locale, tr};
use crate::infra::config::{
    DesktopConfig, WebResearchDesktopSettings, is_forbidden_web_ai_site,
};
use crate::state::research::{
    CitationVerificationStatus, ResearchChallengeNotice, ResearchPanelSnapshot, ResearchSubTab,
    detect_human_action_required, project_research_snapshot,
};

use super::{AppState, DesktopStore, upsert_work_log_and_segment};

#[derive(Clone, Debug)]
struct CachedResearchSnapshot {
    workdir: Option<PathBuf>,
    thread_id: Option<ThreadId>,
    bb_seq: u64,
    rev_seq: u64,
    snapshot: ResearchPanelSnapshot,
}

/// Summary of active API + browser-extension research channels for Composer footer & Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchChannelReadiness {
    pub api_ready: bool,
    pub deepseek_key_reused: bool,
    pub extension_paired: bool,
    pub extension_online: bool,
    pub summary_line: String,
    pub detail_line: String,
}

/// Transient UI state for `RightDockTab::Research`.
#[derive(Clone, Debug)]
pub struct ResearchUiState {
    pub sub_tab: ResearchSubTab,
    pub search_query: String,
    pub status_filter: Option<CitationVerificationStatus>,
    pub expanded_source_index: Option<usize>,
    pub pending_source_jump: Option<usize>,
    pub highlighted_source_index: Option<usize>,
    pub challenge_notices: HashMap<ThreadId, Vec<ResearchChallengeNotice>>,
    pub auto_opened_reports: HashMap<ThreadId, u64>,
    pub revision_seq: u64,
    cache: Arc<Mutex<Option<CachedResearchSnapshot>>>,
}

impl Default for ResearchUiState {
    fn default() -> Self {
        Self {
            sub_tab: ResearchSubTab::Plan,
            search_query: String::new(),
            status_filter: None,
            expanded_source_index: None,
            highlighted_source_index: None,
            pending_source_jump: None,
            challenge_notices: HashMap::new(),
            auto_opened_reports: HashMap::new(),
            revision_seq: 0,
            cache: Arc::new(Mutex::new(None)),
        }
    }
}

impl ResearchUiState {
    pub fn invalidate(&mut self) {
        self.revision_seq = self.revision_seq.saturating_add(1);
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    pub fn reset_thread_transient(&mut self) {
        self.sub_tab = ResearchSubTab::Plan;
        self.search_query.clear();
        self.status_filter = None;
        self.pending_source_jump = None;
        self.expanded_source_index = None;
        self.highlighted_source_index = None;
        self.invalidate();
    }
}

impl DesktopStore {
    /// Returns the active thread's explicit research tier (`Off` | `Fast` | `Deep`).
    #[must_use]
    pub fn active_research_tier(&self) -> ResearchTier {
        if let Some(thread) = self.active_thread() {
            ResearchTier::from_scenario_id(thread.scenario_id.as_deref())
        } else {
            self.draft_research_tier
        }
    }

    /// Updates the active thread's (or pre-thread draft's) research tier, persisting to SQLite.
    pub fn set_active_research_tier(&mut self, tier: ResearchTier) {
        let Some(tid) = self.active_thread_id.clone() else {
            self.draft_research_tier = tier;
            return;
        };
        let next_scenario = match tier {
            ResearchTier::Off => {
                let current = self
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .and_then(|t| t.scenario_id.as_deref());
                if ResearchTier::from_scenario_id(current).is_active() {
                    Some(DEFAULT_DESKTOP_SCENARIO_ID.to_owned())
                } else {
                    None
                }
            }
            ResearchTier::Fast => Some("research-fast".to_owned()),
            ResearchTier::Deep => Some("deep-research".to_owned()),
        };
        if let Some(sc) = next_scenario {
            self.set_thread_scenario(&tid, &sc);
        }
        self.research_ui.invalidate();
    }

    /// Returns the cached read-only [`ResearchPanelSnapshot`] for the active thread.
    #[must_use]
    pub fn active_research_snapshot(&self) -> ResearchPanelSnapshot {
        let wd = self.active_workdir();
        let tid = self.active_thread_id.clone();
        let bb_seq = self.blackboard_ui.mutation_seq;
        let rev_seq = self.research_ui.revision_seq;
        if let Ok(guard) = self.research_ui.cache.lock()
            && let Some(ref cached) = *guard
            && cached.workdir == wd
            && cached.thread_id == tid
            && cached.bb_seq == bb_seq
            && cached.rev_seq == rev_seq
        {
            return cached.snapshot.clone();
        }
        // Legacy workspace-wide blackboards have no session ownership (local threads only;
        // Remote-SSH snapshots are already strictly keyed by `thread_id`).
        let mut bb = self.active_blackboard_snapshot();
        if self.active_remote_ssh_target().is_none()
            && bb.store_path.as_deref().is_some_and(|path| {
                path.parent() != self.active_thread_session_dir().as_deref()
            })
        {
            bb = Default::default();
        }
        let status_frontier = self
            .active_local_session_status()
            .filter(|s| s.frontier_total > 0)
            .map(|s| (s.frontier_covered, s.frontier_total));
        let mut scoped_id = tid.clone();
        if self.active_research_tier() == ResearchTier::Fast {
            // A prior Deep turn may have left its nested report and verdict on the board.
            // Neither identifies the current Fast turn.
            bb.entries.retain(|e| !matches!(e.key.as_str(), "research/meta" | "research/verification"));
            if let Some(thread) = tid.as_deref()
                && let Some(runtime_id) = crate::state::research::fast_runtime_id(
                    &self.thread_session_dir(thread), thread,
                )
            {
                scoped_id = Some(runtime_id);
            }
        }
        let snap = project_research_snapshot(&bb, wd.as_deref(), scoped_id.as_deref(), status_frontier);
        if let Ok(mut guard) = self.research_ui.cache.lock() {
            *guard = Some(CachedResearchSnapshot {
                workdir: wd,
                thread_id: tid,
                bb_seq,
                rev_seq,
                snapshot: snap.clone(),
            });
        }
        snap
    }

    pub fn invalidate_research_snapshot(&mut self) {
        self.research_ui.invalidate();
    }

    /// Opens `RightDockTab::Research`, optionally selecting a sub-tab (`Plan` / `Sources` / `Report`).
    pub fn open_research_panel(&mut self, sub_tab: Option<ResearchSubTab>) {
        self.primary_mode = super::PrimaryMode::Workspace;
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.web_expanded = false;
        self.child_review_expanded = false;
        self.set_file_preview_expanded(false);
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::Research;
        self.remember_dock_item(super::right_tabs::DockItem::Tool(RightDockTab::Research));
        if let Some(tab) = sub_tab {
            self.research_ui.sub_tab = tab;
        }
        self.research_ui.invalidate();
    }

    /// Opens `RightDockTab::Research -> Sources` and highlights/expands 1-based citation `index`.
    pub fn open_research_source(&mut self, index: usize) {
        self.open_research_panel(Some(ResearchSubTab::Sources));
        self.research_ui.highlighted_source_index = Some(index);
        self.research_ui.expanded_source_index = Some(index);
        let snapshot = self.active_research_snapshot();
        if let Some(source) = snapshot.sources.iter().find(|source| source.index == index) {
            if !source.matches_search(&self.research_ui.search_query) {
                self.research_ui.search_query.clear();
            }
            if self.research_ui.status_filter.is_some_and(|status| source.verification != status) {
                self.research_ui.status_filter = None;
            }
        }
        self.research_ui.pending_source_jump = Some(index);
    }

    pub fn take_research_source_jump(&mut self) -> Option<usize> {
        let index = self.research_ui.pending_source_jump.take()?;
        let snapshot = self.active_research_snapshot();
        snapshot.sources.iter()
            .filter(|source| source.matches_search(&self.research_ui.search_query)
                && self.research_ui.status_filter.is_none_or(|status| source.verification == status))
            .position(|source| source.index == index)
    }

    /// Tier-2 (`deep-research`) delivery: automatically slides open `Research -> Report` when
    /// `report.md` is created or updated with a newer revision. Tier-1 (`research-fast`) never
    /// forces the right dock open.
    pub fn maybe_auto_open_deep_research_report(&mut self, thread_id: &str) {
        if self.active_thread_id.as_deref() != Some(thread_id) {
            return;
        }
        let is_deep = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.scenario_id.as_deref())
            .is_some_and(|sc| normalize_desktop_scenario_id(sc) == "deep-research");
        if !is_deep {
            return;
        }
        self.research_ui.invalidate();
        let snap = self.active_research_snapshot();
        if !snap.has_report() {
            return;
        }
        let rev = snap.report_modified_ms.unwrap_or_else(|| {
            snap.report_markdown.as_deref().map_or(0, str::len) as u64
        });
        let prev = self.research_ui.auto_opened_reports.get(thread_id).copied();
        if prev != Some(rev) {
            self.research_ui
                .auto_opened_reports
                .insert(thread_id.to_owned(), rev);
            self.open_research_panel(Some(ResearchSubTab::Report));
        }
    }

    /// Records a dismissible non-blocking browser verification notice when tool output contains
    /// `human_action_required`.
    pub fn record_research_challenge_if_any(
        &mut self,
        thread_id: &str,
        tool_name: &str,
        output: &str,
    ) {
        let Some((url, message)) = detect_human_action_required(tool_name, output) else {
            return;
        };
        let list = self
            .research_ui
            .challenge_notices
            .entry(thread_id.to_owned())
            .or_default();
        if list.iter().any(|n| !n.dismissed && n.url == url) {
            return;
        }
        list.push(ResearchChallengeNotice {
            id: format!("challenge-{}", &Uuid::new_v4().to_string()[..8]),
            url,
            message,
            dismissed: false,
        });
    }

    #[must_use]
    pub fn active_research_challenges(&self) -> Vec<ResearchChallengeNotice> {
        let Some(tid) = self.active_thread_id.as_deref() else {
            return Vec::new();
        };
        self.research_ui
            .challenge_notices
            .get(tid)
            .map(|list| list.iter().filter(|n| !n.dismissed).cloned().collect())
            .unwrap_or_default()
    }

    pub fn dismiss_research_challenge(&mut self, notice_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        if let Some(list) = self.research_ui.challenge_notices.get_mut(&tid) {
            for item in list.iter_mut() {
                if item.id == notice_id {
                    item.dismissed = true;
                }
            }
        }
    }

    /// Appends a subtle lightweight Steering record into the active streaming turn and commits
    /// atomically via `commit_thread_and_timeline` (rolling back UI state on DB failure).
    pub fn record_mid_run_steer_note(&mut self, thread_id: &str, prompt: &str) -> bool {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return false;
        }
        let locale = self.active_locale();
        let prev_timeline = self.timelines.get(thread_id).cloned();
        let entry = WorkLogEntry {
            id: format!("steer-{}", &Uuid::new_v4().to_string()[..8]),
            kind: ToolKind::Blackboard,
            title: tr(locale, "Steer", "纠偏").to_owned(),
            target: trimmed.chars().take(120).collect(),
            status: ToolStatus::Success,
            duration_ms: 0,
            summary: tr(locale, "Mid-run steering sent", "已发送运行中纠偏").to_owned(),
            detail_output: trimmed.to_owned(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let mut updated = false;
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items.iter_mut().rev() {
                if let TimelineItem::AssistantTurn {
                    work_log,
                    segments,
                    ..
                } = item
                {
                    upsert_work_log_and_segment(work_log, segments, entry);
                    updated = true;
                    break;
                }
            }
        }
        if !updated {
            return false;
        }
        if let Some(thread) = self.threads.iter().find(|t| t.id == thread_id).cloned()
            && let Some(items) = self.timelines.get(thread_id)
            && let Err(err) = self.db.commit_thread_and_timeline(&thread, items)
        {
            if let Some(prev) = prev_timeline {
                self.timelines.insert(thread_id.to_owned(), prev);
            }
            self.push_toast(
                ToastLevel::Error,
                tr(
                    locale,
                    "Failed saving steering note to Desktop DB",
                    "保存纠偏记录至桌面数据库失败",
                ),
                Some(err.to_string()),
            );
            return false;
        }
        true
    }

    /// Returns `true` when DeepSeek API credentials are configured via `qioqiod` providers,
    /// environment variables, or `$QIOQIO_HOME/credentials.toml`.
    #[must_use]
    pub fn has_deepseek_search_key_ready(&self) -> bool {
        if self.live_providers.iter().any(|p| {
            p.enabled
                && p.key_stored
                && (p.id.to_ascii_lowercase().contains("deepseek")
                    || p.name.to_ascii_lowercase().contains("deepseek")
                    || p.base_url.to_ascii_lowercase().contains("deepseek"))
        }) {
            return true;
        }
        for key in ["QIOQIO_SEARCH_DEEPSEEK_API_KEY", "DEEPSEEK_API_KEY"] {
            if std::env::var(key)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
            {
                return true;
            }
        }
        let creds_path = DesktopConfig::qioqio_home_dir().join("credentials.toml");
        std::fs::read_to_string(creds_path)
            .ok()
            .and_then(|raw| toml::from_str::<toml::Value>(&raw).ok())
            .and_then(|val| {
                val.get("providers")?
                    .get("deepseek")?
                    .get("api_key")?
                    .as_str()
                    .map(|s| !s.trim().is_empty())
            })
            .unwrap_or(false)
    }

    /// Computes honest live retrieval channel readiness for Composer footer & Environment check.
    #[must_use]
    pub fn research_channel_readiness(&self, locale: Locale) -> ResearchChannelReadiness {
        let deepseek_ready = self.has_deepseek_search_key_ready();
        let other_api_ready = [
            "QIOQIO_SEARCH_BIGMODEL_API_KEY",
            "QIOQIO_SEARCH_ZHIPU_API_KEY",
            "BIGMODEL_API_KEY",
            "ZHIPU_API_KEY",
            "ZHIPUAI_API_KEY",
            "TAVILY_API_KEY",
            "BRAVE_API_KEY",
            "EXA_API_KEY",
        ]
            .iter()
            .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()))
            || self.live_providers.iter().any(|p| {
                p.enabled
                    && p.key_stored
                    && (p.id.to_ascii_lowercase().contains("zhipu")
                        || p.id.to_ascii_lowercase().contains("bigmodel")
                        || p.base_url.to_ascii_lowercase().contains("bigmodel"))
            })
            || self.config.web_research.searxng_url.is_some()
            || self.config.web_research.custom_search_url.is_some();
        let api_ready = deepseek_ready || other_api_ready;
        let ext = self.live_research_extension_status.as_ref();
        let extension_paired = ext.is_some_and(|s| s.paired);
        let extension_online = ext.is_some_and(|s| s.online);

        let api_label = if deepseek_ready {
            tr(locale, "DeepSeek Search ready", "DeepSeek 搜索已就绪")
        } else if other_api_ready {
            tr(locale, "Search API ready", "搜索 API 已就绪")
        } else {
            tr(locale, "No search API key", "未配置搜索 API 密钥")
        };
        let ext_label = if !self.config.web_research.browser_research_enabled {
            tr(locale, "Browser assist off", "浏览器辅助已关闭")
        } else if extension_online {
            tr(locale, "Extension online", "浏览器扩展在线")
        } else if extension_paired {
            tr(locale, "Extension paired (idle)", "扩展已配对（离线）")
        } else {
            tr(locale, "Extension offline", "浏览器扩展离线")
        };

        let summary_line = format!("{api_label} · {ext_label}");
        let detail_line = if api_ready && extension_online {
            tr(
                locale,
                "API-first search with live browser extension fallback enabled.",
                "API 优先检索，遇到动态页或限流时自动升级浏览器扩展。",
            )
            .to_owned()
        } else if api_ready {
            tr(
                locale,
                "Search API is ready; pair the browser extension for JS-rendered pages and Web AI assist.",
                "搜索 API 已就绪；配对浏览器扩展后可支持动态网页与网页 AI 交叉检索。",
            )
            .to_owned()
        } else if extension_online && self.config.web_research.browser_research_enabled {
            tr(
                locale,
                "Using paired browser extension & public academic sources (no API key required).",
                "零密钥模式：将使用在线浏览器扩展与公开学术源执行检索。",
            )
            .to_owned()
        } else {
            tr(
                locale,
                "Configure DeepSeek/Search API or connect the browser extension in Settings.",
                "请在设置中配置 DeepSeek / 搜索 API，或连接浏览器扩展以启用全网检索。",
            )
            .to_owned()
        };

        ResearchChannelReadiness {
            api_ready,
            deepseek_key_reused: deepseek_ready,
            extension_paired,
            extension_online,
            summary_line,
            detail_line,
        }
    }

    /// Collects sanitized `WebResearchDesktopSettings` environment variables for `desktop-stdio`.
    #[must_use]
    pub fn collect_web_research_env_vars(&self) -> Vec<(String, String)> {
        let mut envs = Vec::new();
        let wr = &self.config.web_research;
        if let Some(url) = wr.deepseek_search_base_url.as_deref() {
            envs.push(("QIOQIO_SEARCH_DEEPSEEK_BASE_URL".to_owned(), url.to_owned()));
        }
        if let Some(url) = wr.searxng_url.as_deref() {
            envs.push(("SEARXNG_URL".to_owned(), url.to_owned()));
        }
        if let Some(url) = wr.custom_search_url.as_deref() {
            envs.push(("QIOQIO_CUSTOM_SEARCH_URL".to_owned(), url.to_owned()));
        }
        let clean_sites: Vec<&str> = wr
            .allowed_web_ai_sites
            .iter()
            .map(String::as_str)
            .filter(|s| !is_forbidden_web_ai_site(s))
            .collect();
        if !clean_sites.is_empty() {
            envs.push((
                "QIOQIO_RESEARCH_ALLOWED_WEB_AI_SITES".to_owned(),
                clean_sites.join(","),
            ));
        }
        if !wr.blocked_domains.is_empty() {
            envs.push((
                "QIOQIO_RESEARCH_BLOCKED_DOMAINS".to_owned(),
                wr.blocked_domains.join(","),
            ));
        }
        envs
    }

    /// Materializes a scoped `--profile-overlay` TOML for `web_research` settings without
    /// toggling `enabled = true` on non-research profiles (zero TSecBench / cyber perturbation).
    #[must_use]
    pub fn materialize_thread_web_research_overlay(&self, thread_id: &str) -> Option<PathBuf> {
        let wr = &self.config.web_research;
        let is_research_scenario = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.scenario_id.as_deref())
            .is_some_and(|sc| ResearchTier::from_scenario_id(Some(sc)).is_active());
        let is_customized = wr.primary_search_provider != "auto"
            || !wr.browser_research_enabled
            || !wr.browser_web_ai_enabled
            || wr.deepseek_search_base_url.is_some();
        if !is_research_scenario && !is_customized {
            return None;
        }
        let session_dir = self.thread_session_dir(thread_id);
        let overlay_path = session_dir.join("desktop-web-research-overlay.toml");
        if std::fs::create_dir_all(&session_dir).is_err() {
            return None;
        }
        let mut body = format!(
            "[plugins.config.web_research]\nprimary_provider = {:?}\nenable_browser_extension = {}\nenable_web_ai_assist = {}\n",
            wr.primary_search_provider, wr.browser_research_enabled, wr.browser_web_ai_enabled
        );
        if let Some(base) = wr.deepseek_search_base_url.as_deref() {
            body.push_str(&format!("deepseek_search_base_url = {:?}\n", base));
        }
        let tmp_path = session_dir.join(".desktop-web-research-overlay.toml.tmp");
        let wrote = (std::fs::write(&tmp_path, &body).is_ok()
            && std::fs::rename(&tmp_path, &overlay_path).is_ok())
            || std::fs::write(&overlay_path, &body).is_ok();
        wrote.then_some(overlay_path)
    }

    /// Persists sanitized `WebResearchDesktopSettings` into `desktop.toml`.
    pub fn save_web_research_settings(&mut self, mut settings: WebResearchDesktopSettings) {
        settings.sanitize();
        self.config.web_research = settings;
        let _ = self.config.save(&self.config_path);
    }
}

impl AppState {
    /// Selects a research tier (`Off` | `Fast` | `Deep`) for the active thread (or draft),
    /// synchronizing an already-initialized hosted session when present.
    pub fn select_research_tier(&mut self, tier: ResearchTier, cx: &mut Context<Self>) {
        self.store.set_active_research_tier(tier);
        if let Some(tid) = self.store.active_thread_id.clone() {
            let session_exists = self
                .store
                .thread_session_dir(&tid)
                .join("desktop-session.json")
                .is_file();
            if session_exists
                && !self.store.config.use_in_memory_db
                && !self.store.is_local_session_busy(&tid)
                && self.store.active_harness_bridge.is_none()
            {
                let target = tier.scenario_id().unwrap_or(DEFAULT_DESKTOP_SCENARIO_ID);
                self.switch_local_scenario(target, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Non-destructively steers the active running turn (either attached `HarnessSessionBridge`
    /// via `ClientFrame::Steer` or primary `desktop-stdio` via `LocalSessionInput::Steer`),
    /// recording a subtle Steering note without killing in-flight subagents.
    pub fn steer_active_turn(&mut self, prompt: String, cx: &mut Context<Self>) -> bool {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(tid) = self.store.active_thread_id.clone() else {
            return false;
        };
        let locale = self.store.active_locale();

        let delivered = if let Some(bridge) = self.store.active_harness_bridge.clone() {
            match bridge.send_steer(None, trimmed.to_owned()) {
                Ok(()) => true,
                Err(err) => {
                    self.store.push_toast(
                        ToastLevel::Error,
                        tr(locale, "Steering failed", "发送纠偏失败"),
                        Some(err.to_string()),
                    );
                    cx.notify();
                    return false;
                }
            }
        } else if let Some(handle) = self.store.local_sessions.get(&tid) {
            handle.send_steer(trimmed)
        } else {
            self.store.config.use_in_memory_db
                && self
                    .store
                    .active_thread()
                    .is_some_and(|t| t.status.is_active_work())
        };

        if !delivered {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "No active turn available to steer",
                    "当前没有运行中的回合可纠偏",
                ),
                None,
            );
            cx.notify();
            return false;
        }

        let _ = self.store.record_mid_run_steer_note(&tid, trimmed);
        cx.notify();
        true
    }

    /// User-initiated probe from Settings: discovers local `qioqiod` or warns if offline, then probes.
    pub fn probe_research_extension_status_interactive(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_live_gateway_or_warn(
            "Start qioqiod before probing browser extension status.",
            "请先启动 qioqiod 后再检测浏览器扩展连接状态。",
            cx,
        ) {
            return;
        }
        self.refresh_research_extension_status(cx);
    }

    /// Probes `GET /api/v1/research/extension-status` on `qioqiod` without blocking the UI thread.
    pub fn refresh_research_extension_status(&self, cx: &mut Context<Self>) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.fetch_research_extension_status().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(status)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_research_extension_status = Some(status);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "research_tests.rs"]
mod tests;
