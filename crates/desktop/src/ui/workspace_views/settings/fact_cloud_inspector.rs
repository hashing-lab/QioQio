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

use gpui_kit::Hsla;
use qioqio_facts::{
    FactRecord, FactStore, FactUiSnapshot, LifecycleState, OriginRef, ReviseAction,
    ReviseFactRequest,
};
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

fn render_metric_cell(
    label: &str,
    value: usize,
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
                .child(format!("{value}")),
        )
        .into_any_element()
}

fn render_fact_preview_row(
    app_state: &Entity<AppState>,
    facts_dir: PathBuf,
    fact: &FactRecord,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let pal = *palette;
    let fact_id = fact.id.clone();
    let is_staged = fact.lifecycle == LifecycleState::Staged;
    let is_contested = fact.dispute_state == qioqio_facts::DisputeState::Contested;
    let title = fact.title.clone();
    let meta_line = format!(
        "{} · {} · {}",
        fact.vault,
        fact.kind.as_str(),
        fact.verification_status.as_str()
    );
    let st_approve = app_state.clone();

    h_flex()
        .w_full()
        .px_2p5()
        .py_2()
        .gap_2()
        .items_center()
        .justify_between()
        .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(title),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_muted)
                                .truncate()
                                .child(meta_line),
                        )
                        .when(is_contested, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(pal.danger_soft)
                                    .text_size(pal.fonts.micro)
                                    .text_color(pal.danger)
                                    .child(tr(locale, "Contested", "存在争议")),
                            )
                        }),
                ),
        )
        .when(is_staged, |row| {
            let approve_id = fact_id.clone();
            let dir_for_click = facts_dir.clone();
            row.child(
                action_button(
                    ElementId::Name(format!("m15-approve-{}", fact_id).into()),
                    tr(locale, "Approve", "入库确认"),
                    ControlTone::Secondary,
                    ControlSize::Compact,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    if let Ok(store) = FactStore::open_dir(&dir_for_click) {
                        let _ = store.revise_fact(ReviseFactRequest {
                            fact_id: approve_id.clone(),
                            actor: OriginRef::human("desktop_ui"),
                            reason: "Approved staged fact from Desktop M15 inspector".to_owned(),
                            authorized_write_vault: None,
                            action: ReviseAction::ApproveStaged {
                                mark_verified: true,
                            },
                        });
                        MANUAL_REFRESH_GEN.fetch_add(1, Ordering::Relaxed);
                        st_approve.update(cx, |_, cx| cx.notify());
                    }
                }),
            )
        })
        .into_any_element()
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
                            Icon::new(LucideIcon::Globe)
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
                                    "Local Fact Cloud Status",
                                    "本地事实云实时状态",
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                ElementId::Name("m15-open-fact-cloud-explorer".into()),
                                tr(locale, "Open Explorer", "打开事实云工作台"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::LayoutDashboard))
                            .on_click(move |_, _, cx| {
                                st_open_explorer.update(cx, |s, cx| {
                                    s.open_fact_cloud_explorer_live(0.0, cx);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                ElementId::Name("m15-fact-cloud-refresh".into()),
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
        .child(match snap_res {
            Err(err) => div()
                .w_full()
                .px_3()
                .py_2p5()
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
                .px_3()
                .py_2p5()
                .gap_1()
                .map(|surface| crate::ui::controls::style_surface_card(surface, &pal))
                .child(
                    div()
                        .text_size(pal.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(pal.text_primary)
                        .child(tr(
                            locale,
                            "Local fact store is empty (not initialized yet)",
                            "本地事实库尚未初始化",
                        )),
                )
                .child(
                    div()
                        .text_size(pal.fonts.micro)
                        .line_height(gpui_kit::relative(1.45))
                        .text_color(pal.text_muted)
                        .child(format!(
                            "{}: {} · {}",
                            tr(locale, "Path", "路径"),
                            facts_dir.display(),
                            tr(
                                locale,
                                "Use `qioqio-harness fact add` or enable M15 in a session.",
                                "可通过 `qioqio-harness fact add` 录入或在会话中启用 M15 自动沉淀。"
                            )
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

                // Prioritize staged facts first so users can approve them directly, then recent active.
                let mut preview: Vec<&FactRecord> = snap
                    .facts
                    .iter()
                    .filter(|f| f.lifecycle == LifecycleState::Staged)
                    .collect();
                for f in &snap.facts {
                    if preview.len() >= 6 {
                        break;
                    }
                    if f.lifecycle != LifecycleState::Staged {
                        preview.push(f);
                    }
                }
                preview.truncate(6);

                let vault_summary = st
                    .by_vault
                    .iter()
                    .map(|(k, v)| format!("{k} ({v})"))
                    .collect::<Vec<_>>()
                    .join(" · ");

                v_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .child(render_metric_cell(
                                tr(locale, "Facts", "事实总数"),
                                st.total_facts,
                                pal.accent,
                                pal.accent_soft,
                                palette,
                            ))
                            .child(render_metric_cell(
                                tr(locale, "Verified", "已验证"),
                                verified,
                                pal.success,
                                pal.success_soft,
                                palette,
                            ))
                            .child(render_metric_cell(
                                tr(locale, "Negatives", "负向界定"),
                                negatives,
                                pal.purple,
                                pal.purple_soft,
                                palette,
                            ))
                            .child(render_metric_cell(
                                tr(locale, "Staged", "待审暂存"),
                                staged,
                                if staged > 0 { pal.warning } else { pal.text_secondary },
                                if staged > 0 { pal.warning_soft } else { pal.bg_surface },
                                palette,
                            )),
                    )
                    .child(
                        div()
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child(format!(
                                "db v{} · ledger #{} · {} {} · {} {}{}",
                                st.db_schema_version,
                                st.ledger_version,
                                st.total_edges,
                                tr(locale, "edges", "条关系边"),
                                st.contested_count,
                                tr(locale, "contested", "条争议"),
                                if vault_summary.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {vault_summary}")
                                }
                            )),
                    )
                    .when(!preview.is_empty(), |col| {
                        col.children(preview.into_iter().map(|fact| {
                            render_fact_preview_row(
                                app_state,
                                facts_dir.clone(),
                                fact,
                                locale,
                                palette,
                            )
                        }))
                    })
                    .child(
                        div()
                            .font_family(pal.mono_font_family)
                            .text_size(pal.fonts.micro)
                            .text_color(pal.text_muted)
                            .child("CLI: qioqio-harness fact ui  |  MCP: qioqio-harness fact-mcp"),
                    )
                    .into_any_element()
            }
        })
        .test_support()
        .into_any_element()
}
