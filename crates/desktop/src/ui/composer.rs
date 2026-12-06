use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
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
    ContextChipKind, ReasoningEffort, ToastLevel, WorkMode, catalog_models, mention_files,
    sample_prs, slash_commands,
};
use crate::i18n::{Locale, UiText, t};
use crate::infra::config::DesktopConfig;
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::{AcpConfigChoice, AppState, ComposerPopupKind, PrimaryMode, ResourcesTab};
use crate::theme::T3Palette;
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};

const CHAT_MAX_WIDTH: f32 = 736.0;

/// Unified ChatComposer:
/// - `rounded-2xl` raised card (`max-w-[736px]`)
/// - Inside bottom-left: `+` file attach button + Codex-style Permission Mode switcher (`Supervised / Plan / Full access`) + history recall
/// - Inside bottom-right: unified `[BrandIcon] Model · Effort ⌄` picker + circular `ProgressCircle` ctx ring
///   + single circular action button (red `■` Stop while working, `↑` Send when idle)
/// - Below card: clean borderless metadata bar (`Current checkout / Worktree` on left,
///   `⎇ branch` + clean LobeHub-branded Agent selector on right)
pub fn render_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    model_search_input: &Entity<InputState>,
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
        model_search_input,
        active_backend,
        dynamic_acp_models,
        live_catalog,
        &model_id,
        &active_model_label,
        effort,
        *palette,
    );
    let backend_popover =
        build_backend_popover(app_state, active_backend, acp_backends, *palette);
    let mode_popover = build_mode_popover(app_state, work_mode, mode_text, *palette, locale, cx);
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
                                            Button::new("cmp-attach-btn")
                                                .ghost()
                                                .small()
                                                .rounded(px(999.0))
                                                .icon(Icon::new(LucideIcon::Plus))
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
                                        .child(mode_popover)
                                        .when(has_prompt_history, |row| {
                                            row.child(
                                                Button::new("cmp-history-prev")
                                                    .ghost()
                                                    .small()
                                                    .rounded(px(999.0))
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
                                        .child(ctx_ring_popover)
                                        // Single primary circular button: vibrant red Stop when working, crisp Send when idle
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
                                                .test_support()
                                                .into_any_element()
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
                                                .test_support()
                                                .into_any_element()
                                        }),
                                ),
                        ),
                )
                // Clean borderless metadata bar below composer: Left = Workspace mode, Right = Branch + Agent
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
                                .child(backend_popover),
                        ),
                ),
        )
}

#[derive(Clone)]
struct PickerModelRow {
    id: String,
    label: String,
    subtitle: String,
    provider_key: &'static str,
    brand: BrandIcon,
    is_live_acp: bool,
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

/// Redesigned unified Model + Reasoning Picker synthesizing provider rail, live search,
/// rich model metadata (ACP live + Gateway catalog + built-in), reasoning effort, and M6 routing.
#[allow(clippy::too_many_arguments)]
fn build_model_popover(
    app_state: &Entity<AppState>,
    model_search_input: &Entity<InputState>,
    active_backend: AgentBackend,
    dynamic_acp_models: Vec<AcpConfigChoice>,
    live_catalog: Vec<qioqio_contract::api::Model>,
    active_model_id: &str,
    active_model_label: &str,
    current_effort: ReasoningEffort,
    palette: T3Palette,
) -> Popover {
    let active_id = active_model_id.to_string();
    let app = app_state.clone();
    let search_in = model_search_input.clone();
    let trigger_brand = if active_backend != AgentBackend::Native {
        let model_brand = BrandIcon::for_provider_or_model(active_model_id);
        if model_brand == BrandIcon::QioQio {
            BrandIcon::for_agent_backend(active_backend)
        } else {
            model_brand
        }
    } else {
        BrandIcon::for_provider_or_model(active_model_id)
    };
    let trigger_label = active_model_label.to_string();
    let trigger_effort = current_effort.label();

    let st_trigger_probe = app_state.clone();
    let trigger_btn = Button::new("cmp-model-btn")
        .ghost()
        .small()
        .rounded(px(999.0))
        .on_click(move |_, _, cx| {
            st_trigger_probe.update(cx, |s, cx| {
                let b = s.store.active_agent_backend;
                if b != AgentBackend::Native {
                    s.probe_acp_models_for_backend(b, false, cx);
                }
            });
        })
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(render_brand_icon(trigger_brand, palette.icon(14.5), &palette))
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(trigger_label),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_muted)
                        .child(trigger_effort),
                )
                .child(
                    Icon::new(LucideIcon::ChevronDown)
                        .size(palette.icon(12.0))
                        .text_color(palette.text_muted),
                ),
        );

    Popover::new("cmp-model-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_0()
        .overflow_hidden()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let store_snap = &app.read(cx).store;
            let locale = store_snap.active_locale();
            let live_backend = store_snap.active_agent_backend;
            let is_acp = live_backend != AgentBackend::Native;
            let live_acp_models = if is_acp {
                store_snap.dynamic_acp_models_for_active_backend()
            } else {
                dynamic_acp_models.clone()
            };
            let is_probing_acp = is_acp && store_snap.acp_probe_in_flight.contains(&live_backend);
            let acp_probe_err = if is_acp {
                store_snap.acp_probe_errors.get(&live_backend).cloned()
            } else {
                None
            };
            let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
            let selected_provider = if is_acp {
                None
            } else {
                store_snap.model_picker_provider.clone()
            };
            let cur_model_id = store_snap
                .active_thread()
                .map(|t| t.model_id.clone())
                .unwrap_or_else(|| active_id.clone());
            let cur_model_short = if is_acp {
                live_acp_models
                    .iter()
                    .find(|c| c.value == cur_model_id)
                    .map(|c| c.label.clone())
                    .unwrap_or_else(|| cur_model_id.clone())
            } else {
                live_catalog
                    .iter()
                    .find(|m| m.id == cur_model_id)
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
                            .find(|m| m.id == cur_model_id)
                            .map(|m| m.short_badge)
                    })
                    .unwrap_or_else(|| cur_model_id.clone())
            };
            let cur_effort = store_snap
                .active_thread()
                .map(|t| t.reasoning_effort)
                .unwrap_or(current_effort);
            let cur_adaptive = store_snap.config.adaptive_plugin_routing;

            // Assemble deduplicated list:
            // - ACP mode: STRICTLY live models advertised by the active ACP adapter's `session/new`
            //   (never mix static built-in catalog or unrelated Gateway providers).
            // - Native (`QioQio`) mode: Gateway catalog + active subscriptions/providers + built-in fallback.
            let mut seen = std::collections::HashSet::new();
            let mut rows: Vec<PickerModelRow> = Vec::new();

            if is_acp {
                for choice in &live_acp_models {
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
                        let subtitle = match (
                            choice.group.as_deref().filter(|s| !s.trim().is_empty()),
                            choice.description.as_deref().filter(|s| !s.trim().is_empty()),
                        ) {
                            (Some(grp), Some(desc)) => {
                                format!("{grp} · {} · {desc}", choice.value)
                            }
                            (Some(grp), None) => format!("{grp} · {}", choice.value),
                            (None, Some(desc)) => format!("{} · {desc}", choice.value),
                            (None, None) => {
                                format!("{} ACP · {}", live_backend.short_label(), choice.value)
                            }
                        };
                        rows.push(PickerModelRow {
                            id: choice.value.clone(),
                            label: choice.label.clone(),
                            subtitle,
                            provider_key: provider_filter_key(brand),
                            brand,
                            is_live_acp: true,
                        });
                    }
                }
            } else {
                for m in &live_catalog {
                    if seen.insert(m.id.clone()) {
                        let prov_str = if m.providers.is_empty() {
                            "Gateway".to_owned()
                        } else {
                            m.providers.join(", ")
                        };
                        let brand =
                            BrandIcon::for_provider_or_model(&format!("{} {}", m.id, prov_str));
                        let label = if m.label.trim().is_empty() {
                            m.id.clone()
                        } else {
                            m.label.clone()
                        };
                        let subtitle = if m.context.trim().is_empty() {
                            format!("{prov_str} · {}", m.id)
                        } else {
                            format!("{prov_str} · {} · {}", m.id, m.context.trim())
                        };
                        rows.push(PickerModelRow {
                            id: m.id.clone(),
                            label,
                            subtitle,
                            provider_key: provider_filter_key(brand),
                            brand,
                            is_live_acp: false,
                        });
                    }
                }

                // Also surface live models from connected OAuth subscriptions & discovered providers
                for sub in &store_snap.live_subscriptions {
                    if !sub.enabled || !sub.token_stored {
                        continue;
                    }
                    let sub_models = sub.available_models.iter().cloned().chain(
                        sub.discovered_models
                            .iter()
                            .filter(|m| m.available)
                            .map(|m| m.id.clone()),
                    );
                    for mid in sub_models {
                        if seen.insert(mid.clone()) {
                            let brand = BrandIcon::for_provider_or_model(&format!(
                                "{mid} {}",
                                sub.adapter_id
                            ));
                            rows.push(PickerModelRow {
                                id: mid.clone(),
                                label: mid.clone(),
                                subtitle: format!("{} (OAuth) · {mid}", sub.label),
                                provider_key: provider_filter_key(brand),
                                brand,
                                is_live_acp: false,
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
                                rows.push(PickerModelRow {
                                    id: mid.clone(),
                                    label: mid.clone(),
                                    subtitle: format!("{} · {mid}", prov.display_name()),
                                    provider_key: provider_filter_key(brand),
                                    brand,
                                    is_live_acp: false,
                                });
                            }
                        }
                    }
                }

                for m in catalog_models() {
                    if seen.insert(m.id.clone()) {
                        let brand =
                            BrandIcon::for_provider_or_model(&format!("{} {}", m.id, m.provider));
                        let ctx_label = if m.context_limit >= 1_000_000 {
                            format!("{}M", m.context_limit / 1_000_000)
                        } else {
                            format!("{}k", m.context_limit / 1_000)
                        };
                        rows.push(PickerModelRow {
                            id: m.id.clone(),
                            label: m.display_name,
                            subtitle: format!("{} · {} · {}", m.provider, m.id, ctx_label),
                            provider_key: provider_filter_key(brand),
                            brand,
                            is_live_acp: false,
                        });
                    }
                }
            }

            let filtered: Vec<PickerModelRow> = rows
                .into_iter()
                .filter(|r| {
                    let prov_ok = match selected_provider.as_deref() {
                        None => true,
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
            let catalog_rows: Vec<PickerModelRow> = filtered
                .iter()
                .filter(|r| !r.is_live_acp)
                .cloned()
                .collect();
            let total_shown = filtered.len();

            let rail_providers: &[(&str, &str, BrandIcon)] = &[
                ("claude", "Anthropic / Claude", BrandIcon::Claude),
                ("openai", "OpenAI / Codex", BrandIcon::OpenAi),
                ("zhipu", "Zhipu GLM", BrandIcon::Zhipu),
                ("deepseek", "DeepSeek", BrandIcon::DeepSeek),
                ("gemini", "Google Gemini", BrandIcon::Gemini),
                ("openrouter", "OpenRouter", BrandIcon::OpenRouter),
            ];

            let st_all = app.clone();
            let st_clear = app.clone();
            let search_clear = search_in.clone();
            let st_settings = app.clone();
            let pop_settings = pop.clone();
            let pop_done = pop.clone();
            let st_std = app.clone();
            let st_adapt = app.clone();
            let st_acp_refresh = app.clone();
            let st_acp_retry = app.clone();

            let render_model_row =
                |idx: usize, prefix: &'static str, row: PickerModelRow| {
                    let selected = row.id == cur_model_id;
                    let mid = row.id.clone();
                    let st = app.clone();
                    h_flex()
                        .id(ElementId::Name(format!("{prefix}-{idx}").into()))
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
                        .on_click(move |_, _, cx| {
                            let id = mid.clone();
                            st.update(cx, |s, cx| {
                                s.store.set_active_model(&id);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .flex_1()
                                .min_w_0()
                                .child(render_brand_icon(row.brand, palette.icon(16.0), &palette))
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
                                                .child(row.label),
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
                        .when(selected, |r| {
                            r.child(
                                Icon::new(LucideIcon::Check)
                                    .size(palette.icon(13.5))
                                    .text_color(palette.accent),
                            )
                        })
                        .test_support()
                };

            h_flex()
                .w(px(if is_acp { 576.0 } else { 612.0 }))
                .h(px(364.0))
                .items_stretch()
                .overflow_hidden()
                // Column 1: Compact Provider Brand Rail (Native Gateway mode only; ACP mode lists ONLY that adapter's live models)
                .when(!is_acp, |outer| {
                    outer.child(
                    v_flex()
                        .w(px(46.0))
                        .flex_shrink_0()
                        .py_2()
                        .gap_1()
                        .items_center()
                        .border_r_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface_elevated)
                        .child(
                            h_flex()
                                .id("mdl-rail-all")
                                .cursor_pointer()
                                .size(px(32.0))
                                .rounded_lg()
                                .items_center()
                                .justify_center()
                                .bg(if selected_provider.is_none() {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .tooltip(|window, cx| Tooltip::new("All providers").build(window, cx))
                                .on_click(move |_, _, cx| {
                                    st_all.update(cx, |s, cx| {
                                        s.store.model_picker_provider = None;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Star)
                                        .size(palette.icon(15.0))
                                        .text_color(if selected_provider.is_none() {
                                            palette.accent
                                        } else {
                                            palette.text_muted
                                        }),
                                )
                                .test_support(),
                        )
                        .children(rail_providers.iter().map(|(key, tip, brand)| {
                            let is_active = selected_provider.as_deref() == Some(*key);
                            let st_p = app.clone();
                            let k = (*key).to_string();
                            h_flex()
                                .id(ElementId::Name(format!("mdl-rail-{key}").into()))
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
                                .tooltip({
                                    let tip_str = *tip;
                                    move |window, cx| Tooltip::new(tip_str).build(window, cx)
                                })
                                .on_click(move |_, _, cx| {
                                    let next = k.clone();
                                    st_p.update(cx, |s, cx| {
                                        if s.store.model_picker_provider.as_deref() == Some(next.as_str()) {
                                            s.store.model_picker_provider = None;
                                        } else {
                                            s.store.model_picker_provider = Some(next);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(render_brand_icon(*brand, palette.icon(16.0), &palette))
                                .test_support()
                        })),
                    )
                })
                // Column 2: Searchable Model Catalog
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .border_r_1()
                        .border_color(palette.border_subtle)
                        // Search box
                        .child(
                            h_flex()
                                .px_2p5()
                                .py_1p5()
                                .gap_1p5()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border_subtle)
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
                        // Scrollable model list
                        .child(
                            v_flex()
                                .id("mdl-picker-list-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scrollbar()
                                .p_1p5()
                                .gap_0p5()
                                .when(is_acp, |col| {
                                    col.child(
                                        h_flex()
                                            .px_2p5()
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
                                                            } else if acp_probe_err.is_some() {
                                                                palette.danger
                                                            } else {
                                                                palette.success
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(10.5))
                                                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                            .text_color(palette.text_muted)
                                                            .truncate()
                                                            .child(if locale == Locale::ZhCn {
                                                                format!(
                                                                    "{} ACP 实时模型",
                                                                    live_backend.short_label()
                                                                )
                                                            } else {
                                                                format!(
                                                                    "Live {} ACP Models",
                                                                    live_backend.short_label()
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
                                                    .hover(|s| s.bg(palette.bg_row_hover))
                                                    .on_click(move |_, _, cx| {
                                                        st_acp_refresh.update(cx, |s, cx| {
                                                            s.probe_acp_models_for_backend(
                                                                live_backend,
                                                                true,
                                                                cx,
                                                            );
                                                        });
                                                    })
                                                    .child(
                                                        Icon::new(LucideIcon::RefreshCw)
                                                            .size(palette.icon(11.0))
                                                            .text_color(palette.text_muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fs(10.5))
                                                            .text_color(palette.text_muted)
                                                            .child(if is_probing_acp {
                                                                if locale == Locale::ZhCn {
                                                                    "查询中…"
                                                                } else {
                                                                    "Probing…"
                                                                }
                                                            } else if locale == Locale::ZhCn {
                                                                "刷新"
                                                            } else {
                                                                "Refresh"
                                                            }),
                                                    )
                                                    .test_support(),
                                            ),
                                    )
                                    .children(live_rows.into_iter().enumerate().map(|(i, r)| {
                                        render_model_row(i, "pop-acp-mdl", r)
                                    }))
                                })
                                .when(!is_acp, |col| {
                                    col.children(catalog_rows.into_iter().enumerate().map(|(i, r)| {
                                        render_model_row(i, "pop-cat-mdl", r)
                                    }))
                                })
                                .when(total_shown == 0, |col| {
                                    col.child(
                                        v_flex()
                                            .px_3()
                                            .py_6()
                                            .gap_2()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_center()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(if acp_probe_err.is_some() {
                                                        palette.danger
                                                    } else {
                                                        palette.text_muted
                                                    })
                                                    .child(if is_probing_acp {
                                                        if locale == Locale::ZhCn {
                                                            format!(
                                                                "正在从 {} ACP 实时获取模型列表…",
                                                                live_backend.short_label()
                                                            )
                                                        } else {
                                                            format!(
                                                                "Probing live models from {} ACP…",
                                                                live_backend.short_label()
                                                            )
                                                        }
                                                    } else if let Some(ref err) = acp_probe_err {
                                                        err.clone()
                                                    } else if is_acp && query.is_empty() {
                                                        if locale == Locale::ZhCn {
                                                            format!(
                                                                "{} ACP 尚未返回可选模型（点击上方「刷新」重试）",
                                                                live_backend.short_label()
                                                            )
                                                        } else {
                                                            format!(
                                                                "No selectable models reported by {} ACP yet (click Refresh)",
                                                                live_backend.short_label()
                                                            )
                                                        }
                                                    } else if locale == Locale::ZhCn {
                                                        "没有匹配的模型".to_owned()
                                                    } else {
                                                        "No models match your filter".to_owned()
                                                    }),
                                            )
                                            .when(is_acp && !is_probing_acp && query.is_empty(), |box_el| {
                                                box_el.child(
                                                    Button::new("mdl-acp-empty-retry")
                                                        .outline()
                                                        .xsmall()
                                                        .icon(Icon::new(LucideIcon::RefreshCw))
                                                        .label(if locale == Locale::ZhCn {
                                                            "重新获取 ACP 模型"
                                                        } else {
                                                            "Fetch Live ACP Models"
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            st_acp_retry.update(cx, |s, cx| {
                                                                s.probe_acp_models_for_backend(
                                                                    live_backend,
                                                                    true,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                )
                                            }),
                                    )
                                }),
                        )
                        // Footer with provider settings link
                        .child(
                            h_flex()
                                .px_3()
                                .py_1p5()
                                .items_center()
                                .justify_between()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(format!("{total_shown} models")),
                                )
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
                                                s.store.primary_mode = PrimaryMode::Resources;
                                                s.store.resources_tab = ResourcesTab::Providers;
                                                cx.notify();
                                            });
                                            pop_settings.update(cx, |p, cx| p.dismiss(window, cx));
                                        })
                                        .child(
                                            div()
                                                .text_size(palette.fs(11.5))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("Provider settings"),
                                        )
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(11.5))
                                                .text_color(palette.text_muted),
                                        ),
                                ),
                        ),
                )
                // Column 3: Reasoning Effort, M6 Routing & Done footer
                .child(
                    v_flex()
                        .w(px(196.0))
                        .flex_shrink_0()
                        .h_full()
                        .child(
                            h_flex()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_muted)
                                        .child("Reasoning"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_right()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(cur_model_short),
                                ),
                        )
                        .child(
                            v_flex()
                                .p_1p5()
                                .gap_0p5()
                                .children(ReasoningEffort::ALL.into_iter().map(|eff| {
                                    let selected = eff == cur_effort;
                                    let is_default = eff == ReasoningEffort::High;
                                    let st = app.clone();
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
                                        .on_click(move |_, _, cx| {
                                            st.update(cx, |s, cx| {
                                                s.store.set_active_reasoning_effort(eff);
                                                cx.notify();
                                            });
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
                                                .child(eff.label()),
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
                                                .child("Default")
                                                .into_any_element()
                                        } else {
                                            div().into_any_element()
                                        })
                                        .test_support()
                                })),
                        )
                        // Bottom M6 Routing Segmented Toggle (Standard / Adaptive)
                        .child(
                            v_flex()
                                .mt_auto()
                                .p_2p5()
                                .gap_1p5()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .px_0p5()
                                        .text_size(palette.fs(10.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child("Routing"),
                                )
                                .child(
                                    h_flex()
                                        .p(px(2.5))
                                        .rounded_lg()
                                        .bg(palette.bg_surface_elevated)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .gap(px(2.5))
                                        .child(
                                            h_flex()
                                                .id("mdl-route-standard")
                                                .flex_1()
                                                .cursor_pointer()
                                                .px_2()
                                                .py_1()
                                                .rounded_md()
                                                .items_center()
                                                .justify_center()
                                                .bg(if !cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| {
                                                    if !cur_adaptive {
                                                        s
                                                    } else {
                                                        s.bg(palette.bg_row_hover)
                                                    }
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_std.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(false);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.5))
                                                        .font_weight(if !cur_adaptive {
                                                            gpui_kit::FontWeight::MEDIUM
                                                        } else {
                                                            gpui_kit::FontWeight::NORMAL
                                                        })
                                                        .text_color(if !cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child("Standard"),
                                                )
                                                .test_support(),
                                        )
                                        .child(
                                            h_flex()
                                                .id("mdl-route-adaptive")
                                                .flex_1()
                                                .cursor_pointer()
                                                .px_2()
                                                .py_1()
                                                .gap_1()
                                                .rounded_md()
                                                .items_center()
                                                .justify_center()
                                                .bg(if cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .hover(|s| {
                                                    if cur_adaptive {
                                                        s
                                                    } else {
                                                        s.bg(palette.bg_row_hover)
                                                    }
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_adapt.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(true);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::Zap)
                                                        .size(palette.icon(11.0))
                                                        .text_color(if cur_adaptive {
                                                            palette.accent
                                                        } else {
                                                            palette.text_muted
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.5))
                                                        .font_weight(if cur_adaptive {
                                                            gpui_kit::FontWeight::MEDIUM
                                                        } else {
                                                            gpui_kit::FontWeight::NORMAL
                                                        })
                                                        .text_color(if cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child("Adaptive"),
                                                )
                                                .test_support(),
                                        ),
                                ),
                        )
                        // Footer strip aligned with center column: explicit Done button
                        .child(
                            h_flex()
                                .px_3()
                                .py_1p5()
                                .items_center()
                                .justify_end()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    Button::new("mdl-picker-done")
                                        .outline()
                                        .xsmall()
                                        .label("Done")
                                        .on_click(move |_, window, cx| {
                                            pop_done.update(cx, |p, cx| p.dismiss(window, cx));
                                        }),
                                ),
                        ),
                )
        })
}

/// Clean LobeHub-branded Agent selector: shows ONLY the brand icon + clean agent name
/// (e.g. `Antigravity`, `Claude Code`, `Codex`, `ZCode`, `Pi`, `QioQio`), with no command subtitle.
fn build_backend_popover(
    app_state: &Entity<AppState>,
    current: AgentBackend,
    statuses: Vec<AcpBackendStatus>,
    palette: T3Palette,
) -> Popover {
    let app = app_state.clone();
    let current_brand = BrandIcon::for_agent_backend(current);

    let trigger_btn = Button::new("cmp-backend-btn")
        .ghost()
        .xsmall()
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(render_brand_icon(current_brand, palette.icon(13.0), &palette))
                .child(
                    div()
                        .text_size(palette.fs(12.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(current.short_label()),
                ),
        );

    Popover::new("cmp-backend-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_1()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let has_messages = app.read(cx).store.active_thread_has_messages();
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
                .w(px(224.0))
                .gap_0p5()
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
                    let brand = BrandIcon::for_agent_backend(b);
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
                                .min_w_0()
                                .child(render_brand_icon(brand, palette.icon(15.0), &palette))
                                .child(
                                    div()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(b.display_name()),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(dot_color),
                                )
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
                            .pb_0p5()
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
                                    .child("Switch starts a new compacted session"),
                            ),
                    )
                })
        })
}

/// Codex-inspired Permission Switcher placed on the left of the Composer action row
/// right beside the `+` button.
fn build_mode_popover(
    app_state: &Entity<AppState>,
    current: WorkMode,
    mode_text: &str,
    palette: T3Palette,
    locale: Locale,
    cx: &App,
) -> Popover {
    let app = app_state.clone();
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
    let full_access_hover: gpui_kit::Hsla = if palette.is_dark {
        gpui_kit::rgba(0x9a4b1e48).into()
    } else {
        gpui_kit::rgba(0x9a4b1e22).into()
    };

    let (trigger_icon, trigger_fg, btn_variant) = match current {
        WorkMode::Act => (
            LucideIcon::Hand,
            palette.text_secondary,
            ButtonCustomVariant::new(cx)
                .color(palette.text_muted)
                .foreground(palette.text_secondary)
                .hover(palette.bg_row_hover)
                .active(palette.bg_row_active),
        ),
        WorkMode::Plan => (
            LucideIcon::Eye,
            palette.accent,
            ButtonCustomVariant::new(cx)
                .color(palette.accent)
                .foreground(palette.accent)
                .hover(palette.bg_row_active)
                .active(palette.bg_row_active),
        ),
        WorkMode::Auto => (
            LucideIcon::ShieldAlert,
            full_access_fg,
            ButtonCustomVariant::new(cx)
                .color(full_access_fg)
                .foreground(full_access_fg)
                .hover(full_access_hover)
                .active(full_access_hover),
        ),
    };

    let trigger_btn = Button::new("cmp-mode-btn")
        .custom(btn_variant)
        .small()
        .rounded(px(999.0))
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(trigger_icon)
                        .size(palette.icon(13.5))
                        .text_color(trigger_fg),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(trigger_fg)
                        .child(mode_text.to_string()),
                ),
        );

    Popover::new("cmp-mode-popover")
        .anchor(Anchor::BottomLeft)
        .offset(px(6.0))
        .p_1p5()
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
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
                .rounded(px(999.0))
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
