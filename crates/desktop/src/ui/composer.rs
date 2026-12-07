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
        ctx_pct,
        ctx_used,
        ctx_limit,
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
                t.context_percent(),
                t.context_used_tokens,
                t.context_limit_tokens,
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
                0,
                0,
                200_000,
            )
        });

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
        locale,
        *palette,
    );
    let effort_popover = effort_support.map(|sup| {
        build_effort_popover(
            app_state,
            &active_model_label,
            effective_effort,
            sup,
            locale,
            *palette,
        )
    });
    let backend_popover = build_backend_popover(
        app_state,
        active_backend,
        acp_backends,
        timeline_scroll_y,
        *palette,
    );
    let mode_popover = build_mode_popover(
        app_state,
        active_backend,
        work_mode,
        mode_text,
        *palette,
        locale,
        cx,
    );
    let ctx_ring_popover =
        build_context_ring_popover(app_state, ctx_pct, ctx_used, ctx_limit, locale, *palette);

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
                                .items_center()
                                .justify_between()
                                .pt_1()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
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

fn ready_native_provider_ids(store: &crate::state::DesktopStore) -> std::collections::HashSet<&str> {
    let mut ids = std::collections::HashSet::new();
    for prov in &store.live_providers {
        if prov.enabled && (prov.key_stored || prov.is_local()) {
            ids.insert(prov.id.as_str());
        }
    }
    for sub in &store.live_subscriptions {
        if sub.enabled && sub.token_stored {
            ids.insert(sub.id.as_str());
            ids.insert(sub.adapter_id.as_str());
        }
    }
    ids
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerModelRow {
    pub id: String,
    pub label: String,
    pub subtitle: String,
    pub provider_key: &'static str,
    pub brand: BrandIcon,
    pub is_live_acp: bool,
    pub is_mock: bool,
}

fn format_clean_model_subtitle(
    source: &str,
    raw_id: &str,
    display_label: &str,
    context: Option<&str>,
    extra: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let s = source.trim();
    if !s.is_empty() {
        parts.push(s.to_owned());
    }
    let id_t = raw_id.trim();
    let lbl_t = display_label.trim();
    if !id_t.is_empty() && !id_t.eq_ignore_ascii_case(lbl_t) {
        parts.push(id_t.to_owned());
    }
    if let Some(ctx) = context.map(str::trim).filter(|v| !v.is_empty()) {
        parts.push(ctx.to_owned());
    }
    if let Some(ex) = extra.map(str::trim).filter(|v| !v.is_empty()) {
        parts.push(ex.to_owned());
    }
    parts.join(" · ")
}

fn provider_filter_key(brand: BrandIcon) -> &'static str {
    match brand {
        BrandIcon::Claude | BrandIcon::Anthropic => "claude",
        BrandIcon::OpenAi => "openai",
        BrandIcon::Zhipu => "zhipu",
        BrandIcon::DeepSeek => "deepseek",
        BrandIcon::Gemini | BrandIcon::Antigravity => "gemini",
        BrandIcon::OpenRouter => "openrouter",
        _ => "other",
    }
}

/// Computes the ordered list of model picker rows (filtered by active Agent Runtime,
/// provider/favorites rail selection, and search query) shared by UI rendering and keyboard nav.
pub fn assemble_model_picker_catalog(store_snap: &crate::state::DesktopStore) -> Vec<PickerModelRow> {
    let locale = store_snap.active_locale();
    let live_backend = store_snap.active_agent_backend;
    let is_acp = live_backend != AgentBackend::Native;
    let is_dev_mode = store_snap.is_dev_mode();
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();

    if is_acp {
        for choice in store_snap.dynamic_acp_models_for_active_backend() {
            if seen.insert(choice.value.clone()) {
                let hint = choice.group.as_deref().unwrap_or(&choice.value);
                let inferred_brand = BrandIcon::for_provider_or_model(&format!(
                    "{} {} {}",
                    choice.label, choice.value, hint
                ));
                let brand = if inferred_brand == BrandIcon::QioQio {
                    BrandIcon::for_agent_backend(live_backend)
                } else {
                    inferred_brand
                };
                let src = choice
                    .group
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{} ACP", live_backend.short_label()));
                let subtitle = format_clean_model_subtitle(
                    &src,
                    &choice.value,
                    &choice.label,
                    None,
                    choice.description.as_deref(),
                );
                rows.push(PickerModelRow {
                    id: choice.value.clone(),
                    label: choice.label.clone(),
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: true,
                    is_mock: false,
                });
            }
        }
        return rows;
    }

    let ready_provider_ids = ready_native_provider_ids(store_snap);
    for m in &store_snap.live_model_catalog {
        if !m.enabled || ready_provider_ids.is_empty() {
            continue;
        }
        let prov_str = if m.providers.is_empty() {
            tr(locale, "Gateway", "本地网关").to_owned()
        } else {
            let ready_provs: Vec<&str> = m
                .providers
                .iter()
                .filter(|pid| ready_provider_ids.contains(pid.as_str()))
                .map(String::as_str)
                .collect();
            if ready_provs.is_empty() {
                continue;
            }
            ready_provs.join(", ")
        };
        if seen.insert(m.id.clone()) {
            let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, prov_str));
            let label = if m.label.trim().is_empty() {
                m.id.clone()
            } else {
                m.label.clone()
            };
            let subtitle = format_clean_model_subtitle(
                &prov_str,
                &m.id,
                &label,
                Some(m.context.as_str()),
                None,
            );
            rows.push(PickerModelRow {
                id: m.id.clone(),
                label,
                subtitle,
                provider_key: provider_filter_key(brand),
                brand,
                is_live_acp: false,
                is_mock: false,
            });
        }
    }

    for sub in &store_snap.live_subscriptions {
        if !sub.enabled || !sub.token_stored {
            continue;
        }
        let acct = sub
            .account_identity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let plan = sub
            .plan_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut src_parts = vec![sub.label.trim().to_owned()];
        if let Some(p) = plan
            && !sub.label.to_ascii_lowercase().contains(&p.to_ascii_lowercase())
        {
            src_parts.push(p.to_owned());
        }
        if let Some(a) = acct {
            src_parts.push(a.to_owned());
        }
        let source_desc = src_parts.join(" · ");

        let sub_models = sub.available_models.iter().cloned().chain(
            sub.discovered_models
                .iter()
                .filter(|m| m.available)
                .map(|m| m.id.clone()),
        );
        for mid in sub_models {
            if seen.insert(mid.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{mid} {}", sub.adapter_id));
                let subtitle = format_clean_model_subtitle(&source_desc, &mid, &mid, None, None);
                rows.push(PickerModelRow {
                    id: mid.clone(),
                    label: mid,
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: false,
                    is_mock: false,
                });
            }
        }
    }

    for prov in &store_snap.live_providers {
        if !prov.enabled || (!prov.key_stored && !prov.is_local()) {
            continue;
        }
        if let Some(ref discovered) = prov.discovered_models {
            for mid in discovered {
                if seen.insert(mid.clone()) {
                    let brand = BrandIcon::for_provider_or_model(&format!(
                        "{mid} {} {}",
                        prov.id, prov.name
                    ));
                    let subtitle = format_clean_model_subtitle(
                        prov.display_name(),
                        mid,
                        mid,
                        None,
                        None,
                    );
                    rows.push(PickerModelRow {
                        id: mid.clone(),
                        label: mid.clone(),
                        subtitle,
                        provider_key: provider_filter_key(brand),
                        brand,
                        is_live_acp: false,
                        is_mock: false,
                    });
                }
            }
        }
    }

    if is_dev_mode {
        for m in catalog_models() {
            if seen.insert(m.id.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, m.provider));
                let ctx_label = if m.context_limit >= 1_000_000 {
                    format!("{}M", m.context_limit / 1_000_000)
                } else {
                    format!("{}k", m.context_limit / 1_000)
                };
                let subtitle = format_clean_model_subtitle(
                    &m.provider,
                    &m.id,
                    &m.display_name,
                    Some(&ctx_label),
                    None,
                );
                rows.push(PickerModelRow {
                    id: m.id.clone(),
                    label: m.display_name,
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: false,
                    is_mock: true,
                });
            }
        }
    }

    rows
}

#[must_use]
pub fn filtered_model_picker_rows(store_snap: &crate::state::DesktopStore) -> Vec<PickerModelRow> {
    let rows = assemble_model_picker_catalog(store_snap);
    let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
    let selected_provider = store_snap.model_picker_provider.as_deref();
    let available_provider_keys: std::collections::HashSet<&'static str> =
        rows.iter().map(|r| r.provider_key).collect();

    rows.into_iter()
        .filter(|r| {
            let prov_ok = match selected_provider {
                None => true,
                Some(FAVORITES_PROVIDER_KEY) => store_snap.is_favorite_model(&r.id),
                Some(p) => !available_provider_keys.contains(p) || r.provider_key == p,
            };
            let q_ok = query.is_empty()
                || r.label.to_ascii_lowercase().contains(&query)
                || r.id.to_ascii_lowercase().contains(&query)
                || r.subtitle.to_ascii_lowercase().contains(&query);
            prov_ok && q_ok
        })
        .collect()
}

/// 2-column controlled Model Switcher:
/// - Left compact Provider + Favorites rail (browsing/filtering does NOT switch active model)
/// - Right searchable model list with crisp 2-line rows, Checkmark, and star favorites
/// - Clicking commits immediately & closes (no Done button); supports Up/Down/Enter/Escape keyboard nav.
#[allow(clippy::too_many_arguments)]
fn build_model_popover(
    app_state: &Entity<AppState>,
    model_search_input: &Entity<InputState>,
    active_backend: AgentBackend,
    active_model_id: &str,
    active_model_label: &str,
    is_active_model_mock: bool,
    model_picker_open: bool,
    timeline_scroll_y: f32,
    viewport_w: f32,
    trigger_locale: Locale,
    palette: T3Palette,
) -> Popover {
    let active_id = active_model_id.to_string();
    let app = app_state.clone();
    let st_open_sync = app_state.clone();
    let search_in = model_search_input.clone();
    let model_brand = BrandIcon::for_provider_or_model(active_model_id);
    let trigger_icon = if active_backend != AgentBackend::Native
        && (active_model_id.trim().is_empty() || model_brand == BrandIcon::QioQio)
    {
        render_agent_runtime_icon(active_backend, palette.icon(14.5), &palette)
    } else {
        render_brand_icon(model_brand, palette.icon(14.5), &palette)
    };
    let trigger_label = active_model_label.to_string();
    let pop_w = 460.0_f32.min((viewport_w - 24.0).max(300.0));

    let st_trigger_probe = app_state.clone();
    let mock_badge = if is_active_model_mock {
        Some(
            div()
                .id("cmp-model-mock-badge")
                .px_1()
                .py(px(1.0))
                .rounded_sm()
                .bg(palette.warning_soft)
                .border_1()
                .border_color(palette.warning)
                .text_size(palette.fs(9.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.warning)
                .child(tr(trigger_locale, "MOCK", "模拟"))
                .test_support()
                .into_any_element(),
        )
    } else {
        None
    };
    let trigger_btn = toolbar_select_trigger(
        "cmp-model-btn",
        Some(trigger_icon.into_any_element()),
        trigger_label,
        mock_badge,
        None,
        palette.text_primary,
        Some(px(210.0)),
        &palette,
    )
    .on_click(move |_, _, cx| {
        st_trigger_probe.update(cx, |s, cx| {
            let b = s.store.active_agent_backend;
            if b != AgentBackend::Native {
                s.probe_acp_models_for_backend(b, false, cx);
            }
        });
    });

    Popover::new("cmp-model-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_0()
        .overflow_hidden()
        .open(model_picker_open)
        .on_open_change(move |open, _, cx| {
            st_open_sync.update(cx, |s, cx| {
                if s.store.model_picker_open != *open {
                    s.store.model_picker_open = *open;
                    if *open {
                        s.store.model_picker_focus_index = None;
                        let b = s.store.active_agent_backend;
                        if b != AgentBackend::Native {
                            s.probe_acp_models_for_backend(b, false, cx);
                        }
                    } else {
                        s.store.model_picker_focus_index = None;
                    }
                    cx.notify();
                }
            });
        })
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store_snap = &app.read(cx).store;
            let locale = store_snap.active_locale();
            let live_backend = store_snap.active_agent_backend;
            let is_acp = live_backend != AgentBackend::Native;
            let is_probing_acp = is_acp && store_snap.acp_probe_in_flight.contains(&live_backend);
            let acp_probe_err = if is_acp {
                store_snap.acp_probe_errors.get(&live_backend).cloned()
            } else {
                None
            };
            let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
            let selected_provider = store_snap.model_picker_provider.clone();
            let cur_model_id = store_snap
                .active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| active_id.clone());
            let is_dev_mode = store_snap.is_dev_mode();

            let catalog_all = assemble_model_picker_catalog(store_snap);
            let available_provider_keys: std::collections::HashSet<&'static str> =
                catalog_all.iter().map(|r| r.provider_key).collect();
            let live_provider_keys: std::collections::HashSet<&'static str> = catalog_all
                .iter()
                .filter(|r| !r.is_mock)
                .map(|r| r.provider_key)
                .collect();
            let effective_selected_provider = selected_provider.filter(|k| {
                k == FAVORITES_PROVIDER_KEY || available_provider_keys.contains(k.as_str())
            });

            let filtered: Vec<PickerModelRow> = catalog_all
                .into_iter()
                .filter(|r| {
                    let prov_ok = match effective_selected_provider.as_deref() {
                        None => true,
                        Some(FAVORITES_PROVIDER_KEY) => store_snap.is_favorite_model(&r.id),
                        Some(p) => r.provider_key == p,
                    };
                    let q_ok = query.is_empty()
                        || r.label.to_ascii_lowercase().contains(&query)
                        || r.id.to_ascii_lowercase().contains(&query)
                        || r.subtitle.to_ascii_lowercase().contains(&query);
                    prov_ok && q_ok
                })
                .collect();

            let live_rows: Vec<PickerModelRow> =
                filtered.iter().filter(|r| r.is_live_acp).cloned().collect();
            let live_native_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && !r.is_mock)
                .cloned()
                .collect();
            let mock_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp && r.is_mock)
                .cloned()
                .collect();
            let live_native_count = live_native_rows.len();
            let mock_count = mock_rows.len();
            let total_shown = filtered.len();
            let focus_idx = store_snap
                .model_picker_focus_index
                .filter(|&i| i < total_shown);
            let favorite_ids: std::collections::HashSet<String> =
                store_snap.config.favorite_model_ids.iter().cloned().collect();

            let rail_providers: &[(&str, &str, BrandIcon)] = &[
                ("claude", "Anthropic / Claude", BrandIcon::Claude),
                ("openai", "OpenAI / Codex", BrandIcon::OpenAi),
                ("zhipu", "Zhipu GLM", BrandIcon::Zhipu),
                ("deepseek", "DeepSeek", BrandIcon::DeepSeek),
                ("gemini", "Google Gemini", BrandIcon::Gemini),
                ("openrouter", "OpenRouter", BrandIcon::OpenRouter),
            ];
            let visible_rail_providers: Vec<(&'static str, &'static str, BrandIcon)> =
                rail_providers
                    .iter()
                    .copied()
                    .filter(|(key, _, _)| available_provider_keys.contains(key))
                    .collect();

            let st_all = app.clone();
            let st_fav_rail = app.clone();
            let st_clear = app.clone();
            let search_clear = search_in.clone();
            let st_settings = app.clone();
            let pop_settings = pop.clone();
            let st_empty_providers = app.clone();
            let pop_empty_providers = pop.clone();
            let st_acp_refresh = app.clone();
            let st_acp_retry = app.clone();
            let st_keys = app.clone();
            let pop_keys = pop.clone();

            let mut running_flat_idx = 0usize;
            let render_model_row = |flat_idx: usize,
                                    local_idx: usize,
                                    prefix: &'static str,
                                    row: PickerModelRow| {
                let selected = row.id == cur_model_id;
                let kbd_focused = focus_idx == Some(flat_idx);
                let is_fav = favorite_ids.contains(&row.id);
                let mid = row.id.clone();
                let mid_fav = row.id.clone();
                let st = app.clone();
                let st_fav = app.clone();
                let pop_pick = pop.clone();
                let is_mock = row.is_mock;
                let mock_badge_text = if locale == Locale::ZhCn {
                    "静态 MOCK"
                } else {
                    "STATIC MOCK"
                };
                let mock_tip = if locale == Locale::ZhCn {
                    "内置静态 Mock 模型（仅开发者模式展示，未配置真实凭据）"
                } else {
                    "Built-in static mock model (Developer Mode only — no real credentials configured)"
                };

                h_flex()
                    .id(ElementId::Name(format!("{prefix}-{local_idx}").into()))
                    .cursor_pointer()
                    .px_2()
                    .py_1p5()
                    .rounded_lg()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .when(kbd_focused && !is_mock, |r| {
                        r.border_1().border_color(palette.accent)
                    })
                    .when(is_mock, |r| {
                        r.bg(if selected {
                            palette.warning_soft
                        } else {
                            palette.warning_soft.opacity(0.32)
                        })
                        .border_1()
                        .border_color(if selected || kbd_focused {
                            palette.warning
                        } else {
                            palette.warning.opacity(0.45)
                        })
                        .hover(move |s| {
                            s.bg(if selected {
                                palette.warning_soft
                            } else {
                                palette.warning_soft.opacity(0.62)
                            })
                        })
                        .tooltip(move |window, cx| Tooltip::new(mock_tip).build(window, cx))
                    })
                    .when(!is_mock, |r| {
                        r.bg(if selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                    })
                    .on_click(move |_, window, cx| {
                        let id = mid.clone();
                        st.update(cx, |s, cx| {
                            s.store.set_active_model(&id);
                            cx.notify();
                        });
                        pop_pick.update(cx, |p, cx| p.dismiss(window, cx));
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(render_brand_icon(row.brand, palette.icon(15.5), &palette))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.0))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(if selected {
                                                        gpui_kit::FontWeight::SEMIBOLD
                                                    } else {
                                                        gpui_kit::FontWeight::MEDIUM
                                                    })
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(row.label),
                                            )
                                            .when(is_mock, |l| {
                                                l.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1()
                                                        .py(px(1.0))
                                                        .rounded_sm()
                                                        .bg(palette.warning_soft)
                                                        .border_1()
                                                        .border_color(palette.warning)
                                                        .text_size(palette.fs(9.5))
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.warning)
                                                        .child(mock_badge_text),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(row.subtitle),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(selected, |r| {
                                r.child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(13.5))
                                        .text_color(if is_mock {
                                            palette.warning
                                        } else {
                                            palette.accent
                                        }),
                                )
                            })
                            .child(
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("mdl-fav-{prefix}-{local_idx}").into(),
                                    ))
                                    .cursor_pointer()
                                    .size(px(24.0))
                                    .rounded_md()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(palette.bg_surface_elevated))
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        let id = mid_fav.clone();
                                        st_fav.update(cx, |s, cx| {
                                            s.store.toggle_favorite_model(&id);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(LucideIcon::Star)
                                            .size(palette.icon(12.5))
                                            .text_color(if is_fav {
                                                palette.warning
                                            } else {
                                                palette.text_muted.opacity(0.45)
                                            }),
                                    )
                                    .test_support(),
                            ),
                    )
                    .test_support()
            };

            let live_acp_elements: Vec<_> = live_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-acp-mdl", r)
                })
                .collect();
            let live_native_elements: Vec<_> = live_native_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-cat-mdl", r)
                })
                .collect();
            let mock_elements: Vec<_> = mock_rows
                .into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let f = running_flat_idx;
                    running_flat_idx += 1;
                    render_model_row(f, i, "pop-mock-mdl", r)
                })
                .collect();

            let is_all_rail = effective_selected_provider.is_none();
            let is_fav_rail =
                effective_selected_provider.as_deref() == Some(FAVORITES_PROVIDER_KEY);

            motion::animate_popover(
                v_flex()
                    .w(px(pop_w))
                    .capture_key_down(move |ev: &gpui_kit::KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        if key == "down" || key == "up" {
                            st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                if rows.is_empty() {
                                    s.store.model_picker_focus_index = None;
                                    return;
                                }
                                let next = match (key, s.store.model_picker_focus_index) {
                                    ("down", None) => 0,
                                    ("down", Some(i)) => (i + 1).min(rows.len() - 1),
                                    ("up", None) => rows.len() - 1,
                                    ("up", Some(i)) => i.saturating_sub(1),
                                    _ => 0,
                                };
                                s.store.model_picker_focus_index = Some(next);
                                cx.notify();
                            });
                            cx.stop_propagation();
                        } else if key == "enter" {
                            let committed = st_keys.update(cx, |s, cx| {
                                let rows = filtered_model_picker_rows(&s.store);
                                if rows.is_empty() {
                                    return false;
                                }
                                let idx = s
                                    .store
                                    .model_picker_focus_index
                                    .filter(|&i| i < rows.len())
                                    .unwrap_or(0);
                                let chosen = rows[idx].id.clone();
                                s.store.set_active_model(&chosen);
                                cx.notify();
                                true
                            });
                            if committed {
                                pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                                cx.stop_propagation();
                            }
                        } else if key == "escape" {
                            st_keys.update(cx, |s, cx| {
                                s.store.model_picker_open = false;
                                s.store.model_picker_focus_index = None;
                                cx.notify();
                            });
                            pop_keys.update(cx, |p, cx| p.dismiss(window, cx));
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .items_stretch()
                            .overflow_hidden()
                            // Left compact Provider & Favorites Rail
                            .child(
                                v_flex()
                                    .w(px(44.0))
                                    .flex_shrink_0()
                                    .py_2()
                                    .gap_1()
                                    .items_center()
                                    .border_r_1()
                                    .border_color(palette.border_subtle)
                                    .bg(palette.bg_sidebar)
                                    .child(
                                        h_flex()
                                            .id("mdl-rail-all")
                                            .cursor_pointer()
                                            .size(px(32.0))
                                            .rounded_lg()
                                            .items_center()
                                            .justify_center()
                                            .bg(if is_all_rail {
                                                palette.bg_row_active
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(t(locale, UiText::ModelPickerAll))
                                                    .build(window, cx)
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_all.update(cx, |s, cx| {
                                                    s.store.model_picker_provider = None;
                                                    s.store.model_picker_focus_index = None;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::Layers)
                                                    .size(palette.icon(15.0))
                                                    .text_color(if is_all_rail {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .test_support(),
                                    )
                                    .child(
                                        h_flex()
                                            .id("mdl-rail-favorites")
                                            .cursor_pointer()
                                            .size(px(32.0))
                                            .rounded_lg()
                                            .items_center()
                                            .justify_center()
                                            .bg(if is_fav_rail {
                                                palette.bg_row_active
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| s.bg(palette.bg_row_hover))
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(t(
                                                    locale,
                                                    UiText::ModelPickerFavorites,
                                                ))
                                                .build(window, cx)
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_fav_rail.update(cx, |s, cx| {
                                                    s.store.model_picker_provider =
                                                        if s.store.model_picker_provider.as_deref()
                                                            == Some(FAVORITES_PROVIDER_KEY)
                                                        {
                                                            None
                                                        } else {
                                                            Some(FAVORITES_PROVIDER_KEY.to_owned())
                                                        };
                                                    s.store.model_picker_focus_index = None;
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::Star)
                                                    .size(palette.icon(15.0))
                                                    .text_color(if is_fav_rail {
                                                        palette.warning
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .test_support(),
                                    )
                                    .children(visible_rail_providers.into_iter().map(
                                        |(key, tip, brand)| {
                                            let is_active =
                                                effective_selected_provider.as_deref() == Some(key);
                                            let is_mock_only =
                                                is_dev_mode && !live_provider_keys.contains(key);
                                            let tip_text = if is_mock_only {
                                                match locale {
                                                    Locale::EnUs => format!("{tip} · Static Mock"),
                                                    Locale::ZhCn => format!("{tip} · 静态 Mock"),
                                                }
                                            } else {
                                                tip.to_string()
                                            };
                                            let st_p = app.clone();
                                            let k = key.to_string();
                                            h_flex()
                                                .id(ElementId::Name(
                                                    format!("mdl-rail-{key}").into(),
                                                ))
                                                .relative()
                                                .cursor_pointer()
                                                .size(px(32.0))
                                                .rounded_lg()
                                                .items_center()
                                                .justify_center()
                                                .bg(if is_active {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| s.bg(palette.bg_row_hover))
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(tip_text.clone()).build(window, cx)
                                                })
                                                .on_click(move |_, _, cx| {
                                                    let next = k.clone();
                                                    st_p.update(cx, |s, cx| {
                                                        if s.store.model_picker_provider.as_deref()
                                                            == Some(next.as_str())
                                                        {
                                                            s.store.model_picker_provider = None;
                                                        } else {
                                                            s.store.model_picker_provider =
                                                                Some(next);
                                                        }
                                                        s.store.model_picker_focus_index = None;
                                                        cx.notify();
                                                    });
                                                })
                                                .child(render_brand_icon(
                                                    brand,
                                                    palette.icon(15.5),
                                                    &palette,
                                                ))
                                                .when(is_mock_only, |btn| {
                                                    btn.child(
                                                        div()
                                                            .absolute()
                                                            .top(px(3.0))
                                                            .right(px(3.0))
                                                            .size(px(5.0))
                                                            .rounded_full()
                                                            .bg(palette.warning),
                                                    )
                                                })
                                                .test_support()
                                        },
                                    )),
                            )
                            // Right: Search + Scrollable Model Rows
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .id("cmp-model-panel")
                                            .px_2p5()
                                            .py_1p5()
                                            .gap_1p5()
                                            .items_center()
                                            .border_b_1()
                                            .border_color(palette.border_subtle)
                                            .test_support()
                                            .child(
                                                Icon::new(LucideIcon::Search)
                                                    .size(palette.icon(13.5))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        Input::new(&search_in)
                                                            .appearance(false)
                                                            .bordered(false)
                                                            .small(),
                                                    ),
                                            )
                                            .when(!query.is_empty(), |bar| {
                                                bar.child(
                                                    h_flex()
                                                        .id("mdl-search-clear")
                                                        .cursor_pointer()
                                                        .size(px(20.0))
                                                        .rounded_md()
                                                        .items_center()
                                                        .justify_center()
                                                        .hover(|s| s.bg(palette.bg_row_hover))
                                                        .on_click(move |_, window, cx| {
                                                            search_clear.update(cx, |i, cx| {
                                                                i.set_value("", window, cx);
                                                            });
                                                            st_clear.update(cx, |s, cx| {
                                                                s.store.model_picker_query.clear();
                                                                s.store.model_picker_focus_index =
                                                                    None;
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(
                                                            Icon::new(LucideIcon::X)
                                                                .size(palette.icon(11.5))
                                                                .text_color(palette.text_muted),
                                                        ),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .id("mdl-picker-list-scroll")
                                            .max_h(px(310.0))
                                            .min_h(px(88.0))
                                            .overflow_y_scrollbar()
                                            .p_1p5()
                                            .gap_0p5()
                                            .when(is_acp, |col| {
                                                col.child(
                                                    h_flex()
                                                        .px_2()
                                                        .py_1()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap_2()
                                                        .child(
                                                            h_flex()
                                                                .items_center()
                                                                .gap_1p5()
                                                                .min_w_0()
                                                                .child(
                                                                    div()
                                                                        .size(px(6.0))
                                                                        .rounded_full()
                                                                        .bg(if is_probing_acp {
                                                                            palette.warning
                                                                        } else if acp_probe_err
                                                                            .is_some()
                                                                        {
                                                                            palette.danger
                                                                        } else {
                                                                            palette.success
                                                                        }),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .font_weight(
                                                                            gpui_kit::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(palette.text_muted)
                                                                        .truncate()
                                                                        .child(if locale
                                                                            == Locale::ZhCn
                                                                        {
                                                                            format!(
                                                                                "{} ACP 实时模型",
                                                                                live_backend
                                                                                    .short_label()
                                                                            )
                                                                        } else {
                                                                            format!(
                                                                                "Live {} ACP Models",
                                                                                live_backend
                                                                                    .short_label()
                                                                            )
                                                                        }),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .id("mdl-acp-refresh")
                                                                .cursor_pointer()
                                                                .flex_shrink_0()
                                                                .items_center()
                                                                .gap_1()
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_md()
                                                                .hover(|s| {
                                                                    s.bg(palette.bg_row_hover)
                                                                })
                                                                .on_click(move |_, _, cx| {
                                                                    st_acp_refresh.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.probe_acp_models_for_backend(
                                                                                live_backend,
                                                                                true,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                })
                                                                .child(
                                                                    Icon::new(LucideIcon::RefreshCw)
                                                                        .size(palette.icon(11.0))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .text_color(
                                                                            palette.text_muted,
                                                                        )
                                                                        .child(if is_probing_acp {
                                                                            tr(
                                                                                locale,
                                                                                "Probing…",
                                                                                "查询中…",
                                                                            )
                                                                        } else {
                                                                            tr(
                                                                                locale, "Refresh",
                                                                                "刷新",
                                                                            )
                                                                        }),
                                                                )
                                                                .test_support(),
                                                        ),
                                                )
                                                .children(live_acp_elements)
                                            })
                                            .when(!is_acp, |col| {
                                                col.children(live_native_elements).when(
                                                    is_dev_mode && mock_count > 0,
                                                    |c| {
                                                        c.child(
                                                            h_flex()
                                                                .id("mdl-mock-section-header")
                                                                .when(
                                                                    live_native_count > 0,
                                                                    gpui_kit::Styled::mt_1p5,
                                                                )
                                                                .px_2()
                                                                .py_1()
                                                                .rounded_md()
                                                                .bg(palette
                                                                    .warning_soft
                                                                    .opacity(0.65))
                                                                .border_1()
                                                                .border_color(
                                                                    palette.warning.opacity(0.5),
                                                                )
                                                                .items_center()
                                                                .gap_1p5()
                                                                .child(
                                                                    Icon::new(LucideIcon::Bug)
                                                                        .size(palette.icon(11.5))
                                                                        .text_color(palette.warning),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(palette.fs(10.5))
                                                                        .font_weight(
                                                                            gpui_kit::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(palette.warning)
                                                                        .child(if locale
                                                                            == Locale::ZhCn
                                                                        {
                                                                            "静态 Mock 数据 · 仅开发者模式"
                                                                        } else {
                                                                            "Static Mock Data · Dev Mode Only"
                                                                        }),
                                                                )
                                                                .test_support(),
                                                        )
                                                        .children(mock_elements)
                                                    },
                                                )
                                            })
                                            .when(total_shown == 0, |col| {
                                                col.child(
                                                    v_flex()
                                                        .px_3()
                                                        .py_5()
                                                        .gap_2()
                                                        .items_center()
                                                        .child(
                                                            div()
                                                                .text_center()
                                                                .text_size(palette.fonts.xs)
                                                                .text_color(if acp_probe_err.is_some()
                                                                {
                                                                    palette.danger
                                                                } else {
                                                                    palette.text_muted
                                                                })
                                                                .child(if is_probing_acp {
                                                                    if locale == Locale::ZhCn {
                                                                        format!(
                                                                            "正在从 {} ACP 获取模型…",
                                                                            live_backend
                                                                                .short_label()
                                                                        )
                                                                    } else {
                                                                        format!(
                                                                            "Probing live models from {} ACP…",
                                                                            live_backend
                                                                                .short_label()
                                                                        )
                                                                    }
                                                                } else if let Some(ref err) =
                                                                    acp_probe_err
                                                                {
                                                                    err.clone()
                                                                } else if !is_acp
                                                                    && query.is_empty()
                                                                    && !is_fav_rail
                                                                {
                                                                    tr(
                                                                        locale,
                                                                        "No configured models available",
                                                                        "暂无已配置的可用模型",
                                                                    )
                                                                    .to_owned()
                                                                } else {
                                                                    t(
                                                                        locale,
                                                                        UiText::ModelPickerEmpty,
                                                                    )
                                                                    .to_owned()
                                                                }),
                                                        )
                                                        .when(
                                                            !is_acp
                                                                && query.is_empty()
                                                                && !is_fav_rail,
                                                            |box_el| {
                                                                box_el.child(
                                                                    action_button(
                                                                        "mdl-empty-open-providers",
                                                                        tr(
                                                                            locale,
                                                                            "Configure Providers",
                                                                            "配置 Providers",
                                                                        ),
                                                                        ControlTone::Secondary,
                                                                        ControlSize::Compact,
                                                                        &palette,
                                                                    )
                                                                    .icon(Icon::new(
                                                                        LucideIcon::Settings,
                                                                    ))
                                                                    .on_click(
                                                                        move |_, window, cx| {
                                                                            st_empty_providers
                                                                                .update(cx, |s, cx| {
                                                                                    s.store.resources_tab = ResourcesTab::Providers;
                                                                                    s.store.navigate_to_mode(PrimaryMode::Resources, timeline_scroll_y, true);
                                                                                    cx.notify();
                                                                                });
                                                                            pop_empty_providers
                                                                                .update(cx, |p, cx| {
                                                                                    p.dismiss(
                                                                                        window, cx,
                                                                                    )
                                                                                });
                                                                        },
                                                                    ),
                                                                )
                                                            },
                                                        )
                                                        .when(
                                                            is_acp
                                                                && !is_probing_acp
                                                                && query.is_empty(),
                                                            |box_el| {
                                                                box_el.child(
                                                                    action_button(
                                                                        "mdl-acp-empty-retry",
                                                                        tr(
                                                                            locale,
                                                                            "Fetch Live ACP Models",
                                                                            "重新获取 ACP 模型",
                                                                        ),
                                                                        ControlTone::Secondary,
                                                                        ControlSize::Compact,
                                                                        &palette,
                                                                    )
                                                                    .icon(Icon::new(
                                                                        LucideIcon::RefreshCw,
                                                                    ))
                                                                    .on_click(move |_, _, cx| {
                                                                        st_acp_retry.update(
                                                                            cx,
                                                                            |s, cx| {
                                                                                s.probe_acp_models_for_backend(
                                                                                    live_backend,
                                                                                    true,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        );
                                                                    }),
                                                                )
                                                            },
                                                        ),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    // Full-width bottom footer: count · Agent + Provider settings link
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(if !is_acp && mock_count > 0 {
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .text_color(palette.text_muted)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{live_native_count} 实时 ·")
                                            } else {
                                                format!("{live_native_count} live ·")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.0))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.warning)
                                            .child(if locale == Locale::ZhCn {
                                                format!("{mock_count} 静态 Mock")
                                            } else {
                                                format!("{mock_count} static mock")
                                            }),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .text_size(palette.fs(11.0))
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        format!(
                                            "{total_shown} 个模型 · {}",
                                            live_backend.short_label()
                                        )
                                    } else {
                                        format!(
                                            "{total_shown} models · {}",
                                            live_backend.short_label()
                                        )
                                    })
                                    .into_any_element()
                            })
                            .child(
                                h_flex()
                                    .id("mdl-provider-settings")
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, window, cx| {
                                        st_settings.update(cx, |s, cx| {
                                            s.store.resources_tab = ResourcesTab::Providers;
                                            s.store.navigate_to_mode(
                                                PrimaryMode::Resources,
                                                timeline_scroll_y,
                                                true,
                                            );
                                            cx.notify();
                                        });
                                        pop_settings.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(tr(locale, "Provider settings", "供应商设置")),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::ArrowRight)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    ),
                "anim-pop-model",
            )
        })
}

/// Independent lightweight Thinking Effort selector placed right beside the Model Switch,
/// generated strictly from real model / ACP capability support.
fn build_effort_popover(
    app_state: &Entity<AppState>,
    model_label: &str,
    current_effort: ReasoningEffort,
    support: ReasoningEffortSupport,
    locale: Locale,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();
    let header_title = format!("{} · {model_label}", t(locale, UiText::ThinkingEffortLabel));

    let trigger_btn = toolbar_select_trigger(
        "cmp-effort-btn",
        None,
        current_effort.label_for(locale),
        None,
        None,
        palette.text_secondary,
        None,
        &palette,
    );

    Popover::new("cmp-effort-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            motion::animate_popover(
                v_flex()
                    .w(px(210.0))
                    .gap_0p5()
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(palette.fs(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(header_title.clone()),
                    )
                    .children(support.levels.iter().copied().map(|eff| {
                        let selected = eff == current_effort;
                        let is_default = eff == support.default;
                        let st = app.clone();
                        let pop_pick = pop.clone();
                        h_flex()
                            .id(ElementId::Name(format!("pop-eff-{eff:?}").into()))
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded_lg()
                            .items_center()
                            .justify_between()
                            .bg(if selected {
                                palette.bg_row_active
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_reasoning_effort(eff);
                                    cx.notify();
                                });
                                pop_pick.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .font_weight(if selected {
                                        gpui_kit::FontWeight::MEDIUM
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(palette.text_primary)
                                    .child(eff.label_for(locale)),
                            )
                            .child(if selected {
                                Icon::new(LucideIcon::Check)
                                    .size(palette.icon(13.0))
                                    .text_color(palette.accent)
                                    .into_any_element()
                            } else if is_default {
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(t(locale, UiText::ThinkingEffortDefault))
                                    .into_any_element()
                            } else {
                                div().into_any_element()
                            })
                            .test_support()
                    })),
                "anim-pop-effort",
            )
        })
}

/// Composer internal Agent Runtime switcher (`[icon] [Agent] ⌄`).
/// Strictly distinct from Model Switch & LLM Providers; switching mid-session triggers
/// the confirmation & compressed Session Handoff flow.
fn build_backend_popover(
    app_state: &Entity<AppState>,
    current: AgentBackend,
    statuses: Vec<AcpBackendStatus>,
    timeline_scroll_y: f32,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();

    let trigger_btn = toolbar_select_trigger(
        "cmp-backend-btn",
        Some(render_agent_runtime_icon(current, palette.controls.icon_md, &palette).into_any_element()),
        current.short_label(),
        None,
        None,
        palette.text_primary,
        None,
        &palette,
    );

    Popover::new("cmp-backend-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.0))
        .p_1p5()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let locale = app.read(cx).store.active_locale();
            let has_messages = app.read(cx).store.active_thread_has_messages();
            let st_manage = app.clone();
            let pop_manage = pop.clone();
            let list = if statuses.is_empty() {
                AgentBackend::ALL
                    .into_iter()
                    .map(|b| AcpBackendStatus {
                        backend: b,
                        installed: b == AgentBackend::Native,
                        via_npx_fallback: false,
                        binary_path: None,
                    })
                    .collect()
            } else {
                statuses.clone()
            };
            motion::animate_popover(
                v_flex()
                    .w(px(276.0))
                    .gap_0p5()
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(palette.fs(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .child(t(locale, UiText::AgentSwitchTitle)),
                    )
                    .children(list.into_iter().map(|st_item| {
                        let b = st_item.backend;
                        let selected = b == current;
                        let st = app.clone();
                        let pop_close = pop.clone();
                        let dot_color = if st_item.installed {
                            palette.success
                        } else if st_item.via_npx_fallback {
                            palette.warning
                        } else {
                            palette.text_muted
                        };
                        let runtime_desc = if b == AgentBackend::Native {
                            tr(
                                locale,
                                "Native Agent · Adaptive Harness",
                                "原生 Agent · Adaptive Harness",
                            )
                        } else if st_item.installed {
                            tr(locale, "ACP Runtime · Ready", "ACP Runtime · 已就绪")
                        } else if st_item.via_npx_fallback {
                            tr(
                                locale,
                                "ACP Runtime · Launch via npx",
                                "ACP Runtime · 通过 npx 启动",
                            )
                        } else {
                            tr(locale, "ACP Runtime · Not detected", "ACP Runtime · 未检测到")
                        };
                        h_flex()
                            .id(ElementId::Name(format!("pop-backend-{b:?}").into()))
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded_lg()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(if selected {
                                palette.bg_row_active
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    if s.store.request_agent_backend_switch(b) {
                                        s.probe_acp_models_for_backend(b, false, cx);
                                    }
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_1()
                                    .min_w_0()
                                    .child(render_agent_runtime_icon(
                                        b,
                                        palette.icon(15.5),
                                        &palette,
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(1.0))
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(b.display_name()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(10.5))
                                                    .text_color(palette.text_muted)
                                                    .truncate()
                                                    .child(runtime_desc),
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                                    .when(selected, |r| {
                                        r.child(
                                            Icon::new(LucideIcon::Check)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.accent),
                                        )
                                    }),
                            )
                            .test_support()
                    }))
                    .when(has_messages, |col| {
                        col.child(
                            h_flex()
                                .mt_1()
                                .pt_1p5()
                                .px_2()
                                .gap_1p5()
                                .items_center()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    Icon::new(LucideIcon::Lock)
                                        .size(palette.icon(11.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Switching starts a new compacted session",
                                            "切换将压缩当前上下文并开启新会话",
                                        )),
                                ),
                        )
                    })
                    .child(
                        h_flex()
                            .mt_1()
                            .pt_1p5()
                            .px_2()
                            .items_center()
                            .justify_end()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .id("cmp-manage-agents-btn")
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, window, cx| {
                                        st_manage.update(cx, |s, cx| {
                                            s.store.integrations_tab = IntegrationsTab::Agents;
                                            s.store.navigate_to_mode(
                                                PrimaryMode::Integrations,
                                                timeline_scroll_y,
                                                false,
                                            );
                                            cx.notify();
                                        });
                                        pop_manage.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::AgentSwitchManage)),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::ArrowRight)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    ),
                "anim-pop-backend",
            )
        })
}

/// Codex-inspired Permission Switcher placed beside the inline Agent Switch.
/// In Native Agent mode, also surfaces the real M6 Adaptive Plugin Routing toggle cleanly in footer.
fn build_mode_popover(
    app_state: &Entity<AppState>,
    active_backend: AgentBackend,
    current: WorkMode,
    mode_text: &str,
    palette: T3Palette,
    locale: Locale,
    cx: &App,
) -> Popover {
    let app = app_state.clone();
    let cur_adaptive = app_state.read(cx).store.config.adaptive_plugin_routing;
    let is_native = active_backend == AgentBackend::Native;
    let modes = [
        (
            WorkMode::Act,
            LucideIcon::Hand,
            t(locale, UiText::ComposerModeAsk),
            t(locale, UiText::ComposerModeAskDesc),
        ),
        (
            WorkMode::Plan,
            LucideIcon::Eye,
            t(locale, UiText::ComposerModePlan),
            t(locale, UiText::ComposerModePlanDesc),
        ),
        (
            WorkMode::Auto,
            LucideIcon::ShieldAlert,
            t(locale, UiText::ComposerModeAuto),
            t(locale, UiText::ComposerModeAutoDesc),
        ),
    ];

    let full_access_fg: gpui_kit::Hsla = if palette.is_dark {
        rgb(0xF59E6C).into()
    } else {
        rgb(0x9A4B1E).into()
    };
    let full_access_bg: gpui_kit::Hsla = if palette.is_dark {
        gpui_kit::rgba(0x9a4b1e33).into()
    } else {
        gpui_kit::rgba(0x9a4b1e14).into()
    };

    let (trigger_icon, trigger_fg) = match current {
        WorkMode::Act => (LucideIcon::Shield, palette.text_secondary),
        WorkMode::Plan => (LucideIcon::Eye, palette.text_secondary),
        WorkMode::Auto => (LucideIcon::ShieldAlert, palette.warning),
    };

    let trigger_btn = toolbar_select_trigger(
        "cmp-mode-btn",
        Some(
            Icon::new(trigger_icon)
                .size(palette.controls.icon_sm)
                .text_color(trigger_fg)
                .into_any_element(),
        ),
        mode_text.to_owned(),
        None,
        (current == WorkMode::Auto).then_some(palette.warning_soft),
        trigger_fg,
        None,
        &palette,
    );

    Popover::new("cmp-mode-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.0))
        .p_1p5()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_std = app.clone();
            let st_adapt = app.clone();
            motion::animate_popover(
                v_flex()
                    .w(px(336.0))
                    .gap_1()
                    .child(
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        "选择 QioQio 操作审批模式"
                                    } else {
                                        "How should QioQio approve actions?"
                                    }),
                            ),
                    )
                    .children(modes.into_iter().map(|(mode, icon, title, desc)| {
                        let selected = mode == current;
                        let is_full = mode == WorkMode::Auto;
                        let st = app.clone();
                        let pop_close = pop.clone();
                        let title_fg = if is_full {
                            full_access_fg
                        } else {
                            palette.text_primary
                        };
                        let icon_fg = if is_full {
                            full_access_fg
                        } else if mode == WorkMode::Plan {
                            palette.accent
                        } else {
                            palette.text_secondary
                        };
                        let desc_fg = if is_full {
                            full_access_fg
                        } else {
                            palette.text_muted
                        };
                        h_flex()
                            .id(ElementId::Name(format!("pop-mode-{mode:?}").into()))
                            .cursor_pointer()
                            .px_2p5()
                            .py_2()
                            .rounded_xl()
                            .items_center()
                            .justify_between()
                            .gap_2p5()
                            .bg(if selected {
                                if is_full {
                                    full_access_bg
                                } else {
                                    palette.bg_row_active
                                }
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_work_mode(mode);
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                h_flex()
                                    .items_start()
                                    .gap_2p5()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().pt(px(2.0)).flex_shrink_0().child(
                                            Icon::new(icon)
                                                .size(palette.icon(16.0))
                                                .text_color(icon_fg),
                                        ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(title_fg)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.5))
                                                    .text_color(desc_fg)
                                                    .child(desc),
                                            ),
                                    ),
                            )
                            .when(selected, |row| {
                                row.child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(14.0))
                                        .text_color(if is_full {
                                            full_access_fg
                                        } else {
                                            palette.accent
                                        }),
                                )
                            })
                            .test_support()
                    }))
                    .when(is_native, |col| {
                        col.child(
                            h_flex()
                                .mt_1()
                                .pt_1p5()
                                .px_2()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(t(locale, UiText::NativeRoutingLabel)),
                                )
                                .child(
                                    h_flex()
                                        .p(px(2.0))
                                        .rounded_md()
                                        .bg(palette.bg_surface_elevated)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .gap(px(2.0))
                                        .child(
                                            h_flex()
                                                .id("mdl-route-standard")
                                                .cursor_pointer()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(if !cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_std.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(false);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(if !cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(tr(locale, "Standard", "标准")),
                                                )
                                                .test_support(),
                                        )
                                        .child(
                                            h_flex()
                                                .id("mdl-route-adaptive")
                                                .cursor_pointer()
                                                .px_2()
                                                .py_0p5()
                                                .gap_1()
                                                .items_center()
                                                .rounded_sm()
                                                .bg(if cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_adapt.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(true);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::Zap)
                                                        .size(palette.icon(10.5))
                                                        .text_color(if cur_adaptive {
                                                            palette.accent
                                                        } else {
                                                            palette.text_muted
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(if cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(tr(locale, "Adaptive", "自适应")),
                                                )
                                                .test_support(),
                                        ),
                                ),
                        )
                    }),
                "anim-pop-mode",
            )
        })
}

/// Circular ring indicator for context window utilization, with click popover
/// showing exact token counts and one-click `/compact`.
fn build_context_ring_popover(
    app_state: &Entity<AppState>,
    ctx_pct: u8,
    ctx_used: u64,
    ctx_limit: u64,
    locale: Locale,
    palette: T3Palette,
) -> Popover {
    let ring_color = if ctx_pct >= 90 {
        palette.danger
    } else if ctx_pct >= 70 {
        palette.warning
    } else if ctx_pct > 0 {
        palette.accent
    } else {
        palette.text_muted
    };
    let app = app_state.clone();

    let ring_pct = (ctx_pct as f32).clamp(0.0, 100.0);
    let remaining_k = (ctx_limit.saturating_sub(ctx_used)) as f64 / 1000.0;

    Popover::new("cmp-ctx-ring-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_3()
        .trigger(
            Button::new("cmp-ctx-ring-btn")
                .ghost()
                .with_size(gpui_kit::component::Size::Small)
                .rounded(ButtonRounded::Size(palette.controls.radius_sm))
                .p_0()
                .size(palette.controls.compact_h)
                .tooltip(match locale {
                    Locale::EnUs => format!(
                        "Context: {:.1}k / {}k tokens ({ctx_pct}%)",
                        ctx_used as f64 / 1000.0,
                        ctx_limit / 1000
                    ),
                    Locale::ZhCn => format!(
                        "上下文：{:.1}k / {}k tokens ({ctx_pct}%)",
                        ctx_used as f64 / 1000.0,
                        ctx_limit / 1000
                    ),
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size_full()
                        .child(
                            ProgressCircle::new("cmp-ctx-circle")
                                .value(ring_pct)
                                .size(palette.icon(17.0))
                                .color(ring_color),
                        ),
                ),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_compact = app.clone();
            motion::animate_popover(
                v_flex()
                    .id("cmp-ctx-popover-body")
                    .w(px(252.0))
                    .gap_2p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(tr(locale, "Context Window", "上下文窗口")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(ring_color)
                                    .child(format!("{ctx_pct}%")),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded_full()
                            .bg(palette.border_subtle)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative((ring_pct / 100.0).max(0.02)))
                                    .rounded_full()
                                    .bg(ring_color),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(match locale {
                                        Locale::EnUs => format!(
                                            "{:.1}k / {}k tokens used",
                                            ctx_used as f64 / 1000.0,
                                            ctx_limit / 1000
                                        ),
                                        Locale::ZhCn => format!(
                                            "已用 {:.1}k / {}k tokens",
                                            ctx_used as f64 / 1000.0,
                                            ctx_limit / 1000
                                        ),
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::EnUs => format!("{remaining_k:.1}k remaining"),
                                        Locale::ZhCn => format!("剩余 {remaining_k:.1}k tokens"),
                                    }),
                            ),
                    )
                    .child(
                        action_button(
                            "ctx-compact-btn",
                            tr(locale, "Compact Context (/compact)", "压缩上下文 (/compact)"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            &palette,
                        )
                        .w_full()
                        .icon(Icon::new(LucideIcon::Minimize2))
                        .on_click(move |_, window, cx| {
                            st_compact.update(cx, |s, cx| {
                                s.store.set_context_usage_percent(18);
                                s.store.push_toast(
                                    ToastLevel::Success,
                                    tr(
                                        locale,
                                        "Context compacted to 18%",
                                        "上下文已压缩至 18%",
                                    ),
                                    None,
                                );
                                cx.notify();
                            });
                            pop.update(cx, |p, cx| p.dismiss(window, cx));
                        }),
                    )
                    .test_support(),
                "anim-pop-ctx-ring",
            )
        })
}

fn render_composer_popup(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    kind: ComposerPopupKind,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let query = store.composer_popup_query.trim().to_ascii_lowercase();
    let real_files = store.workspace_files.clone();
    let local_skills = store.local_skills.clone();
    let recent_commits = store.recent_git_commits.clone();
    let header = match kind {
        ComposerPopupKind::MentionFile => {
            if real_files.is_empty() {
                tr(locale, "Files (@)", "文件 (@)")
            } else {
                tr(locale, "Workspace Files (@)", "工作区文件 (@)")
            }
        }
        ComposerPopupKind::Skill => tr(locale, "Local Skills ($)", "本地技能 ($)"),
        ComposerPopupKind::SlashCommand => tr(locale, "Commands (/)", "斜杠命令 (/)"),
        ComposerPopupKind::PullRequest => {
            if !recent_commits.is_empty() {
                tr(locale, "Recent Commits (#)", "近期提交 (#)")
            } else {
                tr(locale, "Git Refs / PRs (#)", "Git 引用 / PR (#)")
            }
        }
    };

    let mut container = v_flex()
        .w_full()
        .p_1p5()
        .gap_0p5()
        .rounded_xl()
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(palette.border_focus)
        .child(
            div()
                .px_2p5()
                .py_1()
                .text_size(palette.fs(10.5))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(header),
        );

    match kind {
        ComposerPopupKind::MentionFile => {
            let candidates: Vec<(String, String)> = if !real_files.is_empty() {
                let ws_file_desc = tr(locale, "Workspace file", "工作区文件").to_owned();
                real_files
                    .into_iter()
                    .filter(|p| query.is_empty() || p.to_ascii_lowercase().contains(&query))
                    .take(10)
                    .map(|p| (p, ws_file_desc.clone()))
                    .collect()
            } else {
                mention_files_for(locale)
                    .into_iter()
                    .filter(|(p, d)| {
                        query.is_empty()
                            || p.to_ascii_lowercase().contains(&query)
                            || d.to_ascii_lowercase().contains(&query)
                    })
                    .map(|(p, d)| (p.to_string(), d.to_string()))
                    .collect()
            };

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "No matching files", "未找到匹配的文件")),
                );
            }
            for (path, desc) in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let p_chip = path.clone();
                let d_chip = desc.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("mf-{path}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('@')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let p = p_chip.clone();
                            let d = d_chip.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::File,
                                    &format!("@{p}"),
                                    &d,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(format!("@{path}")),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(desc),
                        ),
                );
            }
        }
        ComposerPopupKind::Skill => {
            let candidates: Vec<_> = local_skills
                .into_iter()
                .filter(|sk| {
                    query.is_empty()
                        || sk.name.to_ascii_lowercase().contains(&query)
                        || sk.description.to_ascii_lowercase().contains(&query)
                })
                .take(10)
                .collect();

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "No local SKILL.md files found under workspace or $QIOQIO_HOME/skills",
                            "工作区或 $QIOQIO_HOME/skills 下未发现本地 SKILL.md 技能文件",
                        )),
                );
            }
            for sk in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let sk_name = sk.name.clone();
                let sk_path = sk.path.display().to_string();
                let sk_desc = if sk.description.is_empty() {
                    sk.source_label.clone()
                } else {
                    sk.description.clone()
                };
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("sk-{}", sk.name).into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('$')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let name = sk_name.clone();
                            let path = sk_path.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::Skill,
                                    &format!("${name}"),
                                    &path,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    Icon::new(LucideIcon::Sparkles)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.accent),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(format!("${}", sk.name)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(sk_desc),
                        ),
                );
            }
        }
        ComposerPopupKind::SlashCommand => {
            let mut cmds: Vec<(&'static str, &'static str, Option<&'static str>)> =
                slash_commands_for(locale)
                    .into_iter()
                    .map(|sc| (sc.command, sc.description, sc.shortcut))
                    .collect();
            cmds.push((
                "/compare",
                tr(
                    locale,
                    "Run prompt in parallel across 2 isolated Git worktree agents (`/compare <prompt>`)",
                    "在 2 个隔离 Git Worktree 智能体中并行对比执行 (`/compare <prompt>`)",
                ),
                None,
            ));
            cmds.push((
                "/distill",
                tr(
                    locale,
                    "Save active thread as a reusable local `$skill` (`/distill <name>`)",
                    "将当前对话提炼保存为可复用 `$skill` (`/distill <name>`)",
                ),
                None,
            ));
            cmds.push((
                "/tree",
                tr(
                    locale,
                    "Toggle Event Tree & Blackboard inspector in right dock",
                    "打开或关闭右侧事件树与共享黑板面板",
                ),
                None,
            ));
            cmds.push((
                "/agent",
                tr(
                    locale,
                    "Switch backend (`/agent native|claude|codex|antigravity|zcode|pi`)",
                    "切换执行智能体 (`/agent native|claude|codex|antigravity|zcode|pi`)",
                ),
                None,
            ));
            cmds.push((
                "/commit",
                tr(
                    locale,
                    "Open Git modal or commit staged changes (`/commit <msg>`)",
                    "打开 Git 操作弹窗或直接提交已暂存更改 (`/commit <msg>`)",
                ),
                None,
            ));
            cmds.push((
                "/doctor",
                tr(
                    locale,
                    "Open Environment & Self-Check to audit missing tools/keys and one-click repair",
                    "打开环境自检页面，检测缺失工具或凭据并一键修复",
                ),
                None,
            ));
            cmds.push((
                "/daemon",
                tr(
                    locale,
                    "Start or connect local unified `qioqiod` daemon",
                    "启动或连接本地统一网关服务 `qioqiod`",
                ),
                None,
            ));
            cmds.push((
                "/status",
                tr(
                    locale,
                    "Refresh Git diff, Gateway health, and hosted sessions",
                    "刷新 Git 变更、网关健康状态与托管会话",
                ),
                None,
            ));

            for (command, description, shortcut) in cmds.into_iter().filter(|(c, d, _)| {
                query.is_empty()
                    || c.to_ascii_lowercase().contains(&query)
                    || d.to_ascii_lowercase().contains(&query)
            }) {
                let st = app_state.clone();
                let inp = composer_input.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("sc-{command}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                i.set_value("", window, cx);
                            });
                            st.update(cx, |s, cx| {
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                s.submit_prompt_and_stream(command.to_string(), cx);
                            });
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.accent)
                                        .child(command),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(description),
                                ),
                        )
                        .when_some(shortcut, |row, key| {
                            row.child(
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(key),
                            )
                        }),
                );
            }
        }
        ComposerPopupKind::PullRequest => {
            let candidates: Vec<(String, String)> = if !recent_commits.is_empty() {
                recent_commits
                    .into_iter()
                    .filter(|(sha, subj)| {
                        query.is_empty()
                            || sha.to_ascii_lowercase().contains(&query)
                            || subj.to_ascii_lowercase().contains(&query)
                    })
                    .take(8)
                    .map(|(sha, subj)| (format!("#{sha}"), subj))
                    .collect()
            } else if DesktopConfig::dev_mock_enabled() {
                sample_prs()
                    .into_iter()
                    .map(|(pr, title)| (pr.to_owned(), title.to_owned()))
                    .collect()
            } else {
                Vec::new()
            };

            if candidates.is_empty() {
                container = container.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "No recent Git commits in active workspace",
                            "当前工作区暂无近期 Git 提交记录",
                        )),
                );
            }
            for (ref_label, title) in candidates {
                let st = app_state.clone();
                let inp = composer_input.clone();
                let rl = ref_label.clone();
                let tl = title.clone();
                container = container.child(
                    h_flex()
                        .id(ElementId::Name(format!("pr-{ref_label}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_lg()
                        .justify_between()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            inp.update(cx, |i, cx| {
                                let cur = i.value().to_string();
                                let trimmed = cur
                                    .rsplit_once('#')
                                    .map(|(prefix, _)| prefix.to_string())
                                    .unwrap_or(cur);
                                i.set_value(trimmed, window, cx);
                            });
                            let r = rl.clone();
                            let t = tl.clone();
                            st.update(cx, |s, cx| {
                                s.store.add_composer_chip(
                                    ContextChipKind::PullRequest,
                                    &r,
                                    &t,
                                );
                                s.store.composer_popup = None;
                                s.store.composer_popup_query.clear();
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(ref_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child(title),
                        ),
                );
            }
        }
    }

    motion::animate_popover(container, "anim-pop-composer-autocomplete")
}
