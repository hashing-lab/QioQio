use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{ContextChipKind, ToastLevel};
use crate::i18n::{UiText, t};
use crate::state::{AppState, FileTreeSearchMode};
use crate::theme::T3Palette;

#[derive(Clone, Debug)]
enum TreeEntry {
    Dir {
        full_path: String,
        name: String,
        depth: usize,
        expanded: bool,
    },
    File {
        rel_path: String,
        name: String,
        depth: usize,
        snippet: Option<String>,
    },
}

fn should_skip_path(path: &str) -> bool {
    path.split('/').any(|seg| {
        matches!(
            seg,
            ".git" | "target" | "node_modules" | ".next" | "dist" | "__pycache__"
        )
    })
}

fn collect_workspace_paths(app_state: &AppState) -> Vec<String> {
    let mut set: Vec<String> = app_state
        .store
        .workspace_files
        .iter()
        .filter(|p| !p.trim().is_empty() && !should_skip_path(p))
        .cloned()
        .collect();
    if set.is_empty() {
        for diff in app_state.store.active_diffs() {
            if !should_skip_path(&diff.path) && !set.contains(&diff.path) {
                set.push(diff.path.clone());
            }
        }
    }
    set.sort();
    set.dedup();
    set
}

fn build_tree_entries(paths: &[String], expanded: &HashSet<String>) -> Vec<TreeEntry> {
    #[derive(Default)]
    struct Node {
        dirs: BTreeMap<String, Node>,
        files: Vec<(String, String)>,
    }

    fn insert(node: &mut Node, parts: &[&str], full: &str) {
        if parts.len() <= 1 {
            if let Some(name) = parts.first() {
                node.files.push(((*name).to_owned(), full.to_owned()));
            }
            return;
        }
        let dir = parts[0].to_owned();
        let child = node.dirs.entry(dir).or_default();
        insert(child, &parts[1..], full);
    }

    fn flatten(
        node: &Node,
        prefix: &str,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<TreeEntry>,
    ) {
        for (dir_name, child) in &node.dirs {
            let full_path = if prefix.is_empty() {
                dir_name.clone()
            } else {
                format!("{prefix}/{dir_name}")
            };
            let is_exp = expanded.contains(&full_path);
            out.push(TreeEntry::Dir {
                full_path: full_path.clone(),
                name: dir_name.clone(),
                depth,
                expanded: is_exp,
            });
            if is_exp {
                flatten(child, &full_path, depth + 1, expanded, out);
            }
        }
        for (file_name, rel_path) in &node.files {
            out.push(TreeEntry::File {
                rel_path: rel_path.clone(),
                name: file_name.clone(),
                depth,
                snippet: None,
            });
        }
    }

    let mut root = Node::default();
    for path in paths {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if !parts.is_empty() {
            insert(&mut root, &parts, path);
        }
    }
    let mut out = Vec::new();
    flatten(&root, "", 0, expanded, &mut out);
    out
}

fn search_file_contents(
    workdir: Option<&Path>,
    paths: &[String],
    query_lower: &str,
) -> Vec<TreeEntry> {
    let mut out = Vec::new();
    let Some(root) = workdir else {
        for p in paths.iter().filter(|p| p.to_ascii_lowercase().contains(query_lower)).take(80) {
            let name = Path::new(p)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(p)
                .to_owned();
            out.push(TreeEntry::File {
                rel_path: p.clone(),
                name,
                depth: 0,
                snippet: None,
            });
        }
        return out;
    };

    for rel in paths.iter().take(120) {
        if rel.contains("..") {
            continue;
        }
        let abs = root.join(rel);
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 64 * 1024 {
            continue;
        }
        let Ok(raw) = std::fs::read(&abs) else {
            continue;
        };
        if raw.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&raw);
        for (line_idx, line) in text.lines().enumerate() {
            if line.to_ascii_lowercase().contains(query_lower) {
                let name = Path::new(rel)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(rel)
                    .to_owned();
                out.push(TreeEntry::File {
                    rel_path: rel.clone(),
                    name,
                    depth: 0,
                    snippet: Some(format!("L{}: {}", line_idx + 1, line.trim())),
                });
                break;
            }
        }
        if out.len() >= 60 {
            break;
        }
    }
    out
}

pub fn render_file_tree_panel(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let app_ref = app_state.read(cx);
    let store = &app_ref.store;
    let locale = store.active_locale();
    let mode = store.file_tree_search_mode;
    let query = store.file_tree_search.trim().to_owned();
    let query_lower = query.to_ascii_lowercase();
    let expanded = store.file_tree_expanded_dirs.clone();
    let preview_path = store.file_tree_preview_path.clone();
    let preview_content = store.file_tree_preview_content.clone();
    let highlighter = store.highlighter.clone();
    let all_paths = collect_workspace_paths(app_ref);
    let workdir = store.active_workdir();

    let entries: Vec<TreeEntry> = if query_lower.is_empty() {
        build_tree_entries(&all_paths, &expanded)
    } else if mode == FileTreeSearchMode::Content {
        search_file_contents(workdir.as_deref(), &all_paths, &query_lower)
    } else {
        all_paths
            .iter()
            .filter(|p| p.to_ascii_lowercase().contains(&query_lower))
            .take(150)
            .map(|p| {
                let name = Path::new(p)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(p)
                    .to_owned();
                TreeEntry::File {
                    rel_path: p.clone(),
                    name,
                    depth: 0,
                    snippet: None,
                }
            })
            .collect()
    };

    let st_name_mode = app_state.clone();
    let st_content_mode = app_state.clone();
    let st_refresh = app_state.clone();

    let mut dir_seq = 0usize;
    let mut file_seq = 0usize;

    v_flex()
        .id("file-tree-panel")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        // Mode switcher (Name | Content) + Refresh
        .child(
            h_flex()
                .px_3()
                .py_2()
                .gap_1p5()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .gap_1()
                        .p_0p5()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            Button::new("ft-mode-name")
                                .ghost()
                                .xsmall()
                                .label(t(locale, UiText::FileTreeModeName))
                                .when(mode == FileTreeSearchMode::Name, |b| {
                                    b.bg(palette.bg_row_active)
                                })
                                .on_click(move |_, _, cx| {
                                    st_name_mode.update(cx, |s, cx| {
                                        s.store.file_tree_search_mode = FileTreeSearchMode::Name;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("ft-mode-content")
                                .ghost()
                                .xsmall()
                                .label(t(locale, UiText::FileTreeModeContent))
                                .when(mode == FileTreeSearchMode::Content, |b| {
                                    b.bg(palette.bg_row_active)
                                })
                                .on_click(move |_, _, cx| {
                                    st_content_mode.update(cx, |s, cx| {
                                        s.store.file_tree_search_mode = FileTreeSearchMode::Content;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(format!("{}", all_paths.len())),
                        )
                        .child(
                            Button::new("ft-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::RefreshCw))
                                .tooltip(t(locale, UiText::ProvidersRefresh))
                                .on_click(move |_, _, cx| {
                                    st_refresh.update(cx, |s, cx| {
                                        s.refresh_live_git_diff(cx);
                                    });
                                }),
                        ),
                ),
        )
        // Search Input
        .child(
            div()
                .id("ft-search-wrap")
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(Input::new(search_input).small())
                .test_support(),
        )
        // Tree / Search Result List
        .child(
            div()
                .id("ft-list-container")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_flex()
                        .id("ft-tree-scroll")
                        .size_full()
                        .px_2()
                        .py_1p5()
                        .gap_0p5()
                        .overflow_y_scrollbar()
                        .when(entries.is_empty(), |col| {
                            col.child(
                                div()
                                    .py_8()
                                    .px_3()
                                    .text_center()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(t(locale, UiText::FileTreeEmptyHint)),
                            )
                        })
                        .children(entries.into_iter().map(|entry| match entry {
                            TreeEntry::Dir {
                                full_path,
                                name,
                                depth,
                                expanded,
                            } => {
                                let idx = dir_seq;
                                dir_seq += 1;
                                let st_dir = app_state.clone();
                                let dir_key = full_path.clone();
                                let indent = (depth as f32) * 12.0;
                                h_flex()
                                    .id(ElementId::Name(format!("ft-dir-{idx}").into()))
                                    .w_full()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .pl(px(8.0 + indent))
                                    .pr_2()
                                    .py_1()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, _, cx| {
                                        let key = dir_key.clone();
                                        st_dir.update(cx, |s, cx| {
                                            if !s.store.file_tree_expanded_dirs.remove(&key) {
                                                s.store.file_tree_expanded_dirs.insert(key);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        Icon::new(if expanded {
                                            LucideIcon::ChevronDown
                                        } else {
                                            LucideIcon::ChevronRight
                                        })
                                        .size(palette.icon(12.0))
                                        .text_color(palette.text_muted),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::Folder)
                                            .size(palette.icon(13.0))
                                            .text_color(palette.accent),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(palette.fonts.xs)
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(name),
                                    )
                                    .test_support()
                                    .into_any_element()
                            }
                            TreeEntry::File {
                                rel_path,
                                name,
                                depth,
                                snippet,
                            } => {
                                let idx = file_seq;
                                file_seq += 1;
                                let is_sel = preview_path.as_deref() == Some(rel_path.as_str());
                                let st_file = app_state.clone();
                                let path_click = rel_path.clone();
                                let indent = (depth as f32) * 12.0;

                                v_flex()
                                    .id(ElementId::Name(format!("ft-file-{idx}").into()))
                                    .w_full()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .pl(px(8.0 + indent))
                                    .pr_2()
                                    .py_1()
                                    .gap(px(1.0))
                                    .rounded_md()
                                    .bg(if is_sel {
                                        palette.bg_row_active
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| {
                                        if is_sel {
                                            s
                                        } else {
                                            s.bg(palette.bg_row_hover)
                                        }
                                    })
                                    .on_click(move |_, _, cx| {
                                        let p = path_click.clone();
                                        st_file.update(cx, |s, cx| {
                                            s.store.open_file_tree_preview(&p);
                                            cx.notify();
                                        });
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                Icon::new(LucideIcon::FileText)
                                                    .size(palette.icon(12.5))
                                                    .text_color(if is_sel {
                                                        palette.accent
                                                    } else {
                                                        palette.text_muted
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(if query_lower.is_empty() {
                                                        name
                                                    } else {
                                                        rel_path.clone()
                                                    }),
                                            ),
                                    )
                                    .when_some(snippet, |col, snip| {
                                        col.child(
                                            div()
                                                .pl(px(18.0))
                                                .text_size(palette.fonts.micro)
                                                .text_color(palette.text_muted)
                                                .truncate()
                                                .child(snip),
                                        )
                                    })
                                    .test_support()
                                    .into_any_element()
                            }
                        })),
                )
                .test_support(),
        )
        // Read-only Syntax Preview + @ Mention CTA
        .when_some(preview_path, |panel, path| {
            let ext = Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let code_str = preview_content.unwrap_or_default();
            let highlighted = highlighter.highlight(ext, &code_str);
            let st_close = app_state.clone();
            let st_mention = app_state.clone();
            let cmp_mention = composer_input.clone();
            let mention_path = path.clone();

            panel.child(
                v_flex()
                    .id("ft-preview-card")
                    .h(px(230.0))
                    .w_full()
                    .min_w_0()
                    .flex_shrink_0()
                    .bg(palette.bg_surface)
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .bg(palette.bg_surface_elevated)
                            .border_b_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(path),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .flex_shrink_0()
                                    .child(
                                        Button::new("ft-mention-file")
                                            .primary()
                                            .xsmall()
                                            .label(t(locale, UiText::FileTreeMentionBtn))
                                            .on_click(move |_, window, cx| {
                                                let existing = cmp_mention.read(cx).value().to_string();
                                                let next = if existing.trim().is_empty() {
                                                    format!("@{} ", mention_path)
                                                } else if existing.ends_with(char::is_whitespace) {
                                                    format!("{existing}@{} ", mention_path)
                                                } else {
                                                    format!("{existing} @{} ", mention_path)
                                                };
                                                cmp_mention.update(cx, |i, cx| {
                                                    i.set_value(next, window, cx);
                                                });
                                                let basename = Path::new(&mention_path)
                                                    .file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or(&mention_path)
                                                    .to_owned();
                                                let detail = mention_path.clone();
                                                st_mention.update(cx, |s, cx| {
                                                    s.store.add_composer_chip(
                                                        ContextChipKind::File,
                                                        &basename,
                                                        &detail,
                                                    );
                                                    s.store.push_toast(
                                                        ToastLevel::Info,
                                                        t(s.store.active_locale(), UiText::FileTreeMentionBtn),
                                                        Some(detail),
                                                    );
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("ft-preview-close")
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::new(LucideIcon::X))
                                            .on_click(move |_, _, cx| {
                                                st_close.update(cx, |s, cx| {
                                                    s.store.file_tree_preview_path = None;
                                                    s.store.file_tree_preview_content = None;
                                                    cx.notify();
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("ft-preview-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .bg(palette.bg_code)
                            .overflow_y_scrollbar()
                            .children(code_str.lines().take(120).enumerate().map(|(idx, line)| {
                                let tokens = highlighted
                                    .get(idx)
                                    .map(|l| l.tokens.clone())
                                    .unwrap_or_default();
                                h_flex()
                                    .gap_2()
                                    .text_size(palette.fonts.micro)
                                    .child(
                                        div()
                                            .w(px(26.0))
                                            .flex_shrink_0()
                                            .text_right()
                                            .text_color(palette.text_muted)
                                            .child(format!("{}", idx + 1)),
                                    )
                                    .child(if tokens.is_empty() {
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(line.to_owned())
                                            .into_any_element()
                                    } else {
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .children(tokens.into_iter().map(|tok| {
                                                div()
                                                    .text_color(palette.syntax_color(tok.scope))
                                                    .child(tok.text)
                                            }))
                                            .into_any_element()
                                    })
                            })),
                    )
                    .test_support(),
            )
        })
        .test_support()
}
