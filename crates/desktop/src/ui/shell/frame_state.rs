//! State reconciliation before constructing the shell's element tree.

use gpui_kit::{Context, Focusable as _, Window, px};

use crate::i18n::{Locale, UiText, t, tr};
use crate::state::PrimaryMode;
use crate::theme::{
    DesktopPalette, ResolvedUiTypography, apply_desktop_theme_resolved,
    apply_typography_to_gpui_theme, probe_optical_text_metrics, rem_size_for_ui_font,
    resolve_mono_font_family, resolve_ui_typography_live,
};

use super::DesktopShell;

pub(super) struct PreparedFrame {
    pub(super) system_is_dark: bool,
    pub(super) resolved_ui_typography: ResolvedUiTypography,
    pub(super) palette: DesktopPalette,
    pub(super) timeline_scrolling_to_bottom: bool,
}

fn active_timeline_scroll_sig(
    store: &crate::state::DesktopStore,
) -> (usize, usize, usize, usize, bool) {
    use crate::domain::{TimelineItem, TurnSegment};

    let items = store.active_timeline();
    let count = items.len();
    let mut tail_md = 0usize;
    let mut tail_think = 0usize;
    let mut tail_work = 0usize;
    let mut any_streaming = false;

    let tail_start = count.saturating_sub(2);
    for (idx, item) in items.iter().enumerate() {
        if idx < tail_start
            && !matches!(
                item,
                TimelineItem::AssistantTurn {
                    is_streaming: true,
                    ..
                }
            )
        {
            continue;
        }
        match item {
            TimelineItem::AssistantTurn {
                markdown,
                thinking,
                work_log,
                work_log_collapsed,
                segments,
                is_streaming,
                ..
            } => {
                tail_md = tail_md.saturating_add(markdown.len());
                if let Some(tb) = thinking {
                    tail_think = tail_think
                        .saturating_add(tb.text.len())
                        .saturating_add(usize::from(tb.expanded) * 7)
                        .saturating_add(usize::from(tb.is_active) * 13);
                }
                tail_work = tail_work
                    .saturating_add(work_log.len().saturating_mul(1024))
                    .saturating_add(usize::from(*work_log_collapsed) * 19);
                if let Some(last_w) = work_log.last() {
                    tail_work = tail_work
                        .saturating_add(last_w.summary.len())
                        .saturating_add(last_w.detail_output.len())
                        .saturating_add(last_w.status as usize);
                }
                for seg in segments {
                    match seg {
                        TurnSegment::Thinking(tb) => {
                            tail_think = tail_think
                                .saturating_add(tb.text.len())
                                .saturating_add(usize::from(tb.expanded) * 7)
                                .saturating_add(usize::from(tb.is_active) * 13);
                        }
                        TurnSegment::ToolGroup {
                            entry_ids,
                            collapsed,
                            ..
                        } => {
                            tail_work = tail_work
                                .saturating_add(entry_ids.len().saturating_mul(32))
                                .saturating_add(usize::from(*collapsed) * 11);
                        }
                        TurnSegment::Markdown { text, .. } => {
                            tail_md = tail_md.saturating_add(text.len());
                        }
                        TurnSegment::Interaction { item_id } => {
                            tail_work = tail_work.saturating_add(item_id.len());
                        }
                    }
                }
                any_streaming |= *is_streaming;
            }
            TimelineItem::UserMessage { text, .. } => {
                tail_md = tail_md.saturating_add(text.len());
            }
            TimelineItem::ApprovalCard { resolution, .. } => {
                tail_work = tail_work.saturating_add(usize::from(resolution.is_some()) * 23);
            }
            TimelineItem::AskUserCard { submitted, .. } => {
                tail_work = tail_work.saturating_add(usize::from(*submitted) * 29);
            }
            TimelineItem::ProposedPlanCard { markdown, .. } => {
                tail_md = tail_md.saturating_add(markdown.len());
            }
            TimelineItem::ScheduleProposalCard {
                draft,
                status,
                tweaks_expanded,
                ..
            } => {
                tail_md = tail_md.saturating_add(draft.prompt.len() + draft.trigger_expr.len());
                tail_work = tail_work
                    .saturating_add(usize::from(*tweaks_expanded) * 19 + (*status as usize) * 37);
            }
            TimelineItem::ErrorBanner { dismissed, .. } => {
                tail_work = tail_work.saturating_add(usize::from(*dismissed) * 31);
            }
            _ => {}
        }
    }
    (count, tail_md, tail_think, tail_work, any_streaming)
}

impl DesktopShell {
    pub(super) fn prepare_frame(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PreparedFrame {
        self.reset_inactive_settings_search(window, cx);
        let research_thread = self.app_state.read(cx).store.active_thread_id.clone();
        let research_thread_changed = self.research_sources_thread != research_thread;
        if research_thread_changed {
            self.research_sources_thread = research_thread;
            self.research_sources_scroll.set_offset(Default::default());
            self.research_smooth_scroll = None;
            self.last_research_scroll_y = 0.0;
        }
        if research_thread_changed || self.app_state.read(cx).store.research_ui.pending_source_jump.is_some() {
            let (jump, query) = self.app_state.update(cx, |state, _| {
                (state.store.take_research_source_jump(), state.store.research_ui.search_query.clone())
            });
            if self.research_search_input.read(cx).value().as_ref() != query.as_str() {
                self.research_search_input.update(cx, |input, cx| input.set_value(query, window, cx));
            }
            if let Some(row) = jump {
                if let Some((target_y, _)) = crate::ui::messages_timeline::compute_timeline_anchor_target(
                    &self.research_sources_scroll,
                    row,
                    12.0,
                ) && !cx.reduce_motion()
                {
                    let cur_off_y = f32::from(self.research_sources_scroll.offset().y);
                    let cur_max_y = f32::from(self.research_sources_scroll.max_offset().y);
                    self.research_smooth_scroll = Some(super::panel_motion::SmoothScrollTo::to_offset_y(
                        cur_off_y,
                        target_y,
                        cur_max_y,
                        std::time::Instant::now(),
                    ));
                    self.last_research_scroll_y = cur_off_y;
                    window.request_animation_frame();
                } else {
                    self.research_smooth_scroll = None;
                    self.research_sources_scroll.scroll_to_top_of_item(row);
                }
            }
        }
        if let Some(anim) = self.research_smooth_scroll {
            let cur_off_y = f32::from(self.research_sources_scroll.offset().y);
            let cur_max_y = f32::from(self.research_sources_scroll.max_offset().y);
            if (cur_off_y - self.last_research_scroll_y).abs() > 1.0 {
                self.research_smooth_scroll = None;
                self.last_research_scroll_y = cur_off_y;
            } else {
                let (next_y, finished) =
                    anim.sample(cur_max_y, std::time::Instant::now(), cx.reduce_motion());
                self.research_sources_scroll
                    .set_offset(gpui_kit::point(px(0.0), px(next_y)));
                self.last_research_scroll_y = next_y;
                if finished {
                    self.research_smooth_scroll = None;
                } else {
                    window.request_animation_frame();
                }
            }
        }
        // Adapt legacy entry points (including deep links and shortcuts) into the
        // same tab model as explicit clicks on the right dock strip.
        self.app_state.update(cx, |state, cx| {
            if state.store.sync_dock_tabs() {
                cx.notify();
            }
        });
        self.sync_web_viewer_frame(window, cx);
        {
            let store = &self.app_state.read(cx).store;
            let terminal = store.terminal_open.then_some((store.active_terminal_idx, store.terminals.len()));
            if terminal != self.last_terminal_tab {
                if let Some((index, count)) = terminal && index < count {
                    self.terminal_tabs_scroll.scroll_to_item(index);
                }
                self.last_terminal_tab = terminal;
            }
            let selection = store.right_dock_open.then(|| store.selected_dock_item()).flatten();
            if selection != self.last_dock_selection.as_ref() {
                if let Some(index) = selection.and_then(|item| store.dock_items().iter().position(|tab| tab == item)) {
                    self.right_tabs_scroll.scroll_to_item(index);
                }
                self.last_dock_selection = selection.cloned();
            }
        }
        if self.app_state.read(cx).store.schedule_capture_workspace_scroll {
            let scroll_y = f32::from(self.timeline_scroll.offset().y);
            self.app_state.update(cx, |s, _| {
                let store = &mut s.store;
                store.schedule_capture_workspace_scroll = false;
                if store.primary_mode == crate::state::PrimaryMode::Schedules
                    && let Some(origin) = store.page_nav_stack.last_mut()
                    && origin.primary_mode == crate::state::PrimaryMode::Workspace
                {
                    origin.timeline_scroll_offset_y = scroll_y;
                }
            });
        }
        let system_is_dark = matches!(
            window.appearance(),
            gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
        );
        let resolved_theme = self
            .app_state
            .read(cx)
            .store
            .config
            .theme_mode
            .resolve(system_is_dark);
        let (
            font_size_ui,
            font_size_code,
            code_theme_pref,
            code_font_pref,
            ui_typography_pref,
            font_inv_gen,
            active_locale,
            need_bottom,
            restore_y,
            command_palette_open,
            command_palette_query,
            model_open,
            model_query_empty,
            ui_font_picker_target,
            ui_font_query_empty,
            terminal_open_now,
            active_terminal_idle,
            terminal_output_seq,
            mut terminal_auto_scroll,
        ) = {
            let store = &self.app_state.read(cx).store;
            let term_idle = store
                .terminals
                .get(store.active_terminal_idx)
                .is_some_and(|t| matches!(t.pty_status(), crate::infra::terminal::PtyStatus::Idle));
            (
                store.config.clamped_ui_font_size(),
                store.config.clamped_code_font_size(),
                store.config.code_theme,
                store.config.code_font_family.clone(),
                store.config.ui_typography.clone(),
                store.font_inventory_generation,
                store.active_locale(),
                store.pending_scroll_to_bottom,
                store.pending_restore_scroll_y,
                store.command_palette_open,
                store.command_palette_query.clone(),
                store.model_picker_open,
                store.model_picker_query.is_empty(),
                store.ui_font_picker_target,
                store.ui_font_picker_query.is_empty(),
                store.terminal_open,
                term_idle,
                store.terminal_output_seq,
                store.terminal_auto_scroll,
            )
        };
        let resolved_mono_font = resolve_mono_font_family(code_font_pref.as_deref(), cx);
        let resolved_ui_typography = resolve_ui_typography_live(&ui_typography_pref, cx);
        let ui_typo_key = (ui_typography_pref, font_inv_gen);
        let theme_changed = self.last_applied_theme != Some(resolved_theme);
        if theme_changed {
            self.last_applied_theme = Some(resolved_theme);
            apply_desktop_theme_resolved(resolved_theme, cx);
        }
        let ui_typo_changed = self.last_applied_ui_typography.as_ref() != Some(&ui_typo_key);
        if theme_changed
            || self.last_applied_font_size != Some(font_size_ui)
            || self.last_applied_code_font != Some((font_size_code, resolved_mono_font))
            || ui_typo_changed
        {
            self.last_applied_font_size = Some(font_size_ui);
            self.last_applied_code_font = Some((font_size_code, resolved_mono_font));
            self.last_applied_ui_typography = Some(ui_typo_key);
            apply_typography_to_gpui_theme(
                font_size_ui,
                font_size_code,
                resolved_mono_font,
                &resolved_ui_typography,
                cx,
            );
            window.set_rem_size(rem_size_for_ui_font(font_size_ui));
            if ui_typo_changed {
                self.cached_optical_text_metrics =
                    probe_optical_text_metrics(&resolved_ui_typography, window);
            }
        }
        // Synchronize in-conversation search input, focus restoration, and match scrolling.
        {
            let (
                in_ws,
                ts_open,
                ts_query,
                ts_sync_seq,
                ts_scroll_seq,
                active_tid,
                active_match,
            ) = {
                let store = &self.app_state.read(cx).store;
                let active_match = (store.primary_mode == PrimaryMode::Workspace
                    && store.thread_search.open
                    && store.thread_search.scroll_request_seq != self.last_thread_search_scroll_seq)
                    .then(|| store.active_thread_search_results().active_match().cloned())
                    .flatten();
                (
                    store.primary_mode == PrimaryMode::Workspace,
                    store.thread_search.open,
                    store.thread_search.query.clone(),
                    store.thread_search.input_sync_seq,
                    store.thread_search.scroll_request_seq,
                    store.active_thread_id.clone(),
                    active_match,
                )
            };
            if ts_sync_seq != self.last_thread_search_input_sync_seq {
                self.last_thread_search_input_sync_seq = ts_sync_seq;
                if self.thread_search_input.read(cx).value().as_str() != ts_query.as_str() {
                    self.thread_search_input
                        .update(cx, |i, cx| i.set_value(ts_query, window, cx));
                }
            }
            if !ts_open && self.last_thread_search_open {
                let origin = self.thread_search_composer_origin.take();
                let resume_composer = in_ws && origin.is_some() && origin == active_tid;
                if window.focused(cx).is_none()
                    || self
                        .thread_search_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                {
                    if resume_composer {
                        self.composer_input
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx);
                    } else {
                        self.focus_handle.focus(window, cx);
                    }
                }
            }
            self.last_thread_search_open = ts_open;

            if ts_scroll_seq != self.last_thread_search_scroll_seq {
                self.last_thread_search_scroll_seq = ts_scroll_seq;
                if in_ws
                    && ts_open
                    && let Some(matched) = active_match
                {
                    let viewport = self.timeline_scroll.bounds();
                    let cur_off_y = f32::from(self.timeline_scroll.offset().y);
                    let item_in_view = self
                        .timeline_scroll
                        .bounds_for_item(matched.visible_scroll_idx)
                        .is_some_and(|b| {
                            let vp_h = f32::from(viewport.size.height);
                            if vp_h <= 1.0 {
                                return false;
                            }
                            let item_top = f32::from(b.top()) + cur_off_y;
                            let item_bottom = f32::from(b.bottom()) + cur_off_y;
                            item_bottom > f32::from(viewport.top()) + 72.0
                                && item_top < f32::from(viewport.bottom()) - 40.0
                        });
                    if matched.supports_range_reveal() {
                        if !item_in_view {
                            let next_up = crate::ui::messages_timeline::scroll_timeline_to_anchor(
                                &self.timeline_scroll,
                                matched.visible_scroll_idx,
                                88.0,
                            );
                            self.timeline_auto_follow = false;
                            self.timeline_smooth_scroll = None;
                            self.timeline_scroll_follow_pending = false;
                            self.last_timeline_scroll_y =
                                f32::from(self.timeline_scroll.offset().y);
                            self.app_state.update(cx, |s, _| {
                                s.store.pending_scroll_to_bottom = false;
                                s.store.pending_smooth_scroll_to_bottom = false;
                                s.store.pending_smooth_scroll_target_y = None;
                                s.store.timeline_scrolled_up = next_up;
                            });
                        }
                    } else {
                        let (smooth_y, next_up) =
                            match crate::ui::messages_timeline::compute_timeline_anchor_target(
                                &self.timeline_scroll,
                                matched.visible_scroll_idx,
                                88.0,
                            ) {
                                Some((y, up)) => (Some(y), up),
                                None => (
                                    None,
                                    crate::ui::messages_timeline::scroll_timeline_to_anchor(
                                        &self.timeline_scroll,
                                        matched.visible_scroll_idx,
                                        88.0,
                                    ),
                                ),
                            };
                        self.timeline_auto_follow = false;
                        self.timeline_scroll_follow_pending = false;
                        if smooth_y.is_none() {
                            self.timeline_smooth_scroll = None;
                            self.last_timeline_scroll_y =
                                f32::from(self.timeline_scroll.offset().y);
                        }
                        self.app_state.update(cx, |s, _| {
                            s.store.pending_scroll_to_bottom = false;
                            s.store.pending_smooth_scroll_to_bottom = false;
                            s.store.pending_smooth_scroll_target_y = smooth_y;
                            s.store.timeline_scrolled_up = next_up;
                        });
                    }
                }
            }
        }
        let (
            in_workspace,
            active_timeline_tid,
            timeline_content_sig,
            mut timeline_scrolled_up,
            need_smooth_bottom,
            smooth_target_y,
            need_smooth_terminal_bottom,
        ) = {
            let store = &self.app_state.read(cx).store;
            (
                store.primary_mode == PrimaryMode::Workspace,
                store.active_thread_id.clone(),
                active_timeline_scroll_sig(store),
                store.timeline_scrolled_up,
                store.pending_smooth_scroll_to_bottom,
                store.pending_smooth_scroll_target_y,
                store.pending_smooth_terminal_scroll_to_bottom,
            )
        };
        let mut timeline_scrolling_to_bottom = false;
        if in_workspace {
            let cur_max_y = f32::from(self.timeline_scroll.max_offset().y);
            let cur_off_y = f32::from(self.timeline_scroll.offset().y);
            let distance_from_bottom = (cur_max_y + cur_off_y).max(0.0);
            let thread_switched = self.last_timeline_thread_id != active_timeline_tid;

            if let Some(y) = restore_y {
                self.app_state.update(cx, |s, _| {
                    s.store.pending_scroll_to_bottom = false;
                    s.store.pending_smooth_scroll_to_bottom = false;
                    s.store.pending_smooth_scroll_target_y = None;
                    s.store.pending_restore_scroll_y = None;
                });
                self.timeline_scroll
                    .set_offset(gpui_kit::point(px(0.0), px(y)));
                self.last_timeline_thread_id = active_timeline_tid;
                self.last_timeline_content_sig = timeline_content_sig;
                self.last_timeline_scroll_y = y;
                self.last_timeline_max_y = cur_max_y;
                self.timeline_auto_follow =
                    !timeline_scrolled_up && (cur_max_y <= 40.0 || (cur_max_y + y) <= 12.0);
                self.timeline_smooth_scroll = None;
                self.timeline_scroll_follow_pending = false;
            } else {
                // Detect manual user scrolling (including scrollbar thumb drags where `on_scroll`
                // does not fire). Any manual scroll cancels an in-flight smooth transition; upward
                // movement disengages `timeline_auto_follow` immediately.
                let any_pending_jump =
                    need_bottom || need_smooth_bottom || smooth_target_y.is_some();
                let user_moved_up = !thread_switched
                    && !any_pending_jump
                    && cur_off_y > self.last_timeline_scroll_y + 0.5;
                let user_moved_down = !thread_switched
                    && !any_pending_jump
                    && cur_off_y < self.last_timeline_scroll_y - 0.5;

                if thread_switched {
                    self.timeline_auto_follow = !timeline_scrolled_up;
                    self.timeline_smooth_scroll = None;
                } else if user_moved_up {
                    // Ignore passive GPUI offset clamping when content shrinks at the bottom
                    // (e.g., a thinking block collapsing while already pinned to bottom).
                    if cur_max_y > 40.0 && distance_from_bottom > 4.0 {
                        self.timeline_auto_follow = false;
                        self.timeline_smooth_scroll = None;
                        if distance_from_bottom > 48.0 && !timeline_scrolled_up {
                            timeline_scrolled_up = true;
                            self.app_state.update(cx, |s, _| {
                                s.store.timeline_scrolled_up = true;
                            });
                        }
                    }
                } else if !self.timeline_scroll_follow_pending && user_moved_down {
                    // Manual downward scroll cancels any in-flight target-offset glide.
                    if self.timeline_smooth_scroll.is_some() {
                        self.timeline_smooth_scroll = None;
                    }
                    if distance_from_bottom <= 12.0 {
                        self.timeline_auto_follow = true;
                    }
                    if distance_from_bottom <= 48.0 && timeline_scrolled_up {
                        timeline_scrolled_up = false;
                        self.app_state.update(cx, |s, _| {
                            s.store.timeline_scrolled_up = false;
                        });
                    }
                }

                if timeline_scrolled_up && !any_pending_jump {
                    self.timeline_auto_follow = false;
                    // Only cancel a bottom-seeking glide when scrolled up; keep upward/target-offset
                    // glides (dot rail / summary jumps) running smoothly to their anchor.
                    if self
                        .timeline_smooth_scroll
                        .is_some_and(super::panel_motion::SmoothScrollTo::is_bottom)
                    {
                        self.timeline_smooth_scroll = None;
                    }
                }

                let content_changed =
                    thread_switched || timeline_content_sig != self.last_timeline_content_sig;
                let grew = !thread_switched && cur_max_y > self.last_timeline_max_y + 0.5;
                let mut next_recorded_scroll_y = cur_off_y;

                if need_bottom {
                    self.app_state.update(cx, |s, _| {
                        s.store.pending_scroll_to_bottom = false;
                        s.store.pending_smooth_scroll_to_bottom = false;
                        s.store.pending_smooth_scroll_target_y = None;
                        s.store.timeline_scrolled_up = false;
                    });
                    self.timeline_smooth_scroll = None;
                    self.timeline_auto_follow = true;
                    self.timeline_scroll.scroll_to_bottom();
                    timeline_scrolling_to_bottom = true;
                    self.timeline_scroll_follow_pending = true;
                    window.refresh();
                } else if need_smooth_bottom {
                    self.app_state.update(cx, |s, _| {
                        s.store.pending_smooth_scroll_to_bottom = false;
                        s.store.pending_smooth_scroll_target_y = None;
                        s.store.timeline_scrolled_up = false;
                    });
                    self.timeline_auto_follow = true;
                    timeline_scrolling_to_bottom = true;
                    let reduced = cx.reduce_motion();
                    if reduced || distance_from_bottom <= 4.0 {
                        self.timeline_smooth_scroll = None;
                        self.timeline_scroll.scroll_to_bottom();
                        self.timeline_scroll_follow_pending = true;
                        window.refresh();
                    } else {
                        let anim = super::panel_motion::SmoothScrollTo::to_bottom(
                            cur_off_y,
                            cur_max_y,
                            std::time::Instant::now(),
                        );
                        self.timeline_smooth_scroll = Some(anim);
                        self.timeline_scroll_follow_pending = false;
                        window.request_animation_frame();
                    }
                } else if let Some(target_y) = smooth_target_y {
                    self.app_state.update(cx, |s, _| {
                        s.store.pending_smooth_scroll_target_y = None;
                    });
                    let clamped_target = if cur_max_y <= 0.0 {
                        0.0
                    } else {
                        target_y.clamp(-cur_max_y, 0.0)
                    };
                    let target_at_bottom = cur_max_y <= 40.0 || (cur_max_y + clamped_target) <= 12.0;
                    self.timeline_auto_follow = target_at_bottom && !timeline_scrolled_up;
                    let reduced = cx.reduce_motion();
                    if reduced || (clamped_target - cur_off_y).abs() <= 2.0 {
                        self.timeline_smooth_scroll = None;
                        self.timeline_scroll
                            .set_offset(gpui_kit::point(px(0.0), px(clamped_target)));
                        next_recorded_scroll_y = clamped_target;
                    } else {
                        let anim = super::panel_motion::SmoothScrollTo::to_offset_y(
                            cur_off_y,
                            clamped_target,
                            cur_max_y,
                            std::time::Instant::now(),
                        );
                        self.timeline_smooth_scroll = Some(anim);
                        self.timeline_scroll_follow_pending = false;
                        window.request_animation_frame();
                    }
                } else if let Some(anim) = self.timeline_smooth_scroll {
                    let (next_y, finished) =
                        anim.sample(cur_max_y, std::time::Instant::now(), cx.reduce_motion());
                    if anim.is_bottom() {
                        timeline_scrolling_to_bottom = true;
                    }
                    if finished {
                        self.timeline_smooth_scroll = None;
                        if anim.is_bottom() {
                            self.timeline_auto_follow = true;
                            self.timeline_scroll.scroll_to_bottom();
                            self.timeline_scroll_follow_pending = true;
                            next_recorded_scroll_y = -cur_max_y;
                            window.refresh();
                        } else {
                            self.timeline_scroll
                                .set_offset(gpui_kit::point(px(0.0), px(next_y)));
                            next_recorded_scroll_y = next_y;
                        }
                    } else {
                        self.timeline_scroll
                            .set_offset(gpui_kit::point(px(0.0), px(next_y)));
                        next_recorded_scroll_y = next_y;
                        window.request_animation_frame();
                    }
                } else if self.timeline_auto_follow && !timeline_scrolled_up {
                    // Setting the handle's one-shot `scroll_to_bottom` flag before prepaint costs
                    // one bool write and guarantees that EVERY layout growth — streaming tokens,
                    // async `BaseTextView::markdown` background parse commits, expanding tool
                    // cards, or decoded inline images — snaps to the new bottom in the same frame.
                    self.timeline_scroll.scroll_to_bottom();
                    timeline_scrolling_to_bottom = true;
                    if content_changed || grew {
                        self.timeline_scroll_follow_pending = true;
                        window.refresh();
                    } else {
                        self.timeline_scroll_follow_pending = false;
                    }
                } else {
                    self.timeline_scroll_follow_pending = false;
                }

                self.last_timeline_thread_id = active_timeline_tid;
                self.last_timeline_content_sig = timeline_content_sig;
                self.last_timeline_scroll_y = next_recorded_scroll_y;
                self.last_timeline_max_y = cur_max_y;
            }
        } else {
            self.timeline_smooth_scroll = None;
            self.timeline_scroll_follow_pending = false;
        }
        if command_palette_open && !self.last_command_palette_open {
            let store = &self.app_state.read(cx).store;
            self.quick_search_composer_origin = if store.primary_mode
                == crate::state::PrimaryMode::Workspace
                && self
                    .composer_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            {
                store.active_thread_id.clone()
            } else {
                None
            };
            self.palette_scroll.set_offset(Default::default());
            if self.palette_input.read(cx).value().as_str() != command_palette_query.as_str() {
                self.palette_input
                    .update(cx, |i, cx| i.set_value(command_palette_query, window, cx));
            }
            self.palette_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !command_palette_open && self.last_command_palette_open {
            let origin = self.quick_search_composer_origin.take();
            let store = &self.app_state.read(cx).store;
            // A search action can navigate away. Resume typing only if the
            // composer still belongs to the conversation that opened search.
            let resume_composer = origin.is_some()
                && store.primary_mode == crate::state::PrimaryMode::Workspace
                && origin == store.active_thread_id;
            if window.focused(cx).is_none()
                || self.palette_focus_scope.contains_focused(window, cx)
                || self.palette_input.read(cx).focus_handle(cx).is_focused(window)
            {
                if resume_composer {
                    self.composer_input.read(cx).focus_handle(cx).focus(window, cx);
                } else {
                    self.focus_handle.focus(window, cx);
                }
            }
        }
        self.last_command_palette_open = command_palette_open;
        let can_focus_composer = in_workspace && {
            let store = &self.app_state.read(cx).store;
            super::expanded_workspace_dock(store, store.file_preview_expansion()).is_none()
        };
        if model_open && !self.last_model_picker_open {
            if model_query_empty && !self.model_search_input.read(cx).value().is_empty() {
                self.model_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.model_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !model_open && self.last_model_picker_open {
            self.restore_focus_if_input_focused(
                &self.model_search_input,
                can_focus_composer,
                window,
                cx,
            );
        }
        self.last_model_picker_open = model_open;
        if ui_font_picker_target.is_some()
            && self.last_ui_font_picker_target != ui_font_picker_target
        {
            if ui_font_query_empty && !self.ui_font_search_input.read(cx).value().is_empty() {
                self.ui_font_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.ui_font_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if ui_font_picker_target.is_none() && self.last_ui_font_picker_target.is_some() {
            self.restore_focus_if_input_focused(
                &self.ui_font_search_input,
                can_focus_composer,
                window,
                cx,
            );
        }
        self.last_ui_font_picker_target = ui_font_picker_target;
        let (
            summary_qadd_now,
            sched_seeds,
            proj_open_now,
            proj_query_empty,
            branch_open_now,
            branch_query_empty,
            branch_create_now,
        ) = {
            let store = &self.app_state.read(cx).store;
            let has_seed = store.primary_mode == crate::state::PrimaryMode::Schedules
                && store.schedule_page == crate::state::app_state::SchedulePage::Editor
                && (store.schedule_draft.seed_nl.is_some()
                    || store.schedule_draft.seed_title.is_some()
                    || store.schedule_draft.seed_trigger.is_some()
                    || store.schedule_draft.seed_prompt.is_some()
                    || store.schedule_draft.seed_max_runs.is_some());
            (
                store.summary_expand.quick_add_target,
                has_seed,
                store.project_switcher_open,
                store.project_switcher_query.is_empty(),
                store.branch_switcher_open,
                store.branch_switcher_query.is_empty(),
                store.branch_create_mode,
            )
        };
        if proj_open_now && !self.last_project_switcher_open {
            if proj_query_empty && !self.project_search_input.read(cx).value().is_empty() {
                self.project_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.project_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !proj_open_now && self.last_project_switcher_open {
            self.restore_focus_if_input_focused(
                &self.project_search_input,
                can_focus_composer,
                window,
                cx,
            );
        }
        self.last_project_switcher_open = proj_open_now;
        if branch_open_now && !self.last_branch_switcher_open {
            if branch_query_empty && !self.branch_search_input.read(cx).value().is_empty() {
                self.branch_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.branch_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !branch_open_now && self.last_branch_switcher_open {
            self.restore_focus_if_input_focused(
                &self.branch_search_input,
                can_focus_composer,
                window,
                cx,
            );
        }
        self.last_branch_switcher_open = branch_open_now;
        if branch_create_now && !self.last_branch_create_mode {
            self.new_branch_input
                .update(cx, |i, cx| i.set_value("", window, cx));
            self.new_branch_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !branch_create_now && self.last_branch_create_mode {
            if branch_open_now && self.new_branch_input.read(cx).focus_handle(cx).is_focused(window)
            {
                self.branch_search_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            } else {
                self.restore_focus_if_input_focused(
                    &self.new_branch_input,
                    can_focus_composer,
                    window,
                    cx,
                );
            }
        }
        self.last_branch_create_mode = branch_create_now;
        if summary_qadd_now != self.last_summary_quick_add {
            if let Some(target) = summary_qadd_now {
                let locale = self.app_state.read(cx).store.active_locale();
                let placeholder = match target {
                    crate::state::SummaryQuickAddTarget::LiveView => tr(
                        locale,
                        "URL or Title | URL (e.g. http://127.0.0.1:8788)...",
                        "输入地址或 名称 | 地址（如 http://127.0.0.1:8788）…",
                    ),
                    crate::state::SummaryQuickAddTarget::Task
                    | crate::state::SummaryQuickAddTarget::Milestone => {
                        tr(locale, "Add item and press Enter...", "输入内容并回车添加…")
                    }
                };
                self.summary_quick_add_input.update(cx, |i, cx| {
                    i.set_placeholder(placeholder, window, cx);
                    i.set_value("", window, cx);
                });
                self.summary_quick_add_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            } else {
                self.restore_focus_if_input_focused(
                    &self.summary_quick_add_input,
                    can_focus_composer,
                    window,
                    cx,
                );
            }
            self.last_summary_quick_add = summary_qadd_now;
        }
        if sched_seeds {
            let (st_nl, st_t, st_tr, st_p, st_mr) = self.app_state.update(cx, |s, _| {
                (
                    s.store.schedule_draft.seed_nl.take(),
                    s.store.schedule_draft.seed_title.take(),
                    s.store.schedule_draft.seed_trigger.take(),
                    s.store.schedule_draft.seed_prompt.take(),
                    s.store.schedule_draft.seed_max_runs.take(),
                )
            });
            if let Some(v) = st_nl {
                self.schedule_nl_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_t {
                self.schedule_title_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_tr {
                self.schedule_trigger_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_p {
                self.schedule_prompt_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_mr {
                self.schedule_max_runs_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            self.schedule_prompt_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        let clear_git_commit = self.app_state.update(cx, |s, _| {
            std::mem::take(&mut s.store.pending_clear_git_commit_input)
        });
        if clear_git_commit {
            self.commit_input
                .update(cx, |i, cx| i.set_value("", window, cx));
        }
        let current_reset_gen = self.app_state.read(cx).store.config_reset_gen;
        let last_reset_gen = window.use_keyed_state("shell-config-reset-gen", cx, |_, _| 0u64);
        if *last_reset_gen.read(cx) != current_reset_gen {
            last_reset_gen.update(cx, |v, _| *v = current_reset_gen);
            let (relay_url, browser_path) = {
                let cfg = &self.app_state.read(cx).store.config;
                (
                    cfg.remote_hub.effective_relay_url(),
                    cfg.web_viewer.custom_browser_path.clone().unwrap_or_default(),
                )
            };
            self.remote_relay_url_input
                .update(cx, |i, cx| i.set_value(relay_url, window, cx));
            self.web_custom_browser_path_input
                .update(cx, |i, cx| i.set_value(browser_path, window, cx));
        }
        let locale_changed = self.last_applied_locale != Some(active_locale);
        if locale_changed {
            self.last_applied_locale = Some(active_locale);
            cx.set_menus(crate::build_app_menus_for_locale(active_locale));
            self.apply_locale_placeholders(active_locale, window, cx);
            if let Some(page) = &mut self.child_page {
                page.sync_locale(active_locale, window, cx);
            }
        }
        let (composer_ghost_active, composer_is_room) = {
            let store = &self.app_state.read(cx).store;
            let ghost = self.composer_input.read(cx).value().is_empty()
                && store.composer_chips.is_empty()
                && store.composer_popup.is_none()
                && store.active_composer_next_suggestion().is_some();
            let is_room = store
                .active_thread()
                .is_some_and(crate::domain::Thread::is_multi_agent_room);
            (ghost, is_room)
        };
        let composer_schedule_guided = self.app_state.read(cx).store.is_active_schedule_guided();
        let active_ask_has_options = self
            .app_state
            .read(cx)
            .store
            .active_pending_ask_has_options();
        let desired_ph = if let Some(has_options) = active_ask_has_options {
            if has_options {
                tr(
                    active_locale,
                    "Optional note or custom answer (Enter to submit)",
                    "补充说明或自定义回答（可选，Enter 提交）",
                )
            } else {
                tr(
                    active_locale,
                    "Type your answer (Enter to submit)",
                    "输入你的回答（Enter 提交）",
                )
            }
        } else if composer_ghost_active {
            ""
        } else if composer_schedule_guided {
            tr(
                active_locale,
                "Describe when and what to run, e.g. Every weekday at 09:30 check main CI and advisories",
                "描述触发时间和任务内容，例如：每个工作日早上 9:30 检查主分支 CI 与依赖安全，只汇报异常",
            )
        } else if composer_is_room {
            tr(
                active_locale,
                "Message room. @ members or files, $ skills, / commands",
                "输入消息，@ 提及成员或文件，$ 调用技能，/ 执行命令",
            )
        } else {
            t(active_locale, UiText::ComposerPlaceholder)
        };
        let room_ph_state = window.use_keyed_state("shell-cmp-room-ph", cx, |_, _| {
            (false, false, false, None::<bool>, Locale::EnUs)
        });
        let desired_key = (
            composer_ghost_active,
            composer_schedule_guided,
            composer_is_room,
            active_ask_has_options,
            active_locale,
        );
        if *room_ph_state.read(cx) != desired_key
            || composer_ghost_active != self.last_composer_ghost_active
            || locale_changed
        {
            self.last_composer_ghost_active = composer_ghost_active;
            room_ph_state.update(cx, |k, _| *k = desired_key);
            let (min_rows, max_rows) = if active_ask_has_options.is_some() {
                (1, 5)
            } else {
                (2, 7)
            };
            self.composer_input.update(cx, |i, cx| {
                i.set_placeholder(desired_ph, window, cx);
                i.set_auto_grow(min_rows, max_rows, cx);
            });
        }
        if let Some(restored_prompt) = self
            .app_state
            .update(cx, |s, _| s.store.pending_restored_composer_prompt.take())
        {
            self.composer_input.update(cx, |inp, cx| {
                super::modals::set_textarea_and_focus_end(inp, restored_prompt, window, cx);
            });
        }
        if terminal_open_now {
            if !self.last_terminal_open || active_terminal_idle {
                self.app_state.update(cx, |s, cx| {
                    s.ensure_active_terminal_pty(cx);
                });
            }
            if !self.last_terminal_open {
                self.terminal_focus.focus(window, cx);
                self.terminal_scroll_follow_pending = true;
            }
            let term_bounds = self.terminal_scroll.bounds();
            let bw = f32::from(term_bounds.size.width);
            let bh = f32::from(term_bounds.size.height);
            if bw > 80.0 && bh > 40.0 {
                let ui_scale = (font_size_ui / 14.0).clamp(0.85, 1.5);
                let font_px = (12.0 * ui_scale).clamp(10.0, 22.0);
                let cell_w = (font_px * 0.605).max(6.0);
                let row_h = (font_px * 1.42).round().max(15.0);
                let inner_w = (bw - 28.0).max(80.0);
                let inner_h = (bh - 2.0 * crate::ui::terminal_drawer::TERM_PAD_TOP).max(32.0);
                let cols = ((inner_w / cell_w).floor() as usize).clamp(40, 260);
                let rows = ((inner_h / row_h).floor() as usize).clamp(4, 100);
                if self.last_terminal_grid_size != Some((cols, rows)) {
                    self.last_terminal_grid_size = Some((cols, rows));
                    self.app_state.update(cx, |s, cx| {
                        s.resize_active_terminal(cols, rows, cx);
                    });
                }
            }
            let cur_max_y = f32::from(self.terminal_scroll.max_offset().y);
            let cur_off_y = f32::from(self.terminal_scroll.offset().y);
            let term_dist = (cur_max_y + cur_off_y).max(0.0);
            let term_user_moved_up =
                !need_smooth_terminal_bottom && cur_off_y > self.last_terminal_scroll_y + 0.5;
            if term_user_moved_up && !crate::infra::terminal::is_scroll_at_bottom(cur_max_y, cur_off_y) {
                self.terminal_smooth_scroll = None;
                if terminal_auto_scroll {
                    terminal_auto_scroll = false;
                    self.app_state.update(cx, |s, _| {
                        s.store.terminal_auto_scroll = false;
                    });
                }
            } else if !self.terminal_scroll_follow_pending
                && self.terminal_smooth_scroll.is_none()
                && !need_smooth_terminal_bottom
                && (cur_off_y - self.last_terminal_scroll_y).abs() > 0.5
            {
                let at_bottom = crate::infra::terminal::is_scroll_at_bottom(cur_max_y, cur_off_y);
                if at_bottom != terminal_auto_scroll {
                    terminal_auto_scroll = at_bottom;
                    self.app_state.update(cx, |s, _| {
                        s.store.terminal_auto_scroll = at_bottom;
                    });
                }
            }
            let output_advanced = terminal_output_seq != self.last_terminal_output_seq;
            if output_advanced {
                self.last_terminal_output_seq = terminal_output_seq;
            }
            let grew = cur_max_y > self.last_terminal_max_y + 0.5;
            let mut next_term_scroll_y = cur_off_y;

            if need_smooth_terminal_bottom {
                self.app_state.update(cx, |s, _| {
                    s.store.pending_smooth_terminal_scroll_to_bottom = false;
                    s.store.terminal_auto_scroll = true;
                });
                if cx.reduce_motion() || term_dist <= 4.0 {
                    self.terminal_smooth_scroll = None;
                    self.terminal_scroll.scroll_to_bottom();
                    self.terminal_scroll_follow_pending = true;
                    window.refresh();
                } else {
                    self.terminal_smooth_scroll = Some(super::panel_motion::SmoothScrollTo::to_bottom(
                        cur_off_y,
                        cur_max_y,
                        std::time::Instant::now(),
                    ));
                    self.terminal_scroll_follow_pending = false;
                    window.request_animation_frame();
                }
            } else if let Some(anim) = self.terminal_smooth_scroll {
                let (next_y, finished) =
                    anim.sample(cur_max_y, std::time::Instant::now(), cx.reduce_motion());
                if finished {
                    self.terminal_smooth_scroll = None;
                    self.terminal_scroll.scroll_to_bottom();
                    self.terminal_scroll_follow_pending = true;
                    next_term_scroll_y = -cur_max_y;
                    window.refresh();
                } else {
                    self.terminal_scroll
                        .set_offset(gpui_kit::point(px(0.0), px(next_y)));
                    next_term_scroll_y = next_y;
                    window.request_animation_frame();
                }
            } else if terminal_auto_scroll
                && (output_advanced || self.terminal_scroll_follow_pending || grew)
            {
                self.terminal_scroll.scroll_to_bottom();
                if output_advanced {
                    self.terminal_scroll_follow_pending = true;
                    window.refresh();
                } else {
                    self.terminal_scroll_follow_pending = false;
                }
            } else {
                self.terminal_scroll_follow_pending = false;
            }
            self.last_terminal_scroll_y = next_term_scroll_y;
            self.last_terminal_max_y = cur_max_y;
        } else if self.last_terminal_open && self.terminal_focus.is_focused(window) {
            self.focus_handle.focus(window, cx);
            self.terminal_smooth_scroll = None;
            self.terminal_scroll_follow_pending = false;
        } else {
            self.terminal_smooth_scroll = None;
            self.terminal_scroll_follow_pending = false;
        }
        self.last_terminal_open = terminal_open_now;
        let palette = DesktopPalette::for_resolved(resolved_theme)
            .with_font_size(font_size_ui)
            .with_code_appearance(code_theme_pref, resolved_mono_font, font_size_code)
            .with_optical_text_metrics(self.cached_optical_text_metrics);
        PreparedFrame {
            system_is_dark,
            resolved_ui_typography,
            palette,
            timeline_scrolling_to_bottom,
        }
    }

    /// The input and filter share the lifetime of the settings sidebar, not
    /// any particular Back control. Collapsing the sidebar does not leave it.
    fn reset_inactive_settings_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = &self.app_state.read(cx).store;
        if matches!(
            store.primary_mode,
            PrimaryMode::Settings | PrimaryMode::Resources | PrimaryMode::Integrations
        ) {
            return;
        }

        if !store.settings_search_query.is_empty() {
            self.app_state.update(cx, |s, _| s.store.settings_search_query.clear());
        }
        if !self.settings_search_input.read(cx).value().is_empty() {
            self.settings_search_input.update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    fn restore_focus_if_input_focused(
        &self,
        input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
        can_focus_composer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if input.read(cx).focus_handle(cx).is_focused(window) {
            if can_focus_composer {
                self.composer_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            } else {
                self.focus_handle.focus(window, cx);
            }
        }
    }

    fn apply_locale_placeholders(
        &self,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search settings...", "搜索设置…"), window, cx);
        });
        self.composer_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::ComposerPlaceholder), window, cx);
        });
        self.palette_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search QioQio", "搜索 QioQio"), window, cx);
        });
        self.commit_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "feat(desktop): add QioQio GPUI workspace",
                    "提交说明（例如：feat(desktop): 完善功能）",
                ),
                window,
                cx,
            );
        });
        self.provider_name_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Provider name", "供应商名称"), window, cx);
        });
        self.add_provider_key_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Enter a key for this endpoint",
                    "输入此地址对应的密钥",
                ),
                window,
                cx,
            );
        });
        for field in [&self.provider_limits.context, &self.provider_limits.output] {
            field.update(cx, |i, cx| i.set_placeholder(tr(locale, "Auto", "自动"), window, cx));
        }
        self.provider_test_model_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Model ID (optional for testing)",
                    "模型 ID（仅测试时可留空）",
                ),
                window,
                cx,
            );
        });
        self.provider_key_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Paste API key (stored in OS Keychain)",
                    "粘贴 API Key（安全存入本机密钥链）",
                ),
                window,
                cx,
            );
        });
        self.provider_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::ProvidersSearchPlaceholder), window, cx);
        });
        self.oauth_code_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Paste callback URL (http://localhost:1455/...) or code#state",
                    "粘贴回调链接 (http://localhost:1455/...) 或授权码 code#state",
                ),
                window,
                cx,
            );
        });
        self.remote_ws_url_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "ssh://user@host/path or wss://host/ws",
                    "ssh://user@host/path 或 wss://host/ws",
                ),
                window,
                cx,
            );
        });
        self.remote_ws_token_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Session token (memory-only)",
                    "会话令牌（仅保留在内存中）",
                ),
                window,
                cx,
            );
        });
        self.blackboard_note_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "e.g. auth/strategy or fact/api_schema",
                    "例如 auth/strategy 或 fact/api_schema",
                ),
                window,
                cx,
            );
        });
        self.blackboard_value_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Plain text or JSON payload...",
                    "输入纯文本或 JSON 载荷…",
                ),
                window,
                cx,
            );
        });
        self.blackboard_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Filter keys, values, or authors...",
                    "搜索键名、内容或写入者…",
                ),
                window,
                cx,
            );
        });
        self.research_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Filter sources by title, host, or [n]...",
                    "按标题、域名或 [n] 筛选来源…",
                ),
                window,
                cx,
            );
        });
        self.model_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search models...", "搜索模型…"), window, cx);
        });
        self.project_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search projects...", "搜索项目"), window, cx);
        });
        self.branch_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search branches or Worktrees...",
                    "搜索分支或 Worktree…",
                ),
                window,
                cx,
            );
        });
        self.new_branch_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "e.g. feat/new-branch", "例如：feat/new-branch"),
                window,
                cx,
            );
        });
        self.ui_font_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search fonts...", "搜索字体…"), window, cx);
        });
        self.modules_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Filter M01–M18...", "搜索模块 M01–M18…"),
                window,
                cx,
            );
        });
        self.skills_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Search skills...", "搜索 Skill…"),
                window,
                cx,
            );
        });
        self.mcp_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Search MCP servers...", "搜索 MCP 服务器…"),
                window,
                cx,
            );
        });
        self.file_tree_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::FileTreeSearchPlaceholder), window, cx);
        });
        self.diff_filter_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::DiffFilterPlaceholder), window, cx);
        });
        self.trace_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search call trace content...",
                    "搜索调用轨迹内容...",
                ),
                window,
                cx,
            );
        });
        self.thread_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search in conversation...",
                    "在当前对话中搜索…",
                ),
                window,
                cx,
            );
        });
        self.fact_cloud_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search symbols, claims, surfaces, untested gaps...",
                    "搜索符号、声明、Surface 路径或未覆盖缺口…",
                ),
                window,
                cx,
            );
        });
        self.fact_cloud_version_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Target version (drift check)",
                    "目标版本（触发漂移预警）",
                ),
                window,
                cx,
            );
        });
        self.assets_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search titles, tags or attr:key=value",
                    "搜索标题、标签或 attr:key=value",
                ),
                window,
                cx,
            );
        });
        self.summary_quick_add_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Add item and press Enter...", "输入内容并回车添加…"),
                window,
                cx,
            );
        });
        self.schedule_nl_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Check the build every weekday at 9 am",
                    "例如，每个工作日早上 9 点检查构建状态",
                ),
                window,
                cx,
            );
        });
        self.schedule_title_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "e.g. Nightly test sweep", "例如：每日测试巡检"),
                window,
                cx,
            );
        });
        self.schedule_trigger_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "e.g. 30m or 0 9 * * 1-5",
                    "例如：30m 或 0 9 * * 1-5",
                ),
                window,
                cx,
            );
        });
        self.schedule_prompt_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "What should the agent do each time?",
                    "每次运行时，Agent 需要做什么？",
                ),
                window,
                cx,
            );
        });
        self.schedule_max_runs_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Unlimited", "不限次数"), window, cx);
        });
        if let Some((ref inp, _)) = self.app_state.read(cx).store.mission_steer_input {
            let inp = inp.clone();
            inp.update(cx, |i, cx| {
                i.set_placeholder(
                    tr(
                        locale,
                        "Steer directive and press Enter...",
                        "输入纠偏指令并回车…",
                    ),
                    window,
                    cx,
                );
            });
        }
    }

    pub(super) fn drain_web_viewer_events(&mut self, cx: &mut Context<Self>) -> usize {
        let mut wk_events = self.wk_webview_host.drain_events();
        let wk_active = crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && self
                .app_state
                .read(cx)
                .store
                .web_runtime
                .effective_backend_kind()
                == crate::domain::WebBackendKind::WkWebView;

        let rt_events = self.app_state.update(cx, |s, _| {
            let mut drained = s.store.web_runtime.drain_events();
            if wk_active {
                drained.retain(|ev| {
                    should_accept_runtime_event_when_wk_active(ev, &s.store.web_tabs)
                });
            }
            drained
        });

        let total = rt_events.len() + wk_events.len();
        if total > 0 {
            for ev in &wk_events {
                if let crate::domain::WebBackendEvent::Navigated { tab_id, url, .. } = ev {
                    self.web_wk_navigated_urls
                        .insert(tab_id.clone(), url.clone());
                }
            }
            self.app_state.update(cx, |s, cx| {
                for ev in rt_events {
                    s.store.handle_web_backend_event(ev);
                }
                for ev in wk_events.drain(..) {
                    s.store.handle_web_backend_event(ev);
                }
                cx.notify();
            });
        }
        total
    }

    fn sync_web_viewer_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.web_clear_flag.take() {
            let _ = self.wk_webview_host.clear_browsing_data();
            self.web_wk_navigated_urls.clear();
            self.web_snapshot_cache.clear();
        }

        let _ = self.drain_web_viewer_events(cx);
        let has_active_dialog = gpui_kit::component::WindowExt::has_active_dialog(window, cx);

        let (
            active_web,
            any_web_active,
            effective_backend,
            dock_showing_web,
            active_tab_live_snap,
            occluded,
            non_live_ids,
        ) = {
            let store = &self.app_state.read(cx).store;
            let active = store.active_web_tab().cloned();
            let active_key = active.as_ref().map(|t| (t.id.clone(), t.url.clone()));
            let any_active = store.web_tabs.values().any(|t| {
                t.lifecycle == crate::domain::WebLifecycleState::Live || t.is_loading
            });
            let effective = store.web_runtime.effective_backend_kind();
            let dock_showing_web = store.primary_mode == PrimaryMode::Workspace
                && store.right_dock_open
                && store.right_dock_tab == crate::domain::RightDockTab::Web;
            let occluded = super::overlays::OverlayState::capture(store)
                .is_web_viewport_occluded_with_dialog(store, has_active_dialog, cx);
            let non_live: Vec<String> = self
                .web_wk_navigated_urls
                .keys()
                .filter(|id| {
                    !store
                        .web_tabs
                        .get(id.as_str())
                        .is_some_and(|t| t.lifecycle == crate::domain::WebLifecycleState::Live)
                })
                .cloned()
                .collect();
            (
                active_key,
                any_active,
                effective,
                dock_showing_web,
                active,
                occluded,
                non_live,
            )
        };

        self.web_snapshot_cache.retain(|id, _| {
            self.app_state.read(cx).store.web_tabs.contains_key(id)
        });
        for id in non_live_ids {
            self.wk_webview_host.close_tab(&id);
            self.web_wk_navigated_urls.remove(&id);
        }

        if active_web != self.web_last_synced_url {
            let next_val = active_web
                .as_ref()
                .map(|(_, url)| url.clone())
                .unwrap_or_default();
            self.web_last_synced_url = active_web;
            if self.web_address_input.read(cx).value().as_ref() != next_val.as_str() {
                self.web_address_input
                    .update(cx, |i, cx| i.set_value(next_val, window, cx));
            }
        }

        if crate::infra::web_viewer_macos::WkWebViewHost::is_supported() {
            if effective_backend != crate::domain::WebBackendKind::WkWebView
                && !self.web_wk_navigated_urls.is_empty()
            {
                let stale_ids: Vec<String> =
                    self.web_wk_navigated_urls.keys().cloned().collect();
                for id in stale_ids {
                    self.wk_webview_host.close_tab(&id);
                }
                self.web_wk_navigated_urls.clear();
            }
            let show_wk = effective_backend == crate::domain::WebBackendKind::WkWebView
                && dock_showing_web
                && !occluded
                && active_tab_live_snap.as_ref().is_some_and(|tab| {
                    tab.lifecycle == crate::domain::WebLifecycleState::Live
                        && !tab.url.trim().is_empty()
                        && !matches!(
                            tab.load_status,
                            crate::domain::WebLoadStatus::BlockedUrl { .. }
                                | crate::domain::WebLoadStatus::Error { .. }
                                | crate::domain::WebLoadStatus::MissingBrowser { .. }
                                | crate::domain::WebLoadStatus::StaticFallback
                        )
                });
            if show_wk && let Some(tab) = active_tab_live_snap {
                if self.wk_webview_host.ensure_tab_attached(&tab, window).is_ok() {
                    let prev_url = self
                        .web_wk_navigated_urls
                        .get(&tab.id)
                        .map(String::as_str);
                    if prev_url != Some(tab.url.as_str()) {
                        if prev_url.is_some() {
                            let _ = self.wk_webview_host.navigate(&tab.id, &tab.url);
                        }
                        self.web_wk_navigated_urls
                            .insert(tab.id.clone(), tab.url.clone());
                    }
                    let _ = self.wk_webview_host.set_zoom(&tab.id, tab.zoom_factor);
                    if let Some(bounds) = *self.web_viewport_bounds.borrow() {
                        self.wk_webview_host.sync_bounds_and_visibility(
                            &tab.id,
                            bounds,
                            true,
                            window.scale_factor(),
                        );
                    }
                }
            } else {
                self.wk_webview_host.hide_all();
            }
        }

        if any_web_active && !self.web_pump_active {
            self.web_pump_active = true;
            cx.spawn(async move |weak_shell, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(24))
                        .await;
                    let keep_running = weak_shell.update(cx, |shell, cx| {
                        let count = shell.drain_web_viewer_events(cx);
                        if count > 0 {
                            cx.notify();
                        }
                        let still_active = shell.app_state.read(cx).store.web_tabs.values().any(
                            |t| {
                                t.lifecycle == crate::domain::WebLifecycleState::Live
                                    || t.is_loading
                            },
                        );
                        if !still_active {
                            shell.web_pump_active = false;
                        }
                        still_active
                    });
                    if !matches!(keep_running, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
    }
}

fn should_accept_runtime_event_when_wk_active(
    ev: &crate::domain::WebBackendEvent,
    web_tabs: &std::collections::HashMap<crate::domain::WebTabId, crate::domain::WebTabState>,
) -> bool {
    match ev {
        crate::domain::WebBackendEvent::StaticDocumentReady { .. } => true,
        crate::domain::WebBackendEvent::LoadFailed { tab_id, .. } => {
            web_tabs.get(tab_id).is_some_and(|tab| {
                tab.load_status == crate::domain::WebLoadStatus::StaticFallback
                    || tab.active_backend == Some(crate::domain::WebBackendKind::StaticReader)
            })
        }
        crate::domain::WebBackendEvent::Navigated { .. }
        | crate::domain::WebBackendEvent::TitleChanged { .. }
        | crate::domain::WebBackendEvent::LoadingChanged { .. }
        | crate::domain::WebBackendEvent::FrameReady { .. }
        | crate::domain::WebBackendEvent::ConsoleEvent { .. }
        | crate::domain::WebBackendEvent::OpenNewTab { .. }
        | crate::domain::WebBackendEvent::MissingBrowser { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::should_accept_runtime_event_when_wk_active;
    use crate::domain::{
        DecodedWebFrame, StaticWebDocument, WebBackendEvent, WebBackendKind, WebConsoleEntry,
        WebConsoleLevel, WebLifecycleState, WebLoadStatus, WebTabState,
    };
    use std::collections::HashMap;

    fn sample_tab(load_status: WebLoadStatus, active_backend: Option<WebBackendKind>) -> WebTabState {
        WebTabState {
            id: "tab-1".into(),
            thread_id: "t-1".into(),
            position: 0,
            url: "https://example.com".into(),
            address_bar_draft: "https://example.com".into(),
            title: "Example".into(),
            lifecycle: WebLifecycleState::Live,
            load_status,
            incognito: false,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            zoom_factor: 1.0,
            console_drawer_open: false,
            console_entries: Vec::new(),
            unread_error_count: 0,
            last_snapshot_png: None,
            last_active_ms: 0,
            static_document: None,
            active_backend,
        }
    }

    #[test]
    fn wk_active_filters_background_runtime_events() {
        let mut tabs = HashMap::new();
        tabs.insert(
            "tab-1".into(),
            sample_tab(WebLoadStatus::Loading, Some(WebBackendKind::WkWebView)),
        );

        assert!(should_accept_runtime_event_when_wk_active(
            &WebBackendEvent::StaticDocumentReady {
                tab_id: "tab-1".into(),
                doc: StaticWebDocument {
                    url: "https://example.com".into(),
                    title: "Example".into(),
                    content: "hi".into(),
                    is_html: false,
                    truncated: false,
                },
            },
            &tabs,
        ));
        assert!(!should_accept_runtime_event_when_wk_active(
            &WebBackendEvent::LoadFailed {
                tab_id: "tab-1".into(),
                url: "https://example.com".into(),
                error: "no chromium".into(),
            },
            &tabs,
        ));
        for ev in [
            WebBackendEvent::Navigated {
                tab_id: "tab-1".into(),
                url: "https://example.com".into(),
                title: "Example".into(),
                can_go_back: false,
                can_go_forward: false,
            },
            WebBackendEvent::TitleChanged {
                tab_id: "tab-1".into(),
                title: "Other".into(),
            },
            WebBackendEvent::LoadingChanged {
                tab_id: "tab-1".into(),
                is_loading: false,
            },
            WebBackendEvent::FrameReady {
                tab_id: "tab-1".into(),
                frame: DecodedWebFrame::from_rgba(1, 1, vec![0; 4]),
                png_bytes: None,
            },
            WebBackendEvent::ConsoleEvent {
                tab_id: "tab-1".into(),
                entry: WebConsoleEntry {
                    id: "c1".into(),
                    level: WebConsoleLevel::Log,
                    message: "hi".into(),
                    source_url: None,
                    line: None,
                    column: None,
                    stack: None,
                    timestamp_ms: 0,
                },
            },
            WebBackendEvent::OpenNewTab {
                opener_tab_id: "tab-1".into(),
                url: "https://example.com/2".into(),
            },
            WebBackendEvent::MissingBrowser {
                tab_id: "tab-1".into(),
                guidance: "missing".into(),
            },
        ] {
            assert!(!should_accept_runtime_event_when_wk_active(&ev, &tabs));
        }

        tabs.insert(
            "tab-1".into(),
            sample_tab(WebLoadStatus::StaticFallback, None),
        );
        assert!(should_accept_runtime_event_when_wk_active(
            &WebBackendEvent::LoadFailed {
                tab_id: "tab-1".into(),
                url: "https://example.com".into(),
                error: "fetch failed".into(),
            },
            &tabs,
        ));

        tabs.insert(
            "tab-1".into(),
            sample_tab(WebLoadStatus::Loading, Some(WebBackendKind::StaticReader)),
        );
        assert!(should_accept_runtime_event_when_wk_active(
            &WebBackendEvent::LoadFailed {
                tab_id: "tab-1".into(),
                url: "https://example.com".into(),
                error: "reload failed".into(),
            },
            &tabs,
        ));
    }
}
