use crate::interactive::controller::{
    ControllerEvent, RunUiState, TranscriptEntry, TranscriptKind, is_untrusted_profile,
    is_untrusted_user_aux,
};
use crate::interactive::memory_history::{
    HistoryHit, build_history_palette_items, query_history_hits_for_ui,
};
use crate::interactive::palette::{PaletteMode, PaletteState};
use crate::interactive::paste_pill::{try_backspace_at_block, try_backspace_pill};
use crate::interactive::slash::{SLASH_COMMANDS, SlashCommandSpec};
use crate::interactive::tui_state::ChatAppState;
use crate::interactive::tui_text::{
    TranscriptItem, VisibleSlice, next_char_boundary, prev_char_boundary, text_backspace,
    text_insert_char, wrap_transcript_item,
};

impl ChatAppState {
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
                if state != RunUiState::Idle {
                    self.curate_hint = None;
                }
            }
            ControllerEvent::TranscriptAdded(entry) => self.push_entry(entry),
            ControllerEvent::EventObserved(_) => {}
            ControllerEvent::MetricsUpdated(metrics) => self.metrics = metrics,
            ControllerEvent::HistoryReplaced(entries) => self.replace_history(entries),
            ControllerEvent::LocaleChanged(locale) => self.locale = locale,
            ControllerEvent::ModeChanged {
                mode, plan_active, ..
            } => {
                self.interaction_mode = mode;
                self.plan_mode_active = plan_active;
            }
            ControllerEvent::Turn05AutoSwitched(banner) => {
                self.turn05_banner = banner;
            }
            ControllerEvent::SettingsSynced {
                profile,
                user_aux,
                scope,
                explicit_untrusted,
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
                self.explicit_untrusted =
                    explicit_untrusted || is_untrusted_user_aux(&self.user_aux);
                self.profile_implied_untrusted = is_untrusted_profile(&self.profile_snapshot);
                self.recompute_untrusted_repo();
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
            ControllerEvent::CurateConfirmRequested(plan) => {
                self.preview_curate_plan(plan);
            }
            ControllerEvent::SkillPatchConfirmRequested(pending) => {
                self.preview_skill_patch(pending);
            }
            ControllerEvent::CurateHint(hint) => {
                self.curate_hint = hint;
            }
            ControllerEvent::InterceptionRequested(banner) => {
                self.pending_interception = Some(banner);
            }
            ControllerEvent::RepairConfirmRequested(repair) => {
                self.pending_repair = Some(repair);
            }
            ControllerEvent::SandboxStatusChanged(status) => {
                self.sandbox_status = Some(status);
            }
            ControllerEvent::HudUpdated(mut hud) => {
                let win = self.hud.context_window_override;
                let override_lanes = self.hud.raw_lanes_override.clone();
                if hud.context_window_override.is_none() {
                    hud.context_window_override = win;
                }
                if hud.raw_lanes_override.is_none() {
                    hud.raw_lanes_override = override_lanes;
                }
                if hud.agent_streams.is_empty() && !self.hud.agent_streams.is_empty() {
                    hud.agent_streams = self.hud.agent_streams.clone();
                }
                self.hud = hud;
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
        if try_backspace_pill(&mut self.input, &mut self.cursor_byte, &mut self.paste_pills) {
            return;
        }
        if try_backspace_at_block(&mut self.input, &mut self.cursor_byte) {
            return;
        }
        text_backspace(&mut self.input, &mut self.cursor_byte);
    }

    /// Backspace without the `@`-block short-circuit, used by the composer-linked file picker
    /// where Backspace must keep trimming the live query character-by-character.
    pub fn backspace_single_char(&mut self) {
        if try_backspace_pill(&mut self.input, &mut self.cursor_byte, &mut self.paste_pills) {
            return;
        }
        text_backspace(&mut self.input, &mut self.cursor_byte);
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

    pub fn open_history_search(&mut self, query: Option<String>) {
        let q = query.unwrap_or_default();
        let hits = query_history_hits_for_ui(
            self.workdir.as_deref(),
            self.session_dir.as_deref(),
            &self.qioqio_home,
            self.qioqio_home_explicit,
            &q,
            20,
        );
        self.open_history_search_from_hits(if q.is_empty() { None } else { Some(q) }, &hits);
    }

    pub fn open_history_search_from_hits(&mut self, query: Option<String>, hits: &[HistoryHit]) {
        let items = build_history_palette_items(hits);
        let mut st = PaletteState::with_items(PaletteMode::HistorySearch, items);
        if let Some(q) = query {
            st.query = q;
        }
        st.filtered_indices = (0..st.items.len()).collect();
        st.selected = 0;
        st.scroll_offset = 0;
        self.palette = Some(st);
    }

    pub fn refresh_history_search_palette(&self, palette: &mut PaletteState) {
        let hits = query_history_hits_for_ui(
            self.workdir.as_deref(),
            self.session_dir.as_deref(),
            &self.qioqio_home,
            self.qioqio_home_explicit,
            &palette.query,
            20,
        );
        palette.items = build_history_palette_items(&hits);
        palette.filtered_indices = (0..palette.items.len()).collect();
        palette.selected = 0;
        palette.scroll_offset = 0;
    }
}
