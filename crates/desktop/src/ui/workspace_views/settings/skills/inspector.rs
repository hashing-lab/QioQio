//! Pinned right-hand Skill Inspector for `Settings → Skill`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use gpui_kit::FontWeight;
use gpui_kit::component::input::{Textarea, TextareaState};
use qioqio_profiles::capabilities::{
    CapabilityScope, SkillEntry, SkillUpdateStatus, read_skill_markdown,
};

use super::super::super::*;

struct CachedSkillMarkdown {
    path: PathBuf,
    mtime: Option<SystemTime>,
    len: u64,
    content: String,
}

static SKILL_MD_CACHE: OnceLock<Mutex<Option<CachedSkillMarkdown>>> = OnceLock::new();

fn read_skill_markdown_cached(path: &Path) -> String {
    let (mtime, len) = match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    };
    let cache = SKILL_MD_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.path == path
        && entry.mtime == mtime
        && entry.len == len
    {
        return entry.content.clone();
    }
    let content = read_skill_markdown(path).unwrap_or_default();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedSkillMarkdown {
            path: path.to_path_buf(),
            mtime,
            len,
            content: content.clone(),
        });
    }
    content
}

pub(super) fn render_skill_inspector(
    app_state: &Entity<AppState>,
    selected: Option<&SkillEntry>,
    inspector_w: gpui_kit::Pixels,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let pal = *palette;
    let has_workdir = store.active_workdir().is_some();
    let is_editing = store.capabilities_ui.skills_editing;
    let edit_gen = store.capabilities_ui.skills_edit_gen;
    let edit_draft_init = store.capabilities_ui.skills_edit_draft.clone();
    let confirm_delete = store.capabilities_ui.confirm_delete_skill.clone();
    let update_status = selected
        .and_then(|s| store.capabilities_ui.skills_update_statuses.get(&s.key))
        .cloned();

    let Some(entry) = selected else {
        return crate::ui::controls::round_window_bottom_corners(
            v_flex()
                .w(inspector_w)
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .border_l_1()
                .border_color(palette.border_subtle)
                .bg(palette.bg_surface),
            false,
            true,
            window,
            cx,
        )
            .p_5()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(LucideIcon::BookOpen)
                    .size(palette.icon(24.0))
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_muted)
                    .child(tr(
                        locale,
                        "Select a skill to inspect, edit, or manage.",
                        "选择一个 Skill 查看详情、编辑或管理。",
                    )),
            )
            .into_any_element();
    };

    let entry = entry.clone();
    let markdown_preview = if !is_editing {
        read_skill_markdown_cached(&entry.path)
    } else {
        String::new()
    };

    let editor_input = is_editing.then(|| {
        window.use_keyed_state(
            ElementId::Name(format!("skill-inline-editor-{}-{edit_gen}", entry.slug).into()),
            cx,
            |window, cx| {
                let mut state = TextareaState::new(window, cx)
                    .placeholder(tr(locale, "SKILL.md content…", "SKILL.md 正文…"))
                    .rows(16);
                state.set_value(edit_draft_init, window, cx);
                state
            },
        )
    });

    let open_path = entry.path.clone();
    let reveal_dir = entry.dir.clone();
    let attach_name = entry.name.clone();
    let attach_path = entry.path.display().to_string();
    let st_attach = app_state.clone();
    let st_edit = app_state.clone();
    let st_cancel_edit = app_state.clone();
    let st_copy_global = app_state.clone();
    let st_copy_proj = app_state.clone();
    let st_del_req = app_state.clone();
    let st_del_confirm = app_state.clone();
    let st_del_cancel = app_state.clone();
    let st_apply_upd = app_state.clone();
    let copy_dir_g = entry.dir.clone();
    let copy_dir_p = entry.dir.clone();
    let upd_key = entry.key.clone();

    let is_confirming_this_delete = confirm_delete
        .as_ref()
        .is_some_and(|(sc, sl, _)| Some(*sc) == entry.scope && sl == &entry.slug);

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .w(inspector_w)
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(palette.border_subtle)
            .bg(palette.bg_surface),
        false,
        true,
        window,
        cx,
    )
    .overflow_y_scrollbar()
    .id("set-skills-inspector-scroll")
        .p_5()
        .gap_4()
        // Title & metadata
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.fonts.body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!("${}", entry.name)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(palette.bg_canvas)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(entry.source_label.clone()),
                        ),
                )
                .when(!entry.description.is_empty(), |c| {
                    c.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(entry.description.clone()),
                    )
                })
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .font_family(palette.mono_font_family)
                        .text_color(palette.text_muted)
                        .child(entry.path.display().to_string()),
                ),
        )
        // Quick action toolbar
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_2()
                .child(
                    action_button(
                        "skill-inspector-attach",
                        tr(locale, "Attach $skill", "附加 $skill"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        let name = attach_name.clone();
                        let path = attach_path.clone();
                        st_attach.update(cx, |s, cx| {
                            s.store.add_composer_chip(
                                ContextChipKind::Skill,
                                &format!("${name}"),
                                &path,
                            );
                            s.store.primary_mode = PrimaryMode::Workspace;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "skill-inspector-open-editor",
                        tr(locale, "Open File", "打开文件"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, _| {
                        let _ = open::that(&open_path);
                    }),
                )
                .child(
                    action_button(
                        "skill-inspector-reveal",
                        tr(locale, "Open Folder", "打开目录"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, _| {
                        let _ = open::that(&reveal_dir);
                    }),
                )
                .when(!entry.read_only && !is_editing, |row| {
                    let edit_key = entry.key.clone();
                    row.child(
                        action_button(
                            "skill-edit-btn",
                            tr(locale, "Edit", "编辑"),
                            ControlTone::Secondary,
                            ControlSize::Compact,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            let k = edit_key.clone();
                            st_edit.update(cx, |s, cx| {
                                s.store.start_editing_skill_by_key(&k);
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
        // Read-only external copy-to-QioQio banner
        .when(entry.read_only, |col| {
            col.child(
                v_flex()
                    .w_full()
                    .pt_3()
                    .gap_2()
                    .map(|s| crate::ui::controls::style_flat_section(s, palette))
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                locale,
                                "External or workspace skill is read-only. Copy it into QioQio to edit or track independently.",
                                "外部或工作区来源的 Skill 保持严格只读，可复制为 QioQio 自有副本以便编辑与独立管理。",
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                action_button(
                                    "skill-copy-global",
                                    tr(locale, "Copy to Global", "复制到全局"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let dir = copy_dir_g.clone();
                                    st_copy_global.update(cx, |s, cx| {
                                        s.copy_external_skill(dir, CapabilityScope::Global, cx);
                                    });
                                }),
                            )
                            .when(has_workdir, |r| {
                                r.child(
                                    action_button(
                                        "skill-copy-project",
                                        tr(locale, "Copy to Project", "复制到项目"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let dir = copy_dir_p.clone();
                                        st_copy_proj.update(cx, |s, cx| {
                                            s.copy_external_skill(
                                                dir,
                                                CapabilityScope::Project,
                                                cx,
                                            );
                                        });
                                    }),
                                )
                            }),
                    ),
            )
        })
        // Upstream provenance & update card
        .when_some(entry.upstream.clone(), |col, up| {
            col.child(
                v_flex()
                    .w_full()
                    .pt_3()
                    .gap_1p5()
                    .map(|s| crate::ui::controls::style_flat_section(s, palette))
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Source", "来源")),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(
                                up.url
                                    .clone()
                                    .or(up.repo.clone())
                                    .unwrap_or_else(|| up.kind.clone()),
                            ),
                    )
                    .when_some(update_status.clone(), |c, st| match st {
                        SkillUpdateStatus::UpdateAvailable { remote_version, .. } => c.child(
                            h_flex()
                                .pt_1()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.accent)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "发现新版本{}",
                                                remote_version
                                                    .map(|v| format!(" ({v})"))
                                                    .unwrap_or_default()
                                            ),
                                            Locale::EnUs => format!(
                                                "Update available{}",
                                                remote_version
                                                    .map(|v| format!(" ({v})"))
                                                    .unwrap_or_default()
                                            ),
                                        }),
                                )
                                .child(
                                    action_button(
                                        "skill-apply-update",
                                        tr(locale, "Sync Update", "同步更新"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let k = upd_key.clone();
                                        st_apply_upd.update(cx, |s, cx| {
                                            s.apply_skill_update_for_key(k, cx);
                                        });
                                    }),
                                ),
                        ),
                        SkillUpdateStatus::UpToDate { .. } => c.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.success)
                                .child(tr(locale, "Up to date", "已是最新")),
                        ),
                        SkillUpdateStatus::Error { message } => c.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.danger)
                                .child(message),
                        ),
                        SkillUpdateStatus::Untracked => c,
                    }),
            )
        })
        // Companion files (references / scripts)
        .when(!entry.extra_files.is_empty(), |col| {
            col.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(match locale {
                                Locale::ZhCn => {
                                    format!("附属文件 ({})", entry.extra_files.len())
                                }
                                Locale::EnUs => {
                                    format!("Companion Files ({})", entry.extra_files.len())
                                }
                            }),
                    )
                    .children(entry.extra_files.iter().take(12).map(|rel| {
                        div()
                            .text_size(palette.fonts.micro)
                            .font_family(palette.mono_font_family)
                            .text_color(palette.text_muted)
                            .child(rel.clone())
                    })),
            )
        })
        // Inline SKILL.md Editor OR Read-Only Preview
        .when_some(editor_input, |col, ta| {
            let ta_save = ta.clone();
            let st_save = app_state.clone();
            col.child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Edit SKILL.md", "编辑 SKILL.md")),
                    )
                    .child(Textarea::new(&ta).small())
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                action_button(
                                    "skill-edit-cancel",
                                    tr(locale, "Cancel", "取消"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_cancel_edit.update(cx, |s, cx| {
                                        s.store.capabilities_ui.skills_editing = false;
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "skill-edit-save",
                                    tr(locale, "Save", "保存"),
                                    ControlTone::Primary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let val = ta_save.read(cx).value().to_string();
                                    st_save.update(cx, |s, cx| {
                                        s.save_editing_selected_skill(val, cx);
                                    });
                                }),
                            ),
                    ),
            )
        })
        .when(!is_editing, |col| {
            let trimmed_preview = markdown_preview.trim();
            col.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child("SKILL.md"),
                    )
                    .child(if trimmed_preview.is_empty() {
                        div()
                            .w_full()
                            .px_3()
                            .py_2p5()
                            .rounded_lg()
                            .bg(palette.bg_canvas)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No SKILL.md preview available (file missing or empty).",
                                "暂无 SKILL.md 正文预览（文件不存在或内容为空）。",
                            ))
                            .into_any_element()
                    } else {
                        div()
                            .id("skill-inspector-md-preview")
                            .w_full()
                            .max_h(px(220.0))
                            .overflow_y_scrollbar()
                            .p_3()
                            .rounded_lg()
                            .bg(palette.bg_canvas)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.micro)
                            .font_family(palette.mono_font_family)
                            .text_color(palette.text_secondary)
                            .child(
                                trimmed_preview
                                    .chars()
                                    .take(4000)
                                    .collect::<String>(),
                            )
                            .into_any_element()
                    }),
            )
        })
        // Delete section (QioQio-owned skills only)
        .when(!entry.read_only, |col| {
            let scope = entry.scope.unwrap_or(CapabilityScope::Global);
            let slug = entry.slug.clone();
            let dname = entry.name.clone();
            col.child(
                v_flex()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .gap_2()
                    .when(!is_confirming_this_delete, |c| {
                        c.child(
                            action_button(
                                "skill-delete-btn",
                                tr(locale, "Delete Skill", "删除 Skill"),
                                ControlTone::Danger,
                                ControlSize::Compact,
                                &pal,
                            )
                            .on_click(move |_, _, cx| {
                                let sl = slug.clone();
                                let dn = dname.clone();
                                st_del_req.update(cx, |s, cx| {
                                    s.store.capabilities_ui.confirm_delete_skill =
                                        Some((scope, sl, dn));
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .when(is_confirming_this_delete, |c| {
                        let del_target_name = entry.name.clone();
                        c.child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.danger)
                                .child(match locale {
                                    Locale::ZhCn => {
                                        format!("确定永久删除 QioQio Skill「${del_target_name}」及其目录？")
                                    }
                                    Locale::EnUs => format!(
                                        "Permanently delete QioQio skill “${del_target_name}” and its directory?"
                                    ),
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    action_button(
                                        "skill-delete-confirm",
                                        tr(locale, "Confirm Delete", "确认删除"),
                                        ControlTone::Danger,
                                        ControlSize::Compact,
                                        &pal,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_del_confirm.update(cx, |s, cx| {
                                            s.confirm_delete_skill(cx);
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "skill-delete-cancel",
                                        tr(locale, "Cancel", "取消"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        &pal,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_del_cancel.update(cx, |s, cx| {
                                            s.store.capabilities_ui.confirm_delete_skill = None;
                                            cx.notify();
                                        });
                                    }),
                                ),
                        )
                    }),
            )
        })
        .into_any_element()
}
