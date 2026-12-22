use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, Styled as _, px,
};

use crate::domain::modules::ModuleScope;
use crate::domain::{
    RightDockTab, ScheduleRunStatus, ScheduledTask, ThreadSummarySnapshot, TimelineItem, ToolKind,
    ToolStatus,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::{AppState, DesktopStore};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label};

pub(super) fn has_review(summary: &ThreadSummarySnapshot) -> bool {
    summary.diff_files > 0 || summary.diff_added > 0 || summary.diff_removed > 0
}

#[derive(Clone)]
pub(super) struct OverviewRecord {
    id: String,
    title: String,
    destination: Destination,
}

#[derive(Clone)]
enum Destination {
    Turn {
        call: String,
        id: String,
        index: usize,
        status: ToolStatus,
    },
    Schedule {
        id: String,
        run_id: Option<String>,
        running: bool,
    },
    File {
        path: String,
        workspace: PathBuf,
    },
}

#[derive(Clone, Copy)]
pub(super) enum RecordKind {
    Subagent,
    Artifact,
    Background,
}

impl RecordKind {
    fn id(self) -> &'static str {
        match self {
            Self::Subagent => "subagents",
            Self::Artifact => "artifacts",
            Self::Background => "background",
        }
    }

    fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Subagent => tr(locale, "Subagents", "子代理"),
            Self::Artifact => tr(locale, "Artifacts", "产物"),
            Self::Background => tr(locale, "Scheduled runs", "计划执行"),
        }
    }
}

#[derive(Default)]
pub(super) struct SummaryOverview {
    owner: Option<String>,
    files: bool,
    terminal: bool,
    modules: usize,
    research_report: bool,
    research_sources: usize,
    pub(super) subagents: Vec<OverviewRecord>,
    pub(super) artifacts: Vec<OverviewRecord>,
}

/// Only workspaces actually indexed for this conversation are used for files and
/// outputs. Terminal tabs are workspace-global, so a live tab must match that root.
impl SummaryOverview {
    pub(super) fn collect(store: &DesktopStore) -> Self {
        let Some(thread) = store.active_thread() else {
            return Self::default();
        };
        let workspace = store
            .workspace_files_source
            .as_ref()
            .filter(|(id, _)| *id == thread.id)
            .map(|(_, path)| path);
        let indexed: HashSet<&str> = workspace
            .map(|_| {
                store
                    .workspace_files
                    .iter()
                    .map(String::as_str)
                    .filter(|path| !path.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let research_snap = if store.active_research_tier().is_active() {
            Some(store.active_research_snapshot())
        } else {
            None
        };
        let mut overview = Self {
            owner: Some(thread.id.clone()),
            files: !indexed.is_empty()
                || store
                    .active_diffs()
                    .iter()
                    .any(|file| !file.path.trim().is_empty()),
            terminal: workspace.is_some_and(|root| {
                store
                    .terminals
                    .get(store.active_terminal_idx)
                    .is_some_and(|term| term.has_live_pty() && Path::new(&term.cwd) == root)
            }),
            modules: if store.thread_agent_backend(&thread.id) == AgentBackend::Native {
                store
                    .resolve_modules_for_context(
                        ModuleScope::Session,
                        Some(&thread.project_id),
                        Some(&thread.id),
                    )
                    .iter()
                    .filter(|module| module.effective)
                    .count()
            } else {
                0
            },
            research_report: research_snap
                .as_ref()
                .is_some_and(crate::state::research::ResearchPanelSnapshot::has_report),
            research_sources: research_snap.as_ref().map_or(0, |s| s.sources.len()),
            ..Self::default()
        };

        let mut delegations = HashSet::new();
        let mut files = HashSet::new();
        for (index, item) in store.active_timeline().iter().enumerate().rev() {
            let TimelineItem::AssistantTurn { id, work_log, .. } = item else {
                continue;
            };
            for entry in work_log.iter().rev() {
                if crate::state::app_state::child_threads::is_delegation(entry)
                    && delegations.insert((id.as_str(), entry.id.as_str()))
                {
                    let title = [entry.target.trim(), entry.title.trim()]
                        .into_iter()
                        .find(|v| !v.is_empty());
                    if let Some(title) = title {
                        overview.subagents.push(OverviewRecord {
                            id: format!("{id}-{}", entry.id),
                            title: title.to_owned(),
                            destination: Destination::Turn {
                                call: entry.id.clone(),
                                id: id.clone(),
                                index,
                                status: entry.status,
                            },
                        });
                    }
                }
                if entry.kind == ToolKind::Write
                    && entry.status == ToolStatus::Success
                    && let Some(root) = workspace
                    && let Some(rel) = artifact_path(&entry.target, root, &indexed)
                    && files.insert(rel.clone())
                {
                    let title = Path::new(&rel)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(&rel);
                    overview.artifacts.push(OverviewRecord {
                        id: rel.clone(),
                        title: title.to_owned(),
                        destination: Destination::File {
                            path: rel,
                            workspace: root.clone(),
                        },
                    });
                }
            }
        }
        overview
    }
}

/// An artifact here is an observed successful write of an indexed workspace
/// document, not a file name guessed from Markdown or command stdout.
fn artifact_path(raw: &str, root: &Path, indexed: &HashSet<&str>) -> Option<String> {
    let raw = Path::new(raw.trim());
    let relative = if raw.is_absolute() {
        raw.strip_prefix(root).ok()?
    } else {
        raw
    };
    let mut clean = PathBuf::new();
    for part in relative.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    let ext = clean.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "md" | "markdown" | "txt" | "rst" | "adoc" | "csv" | "tsv"
    ) {
        return None;
    }
    let path = clean.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
    indexed.contains(path.as_str()).then_some(path)
}

fn is_background_run(task: &ScheduledTask) -> bool {
    (task.thread_id.is_some() || !task.project_id.is_empty())
        && matches!(
            task.last_status,
            ScheduleRunStatus::Running | ScheduleRunStatus::Queued
        )
}

pub(super) fn take_background_runs(snapshot: &mut ThreadSummarySnapshot) -> Vec<OverviewRecord> {
    let mut records = Vec::new();
    snapshot.schedules.retain(|task| {
        if !is_background_run(task) {
            return true;
        }
        let title = task.title.trim();
        if title.is_empty() {
            return true;
        }
        records.push(OverviewRecord {
            id: task.id.clone(),
            title: title.to_owned(),
            destination: Destination::Schedule {
                id: task.id.clone(),
                run_id: task.active_run_id.clone(),
                running: task.last_status == ScheduleRunStatus::Running,
            },
        });
        false
    });
    snapshot.enabled_schedule_count = snapshot
        .schedules
        .iter()
        .filter(|task| task.enabled)
        .count();
    records
}

pub(super) fn render_entries(
    app: &Entity<AppState>,
    overview: &SummaryOverview,
    locale: Locale,
    palette: &DesktopPalette,
) -> Option<AnyElement> {
    let owner = overview.owner.as_ref()?;
    let mut column = v_flex()
        .id("summary-overview-entries")
        .w_full()
        .items_start();
    if overview.files {
        let app = app.clone();
        let owner = owner.clone();
        column = column.child(
            action_button(
                "summary-overview-files",
                tr(locale, "Files", "文件"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(IconName::File))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| {
                    if state.store.active_thread_id.as_deref() == Some(owner.as_str()) {
                        show_files(state);
                        state.refresh_live_git_diff(cx);
                        cx.notify();
                    }
                });
            }),
        );
    }
    if overview.terminal {
        let app = app.clone();
        let owner = owner.clone();
        column = column.child(
            action_button(
                "summary-overview-terminal",
                tr(locale, "Terminal", "终端"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(IconName::Terminal))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| {
                    if state.store.active_thread_id.as_deref() == Some(owner.as_str()) {
                        state.store.summary_expand.narrow_overlay_expanded = false;
                        if !state.store.terminal_open {
                            state.store.toggle_terminal_drawer();
                        }
                        cx.notify();
                    }
                });
            }),
        );
    }
    if overview.modules > 0 {
        let app = app.clone();
        let owner = owner.clone();
        let n = overview.modules;
        let label = match locale {
            Locale::ZhCn => format!("插件 · {n}"),
            Locale::EnUs => format!("Plugins · {n}"),
        };
        column = column.child(
            action_button(
                "summary-overview-plugins",
                label,
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(IconName::Puzzle))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| {
                    if state.store.active_thread_id.as_deref() == Some(owner.as_str()) {
                        state.store.summary_expand.narrow_overlay_expanded = false;
                        state.store.open_modules_popup_for_session(owner.clone());
                        cx.notify();
                    }
                });
            }),
        );
    }
    if overview.research_report || overview.research_sources > 0 {
        let app = app.clone();
        let owner = owner.clone();
        let open_report = overview.research_report;
        let label = if open_report {
            tr(locale, "Research Report", "研究报告").to_owned()
        } else {
            match locale {
                Locale::ZhCn => format!("研究来源 · {}", overview.research_sources),
                Locale::EnUs => format!("Research · {}", overview.research_sources),
            }
        };
        column = column.child(
            action_button(
                "summary-overview-research",
                label,
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(IconName::BookOpen))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| {
                    if state.store.active_thread_id.as_deref() == Some(owner.as_str()) {
                        state.store.summary_expand.narrow_overlay_expanded = false;
                        let target_sub = if open_report {
                            crate::state::ResearchSubTab::Report
                        } else {
                            crate::state::ResearchSubTab::Sources
                        };
                        state.store.open_research_panel(Some(target_sub));
                        cx.notify();
                    }
                });
            }),
        );
    }
    (overview.files
        || overview.terminal
        || overview.modules > 0
        || overview.research_report
        || overview.research_sources > 0)
        .then(|| column.test_support().into_any_element())
}

fn show_files(state: &mut AppState) {
    state.store.summary_expand.narrow_overlay_expanded = false;
    state.store.right_dock_open = true;
    state.store.right_dock_tab = RightDockTab::Files;
    state.store.diff_review_expanded = false;
    state.store.blackboard_expanded = false;
    state.store.research_expanded = false;
}

fn activate_record(
    app: &Entity<AppState>,
    owner: &str,
    dest: &Destination,
    scroll: &ScrollHandle,
    cx: &mut App,
) {
    if app.read(cx).store.active_thread_id.as_deref() != Some(owner) {
        return;
    }
    match dest {
        Destination::Turn { id, call, index, .. } => {
            if app.update(cx, |s, cx| {
                let opened = s.store.open_child(id, call);
                if opened { cx.notify(); }
                opened
            }) { return; }
            let timeline = app.read(cx).store.active_timeline();
            let raw_index = timeline
                .get(*index)
                .filter(|item| matches!(item, TimelineItem::AssistantTurn { id: actual, .. } if actual == id))
                .map(|_| *index)
                .or_else(|| {
                    timeline.iter().position(
                        |item| matches!(item, TimelineItem::AssistantTurn { id: actual, .. } if actual == id),
                    )
                });
            if let Some(raw_idx) = raw_index {
                let visible_idx =
                    crate::ui::messages_timeline::visible_timeline_index(timeline, raw_idx);
                super::jump_to_turn_action(app, scroll, visible_idx, id, cx);
            }
        }
        Destination::Schedule { id, run_id, .. } => {
            app.update(cx, |state, cx| {
                if state.store.open_observed_schedule_run(id, run_id.as_deref()) {
                    state.store.summary_expand.narrow_overlay_expanded = false;
                    state.refresh_schedules_from_daemon(cx);
                    cx.notify();
                }
            });
        }
        Destination::File { path, workspace } => {
            app.update(cx, |state, cx| {
                if state.store.active_workdir().as_deref() != Some(workspace.as_path()) {
                    return;
                }
                let lower = path.to_ascii_lowercase();
                if lower.ends_with(".md")
                    && (lower.contains(".qioqio/research/") || lower.ends_with("report.md"))
                    && state.store.active_research_snapshot().has_report()
                {
                    state.store.summary_expand.narrow_overlay_expanded = false;
                    state
                        .store
                        .open_research_panel(Some(crate::state::ResearchSubTab::Report));
                    cx.notify();
                    return;
                }
                let scoped = workspace
                    .canonicalize()
                    .ok()
                    .zip(workspace.join(path).canonicalize().ok())
                    .is_some_and(|(root, target)| target.starts_with(&root) && target.is_file());
                if scoped {
                    show_files(state);
                    state.store.open_file_tree_preview(path);
                    cx.notify();
                }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_row(
    app: &Entity<AppState>,
    owner: &str,
    record: &OverviewRecord,
    kind: RecordKind,
    scroll: &ScrollHandle,
    in_dialog: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let id = ElementId::Name(format!("summary-{}-{}", kind.id(), record.id).into());
    let label = match &record.destination {
        Destination::Turn { status, .. } => {
            format!("{} · {}", record.title, status.label_for(locale))
        }
        Destination::Schedule { running, .. } => {
            let status = if *running {
                tr(locale, "Running", "运行中")
            } else {
                tr(locale, "Queued", "排队中")
            };
            format!("{} · {status}", record.title)
        }
        Destination::File { path, .. } if in_dialog => path.clone(),
        Destination::File { .. } => record.title.clone(),
    };
    let dest = record.destination.clone();
    let state = app.clone();
    let owner = owner.to_owned();
    let scroll = scroll.clone();
    let icon = match kind {
        RecordKind::Subagent => IconName::Workflow,
        RecordKind::Artifact => IconName::FileText,
        RecordKind::Background => IconName::Timer,
    };
    action_button(id, label, ControlTone::Ghost, ControlSize::Compact, palette)
        .icon(Icon::new(icon))
        .on_click(move |_, window, cx| {
            if in_dialog {
                window.close_dialog(cx);
            }
            activate_record(&state, &owner, &dest, &scroll, cx);
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_records(
    app: &Entity<AppState>,
    owner: &str,
    scroll: &ScrollHandle,
    records: Vec<OverviewRecord>,
    kind: RecordKind,
    preview_limit: usize,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let count = records.len();
    let preview_len = preview_limit.max(1).min(count);
    let title = kind.label(locale);
    let id = kind.id();
    let mut group =
        v_flex()
            .id(ElementId::Name(format!("summary-sec-{id}").into()))
            .w_full()
            .min_w_0()
            .items_start()
            .child(
                h_flex()
                    .px_2()
                    .gap_2()
                    .items_center()
                    .child(
                        inline_label(title, palette.fonts.micro, palette)
                            .text_color(palette.text_secondary),
                    )
                    .child(
                        inline_label(count.to_string(), palette.fonts.micro, palette)
                            .text_color(palette.text_muted),
                    ),
            )
            .children(records.iter().take(preview_len).map(|record| {
                record_row(app, owner, record, kind, scroll, false, locale, palette)
            }));
    if count > preview_len {
        let app = app.clone();
        let owner = owner.to_owned();
        let records = Rc::new(records);
        let palette = *palette;
        let scroll = scroll.clone();
        group = group.child(
            action_button(
                ElementId::Name(format!("summary-{id}-all").into()),
                tr(locale, "See all", "查看全部"),
                ControlTone::Ghost,
                ControlSize::Compact,
                &palette,
            )
            .on_click(move |_, window, cx| {
                if app.read(cx).store.active_thread_id.as_deref() != Some(owner.as_str()) {
                    return;
                }
                let app = app.clone();
                let owner = owner.clone();
                let records = Rc::clone(&records);
                let scroll = scroll.clone();
                window.open_dialog(cx, move |dialog, window, _| {
                    dialog
                        .title(format!("{title} · {count}"))
                        .centered()
                        .entrance(DialogEntrance::None)
                        .child(
                            v_flex()
                                .id(ElementId::Name(format!("summary-{id}-list").into()))
                                .test_support()
                                .child(
                                    v_flex()
                                        .id(ElementId::Name(format!("summary-{id}-scroll").into()))
                                        .max_h(
                                            (window.viewport_size().height - px(180.0))
                                                .max(px(120.0)),
                                        )
                                        .gap_1()
                                        .overflow_y_scrollbar()
                                        .children(records.iter().map(|record| {
                                            record_row(
                                                &app, &owner, record, kind, &scroll, true, locale,
                                                &palette,
                                            )
                                        })),
                                ),
                        )
                });
            }),
        );
    }
    group.test_support().into_any_element()
}
