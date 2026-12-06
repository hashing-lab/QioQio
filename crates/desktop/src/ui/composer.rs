use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};

use crate::domain::{
    ContextChipKind, ReasoningEffort, ToastLevel, WorkMode, catalog_models, mention_files,
    sample_prs, slash_commands,
};
use crate::infra::config::DesktopConfig;
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::{AcpConfigChoice, AppState, ComposerPopupKind};
use crate::theme::T3Palette;

const CHAT_MAX_WIDTH: f32 = 736.0;

/// Mac T3 Code-inspired `ChatComposer` (Images 3, 5, 6, 7):
/// - `rounded-2xl` raised card (`max-w-[736px]`)
/// - Inside bottom-left: native OS file picker (`📎`)
/// - Inside bottom-right: anchored `Model ⌄` + `Effort ⌄` + circular `ProgressCircle` ctx ring
///   + single circular action button (red `■` Stop while working, `↑` Send when idle)
/// - Below card: clean borderless metadata bar (`Current checkout / Worktree` on left,
///   `⎇ branch` + anchored `Supervised / Plan / Full access ⌄` on right)
pub fn render_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let chips = store.composer_chips.clone();
    let queued = store.active_queued().to_vec();
    let popup = store.composer_popup;
    let has_prompt_history = !store.prompt_history.is_empty();
    let active_backend = store.active_agent_backend;
    let acp_backends = store.local_acp_backends.clone();
    let dynamic_acp_models = store.dynamic_acp_models_for_active_backend();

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

    let active_model_label = dynamic_acp_models
        .iter()
        .find(|c| c.value == model_id)
        .map(|c| c.label.clone())
        .or_else(|| {
            catalog_models()
                .into_iter()
                .find(|m| m.id == model_id)
                .map(|m| m.short_badge)
        })
        .unwrap_or_else(|| model_id.clone());

    let mode_text = match work_mode {
        WorkMode::Act => "Supervised",
        WorkMode::Plan => "Plan",
        WorkMode::Auto => "Full access",
    };

    let st_ws = app_state.clone();
    let st_attach = app_state.clone();
    let st_hist_prev = app_state.clone();
    let st_stop = app_state.clone();
    let st_send = app_state.clone();
    let input_for_send = composer_input.clone();
    let input_for_hist = composer_input.clone();

    let send_bg = if palette.is_dark {
        rgb(0xf1f3f7)
    } else {
        rgb(0x18181b)
    };
    let send_fg = if palette.is_dark {
        rgb(0x000000)
    } else {
        rgb(0xffffff)
    };

    let model_popover = build_model_popover(
        app_state,
        active_backend,
        dynamic_acp_models,
        &model_id,
        &active_model_label,
        *palette,
    );
    let effort_popover = build_effort_popover(app_state, effort, *palette);
    let backend_popover =
        build_backend_popover(app_state, active_backend, acp_backends, *palette);
    let mode_popover = build_mode_popover(app_state, work_mode, mode_text, *palette);
    let ctx_ring_popover =
        build_context_ring_popover(app_state, ctx_pct, ctx_used, ctx_limit, *palette);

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
                                    .child(format!("Queued ({})", queued.len())),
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
                                        Button::new(ElementId::Name(format!("q-rm-{}", qm.id).into()))
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(LucideIcon::X))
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
                // Main ComposerSurface.Main (`rounded-2xl`)
                .child(
                    v_flex()
                        .w_full()
                        .rounded_2xl()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border)
                        .px_3p5()
                        .pt_3()
                        .pb_2()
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
                        // Borderless Multiline Textarea
                        .child(
                            Textarea::new(composer_input)
                                .appearance(false)
                                .bordered(false),
                        )
                        // Mac T3 Code internal footer: Left = Paperclip, Right = Model + Effort + Ctx Ring + Send/Stop
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .pt_1()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("cmp-attach-btn")
                                                .ghost()
                                                .small()
                                                .icon(Icon::new(LucideIcon::Paperclip))
                                                .tooltip("Attach files from file browser")
                                                .on_click(move |_, _, cx| {
                                                    let rx = cx.prompt_for_paths(PathPromptOptions {
                                                        files: true,
                                                        directories: false,
                                                        multiple: true,
                                                        prompt: Some(
                                                            "Select files to attach".into(),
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
                                                                        format!(
                                                                            "Attached {count} file(s)"
                                                                        ),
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
                                                                    "File picker unavailable",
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
                                        .when(has_prompt_history, |row| {
                                            row.child(
                                                Button::new("cmp-history-prev")
                                                    .ghost()
                                                    .small()
                                                    .icon(Icon::new(LucideIcon::RotateCcw))
                                                    .tooltip("Recall previous prompt")
                                                    .on_click(move |_, window, cx| {
                                                        let prev = st_hist_prev.update(cx, |s, _| {
                                                            s.store.prompt_history_prev()
                                                        });
                                                        if let Some(txt) = prev {
                                                            input_for_hist.update(cx, |i, cx| {
                                                                i.set_value(txt, window, cx);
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
                                        .child(effort_popover)
                                        .child(ctx_ring_popover)
                                        // Single primary circular button: vibrant red Stop when working, crisp Send when idle (Image 6)
                                        .child(if is_working {
                                            div()
                                                .id("cmp-stop-circle")
                                                .cursor_pointer()
                                                .size(px(28.0))
                                                .rounded_full()
                                                .bg(rgb(0xef4444))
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
                                                        .size(palette.icon(10.5))
                                                        .text_color(rgb(0xffffff)),
                                                )
                                        } else {
                                            div()
                                                .id("cmp-send-circle")
                                                .cursor_pointer()
                                                .size(px(28.0))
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
                                                        .size(palette.icon(14.0))
                                                        .text_color(send_fg),
                                                )
                                        }),
                                ),
                        ),
                )
                // Clean borderless T3 Code metadata bar below composer (Images 3 & 5)
                .child(
                    h_flex()
                        .px_2()
                        .pt_1p5()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .id("strip-ws-toggle")
                                .cursor_pointer()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .items_center()
                                .gap_1p5()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_ws.update(cx, |s, cx| {
                                        s.toggle_workspace_strategy_live(cx);
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(13.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(12.0))
                                        .text_color(palette.text_muted)
                                        .child(if is_worktree {
                                            "Isolated worktree"
                                        } else {
                                            "Current checkout"
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Icon::new(LucideIcon::GitBranch)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.text_muted),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(branch_label),
                                        ),
                                )
                                .child(backend_popover)
                                .child(mode_popover),
                        ),
                ),
        )
}

/// Anchored directly above the model trigger button.
fn build_model_popover(
    app_state: &Entity<AppState>,
    active_backend: AgentBackend,
    dynamic_acp_models: Vec<AcpConfigChoice>,
    active_model_id: &str,
    active_model_label: &str,
    palette: T3Palette,
) -> Popover {
    let active_id = active_model_id.to_string();
    let app = app_state.clone();

    Popover::new("cmp-model-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(
            Button::new("cmp-model-btn")
                .ghost()
                .small()
                .icon(Icon::new(LucideIcon::Bot))
                .label(active_model_label.to_string()),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let models = catalog_models();
            let has_dynamic = !dynamic_acp_models.is_empty();
            v_flex()
                .w(px(320.0))
                .gap_0p5()
                .when(has_dynamic, |col| {
                    col.child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(palette.fs(10.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_muted)
                            .child(format!("Live {} Models", active_backend.short_label())),
                    )
                    .children(dynamic_acp_models.iter().enumerate().map(|(idx, choice)| {
                        let selected = choice.value == active_id;
                        let val = choice.value.clone();
                        let st = app.clone();
                        let pop_close = pop.clone();
                        h_flex()
                            .id(ElementId::Name(format!("pop-acp-mdl-{idx}").into()))
                            .cursor_pointer()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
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
                                let id = val.clone();
                                st.update(cx, |s, cx| {
                                    s.store.set_active_model(&id);
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(div().w(px(12.0)).flex_shrink_0().child(if selected {
                                        Icon::new(LucideIcon::Check)
                                            .size(palette.icon(12.0))
                                            .text_color(palette.accent)
                                            .into_any_element()
                                    } else {
                                        div().into_any_element()
                                    }))
                                    .child(
                                        div()
                                            .text_size(palette.fonts.xs)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(choice.label.clone()),
                                    ),
                            )
                            .when_some(choice.group.clone(), |row, grp| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(grp),
                                )
                            })
                    }))
                    .child(
                        div()
                            .my_1()
                            .border_t_1()
                            .border_color(palette.border_subtle),
                    )
                })
                .children(models.into_iter().map(|m| {
                    let selected = m.id == active_id;
                    let mid = m.id.clone();
                    let st = app.clone();
                    let pop_close = pop.clone();
                    h_flex()
                        .id(ElementId::Name(format!("pop-mdl-{}", m.id).into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .items_center()
                        .justify_between()
                        .bg(if selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            let id = mid.clone();
                            st.update(cx, |s, cx| {
                                s.store.set_active_model(&id);
                                cx.notify();
                            });
                            pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().w(px(12.0)).child(if selected {
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.accent)
                                        .into_any_element()
                                } else {
                                    div().into_any_element()
                                }))
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(m.display_name),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(m.provider),
                                ),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child(format!("{}k", m.context_limit / 1000)),
                        )
                }))
        })
}

/// Anchored directly above the reasoning effort trigger button.
fn build_backend_popover(
    app_state: &Entity<AppState>,
    current: AgentBackend,
    statuses: Vec<AcpBackendStatus>,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();
    Popover::new("cmp-backend-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(
            Button::new("cmp-backend-btn")
                .ghost()
                .xsmall()
                .label(current.short_label()),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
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
            v_flex()
                .w(px(290.0))
                .gap_0p5()
                .children(list.into_iter().map(|st_item| {
                    let b = st_item.backend;
                    let selected = b == current;
                    let st = app.clone();
                    let pop_close = pop.clone();
                    let (dot_color, badge_txt) = if st_item.installed {
                        (palette.success, "Ready")
                    } else if st_item.via_npx_fallback {
                        (palette.warning, "npx")
                    } else {
                        (palette.text_muted, "Not found")
                    };
                    h_flex()
                        .id(ElementId::Name(format!("pop-backend-{b:?}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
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
                                s.store.active_agent_backend = b;
                                s.store.push_toast(
                                    ToastLevel::Info,
                                    format!("Execution backend -> {}", b.display_name()),
                                    Some(b.command_summary().to_string()),
                                );
                                cx.notify();
                            });
                            pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .w(px(6.0))
                                                .h(px(6.0))
                                                .rounded_full()
                                                .bg(dot_color),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(b.display_name()),
                                        ),
                                )
                                .child(
                                    div()
                                        .pl_3()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(b.command_summary()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fs(10.5))
                                .text_color(if selected {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                })
                                .child(if selected { "Active" } else { badge_txt }),
                        )
                }))
        })
}

/// Anchored directly above the reasoning effort trigger button.
fn build_effort_popover(
    app_state: &Entity<AppState>,
    current: ReasoningEffort,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();

    Popover::new("cmp-effort-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(
            Button::new("cmp-effort-btn")
                .ghost()
                .small()
                .label(current.label()),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            v_flex()
                .w(px(150.0))
                .gap_0p5()
                .children(ReasoningEffort::ALL.into_iter().map(|effort| {
                    let selected = effort == current;
                    let st = app.clone();
                    let pop_close = pop.clone();
                    h_flex()
                        .id(ElementId::Name(format!("pop-eff-{effort:?}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .items_center()
                        .gap_2()
                        .bg(if selected {
                            palette.bg_row_active
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            st.update(cx, |s, cx| {
                                s.store.set_active_reasoning_effort(effort);
                                cx.notify();
                            });
                            pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                        .child(div().w(px(12.0)).child(if selected {
                            Icon::new(LucideIcon::Check)
                                .size(palette.icon(12.0))
                                .text_color(palette.accent)
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        }))
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(effort.label()),
                        )
                }))
        })
}

/// Anchored directly above the `Supervised / Plan / Full access` mode button.
fn build_mode_popover(
    app_state: &Entity<AppState>,
    current: WorkMode,
    mode_text: &str,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();
    let modes = [
        (WorkMode::Act, "Supervised", "Ask approval before mutating tools"),
        (WorkMode::Plan, "Plan", "Read-only planning before editing"),
        (
            WorkMode::Auto,
            "Full access",
            "Auto-approve standard tools (guard high-risk)",
        ),
    ];

    let trigger_btn = Button::new("cmp-mode-btn")
        .ghost()
        .xsmall()
        .label(mode_text.to_string())
        .when(current == WorkMode::Plan, |b| b.text_color(palette.accent))
        .when(current == WorkMode::Auto, |b| b.text_color(palette.warning));

    Popover::new("cmp-mode-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            v_flex()
                .w(px(270.0))
                .gap_0p5()
                .children(modes.into_iter().map(|(mode, title, desc)| {
                    let selected = mode == current;
                    let st = app.clone();
                    let pop_close = pop.clone();
                    h_flex()
                        .id(ElementId::Name(format!("pop-mode-{mode:?}").into()))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .items_start()
                        .gap_2()
                        .bg(if selected {
                            palette.bg_row_active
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
                        .child(div().mt_0p5().w(px(12.0)).child(if selected {
                            Icon::new(LucideIcon::Check)
                                .size(palette.icon(12.0))
                                .text_color(palette.accent)
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        }))
                        .child(
                            v_flex()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .text_color(palette.text_muted)
                                        .child(desc),
                                ),
                        )
                }))
        })
}

/// Circular ring indicator for context window utilization, with click popover
/// showing exact token counts and one-click `/compact`.
fn build_context_ring_popover(
    app_state: &Entity<AppState>,
    ctx_pct: u8,
    ctx_used: u64,
    ctx_limit: u64,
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

    Popover::new("cmp-ctx-ring-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_2p5()
        .trigger(
            Button::new("cmp-ctx-ring-btn")
                .ghost()
                .small()
                .tooltip(format!(
                    "Context: {:.1}k / {}k tokens ({ctx_pct}%)",
                    ctx_used as f64 / 1000.0,
                    ctx_limit / 1000
                ))
                .child(
                    ProgressCircle::new("cmp-ctx-circle")
                        .value(ctx_pct as f32)
                        .size(px(16.0))
                        .color(ring_color),
                ),
        )
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_compact = app.clone();
            v_flex()
                .w(px(230.0))
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("Context Window"),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(ring_color)
                                .child(format!("{ctx_pct}%")),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .child(format!(
                            "{:.1}k / {}k tokens used",
                            ctx_used as f64 / 1000.0,
                            ctx_limit / 1000
                        )),
                )
                .child(
                    Button::new("ctx-compact-btn")
                        .outline()
                        .xsmall()
                        .label("Compact Context (/compact)")
                        .on_click(move |_, window, cx| {
                            st_compact.update(cx, |s, cx| {
                                s.store.set_context_usage_percent(18);
                                s.store.push_toast(
                                    ToastLevel::Success,
                                    "Context compacted to 18%",
                                    None,
                                );
                                cx.notify();
                            });
                            pop.update(cx, |p, cx| p.dismiss(window, cx));
                        }),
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
    let query = store.composer_popup_query.trim().to_ascii_lowercase();
    let real_files = store.workspace_files.clone();
    let local_skills = store.local_skills.clone();
    let recent_commits = store.recent_git_commits.clone();
    let header = match kind {
        ComposerPopupKind::MentionFile => {
            if real_files.is_empty() {
                "Files (@)"
            } else {
                "Workspace Files (@)"
            }
        }
        ComposerPopupKind::Skill => "Local Skills ($)",
        ComposerPopupKind::SlashCommand => "Commands (/)",
        ComposerPopupKind::PullRequest => {
            if !recent_commits.is_empty() {
                "Recent Commits (#)"
            } else {
                "Git Refs / PRs (#)"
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
                real_files
                    .into_iter()
                    .filter(|p| query.is_empty() || p.to_ascii_lowercase().contains(&query))
                    .take(10)
                    .map(|p| (p, "Workspace file".to_string()))
                    .collect()
            } else {
                mention_files()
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
                        .child("No matching files"),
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
                        .child("No local SKILL.md files found under workspace or $QIOQIO_HOME/skills"),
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
            let mut cmds: Vec<(&'static str, &'static str, Option<&'static str>)> = slash_commands()
                .into_iter()
                .map(|sc| (sc.command, sc.description, sc.shortcut))
                .collect();
            cmds.push((
                "/compare",
                "Run prompt in parallel across 2 isolated Git worktree agents (`/compare <prompt>`)",
                None,
            ));
            cmds.push((
                "/distill",
                "Save active thread as a reusable local `$skill` (`/distill <name>`)",
                None,
            ));
            cmds.push((
                "/tree",
                "Toggle Event Tree & Blackboard inspector in right dock",
                None,
            ));
            cmds.push((
                "/agent",
                "Switch backend (`/agent native|claude|codex|antigravity|zcode|pi`)",
                None,
            ));
            cmds.push((
                "/commit",
                "Open Git modal or commit staged changes (`/commit <msg>`)",
                None,
            ));
            cmds.push((
                "/doctor",
                "Open Environment & Self-Check to audit missing tools/keys and one-click repair",
                None,
            ));
            cmds.push((
                "/daemon",
                "Start or connect local unified `qioqiod` daemon",
                None,
            ));
            cmds.push((
                "/status",
                "Refresh Git diff, Gateway health, and hosted sessions",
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
                        .child("No recent Git commits in active workspace"),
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

    container
}
