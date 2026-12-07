use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::input::Position;
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, MoveDown, MoveUp, Textarea, TextareaState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::domain::{
    ContextChipKind, ReasoningEffort, ToastLevel, WorkMode, catalog_models, mention_files_for,
    sample_prs, slash_commands_for,
};
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::config::DesktopConfig;
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::{
    AppState, ComposerPopupKind, IntegrationsTab, PrimaryMode, ReasoningEffortSupport,
    ResourcesTab,
};
use crate::theme::T3Palette;
use crate::ui::brand_icons::{BrandIcon, render_agent_runtime_icon, render_brand_icon};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, toolbar_select_trigger,
};
use crate::ui::motion;

mod context_ring;
mod model_catalog;
mod model_picker;
mod pickers;
mod popups;
use context_ring::*;
pub use model_catalog::{PickerModelRow, assemble_model_picker_catalog, filtered_model_picker_rows};
use model_catalog::*;
use model_picker::*;
use pickers::*;
use popups::*;

const CHAT_MAX_WIDTH: f32 = 760.0;
pub const FAVORITES_PROVIDER_KEY: &str = "__favorites__";

/// Unified ChatComposer:
/// - `rounded-2xl` raised card (`max-w-[760px]`) with gentle border & soft elevation
/// - Inside bottom-left: `+` file attach, inline Agent Runtime switcher, `|` hairline divider,
///   Permission Mode switcher, conditional prompt history recall
/// - Inside bottom-right: 2-column Model Switch, conditional independent Thinking Effort switcher,
///   circular `ProgressCircle` context ring, single circular Send / Stop action button
/// - Below card: clean external env strip (`Current checkout / Isolated worktree` on left, `⎇ branch` on right)
pub fn render_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    model_search_input: &Entity<InputState>,
    timeline_scroll_y: f32,
    palette: &T3Palette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let chips = store.composer_chips.clone();
    let queued = store.active_queued().to_vec();
    let popup = store.composer_popup;
    let ctx_popover_open = store.context_popover_open;
    let has_prompt_history = store.has_prompt_history();
    let active_backend = store.active_agent_backend;
    let acp_backends = store.local_acp_backends.clone();
    let dynamic_acp_models = store.dynamic_acp_models_for_active_backend();
    let live_catalog = store.live_model_catalog.clone();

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
                crate::domain::WorkspaceStrategy::Local => "main".to_string(),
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
                store.config.default_model_id.clone(),
                store.config.default_reasoning_effort,
                store.config.default_work_mode,
                false,
                "main".to_string(),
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
            .map(|c| c.label.clone())
            .unwrap_or_else(|| {
                if store.acp_probe_in_flight.contains(&active_backend) {
                    format!("{}…", active_backend.short_label())
                } else if !dynamic_acp_models.is_empty() {
                    dynamic_acp_models[0].label.clone()
                } else if model_id.trim().is_empty() {
                    tr(store.active_locale(), "Agent default", "Agent 默认模型").to_owned()
                } else {
                    model_id.clone()
                }
            })
    } else {
        live_catalog
            .iter()
            .find(|m| m.id == model_id)
            .map(|m| {
                if m.label.trim().is_empty() {
                    m.id.clone()
                } else {
                    m.label.clone()
                }
            })
            .or_else(|| {
                catalog_models()
                    .into_iter()
                    .find(|m| m.id == model_id)
                    .map(|m| m.short_badge)
            })
            .unwrap_or_else(|| model_id.clone())
    };

    let locale = store.active_locale();
    let mode_text = match work_mode {
        WorkMode::Act => t(locale, UiText::ComposerModeAsk),
        WorkMode::Plan => t(locale, UiText::ComposerModePlan),
        WorkMode::Auto => t(locale, UiText::ComposerModeAuto),
    };

    let st_ws = app_state.clone();
    let st_attach = app_state.clone();
    let st_hist_prev = app_state.clone();
    let st_up = app_state.clone();
    let st_down = app_state.clone();
    let st_stop = app_state.clone();
    let st_send = app_state.clone();
    let input_for_send = composer_input.clone();
    let input_for_hist = composer_input.clone();
    let inp_up = composer_input.clone();
    let inp_down = composer_input.clone();

    let send_bg = palette.accent;
    let send_fg = palette.on_accent;

    let effort_support = store.active_supported_reasoning_efforts();
    let effective_effort = match &effort_support {
        Some(sup) if !sup.levels.contains(&effort) => sup.default,
        _ => effort,
    };
    let model_picker_open = store.model_picker_open;
    let viewport_w = f32::from(window.viewport_size().width);
    let compact_toolbar = viewport_w < 1120.0 || palette.ui_scale >= 1.25;
    let model_trigger_max_w = if compact_toolbar {
        px(148.0)
    } else {
        px(210.0)
    };
    let picker_trigger_max_w = compact_toolbar.then(|| px(116.0));

    let model_popover = build_model_popover(
        app_state,
        model_search_input,
        active_backend,
        &model_id,
        &active_model_label,
        is_active_model_mock,
        model_picker_open,
        timeline_scroll_y,
        viewport_w,
        model_trigger_max_w,
        locale,
        *palette,
    );
    let effort_popover = effort_support.map(|sup| {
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
    let backend_popover = build_backend_popover(
        app_state,
        active_backend,
        acp_backends,
        timeline_scroll_y,
        picker_trigger_max_w,
        *palette,
    );
    let mode_popover = build_mode_popover(
        app_state,
        active_backend,
        work_mode,
        mode_text,
        picker_trigger_max_w,
        *palette,
        locale,
        cx,
    );
    let ctx_ring_popover = build_context_ring_popover(
        app_state,
        composer_input,
        ctx_popover_open,
        ctx_usage,
        compaction_cap,
        locale,
        *palette,
    );

    v_flex()
        .w_full()
        .flex_shrink_0()
        .px_6()
        .pb_3()
        .pt_3()
        .bg(palette.bg_canvas)
        .child(
            v_flex()
                .relative()
                .w_full()
                .max_w(px(CHAT_MAX_WIDTH))
                .mx_auto()
                // Queued follow-up messages dock right above composer
                .when(!queued.is_empty(), |this| {
                    this.child(
                        v_flex()
                            .mx_3()
                            .px_3()
                            .py_2()
                            .gap_1()
                            .rounded_t_xl()
                            .bg(palette.bg_surface)
                            .border_x_1()
                            .border_t_1()
                            .border_color(palette.border)
                            .child(
                                div()
                                    .text_size(palette.fs(10.0))
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::EnUs => format!("Queued ({})", queued.len()),
                                        Locale::ZhCn => format!("排队中 ({})", queued.len()),
                                    }),
                            )
                            .children(queued.into_iter().map(|qm| {
                                let qid = qm.id.clone();
                                let st_rm = app_state.clone();
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_secondary)
                                            .truncate()
                                            .child(qm.text),
                                    )
                                    .child(
                                        icon_button(
                                            ElementId::Name(format!("q-rm-{}", qm.id).into()),
                                            LucideIcon::X,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let id = qid.clone();
                                            st_rm.update(cx, |s, cx| {
                                                s.store.remove_queued_message(&id);
                                                cx.notify();
                                            });
                                        }),
                                    )
                            })),
                    )
                })
                // Inline typing autocomplete popover (`@`, `/`, `#`) right above the textarea
                .when_some(popup, |this, kind| {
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
                                kind,
                                palette,
                                cx,
                            )),
                    )
                })
                // Main Composer Card (`rounded-2xl` with subtle resting border & shadow in light themes)
                .child(
                    v_flex()
                        .id("cmp-card")
                        .w_full()
                        .rounded_2xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if palette.is_dark {
                            palette.border_subtle
                        } else {
                            palette.border.opacity(0.65)
                        })
                        .when(!palette.is_dark, gpui_kit::Styled::shadow_xs)
                        .hover(|s| s.border_color(palette.border))
                        .px_4()
                        .pt_3()
                        .pb_2p5()
                        .gap_2()
                        .test_support()
                        // Quiet context chips
                        .when(!chips.is_empty(), |this| {
                            this.child(h_flex().flex_wrap().gap_1p5().children(chips.into_iter().map(
                                |chip| {
                                    let cid = chip.id.clone();
                                    let st_rm = app_state.clone();
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .px_2()
                                        .py(px(2.0))
                                        .rounded_md()
                                        .bg(palette.bg_surface_elevated)
                                        .border_1()
                                        .border_color(palette.border)
                                        .child(
                                            Icon::new(match chip.kind {
                                                ContextChipKind::Skill => LucideIcon::Sparkles,
                                                ContextChipKind::PullRequest => {
                                                    LucideIcon::GitPullRequest
                                                }
                                                ContextChipKind::File
                                                | ContextChipKind::Paste
                                                | ContextChipKind::Agent => LucideIcon::FileText,
                                            })
                                            .size(palette.icon(11.0))
                                            .text_color(palette.accent),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(11.0))
                                                .text_color(palette.accent)
                                                .child(chip.label),
                                        )
                                        .child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("chip-rm-{}", chip.id).into(),
                                                ))
                                                .cursor_pointer()
                                                .on_click(move |_, _, cx| {
                                                    let id = cid.clone();
                                                    st_rm.update(cx, |s, cx| {
                                                        s.store.remove_composer_chip(&id);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::X)
                                                        .size(palette.icon(10.0))
                                                        .text_color(palette.text_muted),
                                                ),
                                        )
                                },
                            )))
                        })
                        // Borderless Multiline Textarea (with Up/Down prompt history navigation)
                        .child(
                            div()
                                .id("cmp-textarea-wrap")
                                .w_full()
                                .capture_action(move |_: &MoveUp, window, cx| {
                                    if st_up.read(cx).store.composer_popup.is_some() {
                                        return;
                                    }
                                    let (cur_val, cur_line) = {
                                        let r = inp_up.read(cx);
                                        (r.value().to_string(), r.cursor_position().line)
                                    };
                                    if cur_line != 0 {
                                        return;
                                    }
                                    let prev = st_up.update(cx, |s, cx| {
                                        let res = s.store.prompt_history_prev_with_draft(&cur_val);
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
                                        if s.composer_popup.is_some()
                                            || s.prompt_history_cursor.is_none()
                                        {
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
                                        let res = s.store.prompt_history_next();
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
                                .child(
                                    Textarea::new(composer_input)
                                        .appearance(false)
                                        .bordered(false),
                                ),
                        )
                        // Internal footer: Left = `+` attach + Codex-style Permission Switcher + History,
                        // Right = unified `[Brand] Model · Effort` picker + Ctx Ring + Send/Stop
                        .child(
                            h_flex()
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
                                        .child(
                                            icon_button(
                                                "cmp-attach-btn",
                                                LucideIcon::Plus,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .tooltip(tr(
                                                locale,
                                                "Attach files from file browser",
                                                "从文件浏览器附加文件",
                                            ))
                                            .on_click(move |_, _, cx| {
                                                    let rx = cx.prompt_for_paths(PathPromptOptions {
                                                        files: true,
                                                        directories: false,
                                                        multiple: true,
                                                        prompt: Some(
                                                            tr(
                                                                locale,
                                                                "Select files to attach",
                                                                "选择要附加的文件",
                                                            )
                                                            .into(),
                                                        ),
                                                    });
                                                    let weak = st_attach.downgrade();
                                                    cx.spawn(async move |cx| match rx.await {
                                                        Ok(Ok(Some(paths))) => {
                                                            let _ = weak.update(cx, |s, cx| {
                                                                let count = paths.len();
                                                                for path in paths {
                                                                    let name = path
                                                                        .file_name()
                                                                        .and_then(|n| n.to_str())
                                                                        .map(str::to_string)
                                                                        .unwrap_or_else(|| {
                                                                            path.display()
                                                                                .to_string()
                                                                        });
                                                                    s.store.add_composer_chip(
                                                                        ContextChipKind::File,
                                                                        &name,
                                                                        &path.display().to_string(),
                                                                    );
                                                                }
                                                                if count > 0 {
                                                                    s.store.push_toast(
                                                                        ToastLevel::Success,
                                                                        match locale {
                                                                            Locale::EnUs => format!(
                                                                                "Attached {count} file(s)"
                                                                            ),
                                                                            Locale::ZhCn => format!(
                                                                                "已附加 {count} 个文件"
                                                                            ),
                                                                        },
                                                                        None,
                                                                    );
                                                                }
                                                                cx.notify();
                                                            });
                                                        }
                                                        Ok(Err(err)) => {
                                                            let _ = weak.update(cx, |s, cx| {
                                                                s.store.push_toast(
                                                                    ToastLevel::Error,
                                                                    tr(
                                                                        locale,
                                                                        "File picker unavailable",
                                                                        "文件选择器不可用",
                                                                    ),
                                                                    Some(err.to_string()),
                                                                );
                                                                cx.notify();
                                                            });
                                                        }
                                                        _ => {}
                                                    })
                                                    .detach();
                                                }),
                                        )
                                        .child(backend_popover)
                                        .child(div().w(px(1.0)).h(px(16.0)).bg(palette.border_subtle))
                                        .child(mode_popover)
                                        .when(has_prompt_history, |row| {
                                            row.child(
                                                icon_button(
                                                    "cmp-history-prev",
                                                    LucideIcon::RotateCcw,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .tooltip(tr(
                                                    locale,
                                                    "Recall previous prompt (↑ / ↓)",
                                                    "回溯上一条发送记录 (↑ / ↓)",
                                                ))
                                                .on_click(move |_, window, cx| {
                                                    let cur_val =
                                                        input_for_hist.read(cx).value().to_string();
                                                    let prev = st_hist_prev.update(cx, |s, cx| {
                                                        let res = s
                                                            .store
                                                            .prompt_history_prev_with_draft(&cur_val);
                                                        if res.is_some() {
                                                            cx.notify();
                                                        }
                                                        res
                                                    });
                                                    if let Some(txt) = prev {
                                                        input_for_hist.update(cx, |i, cx| {
                                                            set_textarea_history_start(
                                                                i, txt, window, cx,
                                                            );
                                                        });
                                                    }
                                                }),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .ml_auto()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1()
                                        .child(model_popover)
                                        .when_some(effort_popover, gpui_kit::ParentElement::child)
                                        .child(ctx_ring_popover)
                                        // Single primary circular button: vibrant red Stop when working, crisp Send when idle
                                        .child(if is_working {
                                            div()
                                                .id("cmp-stop-circle")
                                                .cursor_pointer()
                                                .size(palette.controls.default_h)
                                                .rounded_full()
                                                .bg(palette.danger)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_click(move |_, _, cx| {
                                                    st_stop.update(cx, |s, cx| {
                                                        s.store.stop_active_stream();
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::Square)
                                                        .size(palette.icon(11.5))
                                                        .text_color(palette.on_accent),
                                                )
                                                .test_support()
                                                .into_any_element()
                                        } else {
                                            div()
                                                .id("cmp-send-circle")
                                                .cursor_pointer()
                                                .size(palette.controls.default_h)
                                                .rounded_full()
                                                .bg(send_bg)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_click(move |_, window, cx| {
                                                    let raw =
                                                        input_for_send.read(cx).value().to_string();
                                                    if raw.trim().is_empty() {
                                                        return;
                                                    }
                                                    input_for_send.update(cx, |inp, cx| {
                                                        inp.set_value("", window, cx);
                                                    });
                                                    st_send.update(cx, |s, cx| {
                                                        s.store.composer_popup = None;
                                                        s.submit_prompt_and_stream(raw, cx);
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::ArrowUp)
                                                        .size(palette.icon(16.0))
                                                        .text_color(send_fg),
                                                )
                                                .test_support()
                                                .into_any_element()
                                        }),
                                ),
                        ),
                )
                // Compact Orca-style single-line metadata strip below composer
                .child(
                    h_flex()
                        .px_1p5()
                        .pt_1()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .id("strip-ws-toggle")
                                .cursor_pointer()
                                .px_1p5()
                                .py(px(2.0))
                                .rounded_md()
                                .items_center()
                                .gap_1()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_ws.update(cx, |s, cx| {
                                        s.toggle_workspace_strategy_live(cx);
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(if is_worktree {
                                            tr(locale, "Isolated worktree", "隔离 Worktree")
                                        } else {
                                            tr(locale, "Current checkout", "当前工作目录")
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Icon::new(LucideIcon::GitBranch)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(branch_label),
                                ),
                        ),
                ),
        )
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
    text: String,
    window: &mut Window,
    cx: &mut gpui_kit::Context<TextareaState>,
) {
    let last_line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let last_col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(text, window, cx);
    inp.set_cursor_position(Position::new(last_line, last_col), window, cx);
}

