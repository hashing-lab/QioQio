use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;

use crate::domain::modules::ModuleScope;
use crate::domain::{
    PlanStatus, RightDockTab, ScheduleRunStatus, ScheduledTask, ThreadSummarySnapshot,
    TimelineItem, ToolKind, ToolStatus, WorkLogEntry,
};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::DesktopStore;
use crate::state::app_state::child_transcript::is_async_launch_receipt;

use super::overview_modals::BackgroundInspectInfo;
pub(super) use super::overview_rows::{render_record_row, render_records, render_top_nav_rows};

const ARTIFACT_IO_CACHE_TTL: Duration = Duration::from_secs(6);
const ARTIFACT_IO_CACHE_MAX_ENTRIES: usize = 512;

struct CachedBool {
    value: bool,
    cached_at: Instant,
}

struct CachedTitle {
    title: String,
    cached_at: Instant,
}

fn dir_exists_cache() -> &'static Mutex<HashMap<PathBuf, CachedBool>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedBool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn artifact_disk_exists_cache() -> &'static Mutex<HashMap<(PathBuf, String), CachedBool>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), CachedBool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn artifact_title_cache() -> &'static Mutex<HashMap<(PathBuf, String), CachedTitle>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), CachedTitle>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_dir_cached(path: &Path) -> bool {
    let now = Instant::now();
    if let Ok(guard) = dir_exists_cache().lock()
        && let Some(entry) = guard.get(path)
        && now.duration_since(entry.cached_at) < ARTIFACT_IO_CACHE_TTL
    {
        return entry.value;
    }
    let value = path.is_dir();
    if let Ok(mut guard) = dir_exists_cache().lock() {
        if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
            guard.retain(|_, v| now.duration_since(v.cached_at) < ARTIFACT_IO_CACHE_TTL);
            if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(path.to_path_buf(), CachedBool { value, cached_at: now });
    }
    value
}

fn is_scoped_disk_file_cached(root: &Path, clean: &Path, rel_str: &str) -> bool {
    let now = Instant::now();
    let key = (root.to_path_buf(), rel_str.to_owned());
    if let Ok(guard) = artifact_disk_exists_cache().lock()
        && let Some(entry) = guard.get(&key)
        && now.duration_since(entry.cached_at) < ARTIFACT_IO_CACHE_TTL
    {
        return entry.value;
    }
    let value = is_dir_cached(root)
        && root
            .canonicalize()
            .ok()
            .zip(root.join(clean).canonicalize().ok())
            .is_some_and(|(canon_root, canon_target)| {
                canon_target.starts_with(&canon_root) && canon_target.is_file()
            });
    if let Ok(mut guard) = artifact_disk_exists_cache().lock() {
        if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
            guard.retain(|_, v| now.duration_since(v.cached_at) < ARTIFACT_IO_CACHE_TTL);
            if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(key, CachedBool { value, cached_at: now });
    }
    value
}

/// Default preview row counts inside the scrollable Overview card before showing `See all`.
pub(super) const SUBAGENT_PREVIEW_LIMIT: usize = 5;
pub(super) const BACKGROUND_PREVIEW_LIMIT: usize = 4;
pub(super) const ARTIFACT_PREVIEW_LIMIT: usize = 4;

pub(super) fn has_review(summary: &ThreadSummarySnapshot) -> bool {
    summary.diff_files > 0 || summary.diff_added > 0 || summary.diff_removed > 0
}

#[derive(Clone)]
pub(super) struct OverviewRecord {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) subtitle: Option<String>,
    pub(super) destination: Destination,
}

#[derive(Clone)]
pub(super) enum Destination {
    Subagent {
        call: String,
        turn_id: String,
        index: usize,
        status: ToolStatus,
        tool_title: String,
        target: String,
        summary: String,
        detail: String,
        duration_ms: u64,
    },
    Schedule {
        id: String,
        run_id: Option<String>,
        running: bool,
    },
    BackgroundJob {
        info: BackgroundInspectInfo,
    },
    File {
        path: String,
        workspace: PathBuf,
    },
    PlanCard {
        id: String,
        index: usize,
    },
    ResearchReport,
}

#[derive(Clone, Copy)]
pub(super) enum RecordKind {
    Subagent,
    Artifact,
    Background,
}

impl RecordKind {
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Subagent => "subagents",
            Self::Artifact => "artifacts",
            Self::Background => "background",
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Subagent => IconName::Workflow,
            Self::Artifact => IconName::FileText,
            Self::Background => IconName::Terminal,
        }
    }

    pub(super) fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Subagent => tr(locale, "Subagents", "子代理"),
            Self::Artifact => tr(locale, "Artifacts", "产物"),
            Self::Background => tr(locale, "Background tasks", "后台任务"),
        }
    }
}

pub(super) struct SummaryOverview {
    pub(super) owner: Option<String>,
    pub(super) files: bool,
    pub(super) terminal: bool,
    pub(super) diff_active: bool,
    pub(super) files_active: bool,
    pub(super) terminal_active: bool,
    pub(super) show_blackboard: bool,
    pub(super) blackboard_active: bool,
    pub(super) blackboard_count: usize,
    pub(super) show_fact_cloud: bool,
    pub(super) fact_cloud_active: bool,
    pub(super) fact_cloud_count: usize,
    pub(super) backend: AgentBackend,
    pub(super) show_plugins: bool,
    pub(super) plugins_count: usize,
    pub(super) research_report: bool,
    pub(super) research_active: bool,
    pub(super) research_sources: usize,
    pub(super) subagents: Vec<OverviewRecord>,
    pub(super) background_jobs: Vec<OverviewRecord>,
    pub(super) artifacts: Vec<OverviewRecord>,
}

impl Default for SummaryOverview {
    fn default() -> Self {
        Self {
            owner: None,
            files: false,
            terminal: false,
            diff_active: false,
            files_active: false,
            terminal_active: false,
            show_blackboard: false,
            blackboard_active: false,
            blackboard_count: 0,
            show_fact_cloud: false,
            fact_cloud_active: false,
            fact_cloud_count: 0,
            backend: AgentBackend::Native,
            show_plugins: false,
            plugins_count: 0,
            research_report: false,
            research_active: false,
            research_sources: 0,
            subagents: Vec::new(),
            background_jobs: Vec::new(),
            artifacts: Vec::new(),
        }
    }
}

impl SummaryOverview {
    pub(super) fn collect(store: &DesktopStore, locale: Locale) -> Self {
        let Some(thread) = store.active_thread() else {
            return Self::default();
        };
        let scoped_indexed_root = store
            .workspace_files_source
            .as_ref()
            .filter(|(id, _)| *id == thread.id)
            .map(|(_, path)| path.clone());
        let live_workdir = store.active_workdir().filter(|p| is_dir_cached(p));
        let workspace_root = scoped_indexed_root.clone().or_else(|| live_workdir.clone());
        let indexed: HashSet<&str> = scoped_indexed_root
            .as_ref()
            .map(|_| {
                store
                    .workspace_files
                    .iter()
                    .map(String::as_str)
                    .filter(|path| !path.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let has_diffs = store
            .active_diffs()
            .iter()
            .any(|file| !file.path.trim().is_empty());
        let has_workspace = workspace_root.is_some();

        let backend = store.thread_agent_backend(&thread.id);
        let (show_plugins, plugins_count) = if backend == AgentBackend::Native {
            let count = store
                .resolve_modules_for_context(
                    ModuleScope::Session,
                    Some(&thread.project_id),
                    Some(&thread.id),
                )
                .iter()
                .filter(|module| module.effective)
                .count();
            (count > 0, count)
        } else {
            let skills_n = store.local_skills.len();
            let mcp_n = store
                .live_capabilities
                .as_ref()
                .map_or(0, |c| c.mcp_servers.iter().filter(|m| m.config_enabled).count());
            (true, skills_n + mcp_n)
        };

        let research_snap = if store.active_research_tier().is_active() {
            Some(store.active_research_snapshot())
        } else {
            None
        };
        let research_report = research_snap
            .as_ref()
            .is_some_and(crate::state::research::ResearchPanelSnapshot::has_report);
        let research_sources = research_snap.as_ref().map_or(0, |s| s.sources.len());

        let bb_activation = store.active_blackboard_activation();
        let show_blackboard = bb_activation.is_active();
        let blackboard_count = if show_blackboard {
            let snap = store.active_blackboard_snapshot();
            let (c, w, a) = snap.layer_counts(false);
            let visible = c + w + a;
            if visible > 0 {
                visible
            } else {
                snap.entries.len()
            }
        } else {
            0
        };
        let show_fact_cloud = store.is_fact_cloud_enabled_for_active_thread();
        let fact_cloud_count = if show_fact_cloud {
            store
                .fact_cloud
                .snapshot
                .as_ref()
                .map_or(0, |snap| snap.stats.total_facts)
        } else {
            0
        };

        let mut overview = Self {
            owner: Some(thread.id.clone()),
            files: has_workspace || !indexed.is_empty() || has_diffs,
            terminal: has_workspace,
            diff_active: store.right_dock_open && store.right_dock_tab == RightDockTab::Diff,
            files_active: store.right_dock_open && store.right_dock_tab == RightDockTab::Files,
            terminal_active: store.terminal_open,
            show_blackboard,
            blackboard_active: store.right_dock_open
                && store.right_dock_tab == RightDockTab::Blackboard,
            blackboard_count,
            show_fact_cloud,
            fact_cloud_active: (store.right_dock_open
                && store.right_dock_tab == RightDockTab::FactCloud)
                || store.primary_mode == crate::state::PrimaryMode::FactCloud,
            fact_cloud_count,
            backend,
            show_plugins,
            plugins_count,
            research_report,
            research_active: store.right_dock_open
                && store.right_dock_tab == RightDockTab::Research,
            research_sources,
            ..Self::default()
        };

        // 1. Live managed background jobs (`bash_pty` auto-detach / `background: true` / `mux_session`)
        let mut seen_bg_ids: HashSet<String> = HashSet::new();
        for job in store.active_background_jobs() {
            if seen_bg_ids.insert(job.id.clone()) {
                let title = compact_command_label(&job.command, &job.id);
                overview.background_jobs.push(OverviewRecord {
                    id: job.id.clone(),
                    title,
                    subtitle: (!job.last_line.trim().is_empty()).then(|| job.last_line.clone()),
                    destination: Destination::BackgroundJob {
                        info: BackgroundInspectInfo {
                            job_id: job.id.clone(),
                            command: job.command.clone(),
                            alive: job.alive,
                            exit_code: job.exit_code,
                            created_at_ms: job.created_at_ms,
                            finished_at_ms: job.finished_at_ms,
                            fallback_output: job.last_line.clone(),
                            is_live_mux: true,
                            turn_id: None,
                            raw_index: None,
                        },
                    },
                });
            }
        }

        // 2. Scan timeline for Subagents (Native + ACP), fallback Background Jobs, and Artifacts
        let mut seen_subagents: HashSet<(&str, &str)> = HashSet::new();
        let mut latest_subagent_turn: Option<usize> = None;
        let mut seen_files: HashSet<String> = HashSet::new();
        let mut seen_plans: HashSet<String> = HashSet::new();
        let mut has_research_md_artifact = false;

        for (index, item) in store.active_timeline().iter().enumerate().rev() {
            match item {
                TimelineItem::ProposedPlanCard {
                    id,
                    title,
                    markdown,
                    status,
                    ..
                } if !matches!(status, PlanStatus::Rejected) => {
                    if seen_plans.insert(id.clone()) {
                        let friendly = clean_plan_title(title, markdown)
                            .unwrap_or_else(|| tr(locale, "Implementation plan", "实现方案").to_owned());
                        overview.artifacts.push(OverviewRecord {
                            id: format!("plan-{id}"),
                            title: friendly,
                            subtitle: None,
                            destination: Destination::PlanCard {
                                id: id.clone(),
                                index,
                            },
                        });
                    }
                }
                TimelineItem::AssistantTurn { id, work_log, .. } => {
                    let turn_has_subagent = work_log.iter().any(|entry| {
                        entry.kind == ToolKind::SubAgent
                            && !entry.id.trim().is_empty()
                            && !subagent_display_title(entry).is_empty()
                    });
                    if turn_has_subagent && latest_subagent_turn.is_none() {
                        latest_subagent_turn = Some(index);
                    }
                    let is_older_subagent_turn =
                        latest_subagent_turn.is_some_and(|latest| index < latest);

                    for (entry_idx, entry) in work_log.iter().enumerate().rev() {
                        // Subagents: keep all subagents from the latest turn that spawned any,
                        // plus any still-running subagents from earlier turns. Already-finished
                        // subagents from older turns are cleared once newer subagents are created.
                        if entry.kind == ToolKind::SubAgent
                            && !entry.id.trim().is_empty()
                            && seen_subagents.insert((id.as_str(), entry.id.as_str()))
                        {
                            let display_title = subagent_display_title(entry);
                            if !display_title.is_empty() {
                                let status = effective_subagent_status(entry, entry_idx, work_log);
                                if is_older_subagent_turn && status != ToolStatus::Running {
                                    continue;
                                }
                                overview.subagents.push(OverviewRecord {
                                    id: format!("{id}-{}", entry.id),
                                    title: display_title,
                                    subtitle: None,
                                    destination: Destination::Subagent {
                                        call: entry.id.clone(),
                                        turn_id: id.clone(),
                                        index,
                                        status,
                                        tool_title: entry.title.clone(),
                                        target: entry.target.clone(),
                                        summary: entry.summary.clone(),
                                        detail: entry.detail_output.clone(),
                                        duration_ms: entry.duration_ms,
                                    },
                                });
                            }
                        }

                        // Fallback background jobs from work_log (auto-detached bash, mux_session, ACP background tasks)
                        if let Some((bg_id, cmd, alive_guess, fallback_out)) =
                            extract_worklog_background_job(entry)
                            && seen_bg_ids.insert(bg_id.clone())
                        {
                            let title = compact_command_label(&cmd, &bg_id);
                            overview.background_jobs.push(OverviewRecord {
                                id: bg_id.clone(),
                                title,
                                subtitle: None,
                                destination: Destination::BackgroundJob {
                                    info: BackgroundInspectInfo {
                                        job_id: bg_id,
                                        command: cmd,
                                        alive: alive_guess,
                                        exit_code: None,
                                        created_at_ms: 0,
                                        finished_at_ms: None,
                                        fallback_output: fallback_out,
                                        is_live_mux: false,
                                        turn_id: Some(id.clone()),
                                        raw_index: Some(index),
                                    },
                                },
                            });
                        }

                        // Artifacts: both Native Write and ACP Edit/Write on document & rich-media files
                        if matches!(entry.kind, ToolKind::Write | ToolKind::Edit)
                            && entry.status == ToolStatus::Success
                            && let Some(root) = workspace_root.as_deref()
                            && let Some(rel) = resolve_artifact_path(&entry.target, root, &indexed)
                            && seen_files.insert(rel.clone())
                        {
                            let lower = rel.to_ascii_lowercase();
                            if lower.ends_with(".md")
                                && (lower.contains(".qioqio/research/")
                                    || lower.ends_with("report.md"))
                            {
                                has_research_md_artifact = true;
                            }
                            let title = extract_friendly_file_title(root, &rel);
                            overview.artifacts.push(OverviewRecord {
                                id: rel.clone(),
                                title,
                                subtitle: Some(rel.clone()),
                                destination: Destination::File {
                                    path: rel,
                                    workspace: root.to_path_buf(),
                                },
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        if research_report && !has_research_md_artifact {
            overview.artifacts.insert(
                0,
                OverviewRecord {
                    id: "research-report".to_owned(),
                    title: tr(locale, "Research report", "研究报告").to_owned(),
                    subtitle: None,
                    destination: Destination::ResearchReport,
                },
            );
        }

        // Surface running subagents at the top while keeping recency order within each bucket
        overview.subagents.sort_by_key(|rec| {
            let running = matches!(
                rec.destination,
                Destination::Subagent {
                    status: ToolStatus::Running,
                    ..
                }
            );
            u8::from(!running)
        });

        overview
    }
}

fn subagent_display_title(entry: &WorkLogEntry) -> String {
    let target = entry.target.trim();
    if !target.is_empty() {
        return target.to_owned();
    }
    let title = entry.title.trim();
    if !title.is_empty() {
        return title.to_owned();
    }
    String::new()
}

fn strip_subagent_label_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("Agent:")
        .or_else(|| trimmed.strip_prefix("Explore:"))
        .or_else(|| trimmed.strip_prefix("[后台]"))
        .or_else(|| trimmed.strip_prefix("[Background]"))
        .map(str::trim)
        .unwrap_or(trimmed)
}

fn normalized_subagent_label(entry: &WorkLogEntry) -> &str {
    let from_title = strip_subagent_label_prefix(&entry.title);
    if !from_title.is_empty() {
        return from_title;
    }
    strip_subagent_label_prefix(&entry.target)
}

/// Resolves the real runtime status for an async-launched ACP subagent (`Agent` returning
/// `async_launched` immediately as `Success` while its sibling `bg_*` card tracks `Running`,
/// `Success`, `Failed`, or `Cancelled`). Non-async entries keep `entry.status` verbatim.
fn effective_subagent_status(
    entry: &WorkLogEntry,
    entry_idx: usize,
    work_log: &[WorkLogEntry],
) -> ToolStatus {
    if entry.status != ToolStatus::Success || !is_async_launch_receipt(&entry.detail_output) {
        return entry.status;
    }
    let label = normalized_subagent_label(entry);
    if label.is_empty() {
        return entry.status;
    }
    let ordinal = work_log[..entry_idx]
        .iter()
        .filter(|prev| {
            prev.kind == ToolKind::SubAgent && normalized_subagent_label(prev) == label
        })
        .count();
    let mut matched = work_log
        .iter()
        .filter(|cand| cand.id.starts_with("bg_") && normalized_subagent_label(cand) == label);
    matched
        .clone()
        .nth(ordinal)
        .or_else(|| matched.next_back())
        .map_or(entry.status, |bg| bg.status)
}

fn compact_command_label(command: &str, fallback_id: &str) -> String {
    let first_line = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return fallback_id.to_owned();
    }
    const MAX_CHARS: usize = 44;
    if first_line.chars().count() <= MAX_CHARS {
        first_line.to_owned()
    } else {
        let mut out: String = first_line.chars().take(MAX_CHARS - 1).collect();
        out.push('…');
        out
    }
}

fn extract_mux_session_id_from_text(text: &str) -> Option<String> {
    let marker = "mux_session=\"";
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    let sid = rest[..end].trim();
    (!sid.is_empty()).then(|| sid.to_owned())
}

fn extract_worklog_background_job(
    entry: &WorkLogEntry,
) -> Option<(String, String, bool, String)> {
    let combined = if !entry.detail_output.is_empty() {
        entry.detail_output.as_str()
    } else {
        entry.summary.as_str()
    };
    if let Some(sid) = extract_mux_session_id_from_text(combined)
        .or_else(|| extract_mux_session_id_from_text(&entry.summary))
    {
        let cmd = if !entry.target.trim().is_empty() {
            entry.target.trim().to_owned()
        } else {
            entry.title.trim().to_owned()
        };
        let alive = entry.status == ToolStatus::Running;
        return Some((sid, cmd, alive, combined.to_owned()));
    }
    let lower_title = entry.title.to_ascii_lowercase();
    if lower_title == "mux_session" {
        let target = entry.target.trim();
        let lower_sum = entry.summary.to_ascii_lowercase();
        let is_read_only_op = lower_sum.contains("list_sessions")
            || lower_sum.contains("capture_pane")
            || lower_sum.contains("kill_session");
        if !is_read_only_op && !target.is_empty() {
            let sid = target
                .split_whitespace()
                .next()
                .unwrap_or(&entry.id)
                .to_owned();
            return Some((
                sid,
                target.to_owned(),
                entry.status == ToolStatus::Running,
                combined.to_owned(),
            ));
        }
    }
    if entry.kind == ToolKind::Bash
        && (lower_title.contains("background") || lower_title.contains("daemon"))
    {
        let cmd = if !entry.target.trim().is_empty() {
            entry.target.trim().to_owned()
        } else {
            entry.title.trim().to_owned()
        };
        return Some((
            format!("bg-{}", entry.id),
            cmd,
            entry.status == ToolStatus::Running,
            combined.to_owned(),
        ));
    }
    None
}

fn is_artifact_extension(ext: &str) -> bool {
    matches!(
        ext,
        "md" | "markdown"
            | "txt"
            | "rst"
            | "adoc"
            | "csv"
            | "tsv"
            | "html"
            | "htm"
            | "pdf"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
    )
}

/// Resolves an observed successful document/rich-media file write or edit under the workspace root.
/// Verifies directly on disk when the workspace exists (so newly created files are never dropped by
/// a stale `workspace_files` index), while still honoring `indexed` for synthetic in-memory workspaces.
fn resolve_artifact_path(raw: &str, root: &Path, indexed: &HashSet<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_path = Path::new(trimmed);
    let relative = if raw_path.is_absolute() {
        raw_path.strip_prefix(root).ok()?
    } else {
        raw_path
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
    if !is_artifact_extension(ext.as_str()) {
        return None;
    }
    let rel_str = clean.to_str()?.replace(std::path::MAIN_SEPARATOR, "/");
    if indexed.contains(rel_str.as_str()) {
        return Some(rel_str);
    }
    if is_scoped_disk_file_cached(root, &clean, &rel_str) {
        return Some(rel_str);
    }
    None
}

fn extract_friendly_file_title(root: &Path, rel: &str) -> String {
    let fallback = Path::new(rel)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel)
        .to_owned();
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("md" | "markdown")) || !is_dir_cached(root) {
        return fallback;
    }
    let now = Instant::now();
    let key = (root.to_path_buf(), rel.to_owned());
    if let Ok(guard) = artifact_title_cache().lock()
        && let Some(entry) = guard.get(&key)
        && now.duration_since(entry.cached_at) < ARTIFACT_IO_CACHE_TTL
    {
        return entry.title.clone();
    }
    let full = root.join(rel);
    let title = std::fs::File::open(full)
        .ok()
        .and_then(|mut file| {
            let mut buf = [0u8; 2048];
            let n = file.read(&mut buf).ok()?;
            let text = String::from_utf8_lossy(&buf[..n]);
            extract_first_markdown_heading(&text)
        })
        .unwrap_or(fallback);
    if let Ok(mut guard) = artifact_title_cache().lock() {
        if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
            guard.retain(|_, v| now.duration_since(v.cached_at) < ARTIFACT_IO_CACHE_TTL);
            if guard.len() >= ARTIFACT_IO_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(
            key,
            CachedTitle {
                title: title.clone(),
                cached_at: now,
            },
        );
    }
    title
}

fn extract_first_markdown_heading(text: &str) -> Option<String> {
    let mut in_frontmatter = false;
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if idx == 0 && trimmed == "---" {
            in_frontmatter = true;
            continue;
        }
        if in_frontmatter {
            if trimmed == "---" || trimmed == "..." {
                in_frontmatter = false;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let heading = rest.trim().trim_end_matches('#').trim();
            if !heading.is_empty() {
                return Some(heading.to_owned());
            }
        }
    }
    None
}

fn clean_plan_title(title: &str, markdown: &str) -> Option<String> {
    let trimmed = title.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_owned());
    }
    extract_first_markdown_heading(markdown)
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
            subtitle: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_heading_skips_frontmatter_and_extracts_h1() {
        let md = "---\ntitle: ignored\n---\n\n# Track2 0day Autonomy Plan\n\nBody text.";
        assert_eq!(
            extract_first_markdown_heading(md).as_deref(),
            Some("Track2 0day Autonomy Plan")
        );
    }

    #[test]
    fn extract_mux_session_id_parses_auto_detach_banner() {
        let banner = "[auto-detached -> mux_session=\"bg_7\" (running, 30000ms, session-scoped).]";
        assert_eq!(
            extract_mux_session_id_from_text(banner).as_deref(),
            Some("bg_7")
        );
    }

    #[test]
    fn resolve_artifact_path_verifies_real_disk_without_stale_index() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("AUDIT_REPORT.md");
        std::fs::write(&report, "# Security Audit Report\n\nFindings...").unwrap();
        let empty_index = HashSet::new();
        let rel = resolve_artifact_path("AUDIT_REPORT.md", dir.path(), &empty_index);
        assert_eq!(rel.as_deref(), Some("AUDIT_REPORT.md"));
        assert_eq!(
            extract_friendly_file_title(dir.path(), "AUDIT_REPORT.md"),
            "Security Audit Report"
        );
    }

    #[test]
    fn effective_subagent_status_tracks_sibling_bg_card_for_async_launch_receipt() {
        let receipt = "Async agent launched successfully.\nagentId: agent_123";
        let work_log = vec![
            WorkLogEntry {
                id: "call_1".into(),
                kind: ToolKind::SubAgent,
                status: ToolStatus::Success,
                title: "Agent: Audit auth".into(),
                target: "Explore: Audit auth".into(),
                duration_ms: 320,
                summary: String::new(),
                detail_output: receipt.into(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
            WorkLogEntry {
                id: "call_2".into(),
                kind: ToolKind::SubAgent,
                status: ToolStatus::Success,
                title: "Agent: Audit billing".into(),
                target: "Explore: Audit billing".into(),
                duration_ms: 310,
                summary: String::new(),
                detail_output: receipt.into(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
            WorkLogEntry {
                id: "bg_auth".into(),
                kind: ToolKind::Mcp,
                status: ToolStatus::Running,
                title: "[后台] Audit auth".into(),
                target: "[后台] Audit auth".into(),
                duration_ms: 0,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
            WorkLogEntry {
                id: "bg_billing".into(),
                kind: ToolKind::Mcp,
                status: ToolStatus::Cancelled,
                title: "[Background] Audit billing".into(),
                target: "[Background] Audit billing".into(),
                duration_ms: 0,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        ];

        assert_eq!(
            effective_subagent_status(&work_log[0], 0, &work_log),
            ToolStatus::Running
        );
        assert_eq!(
            effective_subagent_status(&work_log[1], 1, &work_log),
            ToolStatus::Cancelled
        );
    }
}
