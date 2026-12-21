//! Native pure-Rust GPUI live inspector section for `M16` (`m16_asset_space`).
//!
//! Mounted inside the pinned right-hand `Settings -> Modules` inspector when `m16_asset_space`
//! is selected. Reads live counts across Global, Project, and Session SQLite WAL stores using
//! an mtime+len cache without creating files when uninitialized.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use gpui_kit::Hsla;
use qioqio_assets::{AssetGraphQuery, AssetScope, AssetSpacePaths, AssetStore};

use super::super::*;
use crate::state::DesktopStore;

#[derive(Clone, PartialEq, Eq)]
struct ScopeStamp {
    scope: AssetScope,
    dir: Option<PathBuf>,
    db_mtime: Option<SystemTime>,
    db_len: u64,
    wal_mtime: Option<SystemTime>,
    wal_len: u64,
}

#[derive(Clone)]
struct ScopeSummary {
    scope: AssetScope,
    dir: Option<PathBuf>,
    initialized: bool,
    nodes: usize,
    edges: usize,
    error: Option<String>,
}

struct AssetInspectorCache {
    stamps: Vec<ScopeStamp>,
    manual_gen: u64,
    summaries: Vec<ScopeSummary>,
}

static INSPECTOR_CACHE: OnceLock<Mutex<Option<AssetInspectorCache>>> = OnceLock::new();
static MANUAL_REFRESH_GEN: AtomicU64 = AtomicU64::new(0);

fn file_meta(path: &Path) -> (Option<SystemTime>, u64) {
    match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    }
}

fn load_cached_summaries(store: &DesktopStore) -> Vec<ScopeSummary> {
    let manual_gen = MANUAL_REFRESH_GEN.load(Ordering::Relaxed);
    let mut stamps = Vec::with_capacity(3);
    for scope in [AssetScope::Global, AssetScope::Project, AssetScope::Session] {
        let dir = store.resolved_asset_dir(scope);
        let (db_mtime, db_len, wal_mtime, wal_len) = if let Some(ref d) = dir {
            let db = AssetSpacePaths::db_path(d);
            let wal = db.with_extension("db-wal");
            let (dm, dl) = file_meta(&db);
            let (wm, wl) = file_meta(&wal);
            (dm, dl, wm, wl)
        } else {
            (None, 0, None, 0)
        };
        stamps.push(ScopeStamp {
            scope,
            dir,
            db_mtime,
            db_len,
            wal_mtime,
            wal_len,
        });
    }

    let cache = INSPECTOR_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.manual_gen == manual_gen
        && entry.stamps == stamps
    {
        return entry.summaries.clone();
    }

    let mut summaries = Vec::with_capacity(3);
    for st in &stamps {
        let Some(ref dir) = st.dir else {
            summaries.push(ScopeSummary {
                scope: st.scope,
                dir: None,
                initialized: false,
                nodes: 0,
                edges: 0,
                error: None,
            });
            continue;
        };
        let db = AssetSpacePaths::db_path(dir);
        if !db.exists() {
            summaries.push(ScopeSummary {
                scope: st.scope,
                dir: Some(dir.clone()),
                initialized: false,
                nodes: 0,
                edges: 0,
                error: None,
            });
            continue;
        }
        match AssetStore::open(dir, st.scope)
            .and_then(|s| s.graph(&AssetGraphQuery { max_nodes: 256, ..Default::default() }))
        {
            Ok(g) => summaries.push(ScopeSummary {
                scope: st.scope,
                dir: Some(dir.clone()),
                initialized: true,
                nodes: g.nodes.len(),
                edges: g.edges.len(),
                error: None,
            }),
            Err(err) => summaries.push(ScopeSummary {
                scope: st.scope,
                dir: Some(dir.clone()),
                initialized: true,
                nodes: 0,
                edges: 0,
                error: Some(err.to_string()),
            }),
        }
    }

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(AssetInspectorCache {
            stamps,
            manual_gen,
            summaries: summaries.clone(),
        });
    }
    summaries
}

fn scope_label(scope: AssetScope, locale: Locale) -> &'static str {
    match scope {
        AssetScope::Global => tr(locale, "Global", "全局"),
        AssetScope::Project => tr(locale, "Project", "项目"),
        AssetScope::Session => tr(locale, "Session", "会话"),
    }
}

fn render_scope_cell(
    label: &str,
    value: String,
    fg: Hsla,
    bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .px_2()
        .py_1p5()
        .gap_0p5()
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.28))
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .truncate()
                .child(value),
        )
        .into_any_element()
}

pub fn render_asset_space_live_section(
    app_state: &Entity<AppState>,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let pal = *palette;
    let summaries = load_cached_summaries(&app_state.read(cx).store);
    let st_open = app_state.clone();
    let st_refresh = app_state.clone();

    v_flex()
        .id("set-mod-m16-asset-space-live")
        .w_full()
        .gap_2()
        .pt_2()
        .border_t_1()
        .border_color(pal.border_subtle)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Layers)
                                .size(pal.icon(13.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(
                                    locale,
                                    "3-Layer Asset Space Status",
                                    "三层资产空间实时状态",
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                ElementId::Name("m16-open-asset-explorer".into()),
                                tr(locale, "Open Assets", "打开资产空间"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Layers))
                            .on_click(move |_, _, cx| {
                                st_open.update(cx, |s, cx| {
                                    s.store.open_assets_explorer(0.0);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                ElementId::Name("m16-asset-space-refresh".into()),
                                tr(locale, "Refresh", "刷新"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::RotateCcw))
                            .on_click(move |_, _, cx| {
                                MANUAL_REFRESH_GEN.fetch_add(1, Ordering::Relaxed);
                                st_refresh.update(cx, |_, cx| cx.notify());
                            }),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap_1p5()
                .children(summaries.iter().map(|s| {
                    let val = if s.error.is_some() {
                        tr(locale, "Error", "异常").to_owned()
                    } else if !s.initialized {
                        tr(locale, "Empty", "未初始化").to_owned()
                    } else {
                        format!("{} / {}e", s.nodes, s.edges)
                    };
                    let (fg, bg) = if s.error.is_some() {
                        (pal.danger, pal.danger_soft)
                    } else if s.nodes > 0 {
                        (pal.accent, pal.accent_soft)
                    } else {
                        (pal.text_secondary, pal.bg_surface)
                    };
                    render_scope_cell(scope_label(s.scope, locale), val, fg, bg, palette)
                })),
        )
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .px_2p5()
                .py_2()
                .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                .children(summaries.into_iter().map(|s| {
                    let path_text = s
                        .dir
                        .map(|d| d.display().to_string())
                        .unwrap_or_else(|| tr(locale, "Unavailable", "当前不可用").to_owned());
                    div()
                        .font_family(pal.mono_font_family)
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(format!("{}: {path_text}", scope_label(s.scope, locale)))
                })),
        )
        .child(
            div()
                .font_family(pal.mono_font_family)
                .text_size(pal.fonts.micro)
                .text_color(pal.text_muted)
                .child("CLI: qioqio-harness asset {put,search,graph,path,link}"),
        )
        .test_support()
        .into_any_element()
}
