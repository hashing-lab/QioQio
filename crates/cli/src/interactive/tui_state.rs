use std::path::PathBuf;
use std::time::Instant;

use qioqio_core::{EventId, ReasoningEffort};
use qioqio_profiles::{ProfileConfig, QioqioHome, UserAuxConfig};

use crate::auth::scanner::ScannerEnv;
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::clipboard_notify::{encode_osc52, extract_last_code_or_reply};
use crate::interactive::controller::{
    ControllerEvent, RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::file_picker::list_workspace_files;
pub use crate::interactive::hitl::PendingHitlModal;
use crate::interactive::hud::SwarmHudState;
use crate::interactive::interception::InterceptionBanner;
use crate::interactive::onboarding::OnboardingSession;
use crate::interactive::palette::{
    PaletteMode, PaletteState, build_command_palette_items, build_effort_picker_items,
    build_file_picker_items, build_model_picker_items, build_plugins_palette_items,
    build_provider_picker_items, build_rewind_mode_items, build_rewind_timeline_items,
    build_session_picker_items, build_settings_palette_items,
};
use crate::interactive::paste_pill::{
    PastePill, insert_pasted_text, take_expanded_text, try_backspace_pill,
};
use crate::interactive::rewind::RewindTurnNode;
use crate::interactive::session_ops::SessionSummary;
use crate::interactive::settings::{
    PendingSettingsDiff, SettingScope, load_default_model_and_effort_from_home,
    load_user_aux_from_home, push_recent_model,
};
use crate::interactive::slash::{SLASH_COMMANDS, SlashCommandSpec};
pub(crate) use crate::interactive::tui_text::{
    next_char_boundary, prev_char_boundary, text_backspace, text_insert_char,
};
pub use crate::interactive::tui_text::{TranscriptItem, VisibleSlice, wrap_transcript_item};

/// Complete UI state for the `ratatui` interactive `chat` frontend.
pub struct ChatAppState {
    pub metrics: SessionMetrics,
    pub run_state: RunUiState,
    pub items: Vec<TranscriptItem>,
    cumulative_rows: Vec<usize>,
    cached_width: u16,
    last_viewport_height: usize,
    pub scroll_from_bottom: usize,
    pub auto_follow: bool,
    pub mouse_captured: bool,
    pub should_quit: bool,
    pub input: String,
    pub cursor_byte: usize,
    pub pending_hitl: Option<PendingHitlModal>,
    pub onboarding: Option<OnboardingSession>,
    pub palette: Option<PaletteState>,
    pub pending_nl_diff: Option<PendingSettingsDiff>,
    pub pending_distill: Option<PendingDistillSkill>,
    pub pending_interception: Option<InterceptionBanner>,
    pub profile_snapshot: ProfileConfig,
    pub user_aux: UserAuxConfig,
    pub active_scope: SettingScope,
    pub synced_scope: SettingScope,
    pub locale: Locale,
    pub qioqio_home: PathBuf,
    pub qioqio_home_explicit: bool,
    recent_models_overridden: bool,
    pub focused_collapsible: Option<usize>,
    pub last_ctrl_c: Option<Instant>,
    pub transient_notice: Option<String>,
    pub hud: SwarmHudState,
    pub workdir: Option<PathBuf>,
    pub paste_pills: Vec<PastePill>,
    pub rewind_nodes: Vec<RewindTurnNode>,
    wrap_recompute_count: usize,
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
            should_quit: false,
            input: String::new(),
            cursor_byte: 0,
            pending_hitl: None,
            onboarding: None,
            palette: None,
            pending_nl_diff: None,
            pending_distill: None,
            pending_interception: None,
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
            paste_pills: Vec::new(),
            rewind_nodes: Vec::new(),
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
        let items = build_model_picker_items(&self.user_aux.recent_models, &active_model, &[]);
        self.palette = Some(PaletteState::with_items(PaletteMode::ModelPicker, items));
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
        let items = build_rewind_mode_items(target_event_id, self.locale);
        self.palette = Some(PaletteState::with_items(PaletteMode::RewindTimeline, items));
    }

    pub fn open_session_picker(&mut self, sessions: Vec<SessionSummary>) {
        let items = build_session_picker_items(&sessions);
        self.palette = Some(PaletteState::with_items(PaletteMode::SessionPicker, items));
    }

    pub fn set_workdir(&mut self, path: impl Into<PathBuf>) {
        self.workdir = Some(path.into());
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

    pub fn total_rows(&self) -> usize {
        self.cumulative_rows.last().copied().unwrap_or(0)
    }

    pub fn cached_width(&self) -> u16 {
        self.cached_width
    }

    pub fn wrap_recompute_count(&self) -> usize {
        self.wrap_recompute_count
    }

    pub fn on_resize(&mut self, cols: u16, _rows: u16) {
        let inner_w = cols.saturating_sub(2).max(1);
        if inner_w != self.cached_width {
            self.cached_width = 0;
        }
    }

    /// Recomputes wrapped lines only for items whose `cached_width != width`.
    pub fn ensure_layout(&mut self, width: u16) {
        let target_w = width.max(1);
        if self.cached_width == target_w && self.cumulative_rows.len() == self.items.len() {
            return;
        }
        self.cumulative_rows.clear();
        self.cumulative_rows.reserve(self.items.len());
        let mut running = 0usize;
        for item in &mut self.items {
            if item.cached_width != target_w {
                wrap_transcript_item(item, target_w);
                self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            }
            running = running.saturating_add(item.wrapped_lines.len());
            self.cumulative_rows.push(running);
        }
        self.cached_width = target_w;
    }

    pub fn push_entry(&mut self, entry: TranscriptEntry) {
        let idx = self.items.len();
        let mut item = TranscriptItem::from_entry(entry);
        if item.collapsible {
            self.focused_collapsible = Some(idx);
        }
        if self.cached_width > 0 {
            wrap_transcript_item(&mut item, self.cached_width);
            self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            let prev = self.total_rows();
            self.cumulative_rows
                .push(prev.saturating_add(item.wrapped_lines.len()));
        }
        self.items.push(item);
    }

    pub fn replace_history(&mut self, entries: Vec<TranscriptEntry>) {
        self.items = entries
            .into_iter()
            .map(TranscriptItem::from_entry)
            .collect();
        self.focused_collapsible = self.items.iter().rposition(|it| it.collapsible);
        self.cumulative_rows.clear();
        let width = self.cached_width;
        self.cached_width = 0;
        if width > 0 {
            self.ensure_layout(width);
        }
        self.scroll_from_bottom = 0;
        self.auto_follow = true;
    }

    pub fn push_system_notice(&mut self, msg: impl Into<String>) {
        self.push_entry(TranscriptEntry {
            event_id: None,
            timestamp: String::new(),
            agent_id: "system".to_owned(),
            kind: TranscriptKind::System,
            content: msg.into(),
        });
    }

    pub fn push_error_notice(&mut self, msg: impl Into<String>) {
        self.push_entry(TranscriptEntry {
            event_id: None,
            timestamp: String::new(),
            agent_id: "system".to_owned(),
            kind: TranscriptKind::Error,
            content: msg.into(),
        });
    }

    pub fn apply_controller_event(&mut self, ev: ControllerEvent) {
        match ev {
            ControllerEvent::StatusChanged(state) => {
                self.run_state = state;
                if state == RunUiState::Idle {
                    self.pending_hitl = None;
                }
            }
            ControllerEvent::TranscriptAdded(entry) => self.push_entry(entry),
            ControllerEvent::EventObserved(_) => {}
            ControllerEvent::MetricsUpdated(metrics) => self.metrics = metrics,
            ControllerEvent::HistoryReplaced(entries) => self.replace_history(entries),
            ControllerEvent::LocaleChanged(locale) => self.locale = locale,
            ControllerEvent::SettingsSynced {
                profile,
                user_aux,
                scope,
            } => {
                self.profile_snapshot = *profile;
                if !self.recent_models_overridden || !user_aux.recent_models.is_empty() {
                    self.user_aux = *user_aux;
                } else {
                    let preserved = self.user_aux.recent_models.clone();
                    self.user_aux = *user_aux;
                    self.user_aux.recent_models = preserved;
                }
                self.synced_scope = scope;
                self.active_scope = scope;
                if let Some(enabled) = self.user_aux.hud_enabled {
                    self.hud.enabled = enabled;
                }
                self.refresh_open_palette();
            }
            ControllerEvent::NlDiffConfirmRequested(diff) => {
                self.preview_nl_settings_diff(diff);
            }
            ControllerEvent::DistillConfirmRequested(pending) => {
                self.preview_distill_skill(pending);
            }
            ControllerEvent::InterceptionRequested(banner) => {
                self.pending_interception = Some(banner);
            }
            ControllerEvent::HudUpdated(hud) => {
                let win = self.hud.context_window_override;
                let override_lanes = self.hud.raw_lanes_override.clone();
                self.hud = hud;
                if self.hud.context_window_override.is_none() {
                    self.hud.context_window_override = win;
                }
                if self.hud.raw_lanes_override.is_none() {
                    self.hud.raw_lanes_override = override_lanes;
                }
            }
            ControllerEvent::RewindTimelineUpdated(nodes) => {
                self.rewind_nodes = nodes;
            }
            ControllerEvent::NotifyIdle(_) | ControllerEvent::Osc52Sequence(_) => {}
            ControllerEvent::SystemNotice(msg) => self.push_system_notice(msg),
            ControllerEvent::ErrorNotice(msg) => self.push_error_notice(msg),
            ControllerEvent::ShutdownComplete => self.should_quit = true,
        }
    }

    /// Toggles collapse state on the focused (or most recent) collapsible item and updates
    /// `cumulative_rows` in place without re-wrapping other items.
    pub fn toggle_last_collapsible(&mut self) -> bool {
        let target = self
            .focused_collapsible
            .filter(|&i| i < self.items.len() && self.items[i].collapsible)
            .or_else(|| self.items.iter().rposition(|it| it.collapsible));
        let Some(idx) = target else {
            return false;
        };
        self.focused_collapsible = Some(idx);
        let items_len = self.items.len();
        let item = &mut self.items[idx];
        item.collapsed = !item.collapsed;
        item.cached_width = 0;

        if self.cached_width > 0 && self.cumulative_rows.len() == items_len {
            wrap_transcript_item(item, self.cached_width);
            self.wrap_recompute_count = self.wrap_recompute_count.saturating_add(1);
            let mut running = idx
                .checked_sub(1)
                .and_then(|p| self.cumulative_rows.get(p).copied())
                .unwrap_or(0);
            for i in idx..items_len {
                running = running.saturating_add(self.items[i].wrapped_lines.len());
                self.cumulative_rows[i] = running;
            }
        }
        true
    }

    pub fn scroll_up(&mut self, lines: usize) {
        let max_scroll = self.total_rows().saturating_sub(self.last_viewport_height);
        self.scroll_from_bottom = self
            .scroll_from_bottom
            .saturating_add(lines)
            .min(max_scroll);
        self.auto_follow = self.scroll_from_bottom == 0;
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(lines);
        if self.scroll_from_bottom == 0 {
            self.auto_follow = true;
        }
    }

    pub fn scroll_to_top(&mut self) {
        self.scroll_from_bottom = self.total_rows().saturating_sub(self.last_viewport_height);
        self.auto_follow = self.scroll_from_bottom == 0;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_from_bottom = 0;
        self.auto_follow = true;
    }

    /// Computes the first visible item and skipped visual line offset in `O(log N)`.
    pub fn visible_slice(&mut self, viewport_height: usize) -> VisibleSlice {
        self.last_viewport_height = viewport_height;
        let total = self.total_rows();
        let max_scroll = total.saturating_sub(viewport_height);
        if self.scroll_from_bottom > max_scroll {
            self.scroll_from_bottom = max_scroll;
        }
        if self.scroll_from_bottom == 0 {
            self.auto_follow = true;
        }
        let end_row = total.saturating_sub(self.scroll_from_bottom);
        let first_row = end_row.saturating_sub(viewport_height);
        let first_item = self.cumulative_rows.partition_point(|&cum| cum <= first_row);
        let prev_cum = first_item
            .checked_sub(1)
            .and_then(|i| self.cumulative_rows.get(i).copied())
            .unwrap_or(0);
        let skip_lines = first_row.saturating_sub(prev_cum);
        VisibleSlice {
            first_item,
            skip_lines,
            first_row,
            end_row,
        }
    }

    pub fn matching_slash_hints(&self) -> Vec<&'static SlashCommandSpec> {
        let trimmed = self.input.trim_start();
        if !trimmed.starts_with('/') || trimmed.contains('\n') {
            return Vec::new();
        }
        let prefix = trimmed.to_ascii_lowercase();
        SLASH_COMMANDS
            .iter()
            .filter(|spec| spec.name.starts_with(&prefix) || spec.usage.starts_with(&prefix))
            .collect()
    }

    pub fn autocomplete_slash(&mut self) -> bool {
        let hints = self.matching_slash_hints();
        let Some(first) = hints.first() else {
            return false;
        };
        if first.usage.contains('<') {
            self.input = format!("{} ", first.name);
        } else {
            self.input = first.name.to_owned();
        }
        self.cursor_byte = self.input.len();
        true
    }

    pub fn insert_char(&mut self, ch: char) {
        text_insert_char(
            &mut self.input,
            &mut self.cursor_byte,
            if ch == '\r' { '\n' } else { ch },
        );
    }

    pub fn insert_str(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let pos = self.cursor_byte.min(self.input.len());
        self.input.insert_str(pos, &normalized);
        self.cursor_byte = pos + normalized.len();
    }

    pub fn backspace(&mut self) {
        if !try_backspace_pill(&mut self.input, &mut self.cursor_byte, &mut self.paste_pills) {
            text_backspace(&mut self.input, &mut self.cursor_byte);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor_byte < self.input.len() {
            let next = next_char_boundary(&self.input, self.cursor_byte);
            self.input.drain(self.cursor_byte..next);
        }
    }

    pub fn move_left(&mut self) {
        self.cursor_byte = prev_char_boundary(&self.input, self.cursor_byte);
    }

    pub fn move_right(&mut self) {
        self.cursor_byte = next_char_boundary(&self.input, self.cursor_byte);
    }

    pub fn move_home(&mut self) {
        let before = &self.input[..self.cursor_byte.min(self.input.len())];
        self.cursor_byte = before.rfind('\n').map_or(0, |idx| idx + 1);
    }

    pub fn move_end(&mut self) {
        let cur = self.cursor_byte.min(self.input.len());
        self.cursor_byte = self.input[cur..]
            .find('\n')
            .map_or(self.input.len(), |rel| cur + rel);
    }

    pub fn take_input(&mut self) -> String {
        self.cursor_byte = 0;
        std::mem::take(&mut self.input)
    }
}
