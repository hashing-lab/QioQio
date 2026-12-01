use std::path::PathBuf;
use std::time::Instant;

use qioqio_core::{EventId, ReasoningEffort};
use qioqio_profiles::{ProfileConfig, QioqioHome, UserAuxConfig};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use crate::auth::model_discovery::{DiscoveredModel, collect_local_model_candidates};
use crate::auth::scanner::ScannerEnv;
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::clipboard_notify::{encode_osc52, extract_last_code_or_reply};
use crate::interactive::controller::{RunUiState, SessionMetrics};
use crate::interactive::curate::CuratorPlan;
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::distill_patch::PendingSkillPatch;
use crate::interactive::file_picker::list_workspace_files;
pub use crate::interactive::hitl::PendingHitlModal;
use crate::interactive::hud::SwarmHudState;
use crate::interactive::interception::InterceptionBanner;
use crate::interactive::mode_switch::{InteractionMode, Turn05Banner};
use crate::interactive::onboarding::OnboardingSession;
use crate::interactive::palette::{
    PaletteMode, PaletteState, build_command_palette_items, build_effort_picker_items,
    build_file_picker_items, build_model_picker_items, build_plugins_palette_items,
    build_provider_picker_items, build_rewind_mode_items, build_rewind_timeline_items,
    build_session_picker_items, build_settings_palette_items,
};
use crate::interactive::slash_pickers::{
    build_focus_picker_items, build_hud_picker_items, build_kill_picker_items,
    build_lang_picker_items, build_login_picker_items, build_logout_picker_items,
    build_mode_picker_items, build_plan_picker_items, build_rich_model_picker_items,
    build_team_picker_items, make_option_picker_state,
};
use crate::interactive::paste_pill::{PastePill, insert_pasted_text, take_expanded_text};
use crate::interactive::rewind::RewindTurnNode;
use crate::interactive::session_ops::SessionSummary;
use crate::interactive::settings::{
    PendingSettingsDiff, SettingScope, load_default_model_and_effort_from_home,
    load_user_aux_from_home, push_recent_model,
};
pub use crate::interactive::tui_text::{TranscriptItem, VisibleSlice, wrap_transcript_item};

/// In-progress mouse drag selection over the rendered screen, in terminal cell coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseSelection {
    pub start: Position,
    pub end: Position,
}

impl MouseSelection {
    /// Normalized inclusive cell bounds as `(x0, y0, x1, y1)`.
    fn bounds(self) -> (u16, u16, u16, u16) {
        let (x0, x1) = if self.start.x <= self.end.x {
            (self.start.x, self.end.x)
        } else {
            (self.end.x, self.start.x)
        };
        let (y0, y1) = if self.start.y <= self.end.y {
            (self.start.y, self.end.y)
        } else {
            (self.end.y, self.start.y)
        };
        (x0, y0, x1, y1)
    }

    fn to_rect(self) -> Rect {
        let (x0, y0, x1, y1) = self.bounds();
        let width = (u32::from(x1) - u32::from(x0) + 1).min(u32::from(u16::MAX)) as u16;
        let height = (u32::from(y1) - u32::from(y0) + 1).min(u32::from(u16::MAX)) as u16;
        Rect::new(x0, y0, width, height)
    }
}

/// Cell style applied to the in-progress mouse drag selection (reverses each cell's colors).
pub const MOUSE_SELECTION_STYLE: ratatui::style::Style = ratatui::style::Style::new()
    .add_modifier(ratatui::style::Modifier::REVERSED);

/// Complete UI state for the `ratatui` interactive `chat` frontend.
pub struct ChatAppState {
    pub metrics: SessionMetrics,
    pub run_state: RunUiState,
    pub items: Vec<TranscriptItem>,
    pub(super) cumulative_rows: Vec<usize>,
    pub(super) cached_width: u16,
    pub(super) last_viewport_height: usize,
    pub scroll_from_bottom: usize,
    pub auto_follow: bool,
    pub mouse_captured: bool,
    pub mouse_selection: Option<MouseSelection>,
    /// Snapshot of the last fully rendered frame, so mouse copy can read screen text between draws.
    screen: Buffer,
    pub should_quit: bool,
    pub input: String,
    pub cursor_byte: usize,
    pub pending_hitl: Option<PendingHitlModal>,
    pub onboarding: Option<OnboardingSession>,
    pub palette: Option<PaletteState>,
    pub pending_nl_diff: Option<PendingSettingsDiff>,
    pub pending_distill: Option<PendingDistillSkill>,
    pub pending_curate: Option<CuratorPlan>,
    pub pending_skill_patch: Option<PendingSkillPatch>,
    /// Non-blocking idle suggestion to run `/curate` (rendered above the composer).
    pub curate_hint: Option<String>,
    pub pending_interception: Option<InterceptionBanner>,
    pub pending_repair: Option<crate::interactive::session_repair::PendingRepair>,
    pub sandbox_status: Option<qioqio_plugins::m06_sandbox_isolation::SandboxStatus>,
    pub profile_snapshot: ProfileConfig,
    pub user_aux: UserAuxConfig,
    pub active_scope: SettingScope,
    pub synced_scope: SettingScope,
    pub locale: Locale,
    pub qioqio_home: PathBuf,
    pub qioqio_home_explicit: bool,
    pub(super) recent_models_overridden: bool,
    pub focused_collapsible: Option<usize>,
    pub last_ctrl_c: Option<Instant>,
    pub transient_notice: Option<String>,
    pub hud: SwarmHudState,
    pub workdir: Option<PathBuf>,
    pub session_dir: Option<PathBuf>,
    pub explicit_untrusted: bool,
    pub profile_implied_untrusted: bool,
    pub untrusted_repo: bool,
    pub paste_pills: Vec<PastePill>,
    pub rewind_nodes: Vec<RewindTurnNode>,
    pub interaction_mode: InteractionMode,
    pub plan_mode_active: bool,
    pub turn05_banner: Option<Turn05Banner>,
    pub live_models_cache: Vec<DiscoveredModel>,
    pub fetching_live_models: bool,
    pub(super) wrap_recompute_count: usize,
}

impl ChatAppState {
    pub fn new(initial_metrics: SessionMetrics) -> Self {
        let qioqio_home = if cfg!(test) {
            PathBuf::from(".qioqio")
        } else {
            QioqioHome::resolve(None)
        };
        let mut profile_snapshot = ProfileConfig::default();
        if !initial_metrics.model.trim().is_empty() {
            profile_snapshot.model.default_model = initial_metrics.model.clone();
        }
        Self {
            metrics: initial_metrics,
            run_state: RunUiState::Idle,
            items: Vec::new(),
            cumulative_rows: Vec::new(),
            cached_width: 0,
            last_viewport_height: 20,
            scroll_from_bottom: 0,
            auto_follow: true,
            mouse_captured: true,
            mouse_selection: None,
            screen: Buffer::default(),
            should_quit: false,
            input: String::new(),
            cursor_byte: 0,
            pending_hitl: None,
            onboarding: None,
            palette: None,
            pending_nl_diff: None,
            pending_distill: None,
            pending_curate: None,
            pending_skill_patch: None,
            curate_hint: None,
            pending_interception: None,
            pending_repair: None,
            sandbox_status: None,
            profile_snapshot,
            user_aux: UserAuxConfig::default(),
            active_scope: SettingScope::Session,
            synced_scope: SettingScope::Session,
            locale: Locale::EnUs,
            qioqio_home,
            qioqio_home_explicit: false,
            recent_models_overridden: false,
            focused_collapsible: None,
            last_ctrl_c: None,
            transient_notice: None,
            hud: SwarmHudState::default(),
            workdir: None,
            session_dir: None,
            explicit_untrusted: false,
            profile_implied_untrusted: false,
            untrusted_repo: false,
            paste_pills: Vec::new(),
            rewind_nodes: Vec::new(),
            interaction_mode: InteractionMode::Normal,
            plan_mode_active: false,
            turn05_banner: None,
            live_models_cache: Vec::new(),
            fetching_live_models: false,
            wrap_recompute_count: 0,
        }
    }

    pub fn metrics(&self) -> &SessionMetrics {
        &self.metrics
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    pub fn set_qioqio_home(&mut self, path: PathBuf) {
        self.qioqio_home = path.clone();
        self.qioqio_home_explicit = true;
        self.hydrate_from_qioqio_home();
    }

    fn hydrate_from_qioqio_home(&mut self) {
        let aux = load_user_aux_from_home(&self.qioqio_home);
        if !self.recent_models_overridden && !aux.recent_models.is_empty() {
            self.user_aux.recent_models = aux.recent_models;
        }
        let (def_model, eff) = load_default_model_and_effort_from_home(&self.qioqio_home);
        if let Some(m) = def_model {
            self.profile_snapshot.model.default_model = m;
        }
        if let Some(e) = eff {
            self.profile_snapshot.model.reasoning_effort = Some(e);
            self.profile_snapshot.model.reasoning_sandwich.execution = e;
        }
    }

    pub fn active_palette_mode(&self) -> Option<PaletteMode> {
        self.palette.as_ref().map(PaletteState::mode)
    }

    pub fn is_palette_open(&self) -> bool {
        self.palette.is_some()
    }

    pub fn set_recent_models(&mut self, models: Vec<String>) {
        self.user_aux.recent_models = models;
        self.recent_models_overridden = true;
    }

    pub fn active_reasoning_effort(&self) -> ReasoningEffort {
        self.profile_snapshot
            .model
            .reasoning_effort
            .unwrap_or(ReasoningEffort::Medium)
    }

    pub fn set_active_reasoning_effort(&mut self, effort: ReasoningEffort) {
        self.profile_snapshot.model.reasoning_effort = Some(effort);
        self.profile_snapshot.model.reasoning_sandwich.execution = effort;
    }

    pub fn preview_nl_settings_diff(&mut self, diff: PendingSettingsDiff) {
        self.palette = None;
        self.pending_nl_diff = Some(diff);
    }

    pub fn has_pending_nl_diff(&self) -> bool {
        self.pending_nl_diff.is_some()
    }

    pub fn preview_distill_skill(&mut self, pending: PendingDistillSkill) {
        self.palette = None;
        self.pending_distill = Some(pending);
    }

    pub fn preview_curate_plan(&mut self, plan: CuratorPlan) {
        self.palette = None;
        self.pending_curate = Some(plan);
    }

    pub fn preview_skill_patch(&mut self, pending: PendingSkillPatch) {
        self.palette = None;
        self.pending_skill_patch = Some(pending);
    }

    pub fn set_curate_hint(&mut self, hint: Option<String>) {
        self.curate_hint = hint;
    }

    pub fn push_net_interception_banner(&mut self, target: &str, reason: &str) {
        self.pending_interception = Some(InterceptionBanner::from_net_event(target, reason));
    }

    pub fn push_m10_interception_banner(&mut self, tool: &str, reason: &str) {
        self.pending_interception = Some(InterceptionBanner::from_m10_block(tool, reason));
    }

    pub fn open_command_palette(&mut self) {
        let items = build_command_palette_items(
            &self.profile_snapshot,
            &self.user_aux,
            self.active_scope,
            self.locale,
        );
        self.palette = Some(PaletteState::with_items(PaletteMode::CommandPalette, items));
    }

    pub fn open_slash_command_palette(&mut self) {
        let items = build_command_palette_items(
            &self.profile_snapshot,
            &self.user_aux,
            self.active_scope,
            self.locale,
        );
        let mut st = PaletteState::with_items(PaletteMode::CommandPalette, items);
        st.slash_composer_linked = true;
        st.set_query(self.input.clone());
        self.palette = Some(st);
    }

    pub fn open_settings_console(&mut self) {
        let items = build_settings_palette_items(
            &self.profile_snapshot,
            &self.user_aux,
            self.active_scope,
            self.locale,
        );
        let mut st = PaletteState::with_items(PaletteMode::SettingsConsole, items);
        st.scope = self.active_scope;
        self.palette = Some(st);
    }

    pub fn open_plugins_console(&mut self) {
        let items = build_plugins_palette_items(
            &self.profile_snapshot,
            self.active_scope,
            self.locale,
        );
        let mut st = PaletteState::with_items(PaletteMode::PluginsConsole, items);
        st.scope = self.active_scope;
        self.palette = Some(st);
    }

    pub fn open_model_picker(&mut self) {
        if self.qioqio_home_explicit && !self.recent_models_overridden {
            self.hydrate_from_qioqio_home();
        }
        let active_model = if self.metrics.model.trim().is_empty() {
            self.profile_snapshot.model.default_model.clone()
        } else {
            self.metrics.model.clone()
        };
        let env = if cfg!(test) {
            ScannerEnv::default()
        } else {
            ScannerEnv::from_env()
        };
        let candidates = collect_local_model_candidates(
            &self.profile_snapshot,
            &self.user_aux,
            &self.qioqio_home,
            &env,
            &self.live_models_cache,
        );
        let items = build_rich_model_picker_items(
            &candidates,
            &active_model,
            &self.profile_snapshot.model.provider,
            self.fetching_live_models,
        );
        self.palette = Some(PaletteState::with_items(PaletteMode::ModelPicker, items));
    }

    pub fn apply_live_discovered_models(&mut self, live: Vec<DiscoveredModel>) {
        self.fetching_live_models = false;
        self.live_models_cache = live;
        if self.palette.as_ref().is_some_and(|p| p.mode == PaletteMode::ModelPicker) {
            let active_model = if self.metrics.model.trim().is_empty() {
                self.profile_snapshot.model.default_model.clone()
            } else {
                self.metrics.model.clone()
            };
            let env = if cfg!(test) {
                ScannerEnv::default()
            } else {
                ScannerEnv::from_env()
            };
            let candidates = collect_local_model_candidates(
                &self.profile_snapshot,
                &self.user_aux,
                &self.qioqio_home,
                &env,
                &self.live_models_cache,
            );
            let items = build_rich_model_picker_items(
                &candidates,
                &active_model,
                &self.profile_snapshot.model.provider,
                false,
            );
            if let Some(p) = self.palette.as_mut() {
                p.replace_items_preserving_query(items);
            }
        }
    }

    pub fn open_slash_option_picker(&mut self, cmd_name: &str) {
        let env = if cfg!(test) {
            ScannerEnv::default()
        } else {
            ScannerEnv::from_env()
        };
        let state = match cmd_name {
            "/lang" => make_option_picker_state(
                "Language (/lang)",
                "界面语言 (/lang)",
                build_lang_picker_items(self.locale),
            ),
            "/team" => make_option_picker_state(
                "Team Roster (/team)",
                "多 Agent 编队预设 (/team)",
                build_team_picker_items(&self.profile_snapshot.scenario.id),
            ),
            "/mode" => make_option_picker_state(
                "Interaction Mode (/mode)",
                "交互模式 (/mode)",
                build_mode_picker_items(&self.interaction_mode, &self.profile_snapshot.scenario.id),
            ),
            "/hud" => make_option_picker_state(
                "Swarm HUD (/hud)",
                "多 Agent 态势 HUD (/hud)",
                build_hud_picker_items(self.hud.enabled),
            ),
            "/plan" => make_option_picker_state(
                "Plan Mode (/plan)",
                "只读规划模式 (/plan)",
                build_plan_picker_items(self.plan_mode_active),
            ),
            "/focus" => make_option_picker_state(
                "Focus Swarm Lane (/focus)",
                "聚焦 HUD 泳道 (/focus)",
                build_focus_picker_items(&self.hud),
            ),
            "/kill" => make_option_picker_state(
                "Kill Subagent Branch (/kill)",
                "中止子代理分支 (/kill)",
                build_kill_picker_items(&self.hud),
            ),
            "/login" => make_option_picker_state(
                "Login / Import Credential (/login)",
                "登录与导入本机凭据 (/login)",
                build_login_picker_items(&self.qioqio_home, &env),
            ),
            "/logout" => make_option_picker_state(
                "Remove Stored Credential (/logout)",
                "移除已保存凭据 (/logout)",
                build_logout_picker_items(&self.qioqio_home),
            ),
            _ => return,
        };
        self.palette = Some(state);
    }

    pub fn open_model_picker_with_models(&mut self, models: &[&str]) {
        let active_model = if self.metrics.model.trim().is_empty() {
            self.profile_snapshot.model.default_model.clone()
        } else {
            self.metrics.model.clone()
        };
        let items = build_model_picker_items(&self.user_aux.recent_models, &active_model, models);
        self.palette = Some(PaletteState::with_items(PaletteMode::ModelPicker, items));
    }

    pub fn open_provider_picker(&mut self) {
        let env = if cfg!(test) {
            ScannerEnv::default()
        } else {
            ScannerEnv::from_env()
        };
        let items = build_provider_picker_items(&self.profile_snapshot, &self.qioqio_home, &env);
        self.palette = Some(PaletteState::with_items(PaletteMode::ProviderPicker, items));
    }

    pub fn open_effort_picker(&mut self) {
        let items = build_effort_picker_items(self.active_reasoning_effort());
        self.palette = Some(PaletteState::with_items(PaletteMode::EffortPicker, items));
    }

    pub fn set_hud_enabled(&mut self, enabled: bool) {
        self.hud.enabled = enabled;
        self.user_aux.hud_enabled = Some(enabled);
    }

    pub fn is_hud_visible(&self, terminal_width: u16) -> bool {
        self.hud.enabled && terminal_width >= 85
    }

    pub fn update_swarm_hud(&mut self, f: impl FnOnce(&mut SwarmHudState)) {
        f(&mut self.hud);
    }

    pub fn update_swarm_hud_sample(
        &mut self,
        lanes_summary: &str,
        bb_entries: usize,
        findings: usize,
        intent_lock: Option<&str>,
    ) {
        self.hud.raw_lanes_override = Some(lanes_summary.to_owned());
        self.hud.set_blackboard_counts(bb_entries, findings);
        self.hud.set_intent_lock(intent_lock);
    }

    pub fn set_context_window(&mut self, tokens: u64) {
        self.hud.set_context_window(tokens);
    }

    pub fn set_rewind_nodes_sample(&mut self, nodes: Vec<(&str, &str, usize, usize)>) {
        self.rewind_nodes = nodes
            .into_iter()
            .enumerate()
            .map(|(i, (eid, prompt, steps, files))| RewindTurnNode {
                turn_index: i + 1,
                target_event_id: EventId::from_string(eid),
                user_event_id: EventId::from_string(eid),
                timestamp: "00:00:00".to_owned(),
                prompt_preview: prompt.to_owned(),
                step_count: steps,
                changed_files_count: files,
                snapshot_id: None,
            })
            .collect();
    }

    pub fn open_rewind_picker(&mut self) {
        let items = build_rewind_timeline_items(&self.rewind_nodes);
        self.palette = Some(PaletteState::with_items(PaletteMode::RewindTimeline, items));
    }

    pub fn open_rewind_mode_picker(&mut self, target_event_id: &str) {
        let hazard = self
            .workdir
            .as_deref()
            .is_some_and(crate::interactive::rewind::detect_shared_workspace_hazard);
        let items = build_rewind_mode_items(target_event_id, self.locale, hazard);
        self.palette = Some(PaletteState::with_items(PaletteMode::RewindTimeline, items));
    }

    pub fn open_session_picker(&mut self, sessions: Vec<SessionSummary>) {
        let items = build_session_picker_items(&sessions);
        self.palette = Some(PaletteState::with_items(PaletteMode::SessionPicker, items));
    }

    pub fn set_workdir(&mut self, path: impl Into<PathBuf>) {
        self.workdir = Some(path.into());
    }

    pub fn set_session_dir(&mut self, path: impl Into<PathBuf>) {
        self.session_dir = Some(path.into());
    }

    pub fn recompute_untrusted_repo(&mut self) {
        self.untrusted_repo = self.explicit_untrusted || self.profile_implied_untrusted;
    }

    pub fn set_explicit_untrusted_repo(&mut self, explicit: bool) {
        self.explicit_untrusted = explicit;
        self.recompute_untrusted_repo();
    }

    pub fn set_untrusted_repo(&mut self, untrusted: bool) {
        self.explicit_untrusted = untrusted;
        if !untrusted {
            self.profile_implied_untrusted = false;
        }
        self.recompute_untrusted_repo();
    }

    pub fn file_picker_candidates(&self) -> Vec<String> {
        let dir = self
            .workdir
            .clone()
            .or_else(|| std::env::current_dir().ok());
        dir.map(|d| list_workspace_files(&d, 2000)).unwrap_or_default()
    }

    pub fn open_file_picker(&mut self, at_byte_offset: Option<usize>) {
        let items = build_file_picker_items(self.file_picker_candidates());
        let mut st = PaletteState::with_items(PaletteMode::FilePicker, items);
        st.at_composer_linked = at_byte_offset;
        self.palette = Some(st);
    }

    pub fn handle_bracketed_paste(&mut self, text: &str) {
        insert_pasted_text(
            &mut self.input,
            &mut self.cursor_byte,
            &mut self.paste_pills,
            text,
            self.locale,
        );
    }

    pub fn apply_bracketed_paste(&mut self, text: &str) {
        self.handle_bracketed_paste(text);
    }

    pub fn take_expanded_input(&mut self) -> String {
        take_expanded_text(&mut self.input, &mut self.cursor_byte, &mut self.paste_pills)
    }

    pub fn copy_last_code_or_reply_osc52(&mut self) -> Option<String> {
        let payload = extract_last_code_or_reply(self.items.iter().map(|it| &it.entry));
        let Some(text) = payload else {
            let notice = tr(self.locale, TextKey::Osc52NothingToCopy).to_owned();
            self.transient_notice = Some(notice.clone());
            self.push_system_notice(notice);
            return None;
        };
        let seq = encode_osc52(&text);
        let notice = tr(self.locale, TextKey::Osc52CopiedFmt)
            .replace("{chars}", &text.chars().count().to_string());
        self.transient_notice = Some(notice.clone());
        self.push_system_notice(notice);
        Some(seq)
    }

    pub fn begin_mouse_selection(&mut self, x: u16, y: u16) {
        let pos = Position { x, y };
        self.mouse_selection = Some(MouseSelection {
            start: pos,
            end: pos,
        });
    }

    pub fn drag_mouse_selection(&mut self, x: u16, y: u16) {
        if let Some(sel) = self.mouse_selection.as_mut() {
            sel.end = Position { x, y };
        }
    }

    pub fn mouse_selection_rect(&self) -> Option<Rect> {
        self.mouse_selection.map(MouseSelection::to_rect)
    }

    /// Snapshots the fully rendered frame so mouse copy can read screen text between draws.
    pub fn snapshot_screen(&mut self, buf: &Buffer) {
        self.screen = buf.clone();
    }

    /// Copies the mouse drag-selected screen region via OSC 52 and shows a success notice.
    ///
    /// Returns the OSC 52 sequence for the caller to emit. A selection that collapsed back to a
    /// single cell (a plain click) cancels silently.
    pub fn release_mouse_selection_osc52(&mut self) -> Option<String> {
        let sel = self.mouse_selection.take()?;
        if sel.start == sel.end {
            return None;
        }
        let text = extract_selection_text(&self.screen, sel);
        if text.is_empty() {
            let notice = tr(self.locale, TextKey::Osc52NothingToCopy).to_owned();
            self.transient_notice = Some(notice.clone());
            self.push_system_notice(notice);
            return None;
        }
        let seq = encode_osc52(&text);
        let notice = tr(self.locale, TextKey::Osc52CopiedFmt)
            .replace("{chars}", &text.chars().count().to_string());
        self.transient_notice = Some(notice.clone());
        self.push_system_notice(notice);
        Some(seq)
    }

    pub fn cycle_recent_model(&mut self) -> Option<String> {
        if self.user_aux.recent_models.is_empty() {
            return None;
        }
        let cur = self.metrics.model.trim();
        let next_idx = self
            .user_aux
            .recent_models
            .iter()
            .position(|m| m == cur)
            .map(|i| (i + 1) % self.user_aux.recent_models.len())
            .unwrap_or(0);
        let next = self.user_aux.recent_models[next_idx].clone();
        self.metrics.model = next.clone();
        self.profile_snapshot.model.default_model = next.clone();
        Some(next)
    }

    pub fn record_session_model(&mut self, model: &str) {
        self.metrics.model = model.to_owned();
        self.profile_snapshot.model.default_model = model.to_owned();
        push_recent_model(&mut self.user_aux.recent_models, model);
    }

    pub fn refresh_open_palette(&mut self) {
        let Some(cur) = self.palette.as_ref() else {
            return;
        };
        let mode = cur.mode;
        let query = cur.query.clone();
        let selected = cur.selected;
        let section_filter = cur.section_filter;
        let linked = cur.slash_composer_linked;
        match mode {
            PaletteMode::CommandPalette => self.open_command_palette(),
            PaletteMode::SettingsConsole => self.open_settings_console(),
            PaletteMode::PluginsConsole => self.open_plugins_console(),
            PaletteMode::ModelPicker => self.open_model_picker(),
            PaletteMode::ProviderPicker => self.open_provider_picker(),
            PaletteMode::EffortPicker => self.open_effort_picker(),
            _ => return,
        }
        if let Some(p) = self.palette.as_mut() {
            p.section_filter = section_filter;
            p.slash_composer_linked = linked;
            p.set_query(query);
            if !p.filtered_indices.is_empty() {
                p.selected = selected.min(p.filtered_indices.len().saturating_sub(1));
            }
        }
    }

    pub fn open_onboarding(&mut self) {
        let env = if cfg!(test) {
            ScannerEnv::default()
        } else {
            ScannerEnv::from_env()
        };
        self.onboarding = Some(OnboardingSession::new(
            self.locale,
            self.qioqio_home.clone(),
            &env,
        ));
    }
}

/// Joins the cell symbols inside the normalized selection bounds, trimming trailing blanks and
/// empty edge rows so the copied text matches what the user sees.
fn extract_selection_text(buf: &Buffer, sel: MouseSelection) -> String {
    let (x0, y0, x1, y1) = sel.bounds();
    let mut lines: Vec<String> = Vec::new();
    for y in y0..=y1 {
        let mut line = String::new();
        for x in x0..=x1 {
            if buf.area.contains(Position { x, y }) {
                line.push_str(buf[(x, y)].symbol());
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}
