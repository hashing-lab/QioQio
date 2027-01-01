use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{ContextChipKind, NO_PROJECT_ID};
use crate::i18n::{UiText, t, tr};
use crate::state::app_state::session_files::{
    SessionFileGroup, group_session_touched_files, suggest_project_for_session_files,
};
use crate::state::{AppState, FileTreeSearchMode};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
};

const CONTENT_SEARCH_FILE_CAP: usize = 120;
const CONTENT_SEARCH_RESULT_CAP: usize = 60;
const CONTENT_SEARCH_CACHE_TTL: Duration = Duration::from_secs(8);
const FOCUSED_DIR_CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_MAX_ENTRIES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ContentSearchCacheKey {
    workdir: Option<PathBuf>,
    paths_len: usize,
    first_path: String,
    last_path: String,
    query_lower: String,
}

#[derive(Clone, Debug)]
struct ContentSearchCacheEntry {
    at: Instant,
    entries: Vec<TreeEntry>,
    truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FocusedDirCacheKey {
    workdir: Option<PathBuf>,
    norm_dir: String,
    paths_len: usize,
}

#[derive(Clone, Debug)]
struct FocusedDirCacheEntry {
    at: Instant,
    entries: Vec<TreeEntry>,
}

fn content_search_cache() -> &'static Mutex<HashMap<ContentSearchCacheKey, ContentSearchCacheEntry>>
{
    static CACHE: OnceLock<Mutex<HashMap<ContentSearchCacheKey, ContentSearchCacheEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn focused_dir_cache() -> &'static Mutex<HashMap<FocusedDirCacheKey, FocusedDirCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<FocusedDirCacheKey, FocusedDirCacheEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn invalidate_file_tree_caches() {
    content_search_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    focused_dir_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

fn mention_path_in_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    mention_path: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let return_to_chat = app_state.read(cx).store.file_preview_expansion() == Some(true);
    composer_input.update(cx, |input, cx| {
        let existing = input.value();
        // Edit in place so an existing paste capsule keeps its token and undo data.
        let end = existing.len();
        let clear_blank = !return_to_chat && existing.trim().is_empty();
        let gap = if clear_blank || end == 0 || existing.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let start = if clear_blank { 0 } else { end };
        input.set_selected_range(start..end, cx);
        input.insert(format!("{gap}@{mention_path} "), window, cx);
        if return_to_chat {
            input.focus(window, cx);
        }
    });
    let basename = Path::new(mention_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(mention_path)
        .to_owned();
    let detail = mention_path.to_owned();
    app_state.update(cx, |s, cx| {
        if return_to_chat {
            s.store.set_file_preview_expanded(false);
        }
        s.store
            .add_composer_chip(ContextChipKind::File, &basename, &detail);
        cx.notify();
    });
}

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

fn collect_workspace_paths(app_state: &AppState) -> (Vec<String>, bool) {
    let store = &app_state.store;
    let source_matches = store.workspace_files_source.as_ref().is_none_or(|(id, _)| {
        store.active_thread_id.as_deref() == Some(id.as_str())
    });
    let mut set: Vec<String> = store
        .workspace_files
        .iter()
        .filter(|p| source_matches && !p.trim().is_empty() && !should_skip_path(p))
        .cloned()
        .collect();
    if set.is_empty() {
        for diff in app_state.store.active_diffs() {
            if !should_skip_path(&diff.path) && !set.contains(&diff.path) {
                set.push(diff.path.clone());
            }
        }
    }
    if set.is_empty()
        && store.session_touched_files_source.as_deref() == store.active_thread_id.as_deref()
        && !store.session_touched_files.is_empty()
    {
        return (store.session_touched_files.clone(), true);
    }
    set.sort();
    set.dedup();
    (set, false)
}

fn build_session_touched_tree_entries(
    groups: &[SessionFileGroup],
    expanded: &HashSet<String>,
) -> Vec<TreeEntry> {
    #[derive(Default)]
    struct Node {
        dirs: BTreeMap<String, Node>,
        files: Vec<(String, String)>,
    }

    fn insert(node: &mut Node, parts: &[&str], abs_path: &str) {
        if parts.len() <= 1 {
            if let Some(name) = parts.first() {
                node.files.push(((*name).to_owned(), abs_path.to_owned()));
            }
            return;
        }
        let child = node.dirs.entry(parts[0].to_owned()).or_default();
        insert(child, &parts[1..], abs_path);
    }

    fn flatten(
        node: &Node,
        key_prefix: &str,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<TreeEntry>,
    ) {
        for (dir_name, child) in &node.dirs {
            let full_path = format!("{key_prefix}/{dir_name}");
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
        for (file_name, abs_path) in &node.files {
            out.push(TreeEntry::File {
                rel_path: abs_path.clone(),
                name: file_name.clone(),
                depth,
                snippet: None,
            });
        }
    }

    let mut out = Vec::new();
    for group in groups {
        let is_exp = expanded.contains(&group.dir_key);
        out.push(TreeEntry::Dir {
            full_path: group.dir_key.clone(),
            name: group.label.clone(),
            depth: 0,
            expanded: is_exp,
        });
        if is_exp {
            let mut root = Node::default();
            for (rel, abs) in &group.files {
                let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
                if !parts.is_empty() {
                    insert(&mut root, &parts, abs);
                }
            }
            flatten(&root, &group.dir_key, 1, expanded, &mut out);
        }
    }
    out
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

fn search_file_contents_cached(
    workdir: Option<&Path>,
    paths: &[String],
    query_lower: &str,
) -> (Vec<TreeEntry>, bool) {
    let key = ContentSearchCacheKey {
        workdir: workdir.map(Path::to_path_buf),
        paths_len: paths.len(),
        first_path: paths.first().cloned().unwrap_or_default(),
        last_path: paths.last().cloned().unwrap_or_default(),
        query_lower: query_lower.to_owned(),
    };
    {
        let cache = content_search_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.get(&key)
            && hit.at.elapsed() < CONTENT_SEARCH_CACHE_TTL
        {
            return (hit.entries.clone(), hit.truncated);
        }
    }

    let (entries, truncated) = search_file_contents_uncached(workdir, paths, query_lower);
    let mut cache = content_search_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= CACHE_MAX_ENTRIES {
        cache.clear();
    }
    cache.insert(
        key,
        ContentSearchCacheEntry {
            at: Instant::now(),
            entries: entries.clone(),
            truncated,
        },
    );
    (entries, truncated)
}

fn search_file_contents_uncached(
    workdir: Option<&Path>,
    paths: &[String],
    query_lower: &str,
) -> (Vec<TreeEntry>, bool) {
    let mut out = Vec::new();
    let any_absolute = paths.iter().any(|p| Path::new(p).is_absolute());
    if workdir.is_none() && !any_absolute {
        let mut truncated = false;
        for p in paths.iter().filter(|p| p.to_lowercase().contains(query_lower)) {
            if out.len() >= 80 {
                truncated = true;
                break;
            }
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
        return (out, truncated);
    }

    let mut truncated = paths.len() > CONTENT_SEARCH_FILE_CAP;
    for rel in paths.iter().take(CONTENT_SEARCH_FILE_CAP) {
        if rel.contains("..") {
            continue;
        }
        let abs = if Path::new(rel).is_absolute() {
            PathBuf::from(rel)
        } else if let Some(root) = workdir {
            root.join(rel)
        } else {
            continue;
        };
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
            if line.to_lowercase().contains(query_lower) {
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
        if out.len() >= CONTENT_SEARCH_RESULT_CAP {
            truncated = true;
            break;
        }
    }
    (out, truncated)
}

fn build_focused_dir_entries_cached(
    workdir: Option<&Path>,
    focus_dir: &str,
    workspace_paths: &[String],
) -> Vec<TreeEntry> {
    let norm = focus_dir.trim().trim_start_matches("./").trim_end_matches('/');
    let key = FocusedDirCacheKey {
        workdir: workdir.map(Path::to_path_buf),
        norm_dir: norm.to_owned(),
        paths_len: workspace_paths.len(),
    };
    {
        let cache = focused_dir_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.get(&key)
            && hit.at.elapsed() < FOCUSED_DIR_CACHE_TTL
        {
            return hit.entries.clone();
        }
    }

    let entries = build_focused_dir_entries_uncached(workdir, norm, workspace_paths);
    let mut cache = focused_dir_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= CACHE_MAX_ENTRIES {
        cache.clear();
    }
    cache.insert(
        key,
        FocusedDirCacheEntry {
            at: Instant::now(),
            entries: entries.clone(),
        },
    );
    entries
}

fn build_focused_dir_entries_uncached(
    workdir: Option<&Path>,
    norm: &str,
    workspace_paths: &[String],
) -> Vec<TreeEntry> {
    let mut dirs: Vec<(String, String)> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();

    if let Some(root) = workdir {
        let abs = root.join(norm);
        if let Ok(read_dir) = std::fs::read_dir(&abs) {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.is_empty() || should_skip_path(&name) {
                    continue;
                }
                let rel = format!("{norm}/{name}");
                let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
                if is_dir {
                    dirs.push((name, rel));
                } else {
                    files.push((name, rel));
                }
            }
        }
    }

    if dirs.is_empty() && files.is_empty() {
        let prefix = format!("{norm}/");
        let mut seen_dirs = HashSet::new();
        for p in workspace_paths {
            let Some(rest) = p.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((sub, _)) = rest.split_once('/') {
                if seen_dirs.insert(sub.to_owned()) {
                    dirs.push((sub.to_owned(), format!("{norm}/{sub}")));
                }
            } else if !rest.is_empty() {
                files.push((rest.to_owned(), p.clone()));
            }
        }
    }

    dirs.sort_by_key(|(n, _)| n.to_ascii_lowercase());
    files.sort_by_key(|(n, _)| n.to_ascii_lowercase());

    let mut out = Vec::with_capacity(dirs.len() + files.len());
    for (name, full_path) in dirs {
        out.push(TreeEntry::Dir {
            full_path,
            name,
            depth: 0,
            expanded: false,
        });
    }
    for (name, rel_path) in files {
        out.push(TreeEntry::File {
            rel_path,
            name,
            depth: 0,
            snippet: None,
        });
    }
    out
}

pub fn render_file_tree_panel(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    composer_input: &Entity<TextareaState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let app_ref = app_state.read(cx);
    let store = &app_ref.store;
    let locale = store.active_locale();
    let mode = store.file_tree_search_mode;
    let query = store.file_tree_search.trim().to_owned();
    let query_lower = query.to_lowercase();
    let expanded = store.file_tree_expanded_dirs.clone();
    let focus_dir = store.file_tree_focus_dir.clone();
    let preview_path = store.file_tree_preview_path.clone();
    if let Some(path) = preview_path.clone() {
        return render_file_document(app_state, composer_input, path, palette, window, cx)
            .into_any_element();
    }
    let (all_paths, is_session_touched_fallback) = collect_workspace_paths(app_ref);
    let workdir = store.active_workdir();
    let suggested_bind_project = if is_session_touched_fallback
        && store.active_thread().is_some_and(|t| {
            t.project_id == NO_PROJECT_ID
                && !t.status.is_active_work()
                && !store.is_local_session_busy(&t.id)
        }) {
        suggest_project_for_session_files(&all_paths, &store.projects)
            .map(|p| (p.id.clone(), p.name.clone()))
    } else {
        None
    };
    let active_tid_for_bind = store.active_thread_id.clone();

    let is_focused_dir = focus_dir.is_some() && query_lower.is_empty() && !is_session_touched_fallback;
    let mut content_search_truncated = false;
    let entries: Vec<TreeEntry> = if let Some(ref dir) = focus_dir
        && query_lower.is_empty()
        && !is_session_touched_fallback
    {
        build_focused_dir_entries_cached(workdir.as_deref(), dir, &all_paths)
    } else if query_lower.is_empty() && is_session_touched_fallback {
        let groups = group_session_touched_files(&all_paths, &store.projects);
        build_session_touched_tree_entries(&groups, &expanded)
    } else if query_lower.is_empty() {
        build_tree_entries(&all_paths, &expanded)
    } else if mode == FileTreeSearchMode::Content {
        let (found, truncated) = search_file_contents_cached(workdir.as_deref(), &all_paths, &query_lower);
        content_search_truncated = truncated;
        found
    } else {
        all_paths
            .iter()
            .filter(|p| p.to_lowercase().contains(&query_lower))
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

    let count_label = if query_lower.is_empty() {
        format!("{}", all_paths.len())
    } else {
        format!("{}/{}", entries.len(), all_paths.len())
    };

    let (empty_id, empty_hint) = if all_paths.is_empty() {
        ("ft-empty-workspace", UiText::FileTreeNoFiles)
    } else {
        ("ft-no-matches", UiText::FileTreeEmptyHint)
    };
    let st_mode_seg = app_state.clone();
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
                .child(segmented_control(
                    "ft-mode-seg",
                    vec![
                        SegmentedOption {
                            id: ElementId::Name("ft-mode-name".into()),
                            label: t(locale, UiText::FileTreeModeName).into(),
                            icon: None,
                        },
                        SegmentedOption {
                            id: ElementId::Name("ft-mode-content".into()),
                            label: t(locale, UiText::FileTreeModeContent).into(),
                            icon: None,
                        },
                    ],
                    usize::from(mode == FileTreeSearchMode::Content),
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        let next_mode = if idx == 0 {
                            FileTreeSearchMode::Name
                        } else {
                            FileTreeSearchMode::Content
                        };
                        st_mode_seg.update(cx, |s, cx| {
                            s.store.file_tree_search_mode = next_mode;
                            cx.notify();
                        });
                    },
                ))
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(count_label),
                        )
                        .child(
                            icon_button(
                                "ft-refresh",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(t(locale, UiText::ProvidersRefresh))
                            .on_click(move |_, _, cx| {
                                invalidate_file_tree_caches();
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
                .child(crate::ui::context_menu::with_input_edit_context_menu(
                    Input::new(search_input).small().cleanable(true),
                    search_input,
                    app_state,
                ))
                .test_support(),
        )
        // Content search cap hint
        .when(content_search_truncated, |col| {
            col.child(
                div()
                    .id("ft-content-cap-hint")
                    .w_full()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .bg(palette.bg_surface)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .truncate()
                    .child(tr(
                        locale,
                        "Scanned first 120 files (showing up to 60 matches).",
                        "已扫描前 120 个文件（最多显示 60 条匹配）。",
                    )),
            )
        })
        // Session-touched external files fallback bar (when thread workspace has no files)
        .when(is_session_touched_fallback, |col| {
            let st_bind = app_state.clone();
            col.child(
                h_flex()
                    .id("ft-session-files-bar")
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .bg(palette.bg_surface)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::FolderOpen)
                                    .size(palette.icon(12.0))
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                crate::ui::controls::inline_label(
                                    tr(locale, "Session-touched files", "对话触达的外部文件"),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(palette.text_muted),
                            ),
                    )
                    .when_some(
                        suggested_bind_project.clone().zip(active_tid_for_bind.clone()),
                        |row, ((pid, pname), tid)| {
                            let label = match locale {
                                crate::i18n::Locale::EnUs => format!("Move to {pname}"),
                                crate::i18n::Locale::ZhCn => format!("归入 {pname}"),
                            };
                            row.child(
                                action_button(
                                    "ft-bind-suggested-project",
                                    label.clone(),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .max_w(px(160.0))
                                .min_w_0()
                                .overflow_hidden()
                                .tooltip(label)
                                .px_2()
                                .on_click(move |_, _, cx| {
                                    let t = tid.clone();
                                    let p = pid.clone();
                                    st_bind.update(cx, |s, cx| {
                                        s.move_thread_to_project_live(&t, &p, cx);
                                    });
                                }),
                            )
                        },
                    )
                    .test_support(),
            )
        })
        // Focused directory breadcrumb bar (when opened from a Markdown directory link)
        .when_some(focus_dir.clone(), |col, cur_dir| {
            let st_all = app_state.clone();
            let st_up = app_state.clone();
            let parent_dir = cur_dir
                .rsplit_once('/')
                .map(|(p, _)| p.to_owned())
                .filter(|p| !p.is_empty());
            col.child(
                h_flex()
                    .id("ft-focus-dir-bar")
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_1p5()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .bg(palette.bg_surface)
                    .child(
                        h_flex()
                            .id("ft-focus-dir-back")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px_1p5()
                            .py_0p5()
                            .gap_1()
                            .items_center()
                            .rounded_sm()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, _, cx| {
                                st_all.update(cx, |s, cx| {
                                    s.store.file_tree_focus_dir = None;
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(LucideIcon::ArrowLeft)
                                    .size(palette.icon(11.5))
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                crate::ui::controls::inline_label(
                                    tr(locale, "All", "全部"),
                                    palette.fonts.micro,
                                    palette,
                                )
                                .text_color(palette.text_secondary),
                            )
                            .test_support(),
                    )
                    .when_some(parent_dir, |row, parent| {
                        let up_tip = tr(locale, "Parent directory", "上一级目录");
                        row.child(
                            icon_button(
                                "ft-focus-dir-up",
                                LucideIcon::CornerLeftUp,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(up_tip)
                            .tooltip(up_tip)
                            .on_click(move |_, _, cx| {
                                let p = parent.clone();
                                st_up.update(cx, |s, cx| {
                                    s.store.file_tree_focus_dir = Some(p);
                                    cx.notify();
                                });
                            }),
                        )
                    })
                    .child(
                        Icon::new(LucideIcon::FolderOpen)
                            .size(palette.icon(12.5))
                            .text_color(palette.accent),
                    )
                    .child(
                        crate::ui::controls::inline_label(
                            format!("{cur_dir}/"),
                            palette.fonts.micro,
                            palette,
                        )
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary),
                    )
                    .test_support(),
            )
        })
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
                                    .id(empty_id)
                                    .child(t(locale, empty_hint))
                                    .test_support(),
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
                                let st_ctx = app_state.clone();
                                let cmp_ctx = composer_input.clone();
                                let dir_key = full_path.clone();
                                let dir_copy = full_path.clone();
                                let dir_mention = full_path;
                                let indent = ((depth as f32) * 12.0).min(96.0);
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
                                            s.expand_remote_dir_live(key, is_focused_dir, cx);
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        cx.stop_propagation();
                                        let p_copy = dir_copy.clone();
                                        let p_mention = dir_mention.clone();
                                        let st_m = st_ctx.clone();
                                        let cmp_m = cmp_ctx.clone();
                                        let st_col = st_ctx.clone();
                                        let menu = ContextMenuBuilder::new("ft-dir-menu")
                                            .item(
                                                "ft-ctx-copy-path",
                                                tr(locale, "Copy path", "复制路径"),
                                                Some(LucideIcon::Copy),
                                                move |_, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                                        p_copy.clone(),
                                                    ));
                                                },
                                            )
                                            .item(
                                                "ft-ctx-mention",
                                                tr(locale, "Mention @folder in chat", "在对话中引用 @目录"),
                                                Some(LucideIcon::AtSign),
                                                move |window, cx| {
                                                    mention_path_in_composer(
                                                        &st_m,
                                                        &cmp_m,
                                                        &p_mention,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                            .separator()
                                            .item(
                                                "ft-ctx-collapse-all",
                                                tr(locale, "Collapse all", "全部折叠"),
                                                Some(LucideIcon::ChevronsDownUp),
                                                move |_, cx| {
                                                    st_col.update(cx, |s, cx| {
                                                        s.store.file_tree_expanded_dirs.clear();
                                                        cx.notify();
                                                    });
                                                },
                                            );
                                        open_context_menu(&st_ctx, ev.position, menu, window, cx);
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
                                        crate::ui::controls::inline_label(name, palette.fonts.xs, palette)
                                            .flex_1()
                                            .min_w_0()
                                            .text_color(palette.text_primary)
                                            .truncate(),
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
                                let st_ctx = app_state.clone();
                                let cmp_ctx = composer_input.clone();
                                let path_click = rel_path.clone();
                                let path_copy = rel_path.clone();
                                let path_mention = rel_path.clone();
                                let indent = ((depth as f32) * 12.0).min(96.0);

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
                                            s.open_file_preview_live(&p, &[], cx);
                                        });
                                    })
                                    .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                        cx.stop_propagation();
                                        let p_copy = path_copy.clone();
                                        let p_mention = path_mention.clone();
                                        let st_m = st_ctx.clone();
                                        let cmp_m = cmp_ctx.clone();
                                        let st_col = st_ctx.clone();
                                        let menu = ContextMenuBuilder::new("ft-file-menu")
                                            .item(
                                                "ft-ctx-copy-path",
                                                tr(locale, "Copy path", "复制路径"),
                                                Some(LucideIcon::Copy),
                                                move |_, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                                        p_copy.clone(),
                                                    ));
                                                },
                                            )
                                            .item(
                                                "ft-ctx-mention",
                                                tr(locale, "Mention @file in chat", "在对话中引用 @文件"),
                                                Some(LucideIcon::AtSign),
                                                move |window, cx| {
                                                    mention_path_in_composer(
                                                        &st_m,
                                                        &cmp_m,
                                                        &p_mention,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                            .separator()
                                            .item(
                                                "ft-ctx-collapse-all",
                                                tr(locale, "Collapse all", "全部折叠"),
                                                Some(LucideIcon::ChevronsDownUp),
                                                move |_, cx| {
                                                    st_col.update(cx, |s, cx| {
                                                        s.store.file_tree_expanded_dirs.clear();
                                                        cx.notify();
                                                    });
                                                },
                                            );
                                        open_context_menu(&st_ctx, ev.position, menu, window, cx);
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_1p5()
                                            .items_center()
                                            .child(crate::ui::file_icons::render_file_type_icon(
                                                &rel_path,
                                                palette.icon(13.0),
                                                palette,
                                            ))
                                            .child(
                                                crate::ui::controls::inline_label(
                                                    if query_lower.is_empty() {
                                                        name
                                                    } else {
                                                        rel_path.clone()
                                                    },
                                                    palette.fonts.xs,
                                                    palette,
                                                )
                                                .flex_1()
                                                .min_w_0()
                                                .text_color(palette.text_primary)
                                                .truncate(),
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
        .test_support()
        .into_any_element()
}

fn render_file_document(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    path: String,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    use crate::ui::composer::attachments::AttachmentPreviewData;
    use crate::ui::document_preview::{DockDocumentMode, DocumentPreview, preview_toolbar};
    use gpui_kit::{ObjectFit, StyledImage as _, img};

    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let st_mention = app_state.clone();
    let cmp_mention = composer_input.clone();
    let expanded = store.file_preview_expansion() == Some(true);
    let round_bl = expanded && !store.sidebar_open;
    let mention_path = path.clone();
    let copy_file_code = store.file_tree_preview_content.clone();
    let mention_label = t(locale, UiText::FileTreeMentionBtn);
    let copy_label = tr(locale, "Copy preview content", "复制预览内容");
    let actions = h_flex()
        .gap_1()
        .flex_shrink_0()
        .child(
            icon_button(
                "ft-mention-file",
                LucideIcon::AtSign,
                ControlSize::Compact,
                palette,
            )
            .accessibility_label(mention_label)
            .tooltip(mention_label)
            .on_click(move |_, window, cx| {
                mention_path_in_composer(&st_mention, &cmp_mention, &mention_path, window, cx);
            }),
        )
        .when_some(copy_file_code, |row, copy_file_code| {
            row.child(crate::ui::controls::QuietCopyIcon::new(
                "ft-preview-copy",
                copy_file_code,
                copy_label,
                palette,
            ))
        })
        .into_any_element();
    let path_for_motion = path;
    let data = store.file_preview_data();
    let body = match data {
        Some(AttachmentPreviewData::Text {
            path,
            ext,
            content,
            truncated,
            ..
        }) => DocumentPreview {
            dock_mode: Some(DockDocumentMode {
                app: app_state.clone(),
                thread: store.active_thread_id.clone(),
                path: path_for_motion.clone(),
            }),
            dock: Some((path_for_motion, expanded)),
            surface: "ft",
            actions: Some(actions),
            path: path.display().to_string(),
            ext: ext.clone(),
            content: content.clone(),
            truncated: *truncated,
            locale,
            palette: *palette,
        }
        .into_any_element(),
        other => {
            let detail = match other {
                Some(AttachmentPreviewData::Image {
                    ext,
                    dimensions: Some((width, height)),
                    ..
                }) => format!("{} · {width} × {height}", ext.to_ascii_uppercase()),
                Some(AttachmentPreviewData::Binary {
                    ext, size_bytes, ..
                }) => format!(
                    "{} · {}",
                    ext.to_ascii_uppercase(),
                    crate::ui::composer::attachments::format_file_size(*size_bytes)
                ),
                _ => String::new(),
            };
            let view = match other {
                Some(AttachmentPreviewData::Image { path, .. }) => {
                    let fg = palette.text_muted;
                    let failure = tr(locale, "Unable to decode image", "图片无法解码");
                    v_flex()
                        .id("ft-preview-image")
                        .w_full()
                        .min_w_0()
                        .flex_1()
                        .min_h_0()
                        .p_3()
                        .overflow_hidden()
                        .items_center()
                        .justify_center()
                        .child(
                            img(path.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .with_fallback(move || {
                                    div().text_color(fg).child(failure).into_any_element()
                                }),
                        )
                        .test_support()
                        .into_any_element()
                }
                data => {
                    let is_remote_loading = store
                        .remote_file_preview_loading
                        .as_deref()
                        == Some(path_for_motion.as_str());
                    let (id, title) = if is_remote_loading {
                        (
                            "ft-preview-loading",
                            tr(
                                locale,
                                "Loading file over SSH…",
                                "正在通过远程 SSH 读取文件…",
                            ),
                        )
                    } else if matches!(data, Some(AttachmentPreviewData::Binary { .. }))
                    {
                        (
                            "ft-preview-binary",
                            tr(
                                locale,
                                "Inline preview unavailable for this file",
                                "暂不支持预览此文件",
                            ),
                        )
                    } else {
                        (
                            "ft-preview-missing",
                            tr(
                                locale,
                                "File unavailable in this workspace",
                                "无法读取此工作区中的文件",
                            ),
                        )
                    };
                    let is_missing = !is_remote_loading
                        && !matches!(data, Some(AttachmentPreviewData::Binary { .. }));
                    let st_retry = app_state.clone();
                    let retry_path = path_for_motion.clone();
                    v_flex()
                        .id(id)
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_color(palette.text_muted)
                        .text_size(palette.fonts.sm)
                        .child(Icon::new(LucideIcon::File).size(palette.icon(20.)))
                        .child(title)
                        .when(is_missing, |col| {
                            col.child(
                                action_button(
                                    "ft-preview-retry",
                                    tr(locale, "Retry", "重试"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .icon(Icon::new(LucideIcon::RefreshCw).size(palette.controls.icon_sm))
                                .on_click(move |_, _, cx| {
                                    let p = retry_path.clone();
                                    st_retry.update(cx, |s, cx| {
                                        s.open_file_preview_live(&p, &[], cx);
                                    });
                                }),
                            )
                        })
                        .test_support()
                        .into_any_element()
                }
            };
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(preview_toolbar(
                    "ft-preview-toolbar",
                    None,
                    detail,
                    Some(actions),
                    palette,
                ))
                .child(super::document_preview::content_fade::Content::File {
                    path: path_for_motion,
                    rendered: false,
                    expanded,
                }.fade(view))
                .into_any_element()
        }
    };
    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id("ft-preview-card")
            .flex_1()
            .min_h_0()
            .w_full()
            .min_w_0()
            .bg(palette.bg_canvas)
            .overflow_hidden(),
        round_bl,
        true,
        window,
        cx,
    )
    .child(body)
    .test_support()
}
