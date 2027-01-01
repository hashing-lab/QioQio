//! Multi-tab `+ Add Skill` modal dialog (Local Folder/File, GitHub/URL, `.zip`, Blank Template)
//! with candidate preview checkboxes and conflict resolution.

use std::path::PathBuf;

use gpui_kit::FontWeight;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use qioqio_profiles::capabilities::{CapabilityScope, ConflictPolicy};

use super::super::super::*;
use crate::state::{SkillAddModalState, SkillAddTab};
use crate::ui::controls::{style_dialog_panel, style_surface_card};
use crate::ui::motion;

pub fn render_skill_add_modal(
    app_state: &Entity<AppState>,
    draft: &SkillAddModalState,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let pal = *palette;
    let locale = app_state.read(cx).store.active_locale();
    let has_workdir = app_state.read(cx).store.active_workdir().is_some();
    let key_prefix = format!("skill-add-{}", draft.session_gen);

    let url_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-url").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "e.g. anthropics/skills or https://github.com/org/repo/tree/main/skills",
                "例如：anthropics/skills 或 https://github.com/org/repo/tree/main/skills",
            ))
        },
    );
    let local_path_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-local").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "Local folder containing SKILL.md or path to a .md file",
                "本地包含 SKILL.md 的目录或单个 .md 文件路径",
            ))
        },
    );
    let blank_slug_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-slug").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "my-custom-skill (alphanumeric & hyphens)",
                "my-custom-skill（字母、数字、连字符）",
            ))
        },
    );
    let blank_slug_sub_in = blank_slug_input.clone();
    let st_slug_change = app_state.clone();
    let _blank_slug_sub = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-slug-sub").into()),
        cx,
        move |window, cx| {
            window.subscribe(
                &blank_slug_sub_in,
                cx,
                move |_, ev: &gpui_kit::component::input::InputEvent, _, cx| {
                    if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                        st_slug_change.update(cx, |_, cx| cx.notify());
                    }
                },
            )
        },
    );
    let blank_desc_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-desc").into()),
        cx,
        |window, cx| {
            InputState::new(window, cx).placeholder(tr(
                locale,
                "Short description for skill discovery",
                "简短描述（用于自动发现与 $skill 提示）",
            ))
        },
    );
    let blank_body_input = window.use_keyed_state(
        ElementId::Name(format!("{key_prefix}-body").into()),
        cx,
        |window, cx| {
            TextareaState::new(window, cx)
                .placeholder(tr(
                    locale,
                    "Optional Markdown instructions (leave blank for starter template)",
                    "可选 Markdown 正文（留空则生成标准模板）",
                ))
                .rows(6)
        },
    );

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_tab = app_state.clone();
    let st_scope = app_state.clone();
    let st_conflict = app_state.clone();

    let tab_idx = match draft.tab {
        SkillAddTab::Local => 0,
        SkillAddTab::RemoteUrl => 1,
        SkillAddTab::Zip => 2,
        SkillAddTab::Blank => 3,
    };
    let tab_bar = segmented_control(
        "skill-add-tabs",
        vec![
            SegmentedOption {
                id: "skill-add-tab-local".into(),
                label: tr(locale, "Local", "本地目录/文件").into(),
                icon: None,
            },
            SegmentedOption {
                id: "skill-add-tab-url".into(),
                label: tr(locale, "GitHub / URL", "GitHub / 链接").into(),
                icon: None,
            },
            SegmentedOption {
                id: "skill-add-tab-zip".into(),
                label: tr(locale, ".zip Archive", ".zip 压缩包").into(),
                icon: None,
            },
            SegmentedOption {
                id: "skill-add-tab-blank".into(),
                label: tr(locale, "Blank", "新建模板").into(),
                icon: None,
            },
        ],
        tab_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            let tab = match idx {
                1 => SkillAddTab::RemoteUrl,
                2 => SkillAddTab::Zip,
                3 => SkillAddTab::Blank,
                _ => SkillAddTab::Local,
            };
            st_tab.update(cx, |s, cx| {
                if let Some(m) = s.store.capabilities_ui.skill_add_modal.as_mut() {
                    m.tab = tab;
                    m.error = None;
                    m.candidates.clear();
                    m.selected_rel_paths.clear();
                    m.remote_preview = None;
                }
                cx.notify();
            });
        },
    );

    let scope_idx = match draft.scope {
        CapabilityScope::Global => 0,
        CapabilityScope::Project => 1,
    };
    let no_wd_tip: Option<gpui_kit::SharedString> = (!has_workdir).then(|| {
        tr(
            locale,
            "Open a local project workspace to install to Project scope",
            "请先打开本地项目工作区再安装到当前项目",
        )
        .into()
    });
    let scope_control = segmented_control_with_disabled(
        "skill-add-scope",
        vec![
            DisabledSegmentedOption {
                id: "skill-add-scope-global".into(),
                label: tr(locale, "Global", "全局").into(),
                disabled: false,
                tooltip: None,
            },
            DisabledSegmentedOption {
                id: "skill-add-scope-project".into(),
                label: tr(locale, "Project", "当前项目").into(),
                disabled: !has_workdir,
                tooltip: no_wd_tip,
            },
        ],
        scope_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            let sc = if idx == 1 {
                CapabilityScope::Project
            } else {
                CapabilityScope::Global
            };
            if sc == CapabilityScope::Project && !has_workdir {
                return;
            }
            st_scope.update(cx, |s, cx| {
                let existing_slugs: std::collections::HashSet<String> = s
                    .store
                    .capabilities_ui
                    .skills
                    .iter()
                    .filter(|sk| sk.scope == Some(sc))
                    .map(|sk| sk.slug.clone())
                    .collect();
                if let Some(m) = s.store.capabilities_ui.skill_add_modal.as_mut() {
                    m.scope = sc;
                    for cand in &mut m.candidates {
                        cand.already_exists = existing_slugs.contains(&cand.slug);
                    }
                }
                cx.notify();
            });
        },
    );

    let conflict_idx = match draft.conflict {
        ConflictPolicy::Skip => 0,
        ConflictPolicy::Overwrite => 1,
        ConflictPolicy::Rename => 2,
    };
    let conflict_control = segmented_control(
        "skill-add-conflict",
        vec![
            SegmentedOption {
                id: "skill-add-conflict-skip".into(),
                label: tr(locale, "Skip existing", "同名跳过").into(),
                icon: None,
            },
            SegmentedOption {
                id: "skill-add-conflict-overwrite".into(),
                label: tr(locale, "Overwrite", "覆盖同名").into(),
                icon: None,
            },
            SegmentedOption {
                id: "skill-add-conflict-rename".into(),
                label: tr(locale, "Auto-rename", "自动重命名").into(),
                icon: None,
            },
        ],
        conflict_idx,
        ControlSize::Compact,
        palette,
        move |idx, _, cx| {
            let pol = match idx {
                1 => ConflictPolicy::Overwrite,
                2 => ConflictPolicy::Rename,
                _ => ConflictPolicy::Skip,
            };
            st_conflict.update(cx, |s, cx| {
                if let Some(m) = s.store.capabilities_ui.skill_add_modal.as_mut() {
                    m.conflict = pol;
                }
                cx.notify();
            });
        },
    );

    let selected_count = draft.selected_rel_paths.len();
    let blank_slug_ready = !blank_slug_input.read(cx).value().trim().is_empty();
    let can_submit = match draft.tab {
        SkillAddTab::Blank => blank_slug_ready && !draft.loading,
        _ => selected_count > 0 && !draft.loading,
    };

    let st_confirm = app_state.clone();
    let slug_for_save = blank_slug_input.clone();
    let desc_for_save = blank_desc_input.clone();
    let body_for_save = blank_body_input.clone();

    let max_body_h = (f32::from(window.viewport_size().height) - 240.0).clamp(260.0, 560.0);

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("skill-add-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.close_skill_add_modal();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("skill-add-modal")
                .w(px(640.0))
                .max_w_full()
                .map(|p| style_dialog_panel(p, &pal))
                .on_click(|_, _, cx| cx.stop_propagation())
                .test_support()
                // Header
                .child(
                    h_flex()
                        .px_5()
                        .py_3p5()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .text_size(palette.fonts.body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Add Skill", "添加 Skill")),
                        )
                        .child(
                            icon_button(
                                "skill-add-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.close_skill_add_modal();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Body
                .child(
                    v_flex()
                        .id("skill-add-body-scroll")
                        .max_h(px(max_body_h))
                        .overflow_y_scrollbar()
                        .px_5()
                        .py_4()
                        .gap_4()
                        .child(h_flex().items_center().child(tab_bar))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .flex_wrap()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .child(tr(locale, "Install to", "安装到")),
                                        )
                                        .child(scope_control),
                                )
                                .when(draft.tab != SkillAddTab::Blank, |row| {
                                    row.child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.micro)
                                                    .text_color(palette.text_muted)
                                                    .child(tr(locale, "On conflict", "同名时")),
                                            )
                                            .child(conflict_control),
                                    )
                                }),
                        )
                        // Tab-specific source controls
                        .child(match draft.tab {
                            SkillAddTab::Local => {
                                let st_pick_dir = app_state.clone();
                                let st_pick_file = app_state.clone();
                                let st_scan_local = app_state.clone();
                                let path_in = local_path_input.clone();
                                let path_in_dir = local_path_input.clone();
                                let path_in_file = local_path_input.clone();
                                v_flex()
                                    .w_full()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                action_button(
                                                    "skill-add-pick-dir",
                                                    tr(locale, "Choose Folder…", "选择文件夹…"),
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    let rx = cx.prompt_for_paths(
                                                        gpui_kit::PathPromptOptions {
                                                            files: false,
                                                            directories: true,
                                                            multiple: false,
                                                            prompt: Some(
                                                                tr(
                                                                    locale,
                                                                    "Select Skill folder",
                                                                    "选择 Skill 目录",
                                                                )
                                                                .into(),
                                                            ),
                                                        },
                                                    );
                                                    let st = st_pick_dir.clone();
                                                    let inp = path_in_dir.clone();
                                                    window
                                                        .spawn(cx, async move |cx| {
                                                            if let Ok(Ok(Some(paths))) = rx.await
                                                                && let Some(dir) = paths.into_iter().next()
                                                            {
                                                                let _ = cx.update(|window, cx| {
                                                                    inp.update(cx, |i, cx| {
                                                                        i.set_value(
                                                                            dir.display().to_string(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    });
                                                                    st.update(cx, |s, cx| {
                                                                        s.store.preview_skill_local_or_zip_path(
                                                                            dir, false,
                                                                        );
                                                                        cx.notify();
                                                                    });
                                                                });
                                                            }
                                                        })
                                                        .detach();
                                                }),
                                            )
                                            .child(
                                                action_button(
                                                    "skill-add-pick-md",
                                                    tr(locale, "Choose .md File…", "选择 .md 文件…"),
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, window, cx| {
                                                    let rx = cx.prompt_for_paths(
                                                        gpui_kit::PathPromptOptions {
                                                            files: true,
                                                            directories: false,
                                                            multiple: false,
                                                            prompt: Some(
                                                                tr(
                                                                    locale,
                                                                    "Select SKILL.md file",
                                                                    "选择 SKILL.md 文件",
                                                                )
                                                                .into(),
                                                            ),
                                                        },
                                                    );
                                                    let st = st_pick_file.clone();
                                                    let inp = path_in_file.clone();
                                                    window
                                                        .spawn(cx, async move |cx| {
                                                            if let Ok(Ok(Some(paths))) = rx.await
                                                                && let Some(file) = paths.into_iter().next()
                                                            {
                                                                let _ = cx.update(|window, cx| {
                                                                    inp.update(cx, |i, cx| {
                                                                        i.set_value(
                                                                            file.display().to_string(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    });
                                                                    st.update(cx, |s, cx| {
                                                                        s.store.preview_skill_local_or_zip_path(
                                                                            file, false,
                                                                        );
                                                                        cx.notify();
                                                                    });
                                                                });
                                                            }
                                                        })
                                                        .detach();
                                                }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    with_input_edit_context_menu(
                                                        Input::new(&local_path_input).small(),
                                                        &local_path_input,
                                                        app_state,
                                                    ),
                                                ),
                                            )
                                            .child(
                                                action_button(
                                                    "skill-add-scan-local",
                                                    tr(locale, "Preview", "扫描预览"),
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .on_click(move |_, _, cx| {
                                                    let p = path_in.read(cx).value().to_string();
                                                    st_scan_local.update(cx, |s, cx| {
                                                        s.store.preview_skill_local_or_zip_path(
                                                            PathBuf::from(p.trim()),
                                                            false,
                                                        );
                                                        cx.notify();
                                                    });
                                                }),
                                            ),
                                    )
                                    .into_any_element()
                            }
                            SkillAddTab::RemoteUrl => {
                                let st_fetch = app_state.clone();
                                let u_in = url_input.clone();
                                v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_2()
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    with_input_edit_context_menu(
                                                        Input::new(&url_input).small(),
                                                        &url_input,
                                                        app_state,
                                                    ),
                                                ),
                                            )
                                            .child(
                                                action_button(
                                                    "skill-add-fetch-url",
                                                    if draft.loading {
                                                        tr(locale, "Fetching…", "拉取中…")
                                                    } else {
                                                        tr(locale, "Fetch & Preview", "拉取并预览")
                                                    },
                                                    ControlTone::Secondary,
                                                    ControlSize::Compact,
                                                    palette,
                                                )
                                                .disabled(draft.loading)
                                                .on_click(move |_, _, cx| {
                                                    let raw = u_in.read(cx).value().to_string();
                                                    st_fetch.update(cx, |s, cx| {
                                                        s.preview_remote_skill_url(raw, cx);
                                                    });
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Supports owner/repo, GitHub folder URLs, or direct SKILL.md links.",
                                                "支持 owner/repo、GitHub 目录链接或直链 SKILL.md 地址。",
                                            )),
                                    )
                                    .into_any_element()
                            }
                            SkillAddTab::Zip => {
                                let st_pick_zip = app_state.clone();
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .p_3()
                                    .map(|c| style_surface_card(c, &pal))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_secondary)
                                            .child(if draft.source_input.is_empty() {
                                                tr(
                                                    locale,
                                                    "Select a .zip skill archive containing SKILL.md.",
                                                    "选择一个包含 SKILL.md 的 .zip Skill 压缩包。",
                                                )
                                                .to_owned()
                                            } else {
                                                draft.source_input.clone()
                                            }),
                                    )
                                    .child(
                                        action_button(
                                            "skill-add-pick-zip",
                                            tr(locale, "Choose .zip…", "选择 .zip…"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, window, cx| {
                                            let rx = cx.prompt_for_paths(
                                                gpui_kit::PathPromptOptions {
                                                    files: true,
                                                    directories: false,
                                                    multiple: false,
                                                    prompt: Some(
                                                        tr(
                                                            locale,
                                                            "Select Skill .zip archive",
                                                            "选择 Skill .zip 压缩包",
                                                        )
                                                        .into(),
                                                    ),
                                                },
                                            );
                                            let st = st_pick_zip.clone();
                                            window
                                                .spawn(cx, async move |cx| {
                                                    if let Ok(Ok(Some(paths))) = rx.await
                                                        && let Some(file) = paths.into_iter().next()
                                                    {
                                                        let _ = cx.update(|_, cx| {
                                                            st.update(cx, |s, cx| {
                                                                s.store
                                                                    .preview_skill_local_or_zip_path(
                                                                        file, true,
                                                                    );
                                                                cx.notify();
                                                            });
                                                        });
                                                    }
                                                })
                                                .detach();
                                        }),
                                    )
                                    .into_any_element()
                            }
                            SkillAddTab::Blank => v_flex()
                                .w_full()
                                .gap_2p5()
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(locale, "Skill Slug *", "Skill 标识（slug）*")),
                                        )
                                        .child(with_input_edit_context_menu(
                                            Input::new(&blank_slug_input).small(),
                                            &blank_slug_input,
                                            app_state,
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(locale, "Description", "描述")),
                                        )
                                        .child(with_input_edit_context_menu(
                                            Input::new(&blank_desc_input).small(),
                                            &blank_desc_input,
                                            app_state,
                                        )),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(tr(locale, "Instructions (Markdown)", "指令正文（Markdown）")),
                                        )
                                        .child(Textarea::new(&blank_body_input).small()),
                                )
                                .into_any_element(),
                        })
                        // Error banner
                        .when_some(draft.error.clone(), |col, err| {
                            col.child(
                                div()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(palette.danger.opacity(0.08))
                                    .border_1()
                                    .border_color(palette.danger.opacity(0.24))
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.danger)
                                    .child(err),
                            )
                        })
                        // Candidate preview list with checkboxes
                        .when(!draft.candidates.is_empty(), |col| {
                            let st_sel_all = app_state.clone();
                            let st_sel_none = app_state.clone();
                            col.child(
                                v_flex()
                                    .w_full()
                                    .p_3()
                                    .gap_2()
                                    .map(|c| style_surface_card(c, &pal))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .child(match locale {
                                                        Locale::ZhCn => format!(
                                                            "候选 Skill（已选 {selected_count} / {}）",
                                                            draft.candidates.len()
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Discovered Skills ({selected_count} / {} selected)",
                                                            draft.candidates.len()
                                                        ),
                                                    }),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(
                                                        action_button(
                                                            "skill-add-select-all",
                                                            tr(locale, "All", "全选"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_sel_all.update(cx, |s, cx| {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .capabilities_ui
                                                                    .skill_add_modal
                                                                    .as_mut()
                                                                {
                                                                    m.selected_rel_paths = m
                                                                        .candidates
                                                                        .iter()
                                                                        .map(|c| c.rel_path.clone())
                                                                        .collect();
                                                                }
                                                                cx.notify();
                                                            });
                                                        }),
                                                    )
                                                    .child(
                                                        action_button(
                                                            "skill-add-select-none",
                                                            tr(locale, "None", "清空"),
                                                            ControlTone::Ghost,
                                                            ControlSize::Compact,
                                                            palette,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            st_sel_none.update(cx, |s, cx| {
                                                                if let Some(m) = s
                                                                    .store
                                                                    .capabilities_ui
                                                                    .skill_add_modal
                                                                    .as_mut()
                                                                {
                                                                    m.selected_rel_paths.clear();
                                                                }
                                                                cx.notify();
                                                            });
                                                        }),
                                                    ),
                                            ),
                                    )
                                    .children(draft.candidates.iter().enumerate().map(|(idx, cand)| {
                                        let checked =
                                            draft.selected_rel_paths.contains(&cand.rel_path);
                                        let rel = cand.rel_path.clone();
                                        let st_chk = app_state.clone();
                                        h_flex()
                                            .w_full()
                                            .py_1p5()
                                            .gap_2()
                                            .items_start()
                                            .border_t_1()
                                            .border_color(palette.border_subtle)
                                            .child(
                                                Checkbox::new(ElementId::Name(
                                                    format!(
                                                        "skill-cand-chk-{idx}-{}",
                                                        cand.rel_path
                                                    )
                                                    .into(),
                                                ))
                                                .checked(checked)
                                                .on_click(move |val, _, cx| {
                                                    let r = rel.clone();
                                                    st_chk.update(cx, |s, cx| {
                                                        if let Some(m) = s
                                                            .store
                                                            .capabilities_ui
                                                            .skill_add_modal
                                                            .as_mut()
                                                        {
                                                            if *val {
                                                                m.selected_rel_paths.insert(r);
                                                            } else {
                                                                m.selected_rel_paths.remove(&r);
                                                            }
                                                        }
                                                        cx.notify();
                                                    });
                                                }),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_0p5()
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_size(palette.fonts.xs)
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(palette.text_primary)
                                                                    .child(format!("${}", cand.name)),
                                                            )
                                                            .when(cand.already_exists, |r| {
                                                                r.child(
                                                                    div()
                                                                        .px_1p5()
                                                                        .py(px(1.0))
                                                                        .rounded_sm()
                                                                        .bg(palette.warning.opacity(0.16))
                                                                        .text_size(palette.fonts.micro)
                                                                        .text_color(palette.warning)
                                                                        .child(tr(
                                                                            locale,
                                                                            "Conflict",
                                                                            "同名冲突",
                                                                        )),
                                                                )
                                                            }),
                                                    )
                                                    .when(!cand.description.is_empty(), |c| {
                                                        c.child(
                                                            div()
                                                                .text_size(palette.fonts.micro)
                                                                .text_color(palette.text_secondary)
                                                                .child(cand.description.clone()),
                                                        )
                                                    }),
                                            )
                                    })),
                            )
                        }),
                )
                // Footer
                .child(
                    h_flex()
                        .px_5()
                        .py_3()
                        .justify_end()
                        .gap_2()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            action_button(
                                "skill-add-cancel",
                                tr(locale, "Cancel", "取消"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.close_skill_add_modal();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "skill-add-confirm",
                                if draft.tab == SkillAddTab::Blank {
                                    tr(locale, "Create Skill", "创建 Skill").to_owned()
                                } else {
                                    match locale {
                                        Locale::ZhCn => format!("安装已选 ({selected_count})"),
                                        Locale::EnUs => format!("Install Selected ({selected_count})"),
                                    }
                                },
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .disabled(!can_submit)
                            .on_click(move |_, _, cx| {
                                let slug = slug_for_save.read(cx).value().to_string();
                                let desc = desc_for_save.read(cx).value().to_string();
                                let body = body_for_save.read(cx).value().to_string();
                                st_confirm.update(cx, |s, cx| {
                                    s.confirm_skill_add_modal(
                                        Some(slug),
                                        None,
                                        Some(desc),
                                        Some(body),
                                        cx,
                                    );
                                });
                            }),
                        ),
                ),
            "skill-add-modal-anim",
        ))
}
