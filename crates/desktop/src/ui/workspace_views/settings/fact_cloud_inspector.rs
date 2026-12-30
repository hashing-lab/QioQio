//! Native pure-Rust GPUI live inspector section for `M15` (`m15_fact_cloud`).
//!
//! Mounted inside the pinned right-hand `Settings -> Modules` inspector when `m15_fact_cloud`
//! is selected. Reads live metadata directly from `$QIOQIO_HOME/facts/facts.db` (or
//! `QIOQIO_FACTS_DIR`) without creating files when uninitialized, using an mtime+len
//! cache so GPUI repaints perform zero redundant SQLite I/O.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use qioqio_facts::{FactStore, FactUiSnapshot};
use qioqio_profiles::QioqioHome;

use super::super::*;

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    db_mtime: Option<SystemTime>,
    db_len: u64,
    wal_mtime: Option<SystemTime>,
    wal_len: u64,
    manual_gen: u64,
}

enum CachedSnapshotState {
    Uninitialized(PathBuf),
    Loaded(Box<FactUiSnapshot>),
    Error(String),
}

struct SnapshotCacheEntry {
    stamp: FileStamp,
    state: CachedSnapshotState,
}

static SNAPSHOT_CACHE: OnceLock<Mutex<Option<SnapshotCacheEntry>>> = OnceLock::new();
static MANUAL_REFRESH_GEN: AtomicU64 = AtomicU64::new(0);

fn resolve_local_facts_dir() -> PathBuf {
    if let Some(env_p) = std::env::var_os("QIOQIO_FACTS_DIR")
        && !env_p.is_empty()
    {
        return PathBuf::from(env_p);
    }
    QioqioHome::facts_dir(&QioqioHome::resolve(None))
}

fn file_meta(path: &Path) -> (Option<SystemTime>, u64) {
    match std::fs::metadata(path) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    }
}

fn load_cached_snapshot() -> (PathBuf, Result<Option<FactUiSnapshot>, String>) {
    let dir = resolve_local_facts_dir();
    let db_path = dir.join("facts.db");
    let wal_path = dir.join("facts.db-wal");
    let (db_mtime, db_len) = file_meta(&db_path);
    let (wal_mtime, wal_len) = file_meta(&wal_path);
    let stamp = FileStamp {
        path: db_path.clone(),
        db_mtime,
        db_len,
        wal_mtime,
        wal_len,
        manual_gen: MANUAL_REFRESH_GEN.load(Ordering::Relaxed),
    };

    let cache = SNAPSHOT_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.stamp == stamp
    {
        return match &entry.state {
            CachedSnapshotState::Uninitialized(p) => (p.clone(), Ok(None)),
            CachedSnapshotState::Loaded(snap) => (dir, Ok(Some((**snap).clone()))),
            CachedSnapshotState::Error(msg) => (dir, Err(msg.clone())),
        };
    }

    let next_state = if !db_path.exists() {
        CachedSnapshotState::Uninitialized(dir.clone())
    } else {
        match FactStore::open_dir(&dir).and_then(|s| s.ui_snapshot(12)) {
            Ok(snap) => CachedSnapshotState::Loaded(Box::new(snap)),
            Err(e) => CachedSnapshotState::Error(e.to_string()),
        }
    };

    let out = match &next_state {
        CachedSnapshotState::Uninitialized(p) => (p.clone(), Ok(None)),
        CachedSnapshotState::Loaded(snap) => (dir, Ok(Some((**snap).clone()))),
        CachedSnapshotState::Error(msg) => (dir, Err(msg.clone())),
    };
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(SnapshotCacheEntry {
            stamp,
            state: next_state,
        });
    }
    out
}

pub fn render_fact_cloud_live_section(
    app_state: &Entity<AppState>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let st_open_explorer = app_state.clone();
    let st_refresh = app_state.clone();
    let (facts_dir, snap_res) = load_cached_snapshot();

    v_flex()
        .id("set-mod-m15-fact-cloud-live")
        .w_full()
        .min_w_0()
        .gap_2()
        .pt_3()
        .border_t_1()
        .border_color(pal.border_subtle)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::Globe)
                                .size(pal.icon(13.0))
                                .text_color(pal.text_secondary),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(pal.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .child(tr(locale, "Fact Cloud Status", "事实云状态")),
                        ),
                )
                .child(
                    icon_button(
                        ElementId::Name("m15-fact-cloud-refresh".into()),
                        LucideIcon::RotateCcw,
                        ControlSize::Compact,
                        palette,
                    )
                    .tooltip(tr(locale, "Refresh status", "刷新状态"))
                    .on_click(move |_, _, cx| {
                        MANUAL_REFRESH_GEN.fetch_add(1, Ordering::Relaxed);
                        st_refresh.update(cx, |_, cx| cx.notify());
                    }),
                ),
        )
        .child(
            action_button(
                ElementId::Name("m15-open-fact-cloud-explorer".into()),
                tr(locale, "Open Fact Cloud Explorer", "打开事实云工作台"),
                ControlTone::Secondary,
                ControlSize::Compact,
                palette,
            )
            .w_full()
            .icon(Icon::new(LucideIcon::LayoutDashboard))
            .on_click(move |_, _, cx| {
                st_open_explorer.update(cx, |s, cx| {
                    s.open_fact_cloud_explorer_live(0.0, cx);
                    cx.notify();
                });
            }),
        )
        .child(match snap_res {
            Err(err) => div()
                .w_full()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(pal.danger_soft)
                .border_1()
                .border_color(pal.danger.opacity(0.32))
                .text_size(pal.fonts.micro)
                .text_color(pal.danger)
                .child(format!(
                    "{}: {err}",
                    tr(locale, "Fact store unavailable", "本地事实库暂不可用")
                ))
                .into_any_element(),
            Ok(None) => v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_primary)
                        .child(tr(
                            locale,
                            "Local fact store is not initialized yet",
                            "本地事实库尚未初始化",
                        )),
                )
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted)
                        .child(tr(
                            locale,
                            "Enable M15 in a session or open the Fact Cloud Explorer to start recording verified facts.",
                            "在会话中启用 M15 或打开事实云工作台即可开始沉淀已验证事实。",
                        )),
                )
                .into_any_element(),
            Ok(Some(snap)) => {
                let st = &snap.stats;
                let verified = st
                    .by_verification_status
                    .get("verified")
                    .copied()
                    .unwrap_or(0)
                    + st.by_verification_status
                        .get("independently_reproduced")
                        .copied()
                        .unwrap_or(0);
                let negatives = st.by_kind.get("negative_finding").copied().unwrap_or(0);
                let staged = st.by_lifecycle.get("staged").copied().unwrap_or(0);
                let vault_summary = st
                    .by_vault
                    .iter()
                    .map(|(k, v)| format!("{k} ({v})"))
                    .collect::<Vec<_>>()
                    .join(" · ");
                let display_dir = crate::infra::git::shorten_display_path(&facts_dir);
                let full_dir = facts_dir.display().to_string();

                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(pal.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(pal.text_primary)
                            .child(match locale {
                                Locale::ZhCn => format!(
                                    "{} 条事实 · {} 条已验证 · {} 条负向界定 · {} 条待审",
                                    st.total_facts, verified, negatives, staged
                                ),
                                Locale::EnUs => format!(
                                    "{} facts · {} verified · {} negative · {} staged",
                                    st.total_facts, verified, negatives, staged
                                ),
                            }),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(match locale {
                                Locale::ZhCn => format!(
                                    "{} 条关系边 · {} 条争议{}",
                                    st.total_edges,
                                    st.contested_count,
                                    if vault_summary.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" · {vault_summary}")
                                    }
                                ),
                                Locale::EnUs => format!(
                                    "{} edges · {} contested{}",
                                    st.total_edges,
                                    st.contested_count,
                                    if vault_summary.is_empty() {
                                        String::new()
                                    } else {
                                        format!(" · {vault_summary}")
                                    }
                                ),
                            }),
                    )
                    .when(staged > 0, |col| {
                        col.child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.warning)
                                .child(match locale {
                                    Locale::ZhCn => format!(
                                        "有 {staged} 条待审记录，可在事实云工作台查看并确认入库。"
                                    ),
                                    Locale::EnUs => format!(
                                        "{staged} staged fact(s) pending review in the Fact Cloud Explorer."
                                    ),
                                }),
                        )
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.text_muted)
                                    .truncate()
                                    .child(display_dir),
                            )
                            .child(crate::ui::controls::QuietCopyIcon::new(
                                "m15-copy-facts-dir",
                                full_dir,
                                tr(locale, "Copy path", "复制路径"),
                                &pal,
                            )),
                    )
                    .into_any_element()
            }
        })
        .test_support()
        .into_any_element()
}
