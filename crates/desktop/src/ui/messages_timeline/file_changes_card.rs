//! Turn-end / session-end expandable file changes summary card rendered at the bottom of
//! the latest completed assistant turn (above the minimalist footer), mirroring modern
//! coding-agent diff review cards.

use std::collections::HashSet;
use std::path::Path;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{DiffFile, DiffScope, RightDockTab, ToolKind, ToolStatus, WorkLogEntry};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::state::app_state::right_tabs::DockItem;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label};
use crate::ui::file_icons::{render_file_type_icon, strip_path_line_suffix};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionChangedFileEntry {
    pub rel_path: String,
    pub file_name: String,
    pub parent_dir: String,
    pub diff_file_id: Option<String>,
    pub added: Option<usize>,
    pub removed: Option<usize>,
}

fn split_name_and_parent(rel_path: &str) -> (String, String) {
    let trimmed = rel_path.trim().trim_start_matches("./").trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((parent, name)) if !name.is_empty() => (name.to_owned(), parent.to_owned()),
        _ => (trimmed.to_owned(), String::new()),
    }
}

fn normalize_write_target_rel(raw: &str, project_root: Option<&str>) -> Option<String> {
    let mut candidate = raw.trim();
    for prefix in ["File ", "Write ", "Edit ", "Patch "] {
        if let Some(rest) = candidate.strip_prefix(prefix) {
            candidate = rest.trim();
        }
    }
    let candidate = strip_path_line_suffix(candidate)
        .trim_matches('"')
        .trim_matches('\'')
        .trim();
    if candidate.is_empty() || candidate.contains('\n') {
        return None;
    }
    let normalized = if candidate.starts_with('/') {
        let root = project_root.map(Path::new)?;
        let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let p = Path::new(candidate);
        let p_canon = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let rel = p_canon
            .strip_prefix(&root_canon)
            .or_else(|_| p.strip_prefix(root))
            .ok()?;
        rel.to_string_lossy().replace('\\', "/")
    } else {
        candidate.trim_start_matches("./").replace('\\', "/")
    };
    if normalized.is_empty() || normalized.starts_with("..") || normalized.contains("/../") {
        return None;
    }
    if let Some(root) = project_root {
        let abs = Path::new(root).join(&normalized);
        if abs.exists() && abs.is_dir() {
            return None;
        }
    }
    Some(normalized)
}

/// Collects session-end changed file entries from live Git diffs (preferred) or falls back
/// to completed write/edit tool records from the turn's work log for non-Git workspaces.
pub(super) fn collect_session_changed_files(
    diffs: &[DiffFile],
    work_log: &[WorkLogEntry],
    project_root: Option<&str>,
) -> Vec<SessionChangedFileEntry> {
    if !diffs.is_empty() {
        return diffs
            .iter()
            .filter(|f| !f.path.trim().is_empty())
            .map(|f| {
                let (file_name, parent_dir) = split_name_and_parent(&f.path);
                SessionChangedFileEntry {
                    rel_path: f.path.clone(),
                    file_name,
                    parent_dir,
                    diff_file_id: Some(f.id.clone()),
                    added: Some(f.added),
                    removed: Some(f.removed),
                }
            })
            .collect();
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in work_log {
        if entry.kind != ToolKind::Write || entry.status != ToolStatus::Success {
            continue;
        }
        let Some(rel_path) = normalize_write_target_rel(&entry.target, project_root) else {
            continue;
        };
        if !seen.insert(rel_path.clone()) {
            continue;
        }
        let (file_name, parent_dir) = split_name_and_parent(&rel_path);
        out.push(SessionChangedFileEntry {
            rel_path,
            file_name,
            parent_dir,
            diff_file_id: None,
            added: None,
            removed: None,
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_session_file_changes_card(
    app_state: &Entity<AppState>,
    turn_id: &str,
    thread_id: Option<&str>,
    entries: Vec<SessionChangedFileEntry>,
    collapsed: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> AnyElement {
    if entries.is_empty() {
        return div().into_any_element();
    }

    let count = entries.len();
    let has_git_stats = entries.iter().any(|e| e.added.is_some() || e.removed.is_some());
    let total_added: usize = entries.iter().filter_map(|e| e.added).sum();
    let total_removed: usize = entries.iter().filter_map(|e| e.removed).sum();

    let count_label = match locale {
        Locale::EnUs if count == 1 => "1 file changed".to_owned(),
        Locale::EnUs => format!("{count} files changed"),
        Locale::ZhCn => format!("{count} 个文件变更"),
    };

    let st_toggle = app_state.clone();
    let tid_toggle = thread_id.map(str::to_owned);
    let st_review = app_state.clone();
    let first_rel_path = entries[0].rel_path.clone();

    v_flex()
        .id(ElementId::Name(format!("session-changes-card-{turn_id}").into()))
        .w_full()
        .min_w_0()
        .mt_2()
        .rounded_xl()
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.bg_surface)
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .id(ElementId::Name(
                            format!("session-changes-toggle-{turn_id}").into(),
                        ))
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .items_center()
                        .gap_2()
                        .rounded_md()
                        .py_0p5()
                        .hover(|s| s.opacity(0.85))
                        .on_click(move |_, _, cx| {
                            let tid = tid_toggle.clone();
                            st_toggle.update(cx, |s, cx| {
                                let key = tid
                                    .or_else(|| s.store.active_thread_id.clone())
                                    .unwrap_or_default();
                                if !s.store.session_changes_collapsed.remove(&key) {
                                    s.store.session_changes_collapsed.insert(key);
                                }
                                cx.notify();
                            });
                        })
                        .child(
                            inline_label(count_label, palette.fonts.xs, palette)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .whitespace_nowrap(),
                        )
                        .when(has_git_stats, |row| {
                            row.child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        inline_label(
                                            format!("+{total_added}"),
                                            palette.fonts.xs,
                                            palette,
                                        )
                                        .font_family(palette.mono_font_family)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.diff_add_fg),
                                    )
                                    .child(
                                        inline_label(
                                            format!("-{total_removed}"),
                                            palette.fonts.xs,
                                            palette,
                                        )
                                        .font_family(palette.mono_font_family)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.diff_del_fg),
                                    ),
                            )
                        })
                        .child(
                            Icon::new(if collapsed {
                                LucideIcon::ChevronRight
                            } else {
                                LucideIcon::ChevronDown
                            })
                            .size(palette.icon(12.5))
                            .text_color(palette.text_muted),
                        )
                        .test_support(),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("session-changes-review-{turn_id}").into()),
                        tr(locale, "Review", "审阅变更"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::FileDiff))
                    .on_click(move |_, _, cx| {
                        let first = first_rel_path.clone();
                        st_review.update(cx, |s, cx| {
                            if has_git_stats {
                                s.store.diff_scope = DiffScope::Uncommitted;
                                s.store.activate_dock_item(DockItem::Tool(RightDockTab::Diff));
                                s.refresh_live_git_diff(cx);
                            } else {
                                s.store.open_file_tree_preview(&first);
                            }
                            cx.notify();
                        });
                    }),
                ),
        )
        .when(!collapsed, |card| {
            card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(
                        v_flex()
                            .id(ElementId::Name(
                                format!("session-changes-list-{turn_id}").into(),
                            ))
                            .w_full()
                            .min_w_0()
                            .max_h(px(236.0))
                            .py_1()
                            .overflow_y_scrollbar()
                            .children(entries.into_iter().enumerate().map(|(idx, entry)| {
                                let st_row = app_state.clone();
                                let diff_id = entry.diff_file_id.clone();
                                let rel_click = entry.rel_path.clone();
                                let tip = match locale {
                                    Locale::EnUs if diff_id.is_some() => {
                                        format!("{} · Click to inspect diff", entry.rel_path)
                                    }
                                    Locale::EnUs => {
                                        format!("{} · Click to preview file", entry.rel_path)
                                    }
                                    Locale::ZhCn if diff_id.is_some() => {
                                        format!("{} · 点击查看变更", entry.rel_path)
                                    }
                                    Locale::ZhCn => {
                                        format!("{} · 点击预览文件", entry.rel_path)
                                    }
                                };
                                h_flex()
                                    .id(ElementId::Name(
                                        format!("session-changes-row-{turn_id}-{idx}").into(),
                                    ))
                                    .w_full()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .px_3()
                                    .py_1p5()
                                    .gap_2()
                                    .items_center()
                                    .justify_between()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(tip.clone()).build(window, cx)
                                    })
                                    .on_click(move |_, _, cx| {
                                        let fid = diff_id.clone();
                                        let rel = rel_click.clone();
                                        st_row.update(cx, |s, cx| {
                                            if let Some(file_id) = fid {
                                                s.store.diff_scope = DiffScope::Uncommitted;
                                                s.store.selected_diff_file_id = Some(file_id);
                                                s.store.activate_dock_item(DockItem::Tool(
                                                    RightDockTab::Diff,
                                                ));
                                            } else {
                                                s.store.open_file_tree_preview(&rel);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .overflow_hidden()
                                            .child(render_file_type_icon(
                                                &entry.rel_path,
                                                palette.icon(13.5),
                                                palette,
                                            ))
                                            .child(
                                                inline_label(
                                                    entry.file_name,
                                                    palette.fonts.xs,
                                                    palette,
                                                )
                                                .flex_shrink_0()
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary),
                                            )
                                            .when(!entry.parent_dir.is_empty(), |r| {
                                                r.child(
                                                    inline_label(
                                                        entry.parent_dir,
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_color(palette.text_muted),
                                                )
                                            }),
                                    )
                                    .when(entry.added.is_some() || entry.removed.is_some(), |r| {
                                        r.child(
                                            h_flex()
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    inline_label(
                                                        format!("+{}", entry.added.unwrap_or(0)),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_family(palette.mono_font_family)
                                                    .text_color(palette.diff_add_fg),
                                                )
                                                .child(
                                                    inline_label(
                                                        format!("-{}", entry.removed.unwrap_or(0)),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .font_family(palette.mono_font_family)
                                                    .text_color(palette.diff_del_fg),
                                                ),
                                        )
                                    })
                                    .test_support()
                            })),
                    ),
            )
        })
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileChangeStatus;

    #[test]
    fn collects_git_diffs_with_split_filename_and_parent() {
        let diffs = vec![DiffFile {
            id: "f-1".into(),
            path: "crates/cli/src/wiring/llm.rs".into(),
            status: FileChangeStatus::Modified,
            staged: false,
            language: "rust".into(),
            added: 278,
            removed: 21,
            hunks: vec![],
            checkpoint_turn: None,
        }];
        let out = collect_session_changed_files(&diffs, &[], None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].file_name, "llm.rs");
        assert_eq!(out[0].parent_dir, "crates/cli/src/wiring");
        assert_eq!(out[0].added, Some(278));
        assert_eq!(out[0].removed, Some(21));
        assert_eq!(out[0].diff_file_id.as_deref(), Some("f-1"));
    }

    #[test]
    fn falls_back_to_completed_write_work_log_entries_for_non_git_workspace() {
        let work_log = vec![
            WorkLogEntry {
                id: "w-1".into(),
                kind: ToolKind::Write,
                title: "Write".into(),
                target: "File audit/AUDIT_REPORT.md".into(),
                status: ToolStatus::Success,
                duration_ms: 12,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
            WorkLogEntry {
                id: "w-2".into(),
                kind: ToolKind::Write,
                title: "Write".into(),
                target: "audit/AUDIT_REPORT.md".into(),
                status: ToolStatus::Success,
                duration_ms: 10,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
            WorkLogEntry {
                id: "w-3".into(),
                kind: ToolKind::Read,
                title: "Read".into(),
                target: "audit/metadata.json".into(),
                status: ToolStatus::Success,
                duration_ms: 5,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        ];
        let out = collect_session_changed_files(&[], &work_log, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rel_path, "audit/AUDIT_REPORT.md");
        assert_eq!(out[0].file_name, "AUDIT_REPORT.md");
        assert_eq!(out[0].parent_dir, "audit");
        assert!(out[0].diff_file_id.is_none());
    }
}
