use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::DialogEntrance;

use crate::ui::thread_confirmation::{ThreadAction, request_thread_action};
use super::super::*;

fn runtime_phase_label(phase: qioqio_contract::api::RuntimePhase, locale: Locale) -> &'static str {
    use qioqio_contract::api::RuntimePhase;
    match phase {
        RuntimePhase::Stopped => tr(locale, "Stopped", "已停止"),
        RuntimePhase::ServicesOnly => tr(locale, "Services only", "仅后台服务"),
        RuntimePhase::Applied => tr(locale, "Applied", "已应用"),
        RuntimePhase::Active => tr(locale, "Active", "运行中"),
        RuntimePhase::Stopping => tr(locale, "Stopping", "正在停止"),
        RuntimePhase::Restored => tr(locale, "Restored", "已恢复"),
        RuntimePhase::Failed => tr(locale, "Failed", "异常"),
        RuntimePhase::ExternalChange => tr(locale, "External change", "外部已变更"),
    }
}

fn health_state_label(state: qioqio_contract::api::HealthState, locale: Locale) -> &'static str {
    use qioqio_contract::api::HealthState;
    match state {
        HealthState::Ok => tr(locale, "OK", "正常"),
        HealthState::Degraded => tr(locale, "Degraded", "降级"),
        HealthState::Down => tr(locale, "Down", "离线"),
        HealthState::Disabled => tr(locale, "Disabled", "已关闭"),
    }
}

fn workspace_sub_heading(
    title: &str,
    subtitle: Option<&str>,
    palette: &DesktopPalette,
) -> impl IntoElement {
    v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(palette.fonts.sm)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .when_some(subtitle, |this, sub| {
            this.child(
                div()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(sub.to_owned()),
            )
        })
}

pub(super) fn render_settings_git_worktrees_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let pal = *palette;
    let projects_snapshot: Vec<crate::domain::Project> = store.user_projects().cloned().collect();
    let threads_snapshot = store.threads.clone();
    let linked_worktrees: Vec<crate::infra::git::GitWorktreeInfo> = store
        .git_worktrees
        .iter()
        .filter(|wt| !wt.is_main)
        .cloned()
        .collect();
    let effective_wt_root =
        crate::infra::git::shorten_display_path(&cfg.resolve_worktree_root_dir());
    let has_custom_wt_root = cfg.worktree_root_dir.is_some();

    let mut model_choices: Vec<(String, String)> = Vec::new();
    let mut seen_models = std::collections::HashSet::new();
    for row in crate::ui::composer::assemble_model_picker_catalog(store) {
        if seen_models.insert(row.id.clone()) {
            model_choices.push((row.id, row.label));
        }
    }
    if seen_models.insert(cfg.default_model_id.clone()) {
        model_choices.insert(
            0,
            (cfg.default_model_id.clone(), cfg.default_model_id.clone()),
        );
    }
    if model_choices.len() == 1 {
        for fallback in [
            "claude-sonnet-4-5",
            "claude-opus-4-6",
            "gpt-5.3-codex",
            "deepseek-chat",
            "gemini-2.5-pro",
        ] {
            if seen_models.insert(fallback.to_owned()) {
                model_choices.push((fallback.to_owned(), fallback.to_owned()));
            }
        }
    }
    let current_model_label = model_choices
        .iter()
        .find(|(id, _)| id == &cfg.default_model_id)
        .map(|(_, lbl)| lbl.clone())
        .unwrap_or_else(|| cfg.default_model_id.clone());

    let cfg_reset_gen = store.config_reset_gen;
    let wt_prefix_init = cfg.worktree_prefix.clone();
    let wt_prefix_in = window.use_keyed_state(
        ("set-ws-wt-prefix-in", cfg_reset_gen),
        cx,
        |window, cx| {
            let mut s = InputState::new(window, cx).placeholder("qioqio/");
            s.set_value(wt_prefix_init, window, cx);
            s
        },
    );
    let wt_prefix_sub_in = wt_prefix_in.clone();
    let st_wt_prefix_change = app_state.clone();
    let _wt_prefix_sub = window.use_keyed_state(
        ("set-ws-wt-prefix-sub", cfg_reset_gen),
        cx,
        move |window, cx| {
            window.subscribe(
                &wt_prefix_sub_in,
                cx,
                move |_, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                    if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                        st_wt_prefix_change.update(cx, |_, cx| cx.notify());
                    }
                },
            )
        },
    );
    let wt_prefix_val = wt_prefix_in.read(cx).value().trim().to_owned();
    let wt_prefix_dirty = !wt_prefix_val.is_empty() && wt_prefix_val != cfg.worktree_prefix;

    let st_agent = app_state.clone();
    let st_model = app_state.clone();
    let st_effort = app_state.clone();
    let st_mode = app_state.clone();
    let st_prefix = app_state.clone();
    let wt_prefix_save_in = wt_prefix_in.clone();
    let st_adaptive = app_state.clone();
    let st_wt_pick = app_state.clone();
    let st_wt_reset = app_state.clone();

    let effort_idx = crate::domain::ReasoningEffort::ALL
        .iter()
        .position(|e| *e == cfg.default_reasoning_effort)
        .unwrap_or(2);
    let mode_idx = crate::domain::WorkMode::ALL
        .iter()
        .position(|m| *m == cfg.default_work_mode)
        .unwrap_or(0);

    v_flex()
        .gap_5()
        .child(flat_section_heading(
            tr(locale, "Workspace", "工作区"),
            Some(tr(
                locale,
                "Default preferences for newly created threads and isolated Git worktrees. Changes apply to new threads only.",
                "新建对话与隔离 Git Worktree 的默认偏好；修改后立即保存，仅作用于新建对话，不影响现有对话。",
            )),
            palette,
        ))
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                // 1. Default Agent
                .child(
                    h_flex()
                        .id("set-ws-default-agent-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_4()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fs(13.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Default agent", "默认 Agent")),
                        )
                        .child(
                            FloatingPopover::new("set-ws-agent-popover")
                                .placement(Placement::Bottom)
                                .align(Align::End)
                                .offset(px(6.0))
                                .trigger(select_trigger(
                                    "set-ws-default-agent-btn",
                                    None,
                                    cfg.default_agent_backend.display_name(),
                                    px(210.0),
                                    palette,
                                ))
                                .content(move |_, _, cx| {
                                    let pop = cx.entity();
                                    let cur = cfg.default_agent_backend;
                                    crate::ui::motion::animate_popover(
                                        crate::ui::controls::style_floating_bubble(
                                            v_flex()
                                                .w(px(210.0))
                                                .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                                .gap(px(2.0))
                                                .children(AgentBackend::ALL.into_iter().map(
                                                    |backend| {
                                                        let pop_row = pop.clone();
                                                        let st_a = st_agent.clone();
                                                        let active = cur == backend;
                                                        select_menu_row(
                                                            ElementId::Name(
                                                                format!(
                                                                    "set-ws-agent-{}",
                                                                    backend.config_key()
                                                                )
                                                                .into(),
                                                            ),
                                                            None,
                                                            backend.display_name(),
                                                            None,
                                                            active,
                                                            None,
                                                            &pal,
                                                            move |window, cx| {
                                                                st_a.update(cx, |s, cx| {
                                                                    s.store.config.default_agent_backend =
                                                                        backend;
                                                                    s.store.save_config();
                                                                    cx.notify();
                                                                });
                                                                pop_row.update(cx, |p, cx| {
                                                                    p.dismiss(window, cx);
                                                                });
                                                            },
                                                        )
                                                    },
                                                )),
                                            &pal,
                                        ),
                                        "anim-set-ws-agent-popover",
                                    )
                                }),
                        )
                        .test_support(),
                )
                // 2. Default Model
                .child(
                    h_flex()
                        .id("set-ws-default-model-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_4()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fs(13.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Default model", "默认模型")),
                        )
                        .child({
                            let choices_pop = model_choices.clone();
                            let cur_model = cfg.default_model_id.clone();
                            FloatingPopover::new("set-ws-model-popover")
                                .placement(Placement::Bottom)
                                .align(Align::End)
                                .offset(px(6.0))
                                .trigger(select_trigger(
                                    "set-ws-default-model-btn",
                                    None,
                                    current_model_label,
                                    px(240.0),
                                    palette,
                                ))
                                .content(move |_, _, cx| {
                                    let pop = cx.entity();
                                    let cur = cur_model.clone();
                                    crate::ui::motion::animate_popover(
                                        crate::ui::controls::style_floating_bubble(
                                            v_flex()
                                                .id("set-ws-model-scroll")
                                                .w(px(264.0))
                                                .max_h(px(300.0))
                                                .overflow_y_scrollbar()
                                                .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                                                .gap(px(2.0))
                                                .children(choices_pop.iter().enumerate().map(
                                                    |(idx, (mid, mlabel))| {
                                                        let pop_row = pop.clone();
                                                        let st_m = st_model.clone();
                                                        let active = cur == *mid;
                                                        let next_id = mid.clone();
                                                        select_menu_row(
                                                            ElementId::Name(
                                                                format!("set-ws-model-{idx}")
                                                                    .into(),
                                                            ),
                                                            None,
                                                            mlabel.clone(),
                                                            None,
                                                            active,
                                                            None,
                                                            &pal,
                                                            move |window, cx| {
                                                                let id = next_id.clone();
                                                                st_m.update(cx, |s, cx| {
                                                                    s.store.config.default_model_id =
                                                                        id;
                                                                    s.store.save_config();
                                                                    cx.notify();
                                                                });
                                                                pop_row.update(cx, |p, cx| {
                                                                    p.dismiss(window, cx);
                                                                });
                                                            },
                                                        )
                                                    },
                                                )),
                                            &pal,
                                        ),
                                        "anim-set-ws-model-popover",
                                    )
                                })
                        })
                        .test_support(),
                )
                // 3. Default Reasoning Effort
                .child(
                    h_flex()
                        .id("set-ws-default-effort-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_4()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fs(13.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Default reasoning effort",
                                    "默认推理深度",
                                )),
                        )
                        .child(segmented_control(
                            "set-ws-default-effort-seg",
                            crate::domain::ReasoningEffort::ALL
                                .into_iter()
                                .map(|eff| SegmentedOption {
                                    id: ElementId::Name(
                                        format!("set-ws-effort-{}", eff.as_cli_arg()).into(),
                                    ),
                                    label: eff.label_for(locale).into(),
                                    icon: None,
                                })
                                .collect(),
                            effort_idx,
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                if let Some(&next) = crate::domain::ReasoningEffort::ALL.get(idx) {
                                    st_effort.update(cx, |s, cx| {
                                        s.store.config.default_reasoning_effort = next;
                                        s.store.save_config();
                                        cx.notify();
                                    });
                                }
                            },
                        ))
                        .test_support(),
                )
                // 4. Default Work Mode
                .child(
                    h_flex()
                        .id("set-ws-default-mode-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_4()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fs(13.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Default work mode", "默认执行模式")),
                        )
                        .child(segmented_control(
                            "set-ws-default-mode-seg",
                            crate::domain::WorkMode::ALL
                                .into_iter()
                                .enumerate()
                                .map(|(idx, mode)| SegmentedOption {
                                    id: ElementId::Name(format!("set-ws-mode-{idx}").into()),
                                    label: mode.label_for(locale).into(),
                                    icon: None,
                                })
                                .collect(),
                            mode_idx,
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                if let Some(&next) = crate::domain::WorkMode::ALL.get(idx) {
                                    st_mode.update(cx, |s, cx| {
                                        s.store.config.default_work_mode = next;
                                        s.store.save_config();
                                        cx.notify();
                                    });
                                }
                            },
                        ))
                        .test_support(),
                )
                // 5. Worktree Branch Prefix
                .child(
                    h_flex()
                        .id("set-ws-wt-prefix-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_4()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Worktree branch prefix",
                                            "Worktree 分支前缀",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Prefix prepended to auto-created Git worktree branches.",
                                            "创建隔离 Git worktree 时自动生成的分支名前缀。",
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(px(164.0))
                                        .child(with_input_edit_context_menu(
                                            Input::new(&wt_prefix_in).small(),
                                            &wt_prefix_in,
                                            app_state,
                                        )),
                                )
                                .when(wt_prefix_dirty, |row| {
                                    row.child(
                                        action_button(
                                            "set-ws-wt-prefix-save",
                                            tr(locale, "Save", "保存"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let next = wt_prefix_save_in
                                                .read(cx)
                                                .value()
                                                .trim()
                                                .to_owned();
                                            if next.is_empty() {
                                                return;
                                            }
                                            st_prefix.update(cx, |s, cx| {
                                                s.store.config.worktree_prefix = next;
                                                s.store.save_config();
                                                cx.notify();
                                            });
                                        }),
                                    )
                                }),
                        )
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("set-wt-root-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_x_3()
                        .gap_y_2()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .test_support()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Worktree storage directory",
                                            "Worktree 存储目录",
                                        )),
                                )
                                .child(
                                    div()
                                        .id("set-wt-root-path")
                                        .truncate()
                                        .text_size(palette.fs(12.0))
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted)
                                        .child(effective_wt_root)
                                        .test_support(),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .when(has_custom_wt_root, |row| {
                                    row.child(
                                        action_button(
                                            "set-wt-root-reset",
                                            tr(locale, "Reset", "恢复默认"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            st_wt_reset.update(cx, |s, cx| {
                                                s.store.set_worktree_root_dir(None);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    action_button(
                                        "set-wt-root-pick",
                                        tr(locale, "Choose Folder", "选择文件夹"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::FolderOpen))
                                    .on_click(move |_, _, cx| {
                                        let rx = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some(
                                                tr(
                                                    locale,
                                                    "Select root folder for Git worktrees",
                                                    "选择 Git Worktree 根目录",
                                                )
                                                .into(),
                                            ),
                                        });
                                        let weak = st_wt_pick.downgrade();
                                        cx.spawn(async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await
                                                && let Some(dir) = paths.into_iter().next()
                                            {
                                                let dir_str = dir.display().to_string();
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.store.set_worktree_root_dir(Some(dir_str));
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    }),
                                ),
                        ),
                )
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Adaptive plugin loading",
                        "智能精简插件加载",
                    ),
                    tr(
                        locale,
                        "Skips heavy plugin hooks on lightweight read-only prompts for faster replies while keeping safety guards and KV-cache prefixes intact.",
                        "在轻量只读提问时跳过重型插件钩子以提升响应速度，同时完整保留安全校验与缓存前缀。",
                    ),
                    "set-adaptive-routing",
                    cfg.adaptive_plugin_routing,
                    palette,
                    move |val, cx| {
                        st_adaptive.update(cx, |s, cx| {
                            s.store.set_adaptive_plugin_routing(val);
                            cx.notify();
                        });
                    },
                )),
        )
        .when(!linked_worktrees.is_empty(), |col| {
            let wt_count = linked_worktrees.len();
            col.child(
                v_flex()
                    .id("set-worktrees-section")
                    .gap_3()
                    .test_support()
                    .child(workspace_sub_heading(
                        tr(locale, "Active Git Worktrees", "当前活跃 Worktrees"),
                        Some(tr(
                            locale,
                            "Isolated Git worktrees discovered for the active repository via `git worktree list`.",
                            "通过 `git worktree list` 实时发现的当前仓库隔离工作树。",
                        )),
                        palette,
                    ))
                    .child(
                        settings_group_card(palette).children(
                            linked_worktrees.into_iter().enumerate().map(|(idx, wt)| {
                                let is_last = idx + 1 == wt_count;
                                let title = wt.branch.clone().unwrap_or_else(|| {
                                    wt.path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("worktree")
                                        .to_string()
                                });
                                let short_path = crate::infra::git::shorten_display_path(&wt.path);
                                let wt_title_confirm = title.clone();
                                let wt_path_confirm = short_path.clone();
                                let rm_path = wt.path.clone();
                                let rm_branch = wt.branch.clone();
                                let st_rm = app_state.clone();
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .py_3()
                                    .gap_3()
                                    .items_center()
                                    .when(!is_last, |r| {
                                        r.border_b_1().border_color(palette.border_subtle)
                                    })
                                    .child(
                                        Icon::new(LucideIcon::GitFork)
                                            .size(palette.icon(15.0))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fs(13.5))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(palette.fs(12.0))
                                                    .font_family(palette.mono_font_family)
                                                    .text_color(palette.text_muted)
                                                    .child(short_path),
                                            ),
                                    )
                                    .child({
                                        action_button(
                                            ElementId::Name(format!("set-wt-rm-{idx}").into()),
                                            tr(locale, "Remove", "移除"),
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, window, cx| {
                                            if window.has_active_dialog(cx) {
                                                return;
                                            }
                                            let p = rm_path.clone();
                                            let b = rm_branch.clone();
                                            let st_confirm = st_rm.clone();
                                            let wt_name = wt_title_confirm.clone();
                                            let wt_dir = wt_path_confirm.clone();
                                            window.open_alert_dialog(cx, move |dialog, _, _| {
                                                let p_run = p.clone();
                                                let b_run = b.clone();
                                                let st_run = st_confirm.clone();
                                                let title_text = match locale {
                                                    Locale::ZhCn => {
                                                        format!("移除 Git Worktree「{wt_name}」？")
                                                    }
                                                    Locale::EnUs => {
                                                        format!("Remove Git worktree “{wt_name}”?")
                                                    }
                                                };
                                                dialog
                                                    .title(title_text)
                                                    .entrance(DialogEntrance::None)
                                                    .centered()
                                                    .on_ok(|_, _, _| false)
                                                    .child(
                                                        v_flex()
                                                            .min_w_0()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .font_family(
                                                                        pal.mono_font_family,
                                                                    )
                                                                    .text_size(pal.fonts.micro)
                                                                    .text_color(pal.text_primary)
                                                                    .child(wt_dir.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(pal.fonts.xs)
                                                                    .text_color(pal.text_secondary)
                                                                    .child(tr(
                                                                        locale,
                                                                        "This removes the linked Git worktree directory and any uncommitted files inside it.",
                                                                        "此操作会删除该隔离 Git Worktree 目录及其内部未提交的修改。",
                                                                    )),
                                                            ),
                                                    )
                                                    .footer(
                                                        h_flex()
                                                            .w_full()
                                                            .justify_end()
                                                            .gap_2()
                                                            .child(
                                                                action_button(
                                                                    "set-wt-rm-cancel",
                                                                    tr(locale, "Cancel", "取消"),
                                                                    ControlTone::Ghost,
                                                                    ControlSize::Default,
                                                                    &pal,
                                                                )
                                                                .on_click(|_, window, cx| {
                                                                    window.close_dialog(cx)
                                                                }),
                                                            )
                                                            .child(
                                                                action_button(
                                                                    "set-wt-rm-confirm",
                                                                    tr(
                                                                        locale,
                                                                        "Remove Worktree",
                                                                        "确认移除",
                                                                    ),
                                                                    ControlTone::Danger,
                                                                    ControlSize::Default,
                                                                    &pal,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    let p_ok = p_run.clone();
                                                                    let b_ok = b_run.clone();
                                                                    st_run.update(cx, |s, cx| {
                                                                        s.remove_worktree_by_path_live(
                                                                            p_ok, b_ok, cx,
                                                                        );
                                                                    });
                                                                    window.close_dialog(cx);
                                                                }),
                                                            ),
                                                    )
                                            });
                                        })
                                    })
                            }),
                        ),
                    ),
            )
        })
        .child({
            let st_proj_add = app_state.clone();
            let can_remove_any = !projects_snapshot.is_empty();
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .child(workspace_sub_heading(
                            tr(locale, "Workspace Projects", "工作区项目"),
                            Some(tr(
                                locale,
                                "Projects shown in the sidebar. Removing a project here does not delete files on disk.",
                                "显示在侧栏的工作区目录。从此处移除项目不会删除本地磁盘文件。",
                            )),
                            palette,
                        ))
                        .child(
                            action_button(
                                "set-proj-add",
                                t(locale, UiText::SidebarAddProject),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FolderPlus))
                            .on_click(move |_, _, cx| {
                                    st_proj_add.update(cx, |s, cx| {
                                        s.store.new_project_modal =
                                            crate::state::NewProjectModalState {
                                                open: true,
                                                source_location:
                                                    crate::domain::ExecutionLocationKind::Local,
                                                source_folder: None,
                                                remote_host: None,
                                                error: None,
                                            };
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    settings_group_card(palette).children(
                        projects_snapshot.iter().enumerate().map(|(idx, proj)| {
                            let pid = proj.id.clone();
                            let thread_count = threads_snapshot
                                .iter()
                                .filter(|t| !t.archived && t.project_id == proj.id)
                                .count();
                            let is_last = idx + 1 == projects_snapshot.len();
                            let st_rm = app_state.clone();
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .py_3()
                                .gap_3()
                                .items_center()
                                .when(!is_last, |r| {
                                    r.border_b_1().border_color(palette.border_subtle)
                                })
                                .child(
                                    Icon::new(LucideIcon::Folder)
                                        .size(palette.icon(15.0))
                                        .text_color(palette.text_secondary),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(13.5))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(proj.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fs(12.0))
                                                .text_color(palette.text_muted)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "{} · {} 个对话",
                                                        proj.root_path, thread_count
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{} · {} {}",
                                                        proj.root_path,
                                                        thread_count,
                                                        if thread_count == 1 {
                                                            "thread"
                                                        } else {
                                                            "threads"
                                                        }
                                                    ),
                                                }),
                                        ),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("set-proj-rm-{}", proj.id).into(),
                                        ),
                                        tr(locale, "Remove", "移除"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(!can_remove_any)
                                    .on_click(move |_, _, cx| {
                                        st_rm.update(cx, |s, cx| {
                                            let Some(project) = s.store.projects.iter().find(|p| p.id == pid) else {
                                                return;
                                            };
                                            s.store.delete_confirm_modal = Some(crate::state::DeleteConfirmTarget::Project {
                                                id: pid.clone(),
                                                name: project.name.clone(),
                                                thread_count: s.store.threads.iter().filter(|t| t.project_id == pid).count(),
                                            });
                                            cx.notify();
                                        });
                                    }),
                                )
                        }),
                    ),
                )
        })
        .child({
            let mut archived_threads: Vec<crate::domain::Thread> = threads_snapshot
                .iter()
                .filter(|t| t.archived)
                .cloned()
                .collect();
            archived_threads.sort_by(|a, b| {
                b.archived_at_ms
                    .cmp(&a.archived_at_ms)
                    .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
            });
            let archived_count = archived_threads.len();
            let st_restore_all = app_state.clone();
            let archived_ids_all: Vec<String> =
                archived_threads.iter().map(|t| t.id.clone()).collect();

            v_flex()
                .id("set-archived-section")
                .gap_3()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .child(workspace_sub_heading(
                            tr(locale, "Archived Chats", "已归档对话"),
                            Some(tr(
                                locale,
                                "Non-destructively hidden from the sidebar. Restore any chat back to its project at any time.",
                                "已从侧栏收纳的对话，完整保留历史记录，可随时恢复回原项目或彻底删除。",
                            )),
                            palette,
                        ))
                        .when(archived_count > 1, |row| {
                            row.child(
                                action_button(
                                    "set-archived-restore-all",
                                    tr(locale, "Restore all", "全部恢复"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::ArchiveRestore))
                                .on_click(move |_, _, cx| {
                                    let ids = archived_ids_all.clone();
                                    st_restore_all.update(cx, |s, cx| {
                                        for id in &ids {
                                            s.store.unarchive_thread(id);
                                        }
                                        cx.notify();
                                    });
                                }),
                            )
                        }),
                )
                .child(if archived_threads.is_empty() {
                    settings_group_card(palette)
                        .child(
                            div()
                                .py_4()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No archived chats.",
                                    "暂无已归档对话。",
                                )),
                        )
                        .into_any_element()
                } else {
                    settings_group_card(palette)
                        .children(archived_threads.into_iter().enumerate().map(|(idx, th)| {
                            let is_last = idx + 1 == archived_count;
                            let tid_restore = th.id.clone();
                            let pal_delete = *palette;
                            let tid_delete = th.id.clone();
                            let st_restore = app_state.clone();
                            let st_delete = app_state.clone();
                            let proj_name = projects_snapshot
                                .iter()
                                .find(|p| p.id == th.project_id)
                                .map(|p| p.name.as_str())
                                .unwrap_or("workspace")
                                .to_owned();

                            h_flex()
                                .id(ElementId::Name(format!("set-arch-row-{}", th.id).into()))
                                .w_full()
                                .min_w_0()
                                .py_2p5()
                                .gap_3()
                                .items_center()
                                .when(!is_last, |r| {
                                    r.border_b_1().border_color(palette.border_subtle)
                                })
                                .child(
                                    Icon::new(LucideIcon::Archive)
                                        .size(palette.icon(14.5))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.sm)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child(th.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(proj_name),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-arch-restore-{}", th.id).into(),
                                                ),
                                                tr(locale, "Restore", "恢复"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                let id = tid_restore.clone();
                                                st_restore.update(cx, |s, cx| {
                                                    s.store.unarchive_thread(&id);
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                        .child(
                                            action_button(
                                                ElementId::Name(
                                                    format!("set-arch-del-{}", th.id).into(),
                                                ),
                                                tr(locale, "Delete", "删除"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                request_thread_action(&st_delete, &tid_delete, ThreadAction::Delete, pal_delete, window, cx);
                                            }),
                                        ),
                                )
                                .test_support()
                        }))
                        .into_any_element()
                })
                .test_support()
        })
        .into_any_element()

}

pub(super) fn render_settings_storage_toml_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = store.config.clone();
    let live_status = store.live_runtime_status.clone();
    let diag_checks = store.live_diagnostics_checks.clone();
    let diag_running = store.live_diagnostics_running;
    let diag_err = store.live_diagnostics_error.clone();
    let config_path_str = store.config_path.display().to_string();
    let log_dir_path = crate::infra::config::DesktopConfig::qioqio_home_dir().join("logs");
    let log_dir_display = crate::infra::git::shorten_display_path(&log_dir_path);
    let log_dir_full = log_dir_path.display().to_string();
    let active_turn_running = store
        .active_thread()
        .is_some_and(|t| t.status.is_active_work());
    let pal = *palette;
    let db_label_raw = store.db.path_label();
    let db_label = if db_label_raw == ":memory:" {
        tr(
            locale,
            "In-memory only (not persisted across restarts)",
            "仅内存，本次运行有效",
        )
    } else {
        db_label_raw
    };
    let st_dev_tools = app_state.clone();
    let st_diag = app_state.clone();

    v_flex()
        .gap_6()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .gap_3()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(flat_section_heading(
                            tr(locale, "Advanced", "高级"),
                            Some(tr(
                                locale,
                                "Local diagnostics, storage paths, logs, developer tools, and preference reset.",
                                "本机与网关诊断、本地存储与日志路径、开发者工具与偏好重置。",
                            )),
                            palette,
                        )),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .flex_wrap()
                        .gap_2()
                        .child({
                            let st_doc = app_state.clone();
                            action_button(
                                "set-diag-doctor",
                                tr(
                                    locale,
                                    "Local Engine Check",
                                    "本机引擎自检",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_doc.update(cx, |s, cx| {
                                    s.run_harness_doctor(cx);
                                });
                            })
                        })
                        .child(
                            action_button(
                                "set-diag-run",
                                if diag_running {
                                    tr(locale, "Checking…", "检测中…")
                                } else {
                                    tr(
                                        locale,
                                        "Check Gateway Health",
                                        "网关连通性检查",
                                    )
                                },
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(diag_running)
                            .on_click(move |_, _, cx| {
                                    st_diag.update(cx, |s, cx| {
                                        s.run_gateway_diagnostics(cx);
                                    });
                                }),
                        ),
                ),
        )
        .when_some(store.live_harness_doctor_error.clone(), |col, err| {
            col.child(
                div()
                    .text_size(palette.fs(12.0))
                    .text_color(palette.danger)
                    .child(err),
            )
        })
        .when_some(store.live_harness_doctor.clone(), |col, doc| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(flat_info_row(
                        tr(locale, "Auth Authority", "认证授权源"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}（{} 个网关供应商）",
                                doc.auth_authority, doc.registered_providers
                            ),
                            Locale::EnUs => format!(
                                "{} ({} gateway providers)",
                                doc.auth_authority, doc.registered_providers
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "qioqiod Daemon", "qioqiod 守护进程"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{} · {} 个托管对话",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                            Locale::EnUs => format!(
                                "{} · {} hosted sessions",
                                doc.daemon_status, doc.hosted_session_count
                            ),
                        },
                        palette,
                    ))
                    .child(flat_info_row(
                        tr(locale, "ACP Adapters", "ACP 适配器"),
                        &match locale {
                            Locale::ZhCn => format!(
                                "{}/{} 已就绪 ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                            Locale::EnUs => format!(
                                "{}/{} on PATH ({})",
                                doc.acp_ready_count,
                                doc.acp_total_count,
                                doc.acp_summary
                            ),
                        },
                        palette,
                    )),
            )
        })
        .child({
            let events = store.active_thread_session_events();
            v_flex()
                .when(!events.is_empty(), |col| {
                    col.gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "当前对话事件树（{} 条事件）",
                                        events.len()
                                    ),
                                    Locale::EnUs => format!(
                                        "Active Thread Event Tree ({} events)",
                                        events.len()
                                    ),
                                }),
                        )
                        .children(events.into_iter().rev().take(6).map(|ev| {
                            let eid = ev.event_id.clone();
                            let ev_summary = format!("[{}] {}", ev.kind, ev.preview);
                            let ev_summary_confirm = ev_summary.clone();
                            let st_rw = app_state.clone();
                            h_flex()
                                .py_1()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(ev_summary),
                                )
                                .child(
                                    action_button(
                                        ElementId::Name(
                                            format!("ev-rewind-{}", ev.event_id).into(),
                                        ),
                                        tr(
                                            locale,
                                            "Rewind here",
                                            "回退至此",
                                        ),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .disabled(active_turn_running)
                                    .when(active_turn_running, |b| {
                                        b.tooltip(tr(
                                            locale,
                                            "Stop the active turn before rewinding the event tree",
                                            "请先停止当前正在运行的回复，再回退事件树",
                                        ))
                                    })
                                    .on_click(move |_, window, cx| {
                                        if window.has_active_dialog(cx) {
                                            return;
                                        }
                                        let busy_now = st_rw
                                            .read(cx)
                                            .store
                                            .active_thread()
                                            .is_some_and(|t| t.status.is_active_work());
                                        if busy_now {
                                            return;
                                        }
                                        let target = eid.clone();
                                        let summary = ev_summary_confirm.clone();
                                        let st_confirm = st_rw.clone();
                                        window.open_alert_dialog(cx, move |dialog, _, cx| {
                                            let target_ok = target.clone();
                                            let st_ok = st_confirm.clone();
                                            let still_busy = st_confirm
                                                .read(cx)
                                                .store
                                                .active_thread()
                                                .is_some_and(|t| t.status.is_active_work());
                                            dialog
                                                .title(tr(
                                                    locale,
                                                    "Rewind conversation to this event?",
                                                    "将对话回退至此事件节点？",
                                                ))
                                                .entrance(DialogEntrance::None)
                                                .centered()
                                                .on_ok(|_, _, _| false)
                                                .child(
                                                    v_flex()
                                                        .min_w_0()
                                                        .gap_2()
                                                        .child(
                                                            div()
                                                                .font_family(pal.mono_font_family)
                                                                .text_size(pal.fonts.micro)
                                                                .text_color(pal.text_primary)
                                                                .child(summary.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(pal.fonts.xs)
                                                                .text_color(if still_busy {
                                                                    pal.danger
                                                                } else {
                                                                    pal.text_secondary
                                                                })
                                                                .child(if still_busy {
                                                                    tr(
                                                                        locale,
                                                                        "Stop the active turn before rewinding.",
                                                                        "当前对话正在运行中，请先停止后再回退。",
                                                                    )
                                                                } else {
                                                                    tr(
                                                                        locale,
                                                                        "Subsequent events after this checkpoint will no longer be in the active branch.",
                                                                        "回退后，该节点之后的事件将不再处于当前活跃分支中。",
                                                                    )
                                                                }),
                                                        ),
                                                )
                                                .footer(
                                                    h_flex()
                                                        .w_full()
                                                        .justify_end()
                                                        .gap_2()
                                                        .child(
                                                            action_button(
                                                                "ev-rewind-cancel",
                                                                tr(locale, "Cancel", "取消"),
                                                                ControlTone::Ghost,
                                                                ControlSize::Default,
                                                                &pal,
                                                            )
                                                            .on_click(|_, window, cx| {
                                                                window.close_dialog(cx)
                                                            }),
                                                        )
                                                        .child(
                                                            action_button(
                                                                "ev-rewind-confirm",
                                                                tr(
                                                                    locale,
                                                                    "Rewind here",
                                                                    "确认回退",
                                                                ),
                                                                ControlTone::Danger,
                                                                ControlSize::Default,
                                                                &pal,
                                                            )
                                                            .disabled(still_busy)
                                                            .on_click(move |_, window, cx| {
                                                                let t = target_ok.clone();
                                                                let applied =
                                                                    st_ok.update(cx, |s, cx| {
                                                                        if s.store
                                                                            .active_thread()
                                                                            .is_some_and(|th| {
                                                                                th.status
                                                                                    .is_active_work()
                                                                            })
                                                                        {
                                                                            return false;
                                                                        }
                                                                        s.store
                                                                            .rewind_active_thread_to_event(
                                                                                &t,
                                                                            );
                                                                        cx.notify();
                                                                        true
                                                                    });
                                                                if applied {
                                                                    window.close_dialog(cx);
                                                                }
                                                            }),
                                                        ),
                                                )
                                        });
                                    }),
                                )
                        }))
                })
        })
        .children(diag_err.map(|err| {
            div()
                .text_size(palette.fs(12.0))
                .text_color(palette.danger)
                .child(err)
        }))
        .when(!diag_checks.is_empty(), |col| {
            col.child(
                v_flex()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .children(diag_checks.into_iter().map(|chk| {
                        h_flex()
                            .py_2p5()
                            .justify_between()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_size(palette.fs(13.0))
                                            .text_color(palette.text_primary)
                                            .child(chk.title),
                                    )
                                    .when_some(chk.detail, |c, d| {
                                        c.child(
                                            div()
                                                .text_size(palette.fs(11.5))
                                                .text_color(palette.text_muted)
                                                .child(d),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fs(12.0))
                                    .text_color(if chk.ok {
                                        palette.success
                                    } else {
                                        palette.warning
                                    })
                                    .child(if chk.ok {
                                        tr(locale, "OK", "正常")
                                    } else {
                                        tr(locale, "Check", "需检查")
                                    }),
                            )
                    })),
            )
        })
        .child(
            v_flex()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child({
                    let open_logs_path = log_dir_path.clone();
                    h_flex()
                        .id("set-diag-logs-row")
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Application logs", "运行日志目录")),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(log_dir_display),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1p5()
                                .child(crate::ui::controls::QuietCopyIcon::new(
                                    "set-diag-copy-logs-path",
                                    log_dir_full,
                                    tr(locale, "Copy log directory path", "复制日志路径"),
                                    palette,
                                ))
                                .child(
                                    action_button(
                                        "set-diag-open-logs",
                                        tr(locale, "Open log directory", "打开日志目录"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::FolderOpen))
                                    .on_click(move |_, _, _| {
                                        let _ = std::fs::create_dir_all(&open_logs_path);
                                        let _ = open::that(&open_logs_path);
                                    }),
                                ),
                        )
                        .test_support()
                })
                .child(super::super::details::Details::new(
                    "set-diag-runtime-paths",
                    tr(locale, "Service & storage details", "服务和存储详情"),
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .child(flat_info_row(
                            tr(locale, "Service internals", "服务内部状态"),
                            &match &live_status {
                                Some(st) => {
                                    let phase_str = runtime_phase_label(st.phase, locale);
                                    let proxy_str =
                                        health_state_label(st.system_proxy.state, locale);
                                    match locale {
                                        Locale::ZhCn => format!(
                                            "阶段: {phase_str} · 网关 :{} · 前端 :{} · 代理: {proxy_str}",
                                            st.gateway.port, st.frontend.port
                                        ),
                                        Locale::EnUs => format!(
                                            "Phase: {phase_str} · Gateway :{} · Frontend :{} · Proxy: {proxy_str}",
                                            st.gateway.port, st.frontend.port
                                        ),
                                    }
                                }
                                None => tr(locale, "Disconnected", "未连接")
                                    .to_owned(),
                            },
                            palette,
                        ))
                        .child(flat_info_row(
                            tr(locale, "Preferences TOML", "TOML 配置文件"),
                            &config_path_str,
                            palette,
                        ))
                        .child(flat_info_row(
                            tr(locale, "Local SQLite WAL", "本地 SQLite WAL"),
                            db_label,
                            palette,
                        )),
                    palette,
                ))
                .child(setting_toggle_row(
                    tr(
                        locale,
                        "Show Developer Panel controls",
                        "显示开发者面板入口",
                    ),
                    tr(
                        locale,
                        "Show the component preview, mock transport, and debugging tools in the Workspace sidebar.",
                        "在工作区右栏显示组件预览、模拟传输和其他调试工具。",
                    ),
                    "set-view-devtools",
                    cfg.show_developer_tools,
                    palette,
                    move |v, cx| {
                        st_dev_tools.update(cx, |s, cx| {
                            s.store.set_show_developer_tools(v);
                            cx.notify();
                        });
                    },
                ))
                .child({
                    let st_reset = app_state.clone();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .py_3p5()
                        .gap_4()
                        .justify_between()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(
                                            locale,
                                            "Restore Default Preferences",
                                            "恢复默认偏好",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(12.0))
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Resets theme, fonts, and workspace defaults. Conversations, projects, and API keys are untouched.",
                                            "重置外观、字体与工作区默认配置；已保存对话、项目与 API 密钥不受影响。",
                                        )),
                                ),
                        )
                        .child(
                            action_button(
                                "set-reset-config-btn",
                                tr(locale, "Restore Defaults…", "恢复默认…"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_reset.update(cx, |s, cx| {
                                        s.store.delete_confirm_modal =
                                            Some(DeleteConfirmTarget::ResetConfig);
                                        cx.notify();
                                    });
                                }),
                        )
                }),
        )
        .into_any_element()

}
