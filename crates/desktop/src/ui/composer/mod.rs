use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::input::{InputContent, Position};
use gpui_kit::base::{Align, Placement, TestSupportExt as _};
use gpui_kit::component::input::{Input, InputState, MoveDown, MoveUp, Paste, Textarea, TextareaState};
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardEntry, ElementId, Entity, ExternalPaths, Focusable as _, ImageFormat,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, RenderOnce,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::domain::{ReasoningEffort, ToastLevel, WorkMode, catalog_models};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::{
    AppState, ComposerPopupKind, IntegrationsTab, ReasoningEffortSupport, ResourcesTab,
};
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, toolbar_select_trigger,
};
use crate::ui::messages_timeline::{CHAT_MAX_WIDTH, compute_chat_column_gutters, render_pending_dock};
use crate::ui::motion;
use crate::ui::popover::FloatingPopover;

mod add_context_menu;
pub(crate) mod attachments;
mod context_ring;
mod model_catalog;
mod model_picker;
mod paste;
mod pickers;
mod popup_fuzzy;
pub(crate) mod popup_items;
mod popups;
mod queue_tray;
mod speech_controls;
mod toolbar;
mod workspace_shelf;

pub(crate) use paste::expanded_paste_text;
use add_context_menu::build_add_context_popover;
use attachments::render_composer_attachments;
use context_ring::*;
pub use model_catalog::{
    PickerModelOrigin, PickerModelRow, acp_rail_key, assemble_model_picker_catalog,
    clean_model_display_label, filtered_model_picker_rows, parse_acp_rail_key,
};
pub(crate) use model_catalog::resolve_active_model_channel_info;
use model_catalog::*;
use model_picker::*;
use pickers::*;
use popups::*;
use queue_tray::render_queue_tray;
use speech_controls::{build_speech_popover, render_active_waveform_pill};
use workspace_shelf::render_workspace_top_shelf;

pub const FAVORITES_PROVIDER_KEY: &str = "__favorites__";

/// The empty and active conversation share one input, workspace shelf and adaptive footer.
#[allow(clippy::too_many_arguments)]
pub fn render_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    speech_state: &Entity<gpui_kit::component::speech::SpeechState>,
    model_search_input: &Entity<InputState>,
    project_search_input: &Entity<InputState>,
    branch_search_input: &Entity<InputState>,
    new_branch_input: &Entity<InputState>,
    popup_scroll: &ScrollHandle,
    pending_dock_state: Entity<(bool, Option<(String, usize)>)>,
    timeline_scroll_y: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let toolbar_state = window.use_keyed_state("cmp-toolbar-state", cx, |_, _| {
        toolbar::ToolbarState::default()
    });
    let store = &app_state.read(cx).store;
    let composer_focused = composer_input.read(cx).focus_handle(cx).is_focused(window);
    let (skills, chips): (Vec<_>, Vec<_>) = store.composer_chips.iter().cloned()
        .partition(|chip| matches!(chip.kind, crate::domain::ContextChipKind::Skill));
    let research_tier = store.active_research_tier();
    let schedule_guided = store.is_active_schedule_guided();
    let project_root = store.active_project().map(|p| p.root_path.clone());
    let queued = store.active_queued().to_vec();
    let compacting_active_thread = store.active_thread_id.is_some()
        && store.compaction_in_flight == store.active_thread_id;
    let popup = store.composer_popup;
    let ctx_popover_open = store.context_popover_open;
    let active_backend = store.active_agent_backend;
    let acp_backends = store.local_acp_backends.clone();
    let dynamic_acp_models = store.dynamic_acp_models_for_active_backend();
    let live_catalog = store.live_model_catalog.clone();

    let default_branch = store
        .active_project()
        .map(|p| p.default_branch.clone())
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| "main".to_string());
    let (
        is_working,
        model_id,
        effort,
        work_mode,
        is_worktree,
        branch_label,
        ctx_usage,
    ) = store
        .active_thread()
        .map(|t| {
            let branch = match &t.workspace_strategy {
                crate::domain::WorkspaceStrategy::Local => default_branch.clone(),
                crate::domain::WorkspaceStrategy::Worktree { branch, .. } => branch.clone(),
            };
            (
                t.status.is_active_work(),
                t.model_id.clone(),
                t.reasoning_effort,
                t.work_mode,
                t.workspace_strategy.is_worktree(),
                branch,
                t.context_usage_view(),
            )
        })
        .unwrap_or_else(|| {
            (
                false,
                store.preferred_model_for_backend(active_backend),
                store.config.default_reasoning_effort,
                store.config.default_work_mode,
                false,
                default_branch.clone(),
                crate::domain::ContextUsageView {
                    source: crate::domain::ContextUsageSource::Unknown,
                    last_input_tokens: None,
                    last_turn_input_tokens: None,
                    active_context_est_tokens: None,
                    limit_tokens: None,
                    percent: None,
                },
            )
        });
    let compaction_cap = store.active_compaction_capability();

    let is_dev_mode = store.is_dev_mode();
    let ready_ids = ready_native_provider_ids(store);
    let in_live_catalog = !ready_ids.is_empty()
        && live_catalog.iter().any(|m| {
            m.id == model_id
                && m.enabled
                && (m.providers.is_empty()
                    || m.providers.iter().any(|pid| ready_ids.contains(pid.as_str())))
        });
    let in_live_subs = store.live_subscriptions.iter().any(|s| {
        s.enabled
            && s.token_stored
            && (s.available_models.iter().any(|m| m == &model_id)
                || s.discovered_models
                    .iter()
                    .any(|m| m.available && m.id == model_id))
    });
    let in_live_provs = store.live_providers.iter().any(|p| {
        p.enabled
            && (p.key_stored || p.is_local())
            && p.discovered_models
                .as_ref()
                .is_some_and(|ms| ms.iter().any(|m| m == &model_id))
    });
    let is_active_model_mock = is_dev_mode
        && active_backend == AgentBackend::Native
        && !in_live_catalog
        && !in_live_subs
        && !in_live_provs
        && catalog_models().iter().any(|m| m.id == model_id);

    let active_model_label = if active_backend != AgentBackend::Native {
        dynamic_acp_models
            .iter()
            .find(|c| c.value == model_id)
            .map(|c| clean_model_display_label(&c.label, &c.value))
            .or_else(|| {
                if active_backend != AgentBackend::AcpAntigravity
                    && !model_id.trim().is_empty()
                    && store.has_gateway_pool_model(&model_id)
                {
                    live_catalog
                        .iter()
                        .find(|m| m.id == model_id)
                        .map(|m| clean_model_display_label(&m.label, &m.id))
                        .or_else(|| Some(clean_model_display_label("", &model_id)))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                if store.acp_probe_in_flight.contains(&active_backend) {
                    format!("{}…", active_backend.short_label())
                } else if !dynamic_acp_models.is_empty() {
                    clean_model_display_label(
                        &dynamic_acp_models[0].label,
                        &dynamic_acp_models[0].value,
                    )
                } else if model_id.trim().is_empty() {
                    tr(store.active_locale(), "Agent default", "Agent 默认模型").to_owned()
                } else {
                    clean_model_display_label("", &model_id)
                }
            })
    } else {
        live_catalog
            .iter()
            .find(|m| m.id == model_id)
            .map(|m| clean_model_display_label(&m.label, &m.id))
            .or_else(|| {
                store.find_cross_acp_model_owner(&model_id).and_then(|owner| {
                    store
                        .dynamic_acp_models_for_backend(owner)
                        .into_iter()
                        .find(|c| c.value == model_id)
                        .map(|c| clean_model_display_label(&c.label, &c.value))
                })
            })
            .or_else(|| {
                catalog_models()
                    .into_iter()
                    .find(|m| m.id == model_id)
                    .map(|m| m.short_badge)
            })
            .unwrap_or_else(|| clean_model_display_label("", &model_id))
    };

    let locale = store.active_locale();
    let workspace_storage_error = store.workspace_storage_error.clone();
    let storage_blocked = workspace_storage_error.is_some();
    let mode_text = match work_mode {
        WorkMode::Act => t(locale, UiText::ComposerModeAsk),
        WorkMode::Plan => t(locale, UiText::ComposerModePlan),
        WorkMode::Auto => t(locale, UiText::ComposerModeAuto),
    };

    let skills_count = store.local_skills.len();
    let session_mod_overrides = store
        .active_thread()
        .map_or(0, |t| t.module_overrides.len());
    let room_member_count = store
        .active_thread()
        .map_or(0, |t| t.room_participants().len());
    let add_context_popover = build_add_context_popover(
        app_state,
        composer_input,
        room_member_count > 1,
        room_member_count,
        skills_count,
        research_tier,
        session_mod_overrides,
        locale,
        *palette,
    );
    let st_drop = app_state.clone();
    let st_paste = app_state.clone();
    let drop_accent = palette.accent;
    let drop_accent_soft = palette.accent_soft;
    let st_up = app_state.clone();
    let st_down = app_state.clone();
    let st_stop = app_state.clone();
    let st_send = app_state.clone();
    let st_steer = app_state.clone();
    let st_interrupt = app_state.clone();
    let input_for_send = composer_input.clone();
    let input_for_steer = composer_input.clone();
    let input_for_interrupt = composer_input.clone();
    let inp_up = composer_input.clone();
    let inp_down = composer_input.clone();
    let inp_paste = composer_input.clone();

    let draft = composer_input.read(cx).value();
    let room_ctx = store.active_thread().and_then(|t| {
        let cfg = t.room_config.as_ref()?;
        (cfg.participants.len() > 1).then(|| (t.id.clone(), cfg.clone()))
    });
    let is_room_thread = room_ctx.is_some();
    let room_next_isolation = store.room_next_isolation;
    let room_busy_steer_target = room_ctx.as_ref().and_then(|(tid, cfg)| {
        crate::ui::room::resolve_room_busy_steer_target(store, tid, cfg, &draft)
    });
    let can_send = !draft.trim().is_empty() || !chips.is_empty();
    let ghost_suggestion = if draft.is_empty()
        && store.composer_chips.is_empty()
        && !is_working
        && popup.is_none()
    {
        store.active_composer_next_suggestion().map(ToOwned::to_owned)
    } else {
        None
    };
    let st_ghost_accept = app_state.clone();
    let inp_ghost_focus = composer_input.clone();
    let inp_ghost_accept = composer_input.clone();
    // Slash commands can execute immediately; don't advertise them as queued messages.
    // Multi-agent rooms never block or queue behind busy siblings.
    // Mid-run non-destructive steering (`LocalSessionInput::Steer`) is only drained by the
    // Native `qioqio-core` engine; external ACP runtimes block inside a single `session/prompt`
    // RPC, so surface `Interrupt & Send` directly for all backends and show `Steer` only where
    // mid-turn steering is genuinely delivered.
    let single_agent_working = !is_room_thread && is_working;
    let can_queue = can_send && !draft.trim_start().starts_with('/');
    let supports_mid_run_steer = active_backend == AgentBackend::Native;
    let can_interrupt_send = single_agent_working && !compacting_active_thread && can_queue;
    let can_steer = single_agent_working
        && supports_mid_run_steer
        && !compacting_active_thread
        && !draft.trim().is_empty()
        && !draft.trim_start().starts_with('/');
    let queue_followup = !is_room_thread && can_queue && (is_working || compacting_active_thread);
    let send_label = if let Some(ref handle) = room_busy_steer_target {
        match locale {
            Locale::EnUs => format!("Steer @{handle}"),
            Locale::ZhCn => format!("插话纠偏 @{handle}"),
        }
    } else if queue_followup {
        tr(locale, "Queue follow-up", "排队发送").to_owned()
    } else {
        t(locale, UiText::ComposerSend).to_owned()
    };
    let send_tip = format!("{send_label} ({})", tr(locale, "Enter", "回车"));
    let stop_tip = t(locale, UiText::ComposerStop);

    let effort_support = store.active_supported_reasoning_efforts();
    let effective_effort = match &effort_support {
        Some(sup) if !sup.levels.contains(&effort) => sup.default,
        _ => effort,
    };
    let model_picker_open = store.model_picker_open;
    let viewport_w = f32::from(window.viewport_size().width);
    let speech_status = speech_state.read(cx).status();
    let mut reserve = 0.0;
    if speech_status.is_active() {
        reserve += 110.0;
    }
    if is_working {
        reserve += 36.0;
    }
    if can_interrupt_send {
        reserve += 86.0;
    }
    if can_steer {
        reserve += 64.0;
    }
    if room_busy_steer_target.is_some() || queue_followup {
        reserve += 68.0;
    }
    let toolbar = toolbar_state.read(cx);
    let layout = toolbar.layout(palette.ui_scale, reserve);
    // A command such as /context can open a controlled picker without clicking More.
    // Keep that trigger mounted until the picker owning its state is dismissed.
    let inline_context = ctx_popover_open && !toolbar.showing("cmp-more-context");
    let inline_speech = store.speech_popover_open && !toolbar.showing("cmp-more-speech");
    let compact_toolbar = layout.overflow;
    let mut more = toolbar::MoreMenu::default();
    let active_model_channel = resolve_active_model_channel_info(store, active_backend, &model_id);
    let active_model_relay_tag = active_model_channel
        .as_ref()
        .filter(|(short_tag, _)| is_relay_channel_for_model(&model_id, short_tag))
        .map(|(short_tag, _)| short_tag.clone());
    let active_model_tooltip = active_model_channel.as_ref().map(|(short_tag, detail)| {
        let ch_line = if detail.eq_ignore_ascii_case(short_tag) {
            format!("{}: {short_tag}", tr(locale, "Channel", "渠道"))
        } else {
            format!("{}: {short_tag} ({detail})", tr(locale, "Channel", "渠道"))
        };
        if active_model_label.eq_ignore_ascii_case(&model_id) || model_id.trim().is_empty() {
            format!("{active_model_label}\n{ch_line}")
        } else {
            format!("{active_model_label} ({model_id})\n{ch_line}")
        }
    });
    let model_trigger_max_w = if compact_toolbar {
        layout.label_width
    } else if active_model_relay_tag.is_some() {
        px((268.0 * palette.ui_scale).round().min(320.0))
    } else {
        px((224.0 * palette.ui_scale).round().min(280.0))
    };
    let picker_trigger_max_w = Some(px(124.0 * palette.ui_scale));

    let model_popover = build_model_popover(
        app_state,
        model_search_input,
        active_backend,
        &model_id,
        &active_model_label,
        active_model_relay_tag.as_deref(),
        active_model_tooltip,
        is_active_model_mock,
        model_picker_open,
        timeline_scroll_y,
        viewport_w,
        model_trigger_max_w,
        locale,
        *palette,
    );
    let mut effort_popover = effort_support.map(|sup| {
        build_effort_popover(
            app_state,
            &active_model_label,
            effective_effort,
            sup,
            picker_trigger_max_w,
            locale,
            *palette,
        )
    });
    let mut backend_popover = (!is_room_thread).then(|| build_backend_popover(
        app_state,
        active_backend,
        acp_backends,
        timeline_scroll_y,
        picker_trigger_max_w,
        *palette,
    ));
    let mode_popover = build_mode_popover(
        app_state,
        active_backend,
        work_mode,
        mode_text,
        Some(layout.label_width),
        *palette,
        locale,
        cx,
    );
    let room_target_popover = room_ctx.as_ref().map(|(tid, cfg)| {
        crate::ui::room::build_room_target_popover(
            app_state,
            tid.clone(),
            cfg.clone(),
            &draft,
            locale,
            *palette,
        )
    });
    let room_worktree_toggle = is_room_thread.then(|| {
        crate::ui::room::render_room_worktree_toggle(app_state, room_next_isolation, locale, palette)
    });
    let context_label = ctx_usage.percent.map(|pct| format!("{pct}%"))
        .unwrap_or_else(|| tr(locale, "Unknown", "未知").to_owned());
    let context_breakdown = {
        let local_rows = store
            .active_local_session_status()
            .map(|status| status.context_breakdown.clone())
            .unwrap_or_default();
        if !local_rows.is_empty() {
            local_rows
        } else {
            store
                .active_thread_id
                .as_ref()
                .and_then(|tid| store.thread_context_breakdown.get(tid))
                .map(|cats| format_context_category_breakdown(cats, locale))
                .unwrap_or_default()
        }
    };
    let (acp_cw_options, acp_cw_selected) = store.active_acp_context_window_options();
    let mut ctx_ring_popover = Some(build_context_ring_popover(
        app_state,
        composer_input,
        ctx_popover_open,
        ctx_usage,
        compaction_cap,
        context_breakdown,
        acp_cw_options,
        acp_cw_selected,
        locale,
        *palette,
    ));
    if compact_toolbar {
        if let Some(backend) = backend_popover.take() {
            more.push("cmp-more-backend", tr(locale, "Agent runtime", "运行后端"),
                active_backend.short_label().to_string(), backend);
        }
        if !is_room_thread && let Some(effort) = effort_popover.take() {
            more.push("cmp-more-effort", t(locale, UiText::ThinkingEffortLabel),
                effective_effort.label_for(locale).to_string(), effort);
        }
    }
    let speech_button = if speech_status.is_active() {
        Some(render_active_waveform_pill(
            app_state, speech_state, speech_status, palette, window, cx,
        ))
    } else {
        let speech = build_speech_popover(
            app_state, composer_input, speech_state, storage_blocked, timeline_scroll_y, palette, cx,
        );
        if compact_toolbar && !inline_speech && !storage_blocked && !store.is_speech_download_active() {
            let engine = store.speech_recognizer.resolve_engine(cx);
            let voice_label = if engine.is_ready() {
                tr(locale, "Start dictation", "开始听写")
            } else {
                tr(locale, "Set up voice input", "设置语音输入")
            };
            more.push("cmp-more-speech", voice_label, String::new(), speech);
            None
        } else {
            Some(speech.into_any_element())
        }
    };
    if layout.hide_context && !inline_context && let Some(context) = ctx_ring_popover.take() {
        more.push("cmp-more-context", tr(locale, "Context window", "上下文窗口"), context_label, context);
    }
    let more_popover = more.render(toolbar_state.clone(), locale, *palette);

    let gutters = compute_chat_column_gutters(store, window);
    let show_workspace_shelf = !store.is_active_thread_workspace_locked();
    let workspace_top_shelf = show_workspace_shelf.then(|| {
        render_workspace_top_shelf(
            app_state,
            project_search_input,
            branch_search_input,
            new_branch_input,
            is_worktree,
            &branch_label,
            locale,
            viewport_w,
            palette,
            cx,
        )
    });

    let (pending_dock, fused_ask_composer) = render_pending_dock(
        app_state,
        composer_input,
        palette,
        locale,
        pending_dock_state,
        window,
        cx,
    );
    let composer_wrap = v_flex()
        .w_full()
        .flex_shrink_0()
        .pl(px(gutters.composer_pl))
        .pr(px(gutters.target_pr))
        .pb_2p5()
        .pt_0()
        .bg(palette.bg_canvas)
        .child(
            v_flex()
                .relative()
                .w_full()
                .max_w(px(CHAT_MAX_WIDTH))
                .mx_auto()
                // Queued follow-up messages dock right above composer
                .when(!queued.is_empty(), |this| {
                    this.child(render_queue_tray(
                        app_state,
                        composer_input,
                        queued,
                        compacting_active_thread,
                        palette,
                        locale,
                        window,
                        cx,
                    ))
                })
                // Inline typing autocomplete popover (`@`, `/`, `#`) right above the textarea
                .when(!fused_ask_composer, |this| {
                    this.when_some(popup, |this, kind| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_full()
                                .mb_1p5()
                                .child(render_composer_popup(
                                    app_state,
                                    composer_input,
                                    popup_scroll,
                                    kind,
                                    palette,
                                    crate::ui::shortcut_hints::ShortcutHints::for_window(window),
                                    cx,
                                )),
                        )
                    })
                })
                .when_some(pending_dock, gpui_kit::ParentElement::child)
                // Clean vertical stack: when an uncollapsed AskUserCard is active it fuses the
                // composer input directly inside `pending-dock`, avoiding two stacked input boxes.
                .when(!fused_ask_composer, |this| {
                    this.child(
                    v_flex()
                        .id("cmp-unified-tray")
                        .w_full()
                        .test_support()
                        .when_some(workspace_top_shelf, gpui_kit::ParentElement::child)
                        .when_some(workspace_storage_error, |tray, detail| {
                            tray.child(
                                h_flex()
                                    .id("workspace-storage-error")
                                    .w_full()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_2()
                                    .text_color(palette.danger)
                                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                                    .child(Icon::new(LucideIcon::CircleAlert).size(palette.controls.icon_sm))
                                    .child(crate::ui::controls::inline_label(
                                        tr(locale,
                                            "Workspace storage unavailable. You can edit your draft, but sending is paused.",
                                            "工作区存储不可用。仍可编辑草稿，暂时无法发送。"),
                                        palette.fonts.xs, palette,
                                    ))
                                    .test_support(),
                            )
                        })
                        .child(
                            v_flex()
                                .id("cmp-card")
                        .w_full()
                        .rounded_2xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if composer_focused { palette.border_focus } else { palette.border_subtle })
                        .when(!composer_focused, |card| card.hover(|s| s.border_color(palette.border)))
                        .drag_over::<ExternalPaths>(move |style, _, _, _| {
                            style
                                .border_2()
                                .border_color(drop_accent)
                                .bg(drop_accent_soft)
                        })
                        .on_drop(move |paths: &ExternalPaths, _, cx| {
                            let dropped = paths.paths().to_vec();
                            if dropped.is_empty() {
                                return;
                            }
                            st_drop.update(cx, |s, cx| {
                                let added = s.store.add_composer_files(&dropped);
                                if added > 0 {
                                    let loc = s.store.active_locale();
                                    s.store.push_toast(
                                        ToastLevel::Success,
                                        match loc {
                                            Locale::EnUs => format!("Attached {added} item(s)"),
                                            Locale::ZhCn => format!("已添加 {added} 个附件"),
                                        },
                                        None,
                                    );
                                }
                                cx.notify();
                            });
                        })
                        .px_4()
                        .pt_3()
                        .pb_2p5()
                        .gap_2()
                        .test_support()
                        .when(schedule_guided, |this| {
                            let lock_tip = tr(
                                locale,
                                "Guided schedule creation mode: describe when and what to run to generate a review card",
                                "定时任务引导模式：输入自然语言描述后将生成定时计划审核卡片，确认后自动启用",
                            );
                            this.child(
                                h_flex()
                                    .id("cmp-schedule-mode-tag")
                                    .self_start()
                                    .items_center()
                                    .gap_1p5()
                                    .px_2p5()
                                    .py_1()
                                    .rounded(palette.controls.radius_md)
                                    .bg(palette.accent_soft)
                                    .border_1()
                                    .border_color(palette.accent.opacity(0.32))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(lock_tip).build(window, cx)
                                    })
                                    .child(
                                        Icon::new(LucideIcon::CalendarClock)
                                            .size(palette.controls.icon_sm)
                                            .text_color(palette.accent)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.accent)
                                            .child(tr(
                                                locale,
                                                "Create scheduled task",
                                                "创建定时任务",
                                            )),
                                    )
                                    .test_support(),
                            )
                        })
                        .when(research_tier.is_active() || !skills.is_empty(), |this| {
                            this.child(CapabilityBlocks {
                                app: app_state.clone(),
                                input: composer_input.clone(),
                                research: research_tier,
                                skills,
                                project_root: project_root.clone(),
                                palette: *palette,
                                locale,
                            })
                        })
                        // Inline attachment thumbnails & file/context chips (click to preview)
                        .when(!chips.is_empty(), |this| {
                            this.child(render_composer_attachments(
                                app_state,
                                chips,
                                project_root,
                                palette,
                                locale,
                            ))
                        })
                        // Borderless Multiline Textarea (with Up/Down history & Codex-style Ghost Suggestion)
                        .child(
                            div()
                                .id("cmp-textarea-wrap")
                                .test_support()
                                .relative()
                                .w_full()
                                .capture_action(move |_: &Paste, window, cx| {
                                    let Some(item) = cx.read_from_clipboard() else {
                                        return;
                                    };
                                    let mut images: Vec<(Vec<u8>, &'static str)> = Vec::new();
                                    let mut paths = Vec::new();
                                    for entry in item.entries() {
                                        match entry {
                                            ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                                                let ext = match image.format {
                                                    ImageFormat::Png => "png",
                                                    ImageFormat::Jpeg => "jpg",
                                                    ImageFormat::Webp => "webp",
                                                    ImageFormat::Gif => "gif",
                                                    ImageFormat::Svg => "svg",
                                                    ImageFormat::Bmp => "bmp",
                                                    ImageFormat::Tiff => "tiff",
                                                    ImageFormat::Ico => "ico",
                                                    ImageFormat::Pnm => "pnm",
                                                };
                                                images.push((image.bytes.clone(), ext));
                                            }
                                            ClipboardEntry::ExternalPaths(ext_paths) => {
                                                paths.extend(ext_paths.paths().iter().cloned());
                                            }
                                            _ => {}
                                        }
                                    }
                                    if !images.is_empty() || !paths.is_empty() {
                                        st_paste.update(cx, |s, cx| {
                                            for (bytes, ext) in images {
                                                if let Err(err) = s.store.attach_composer_clipboard_image(&bytes, ext) {
                                                    let loc = s.store.active_locale();
                                                    s.store.push_toast(
                                                        ToastLevel::Error,
                                                        tr(loc, "Failed to paste image", "粘贴图片失败"),
                                                        Some(err),
                                                    );
                                                }
                                            }
                                            if !paths.is_empty() {
                                                let added = s.store.add_composer_files(&paths);
                                                if added > 0 {
                                                    let loc = s.store.active_locale();
                                                    s.store.push_toast(
                                                        ToastLevel::Success,
                                                        match loc {
                                                            Locale::EnUs => format!("Attached {added} item(s)"),
                                                            Locale::ZhCn => format!("已添加 {added} 个附件"),
                                                        },
                                                        None,
                                                    );
                                                }
                                            }
                                            cx.notify();
                                        });
                                        cx.stop_propagation();
                                        return;
                                    }
                                    let Some(token) = item
                                        .text()
                                        .and_then(|text| paste::paste_token(&text))
                                    else {
                                        return;
                                    };
                                    if inp_paste.update(cx, |input, cx| {
                                        input.replace_with_token(token, window, cx)
                                    }).is_ok() {
                                        cx.stop_propagation();
                                    }
                                })
                                .capture_action(move |_: &MoveUp, window, cx| {
                                    if st_up.read(cx).store.composer_popup.is_some() {
                                        cx.stop_propagation();
                                        return;
                                    }
                                    let (cur_val, cur_line) = {
                                        let r = inp_up.read(cx);
                                        (r.content(), r.cursor_position().line)
                                    };
                                    if cur_line != 0 {
                                        return;
                                    }
                                    let prev = st_up.update(cx, |s, cx| {
                                        let res = s.store.prompt_history_prev_with_content(cur_val);
                                        if res.is_some() {
                                            cx.notify();
                                        }
                                        res
                                    });
                                    if let Some(txt) = prev {
                                        inp_up.update(cx, |i, cx| {
                                            set_textarea_history_start(i, txt, window, cx);
                                        });
                                        cx.stop_propagation();
                                    }
                                })
                                .capture_action(move |_: &MoveDown, window, cx| {
                                    {
                                        let s = &st_down.read(cx).store;
                                        if s.composer_popup.is_some() {
                                            cx.stop_propagation();
                                            return;
                                        }
                                        if s.prompt_history_cursor.is_none() {
                                            return;
                                        }
                                    }
                                    let (cur_val, cur_line) = {
                                        let r = inp_down.read(cx);
                                        (r.value().to_string(), r.cursor_position().line)
                                    };
                                    let last_line = cur_val.bytes().filter(|&b| b == b'\n').count() as u32;
                                    if cur_line < last_line {
                                        return;
                                    }
                                    let next = st_down.update(cx, |s, cx| {
                                        let res = s.store.prompt_history_next_content();
                                        if res.is_some() {
                                            cx.notify();
                                        }
                                        res
                                    });
                                    if let Some(txt) = next {
                                        inp_down.update(cx, |i, cx| {
                                            set_textarea_history_end(i, txt, window, cx);
                                        });
                                        cx.stop_propagation();
                                    }
                                })
                                .child({
                                    let textarea_el =
                                        crate::ui::context_menu::with_textarea_edit_context_menu(
                                            Textarea::new(composer_input)
                                                .appearance(false)
                                                .bordered(false),
                                            composer_input,
                                            app_state,
                                        );
                                    if ghost_suggestion.is_some() {
                                        div()
                                            .absolute()
                                            .top_0()
                                            .left_0()
                                            .right_0()
                                            .child(textarea_el)
                                            .into_any_element()
                                    } else {
                                        textarea_el.into_any_element()
                                    }
                                })
                                .when_some(ghost_suggestion, |wrap, suggestion_text| {
                                    wrap.child(
                                        v_flex()
                                            .id("cmp-ghost-suggestion")
                                            .w_full()
                                            .min_h(px(46.0))
                                            .px(px(6.0))
                                            .py(px(3.0))
                                            .gap_1p5()
                                            .cursor_text()
                                            .on_mouse_down(
                                                gpui_kit::MouseButton::Left,
                                                move |_, window, cx| {
                                                    inp_ghost_focus
                                                        .read(cx)
                                                        .focus_handle(cx)
                                                        .focus(window, cx);
                                                },
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .text_size(palette.fonts.sm)
                                                    .line_height(gpui_kit::relative(1.5))
                                                    .text_color(palette.text_muted.opacity(0.75))
                                                    .child(suggestion_text),
                                            )
                                            .child(
                                                h_flex().items_center().child(
                                                    div()
                                                        .id("cmp-suggestion-accept")
                                                        .cursor_pointer()
                                                        .px_2()
                                                        .py(px(2.5))
                                                        .rounded_md()
                                                        .bg(palette.bg_sidebar)
                                                        .hover(|s| s.bg(palette.bg_row_hover))
                                                        .active(|s| s.bg(palette.bg_row_active))
                                                        .text_size(palette.fonts.micro)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_muted)
                                                        .on_mouse_down(
                                                            gpui_kit::MouseButton::Left,
                                                            |_, _, cx| {
                                                                cx.stop_propagation();
                                                            },
                                                        )
                                                        .on_click(move |_, window, cx| {
                                                            let accepted =
                                                                st_ghost_accept.update(cx, |s, cx| {
                                                                    let txt = s
                                                                        .store
                                                                        .accept_active_composer_suggestion();
                                                                    if txt.is_some() {
                                                                        cx.notify();
                                                                    }
                                                                    txt
                                                                });
                                                            if let Some(txt) = accepted {
                                                                inp_ghost_accept.update(
                                                                    cx,
                                                                    |inp, cx| {
                                                                        set_textarea_history_end(
                                                                            inp, txt, window, cx,
                                                                        );
                                                                        inp.focus_handle(cx)
                                                                            .focus(window, cx);
                                                                    },
                                                                );
                                                            }
                                                        })
                                                        .child(tr(
                                                            locale,
                                                            "Press Tab to accept",
                                                            "按 Tab 键接受",
                                                        ))
                                                        .test_support(),
                                                ),
                                            )
                                            .test_support(),
                                    )
                                }),
                        )
                        // Measure the padded content lane, including live split and drawer changes.
                        .child(
                            h_flex()
                                .id("cmp-toolbar")
                                .relative()
                                .w_full()
                                .test_support()
                                .child(toolbar::measure_toolbar(toolbar_state))
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_x_2()
                                .gap_y_1p5()
                                .pt_1()
                                .child(
                                    h_flex()
                                        .flex_wrap()
                                        .min_w_0()
                                        .items_center()
                                        .gap_1()
                                        .child(add_context_popover)
                                        .when_some(backend_popover, gpui_kit::ParentElement::child)
                                        .when_some(room_target_popover, gpui_kit::ParentElement::child)
                                        .child(mode_popover)
                                        .when_some(room_worktree_toggle, gpui_kit::ParentElement::child),
                                )
                                .child(
                                    h_flex()
                                        .ml_auto()
                                        .max_w_full()
                                        .flex_wrap()
                                        .justify_end()
                                        .items_center()
                                        .gap_1()
                                        .when(!is_room_thread, |row| {
                                            row.child(model_popover)
                                                .when_some(effort_popover, gpui_kit::ParentElement::child)
                                        })
                                        .when_some(ctx_ring_popover, gpui_kit::ParentElement::child)
                                        .when_some(more_popover, gpui_kit::ParentElement::child)
                                        .when_some(speech_button, gpui_kit::ParentElement::child)
                                        .when(is_working, |row| {
                                            row.child(
                                                icon_button(
                                                    "cmp-stop-circle",
                                                    LucideIcon::Square,
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .accessibility_label(stop_tip)
                                                .tooltip(stop_tip)
                                                .on_click(move |_, _, cx| {
                                                    st_stop.update(cx, |s, cx| {
                                                        s.store.stop_active_stream();
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                        })
                                        .when(can_interrupt_send, |row| {
                                            let interrupt_tip = tr(
                                                locale,
                                                "Stop the active turn immediately and send this message now",
                                                "立即打断当前运行中的回合，并立刻发出这条消息",
                                            );
                                            row.child(
                                                action_button(
                                                    "cmp-interrupt-send-btn",
                                                    tr(locale, "Interrupt & Send", "打断发送"),
                                                    ControlTone::Primary,
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .disabled(storage_blocked)
                                                .accessibility_label(interrupt_tip)
                                                .tooltip(interrupt_tip)
                                                .on_click(move |_, window, cx| {
                                                    if st_interrupt.read(cx).store.workspace_storage_error.is_some() {
                                                        return;
                                                    }
                                                    let raw = expanded_paste_text(
                                                        &input_for_interrupt.read(cx).content(),
                                                    );
                                                    if raw.trim().is_empty()
                                                        && st_interrupt.read(cx).store.composer_chips.is_empty()
                                                    {
                                                        return;
                                                    }
                                                    let dispatched = st_interrupt.update(cx, |s, cx| {
                                                        s.store.dismiss_composer_popup();
                                                        s.interrupt_and_send_prompt(raw, cx)
                                                    });
                                                    if dispatched {
                                                        input_for_interrupt.update(cx, |inp, cx| {
                                                            inp.set_value("", window, cx);
                                                        });
                                                        st_interrupt.update(cx, |s, _| {
                                                            s.store.clear_active_composer_draft_text();
                                                        });
                                                    }
                                                }),
                                            )
                                        })
                                        .when(can_steer, |row| {
                                            let steer_tip = tr(
                                                locale,
                                                "Inject steering mid-turn without cancelling active run or subagents (Native runtime)",
                                                "向运行中回合无损插入纠偏指令，不中断当前任务与子代理（Native 运行时）",
                                            );
                                            row.child(
                                                action_button(
                                                    "cmp-steer-btn",
                                                    tr(locale, "Steer", "纠偏"),
                                                    if can_interrupt_send {
                                                        ControlTone::Secondary
                                                    } else {
                                                        ControlTone::Primary
                                                    },
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .disabled(storage_blocked)
                                                .accessibility_label(steer_tip)
                                                .tooltip(steer_tip)
                                                .on_click(move |_, window, cx| {
                                                    if st_steer.read(cx).store.workspace_storage_error.is_some() {
                                                        return;
                                                    }
                                                    let raw = expanded_paste_text(&input_for_steer.read(cx).content());
                                                    if raw.trim().is_empty() {
                                                        return;
                                                    }
                                                    let sent = st_steer.update(cx, |s, cx| {
                                                        s.store.dismiss_composer_popup();
                                                        s.steer_active_turn(raw, cx)
                                                    });
                                                    if sent {
                                                        input_for_steer.update(cx, |inp, cx| {
                                                            inp.set_value("", window, cx);
                                                        });
                                                        st_steer.update(cx, |s, _| {
                                                            s.store.clear_active_composer_draft_text();
                                                        });
                                                    }
                                                }),
                                            )
                                        })
                                        .when(!single_agent_working || queue_followup, |row| {
                                            let is_room_steer = room_busy_steer_target.is_some();
                                            let id = if is_room_steer {
                                                "cmp-room-steer-send"
                                            } else if single_agent_working {
                                                "cmp-queue-btn"
                                            } else {
                                                "cmp-send-circle"
                                            };
                                            let button = if is_room_steer {
                                                action_button(
                                                    id,
                                                    tr(locale, "Steer", "插话纠偏"),
                                                    ControlTone::Primary,
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                                .icon(Icon::new(LucideIcon::Send))
                                            } else if single_agent_working {
                                                // Text makes the second action recognizable without hover.
                                                action_button(
                                                    id,
                                                    tr(locale, "Queue", "排队"),
                                                    if can_interrupt_send || can_steer {
                                                        ControlTone::Secondary
                                                    } else {
                                                        ControlTone::Primary
                                                    },
                                                    ControlSize::Default,
                                                    palette,
                                                )
                                            } else {
                                                crate::ui::controls::send_button(
                                                    id, LucideIcon::ArrowUp, palette,
                                                )
                                            };
                                            row.child(
                                                button
                                                    .disabled(!can_send || storage_blocked)
                                                    .accessibility_label(send_label)
                                                    .tooltip(send_tip)
                                                    .on_click(move |_, window, cx| {
                                                        if st_send.read(cx).store.workspace_storage_error.is_some() {
                                                            return;
                                                        }
                                                        let raw = expanded_paste_text(&input_for_send.read(cx).content());
                                                        if raw.trim().is_empty()
                                                            && st_send.read(cx).store.composer_chips.is_empty()
                                                        {
                                                            return;
                                                        }
                                                        let literal = input_for_send.read(cx).value().to_string();
                                                        if popup_items::select_research_slash(
                                                            &st_send, &input_for_send, &literal, window, cx,
                                                        ) || popup_items::select_typed_skill_slash(
                                                            &st_send, &input_for_send, &literal, window, cx,
                                                        ) {
                                                            return;
                                                        }
                                                        input_for_send.update(cx, |inp, cx| {
                                                            inp.set_value("", window, cx);
                                                        });
                                                        st_send.update(cx, |s, cx| {
                                                            s.store.clear_active_composer_draft_text();
                                                            s.store.dismiss_composer_popup();
                                                            s.submit_prompt_and_stream(raw, cx);
                                                        });
                                                    }),
                                            )
                                        }),
                                ),
                        ),
                        ),
                )
                }),
        );
    if (gutters.target_pr - gutters.prev_pr).abs() > 0.5 {
        motion::animate_summary_gutter(
            composer_wrap,
            gutters.prev_pr,
            gutters.target_pr,
            ElementId::Name(
                format!("anim-cmp-summary-gutter-{}", gutters.summary_anim_gen).into(),
            ),
        )
        .into_any_element()
    } else {
        composer_wrap.into_any_element()
    }
}

fn set_textarea_history_start(
    inp: &mut TextareaState,
    text: String,
    window: &mut Window,
    cx: &mut gpui_kit::Context<TextareaState>,
) {
    let first_col = text
        .split('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(text, window, cx);
    inp.set_cursor_position(Position::new(0, first_col), window, cx);
}

fn set_textarea_history_end(
    inp: &mut TextareaState,
    content: impl Into<InputContent>,
    window: &mut Window,
    cx: &mut gpui_kit::Context<TextareaState>,
) {
    let content = content.into();
    let text = content.text();
    let last_line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let last_col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(content, window, cx);
    inp.set_cursor_position(Position::new(last_line, last_col), window, cx);
}


#[derive(IntoElement)]
struct CapabilityBlocks {
    app: Entity<AppState>,
    input: Entity<TextareaState>,
    research: crate::domain::ResearchTier,
    skills: Vec<crate::domain::ContextChip>,
    project_root: Option<String>,
    palette: DesktopPalette,
    locale: Locale,
}

impl RenderOnce for CapabilityBlocks {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        render_capability_blocks(
            &self.app,
            &self.input,
            self.research,
            self.skills,
            self.project_root.as_deref(),
            &self.palette,
            self.locale,
            window,
            cx,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_capability_blocks(
    app: &Entity<AppState>,
    input: &Entity<TextareaState>,
    research: crate::domain::ResearchTier,
    skills: Vec<crate::domain::ContextChip>,
    project_root: Option<&str>,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    use crate::domain::ResearchTier;
    use gpui_kit::base::{InteractiveElementExt as _, ScrollBounce};

    let count = skills.len() + usize::from(research.is_active());
    // The convenience scrollbar owns a private handle. Share a native handle
    // with the buttons here so they can reveal themselves on keyboard focus.
    let scroll = (count > 4).then(|| {
        window
            .use_keyed_state("cmp-capability-scroll", cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone()
    });
    let mut row_index = 0;
    type CapabilityAction = Box<dyn Fn(&mut App)>;
    let mut row = |id: ElementId, remove_id: ElementId, icon, label: String,
               preview: Option<(ElementId, CapabilityAction)>, remove: CapabilityAction| {
        let index = row_index;
        row_index += 1;
        let focus = scroll.as_ref().map(|scroll| {
            let state = window.use_keyed_state((remove_id.clone(), "focus"), cx, |_, cx| {
                (cx.focus_handle(), std::cell::Cell::new(false))
            });
            let (handle, was_focused) = state.read(cx);
            let is_focused = handle.is_focused(window);
            // Do not re-center on every frame; wheel scrolling remains independent.
            if is_focused && !was_focused.replace(true) {
                scroll.scroll_to_item(index);
            } else if !is_focused {
                was_focused.set(false);
            }
            handle.clone()
        });
        let input = input.clone();
        let remove_label = match locale {
            Locale::ZhCn => format!("移除{label}"),
            Locale::EnUs => format!("Remove {label}"),
        };
        h_flex()
            .id(id)
            .min_w_0()
            .max_w_full()
            .self_start()
            .gap_1p5()
            .pl_2()
            .pr_0p5()
            .rounded(palette.controls.radius_md)
            .bg(palette.bg_sidebar)
            .child(Icon::new(icon).size(palette.controls.icon_sm)
                .text_color(palette.text_secondary).flex_shrink_0())
            .child(
                div().min_w_0().truncate().text_size(palette.fonts.sm)
                    .text_color(palette.text_primary).child(label)
                    .map(|name| match preview {
                        Some((id, open)) => name.id(id).cursor_pointer()
                            .on_click(move |_, _, cx| open(cx))
                            .test_support()
                            .into_any_element(),
                        None => name.into_any_element(),
                    }),
            )
            .child(icon_button(remove_id, LucideIcon::X, ControlSize::Compact, palette)
                .when_some(focus, |button, handle| button.track_focus(&handle))
                .flex_shrink_0()
                .accessibility_label(remove_label.clone())
                .tooltip(remove_label)
                .on_click(move |_, window, cx| {
                    remove(cx);
                    input.read(cx).focus_handle(cx).focus(window, cx);
                }))
            .test_support()
    };
    let mut blocks = v_flex().w_full().gap_1();
    let name = match research {
        ResearchTier::Off => None,
        ResearchTier::Fast => Some(tr(locale, "Quick research", "快速研究")),
        ResearchTier::Deep => Some(tr(locale, "Deep research", "深度研究")),
    };
    if let Some(name) = name {
        let state = app.clone();
        blocks = blocks.child(row(
            "cmp-capability-research".into(), "cmp-capability-research-remove".into(),
            LucideIcon::Search, name.to_owned(), None, Box::new(move |cx| {
                state.update(cx, |s, cx| s.select_research_tier(ResearchTier::Off, cx));
            }),
        ));
    }
    for skill in skills {
        let state = app.clone();
        let id = skill.id.clone();
        let label = skill.label.trim_start_matches('$').to_owned();
        let preview = attachments::resolve_attachment_path(&skill.detail, project_root).map(|_| {
            let app = app.clone();
            let target = skill.clone();
            let open: CapabilityAction = Box::new(move |cx| {
                app.update(cx, |s, cx| {
                    s.store.open_attachment_preview(target.clone(), Some(target.id.clone()));
                    cx.notify();
                });
            });
            (ElementId::Name(format!("cmp-capability-skill-preview-{id}").into()), open)
        });
        blocks = blocks.child(row(
            ElementId::Name(format!("cmp-capability-skill-{id}").into()),
            ElementId::Name(format!("cmp-capability-skill-remove-{id}").into()),
            LucideIcon::Sparkles, label, preview,
            Box::new(move |cx| {
                state.update(cx, |s, cx| {
                    s.store.remove_composer_chip(&id);
                    cx.notify();
                });
            }),
        ));
    }
    v_flex()
        .id("cmp-capability-blocks")
        .w_full()
        .child(if let Some(scroll) = scroll {
            let area = blocks
                .id("cmp-capability-scroll")
                .max_h(palette.controls.compact_h * 4. + px(12.))
                .overflow_y_scroll()
                .lock_scroll_axis()
                .track_scroll(&scroll);
            div()
                .relative()
                .w_full()
                .child(ScrollBounce::new("cmp-capability-bounce", &scroll, area))
                .when(!window.is_inspector_picking(cx), |viewport| {
                    viewport.child(div().absolute().inset_0().child(
                        Scrollbar::vertical(&scroll)
                            .id("cmp-capability-scrollbar")
                            .viewport_from_layout(),
                    ))
                })
                .into_any_element()
        } else {
            blocks.into_any_element()
        })
        .test_support()
}
