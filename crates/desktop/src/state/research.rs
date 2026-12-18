//! Pure research panel state projection, disk artifact fallback, citation link rewriting,
//! and non-blocking browser challenge extraction for Dual-Tier Deep Research.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use qioqio_plugins::m14_frontier_ledger::FrontierCellState;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::i18n::{Locale, tr};
use crate::state::blackboard::BlackboardSnapshot;

pub const RESEARCH_CITE_SCHEME: &str = "qioqio-cite://source/";

/// Segmented sub-tabs inside `RightDockTab::Research`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchSubTab {
    #[default]
    Plan,
    Sources,
    Report,
}

impl ResearchSubTab {
    pub const ALL: [Self; 3] = [Self::Plan, Self::Sources, Self::Report];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Plan => tr(locale, "Plan", "计划"),
            Self::Sources => tr(locale, "Sources", "来源"),
            Self::Report => tr(locale, "Report", "报告"),
        }
    }
}

/// Deterministic `M08` ledger verification status for a research source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationVerificationStatus {
    Verified,
    Contradicted,
    #[default]
    Unverified,
}

impl CitationVerificationStatus {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Verified => tr(locale, "Verified", "已核验"),
            Self::Contradicted => tr(locale, "Contradicted", "存在冲突"),
            Self::Unverified => tr(locale, "Unverified", "未核验"),
        }
    }
}

/// Deduplicated `[1]..[N]` source card projected from Blackboard provenance and/or
/// `.qioqio/research/<session_id>/sources/*.meta.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchSourceCard {
    pub index: usize,
    pub source_id: String,
    pub title: String,
    pub url: String,
    pub independence_key: String,
    pub channel_label: String,
    pub fetched_at_utc: String,
    pub verification: CitationVerificationStatus,
    pub corroborates: Vec<String>,
    pub contradicts: Vec<String>,
    pub excerpt: Option<String>,
    pub snapshot_path: Option<PathBuf>,
}

/// Dismissible notice shown when a browser-assisted fetch/search encounters a verification wall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchChallengeNotice {
    pub id: String,
    pub url: Option<String>,
    pub message: String,
    pub dismissed: bool,
}

/// Tier-2 Frontier coverage summary projected from `M14` cells or local session status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResearchFrontierMetrics {
    pub covered: usize,
    pub total: usize,
    pub closed_boundaries: usize,
    pub active_cells: usize,
}

/// Complete read-only projection rendered by `ui::research_panel`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResearchPanelSnapshot {
    pub research_dir: Option<PathBuf>,
    pub report_path: Option<PathBuf>,
    pub report_markdown: Option<String>,
    pub report_modified_ms: Option<u64>,
    pub sources: Vec<ResearchSourceCard>,
    pub frontier: ResearchFrontierMetrics,
    pub verified_count: usize,
    pub contradicted_count: usize,
    pub unverified_count: usize,
    pub verification_summary: Option<String>,
}

impl ResearchPanelSnapshot {
    #[must_use]
    pub fn has_report(&self) -> bool {
        self.report_markdown
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }

    #[must_use]
    pub fn has_any_content(&self) -> bool {
        self.has_report() || !self.sources.is_empty() || self.frontier.total > 0
    }
}

#[derive(Deserialize)]
struct DiskSourceMeta {
    #[serde(default)]
    source_id: String,
    #[serde(default)]
    requested_url: String,
    #[serde(default)]
    final_url: String,
    #[serde(default)]
    independence_key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    fetched_at_utc: String,
    #[serde(default)]
    channel: String,
}

/// Formats a raw retrieval channel identifier into a concise UI badge label.
#[must_use]
pub fn format_channel_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "deepseek" | "deepseek_api" | "deepseek_search" | "deepseek_fetch" | "api" => {
            "DeepSeek API".to_owned()
        }
        "browser_dom" | "browser" | "browser_extension" | "page_extract" | "serp_search" => {
            "Browser DOM".to_owned()
        }
        "web_ai_lead" | "web_ai_synthesis" | "web_ai_query" => "Web AI Lead".to_owned(),
        "workspace_file" | "local_repo" | "workspace" => "Local Repo".to_owned(),
        "local_fetch" | "http" => "Web Fetch".to_owned(),
        "public_academic" | "arxiv" | "openalex" | "crossref" | "wikipedia" => {
            "Academic API".to_owned()
        }
        "" => "Web Source".to_owned(),
        other => other.to_owned(),
    }
}

/// Projects a [`ResearchPanelSnapshot`] from live Blackboard state, optional local status counts,
/// and read-only disk artifacts under `<work_dir>/.qioqio/research/`.
#[must_use]
pub fn project_research_snapshot(
    blackboard: &BlackboardSnapshot,
    workdir: Option<&Path>,
    thread_id: Option<&str>,
    status_frontier: Option<(usize, usize)>,
) -> ResearchPanelSnapshot {
    let meta_val = blackboard
        .entries
        .iter()
        .find(|e| e.key == "research/meta")
        .map(|e| &e.value);
    let verification_val = blackboard
        .entries
        .iter()
        .find(|e| e.key == "research/verification")
        .map(|e| &e.value);

    let (research_dir, report_path) =
        resolve_research_paths(meta_val, workdir, thread_id);

    let mut report_markdown = None;
    let mut report_modified_ms = None;
    if let Some(ref rp) = report_path
        && let Ok(text) = fs::read_to_string(rp)
        && !text.trim().is_empty()
    {
        report_modified_ms = file_modified_ms(rp);
        report_markdown = Some(text);
    }

    let disk_verification = research_dir
        .as_deref()
        .map(|d| d.join("verification_status.json"))
        .filter(|p| regular_file(p))
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let ver_root = verification_val.or(disk_verification.as_ref());
    let (ver_by_key, verification_summary) = parse_verification_lookup(ver_root);

    // Collect deduplicated sources from disk `.meta.json` + blackboard `frontier/evidence/*`.
    let mut by_dedup: BTreeMap<String, ResearchSourceCard> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    if let Some(ref dir) = research_dir {
        let sources_dir = dir.join("sources");
        if regular_dir(&sources_dir) {
            let mut meta_files: Vec<PathBuf> = fs::read_dir(&sources_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| regular_file(p))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".meta.json"))
                })
                .collect();
            meta_files.sort();
            for meta_path in meta_files {
                let Ok(raw) = fs::read_to_string(&meta_path) else {
                    continue;
                };
                let Ok(meta) = serde_json::from_str::<DiskSourceMeta>(&raw) else {
                    continue;
                };
                let url = if !meta.final_url.trim().is_empty() {
                    meta.final_url.trim().to_owned()
                } else {
                    meta.requested_url.trim().to_owned()
                };
                let dedup = source_dedup_key(&meta.source_id, &url);
                if dedup.is_empty() {
                    continue;
                }
                let md_path = meta_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.trim_end_matches(".meta.json"))
                    .map(|stem| sources_dir.join(format!("{stem}.md")))
                    .filter(|p| regular_file(p));
                let excerpt = md_path.as_deref().and_then(read_snapshot_excerpt);
                let title = if !meta.title.trim().is_empty() {
                    meta.title.trim().to_owned()
                } else if !url.is_empty() {
                    url.clone()
                } else {
                    meta.source_id.clone()
                };
                let host = if !meta.independence_key.trim().is_empty() {
                    meta.independence_key.trim().to_owned()
                } else {
                    host_from_locator(&url)
                };
                let status = lookup_verification_status(
                    &ver_by_key,
                    &meta.source_id,
                    &url,
                    false,
                );
                if !by_dedup.contains_key(&dedup) {
                    order.push(dedup.clone());
                }
                by_dedup.insert(
                    dedup,
                    ResearchSourceCard {
                        index: 0,
                        source_id: meta.source_id,
                        title,
                        url,
                        independence_key: host,
                        channel_label: format_channel_label(&meta.channel),
                        fetched_at_utc: meta.fetched_at_utc,
                        verification: status,
                        corroborates: Vec::new(),
                        contradicts: Vec::new(),
                        excerpt,
                        snapshot_path: md_path,
                    },
                );
            }
        }
    }

    // Merge blackboard `frontier/evidence/*` and `research/source/*` records.
    for entry in &blackboard.entries {
        if !entry.key.starts_with("frontier/evidence/") && !entry.key.starts_with("research/source/") {
            continue;
        }
        let val = &entry.value;
        let prov = val.get("provenance").unwrap_or(val);
        let url = first_nonempty_str(prov, &["source_locator", "final_url", "url", "requested_url"])
            .or_else(|| first_nonempty_str(val, &["source_locator", "url", "target"]))
            .unwrap_or_default();
        let source_id = first_nonempty_str(prov, &["source_id", "id"])
            .or_else(|| first_nonempty_str(val, &["id", "evidence_id"]))
            .unwrap_or_else(|| entry.key.clone());
        let dedup = source_dedup_key(&source_id, &url);
        if dedup.is_empty() {
            continue;
        }
        let contradicts = str_vec(prov, "contradicts");
        let corroborates = str_vec(prov, "corroborates");
        let has_contradiction = !contradicts.is_empty();
        let snapshot_loc = first_nonempty_str(prov, &["snapshot_locator", "snapshot_path"]);
        let snapshot_path = snapshot_loc
            .as_deref()
            .and_then(|loc| resolve_snapshot_locator(loc, workdir, research_dir.as_deref()));
        let excerpt = first_nonempty_str(prov, &["verbatim_excerpt", "excerpt", "summary"])
            .or_else(|| first_nonempty_str(val, &["summary", "claim", "detail"]))
            .or_else(|| snapshot_path.as_deref().and_then(read_snapshot_excerpt));
        let title = first_nonempty_str(prov, &["title"])
            .or_else(|| first_nonempty_str(val, &["title", "label", "summary"]))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !url.is_empty() {
                    url.clone()
                } else {
                    source_id.clone()
                }
            });
        let host = first_nonempty_str(prov, &["independence_key", "host"])
            .unwrap_or_else(|| host_from_locator(&url));
        let channel = first_nonempty_str(prov, &["channel", "source_kind"]).unwrap_or_default();
        let fetched_at = first_nonempty_str(prov, &["fetched_at_utc", "timestamp"])
            .unwrap_or_else(|| entry.updated_at.to_rfc3339());
        if let Some(existing) = by_dedup.get_mut(&dedup) {
            if existing.excerpt.is_none() {
                existing.excerpt = excerpt;
            }
            for c in corroborates {
                if !existing.corroborates.contains(&c) {
                    existing.corroborates.push(c);
                }
            }
            for c in contradicts {
                if !existing.contradicts.contains(&c) {
                    existing.contradicts.push(c);
                }
            }
            if !existing.contradicts.is_empty() {
                existing.verification = CitationVerificationStatus::Contradicted;
            } else {
                existing.verification = lookup_verification_status(
                    &ver_by_key,
                    &existing.source_id,
                    &existing.url,
                    false,
                );
            }
        } else {
            let status = lookup_verification_status(
                &ver_by_key,
                &source_id,
                &url,
                has_contradiction,
            );
            order.push(dedup.clone());
            by_dedup.insert(
                dedup,
                ResearchSourceCard {
                    index: 0,
                    source_id,
                    title,
                    url,
                    independence_key: host,
                    channel_label: format_channel_label(&channel),
                    fetched_at_utc: fetched_at,
                    verification: status,
                    corroborates,
                    contradicts,
                    excerpt,
                    snapshot_path,
                },
            );
        }
    }

    let mut sources = Vec::with_capacity(order.len());
    let mut verified_count = 0usize;
    let mut contradicted_count = 0usize;
    let mut unverified_count = 0usize;
    for key in order {
        if let Some(mut card) = by_dedup.remove(&key) {
            card.index = sources.len() + 1;
            match card.verification {
                CitationVerificationStatus::Verified => verified_count += 1,
                CitationVerificationStatus::Contradicted => contradicted_count += 1,
                CitationVerificationStatus::Unverified => unverified_count += 1,
            }
            sources.push(card);
        }
    }

    let frontier = project_frontier_metrics(blackboard, status_frontier);

    ResearchPanelSnapshot {
        research_dir,
        report_path,
        report_markdown,
        report_modified_ms,
        sources,
        frontier,
        verified_count,
        contradicted_count,
        unverified_count,
        verification_summary,
    }
}

fn project_frontier_metrics(
    blackboard: &BlackboardSnapshot,
    status_frontier: Option<(usize, usize)>,
) -> ResearchFrontierMetrics {
    if !blackboard.frontier_cells.is_empty() {
        let total = blackboard.frontier_cells.len();
        let mut covered = 0usize;
        let mut closed_boundaries = 0usize;
        let mut active_cells = 0usize;
        for cell in &blackboard.frontier_cells {
            match cell.state {
                FrontierCellState::Verified { .. } => covered += 1,
                FrontierCellState::HardClosed { .. } => {
                    covered += 1;
                    closed_boundaries += 1;
                }
                FrontierCellState::ScopedTried { .. } => {
                    covered += 1;
                }
                FrontierCellState::InProgress { .. }
                | FrontierCellState::Uncovered
                | FrontierCellState::ReopenCandidate { .. }
                | FrontierCellState::EnvError { .. } => active_cells += 1,
            }
        }
        return ResearchFrontierMetrics {
            covered,
            total,
            closed_boundaries,
            active_cells,
        };
    }
    let summary = &blackboard.frontier_summary;
    if summary.total > 0 {
        return ResearchFrontierMetrics {
            covered: summary.covered,
            total: summary.total,
            closed_boundaries: summary.hard_closed,
            active_cells: summary.total.saturating_sub(summary.covered),
        };
    }
    if let Some((covered, total)) = status_frontier
        && total > 0
    {
        return ResearchFrontierMetrics {
            covered,
            total,
            closed_boundaries: 0,
            active_cells: total.saturating_sub(covered),
        };
    }
    ResearchFrontierMetrics::default()
}

impl ResearchSourceCard {
    pub(crate) fn matches_search(&self, raw: &str) -> bool {
        let query = raw.trim().to_lowercase();
        query.is_empty()
            || [&self.title, &self.url, &self.independence_key, &self.channel_label]
                .iter().any(|text| text.to_lowercase().contains(&query))
            || format!("[{}]", self.index) == query
            || self.index.to_string() == query
    }
}

const FAST_BINDING: &str = "desktop-fast-research.json";

#[derive(Serialize, Deserialize)]
struct FastBinding {
    thread_id: String,
    runtime_id: String,
}

// Desktop's hosted CLI allocates a new UUID per turn, even on --resume.
// Capture it while that exact child holds this thread's event log lock.
// Never infer ownership from artifact timestamps or trust a stale lock file.
pub(crate) fn bind_fast_owner(dir: &Path, thread: &str, pid: u32) -> bool {
    use std::io::Write as _;

    let log = dir.join("events.jsonl");
    if !regular_dir(dir) || !regular_file(&log) || !regular_file(&dir.join("events.jsonl.lock")) {
        return false;
    }
    let Some(owner) = qioqio_core::probe_active_session_owner(&log) else {
        return false;
    };
    if owner.pid != pid || owner.owner_kind != "cli-interactive" {
        return false;
    }
    let Some(runtime_id) = owner.session_id.filter(|s| uuid::Uuid::parse_str(s).is_ok()) else {
        return false;
    };
    let binding = FastBinding { thread_id: thread.to_owned(), runtime_id };
    let Ok(bytes) = serde_json::to_vec(&binding) else { return false };
    let tmp = dir.join(format!(".{FAST_BINDING}.{}", uuid::Uuid::new_v4()));
    let Ok(mut file) = fs::File::create_new(&tmp) else { return false };
    let written = file.write_all(&bytes);
    drop(file);
    if written.is_err() || fs::rename(&tmp, dir.join(FAST_BINDING)).is_err() {
        let _ = fs::remove_file(tmp);
        return false;
    }
    true
}

pub(crate) fn fast_runtime_id(dir: &Path, thread: &str) -> Option<String> {
    let path = dir.join(FAST_BINDING);
    if !regular_dir(dir) || !regular_file(&path) || fs::metadata(&path).ok()?.len() > 1024 {
        return None;
    }
    let binding: FastBinding = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (binding.thread_id == thread && uuid::Uuid::parse_str(&binding.runtime_id).is_ok())
        .then_some(binding.runtime_id)
}

fn regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

// A desktop thread can own a distinct runtime session. Only its scoped
// blackboard can establish that binding; a path or modification time cannot.
fn resolve_research_paths(
    meta_val: Option<&Value>,
    workdir: Option<&Path>,
    thread_id: Option<&str>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let (Some(wd), Some(tid)) = (workdir, thread_id) else {
        return (None, None);
    };
    let runtime_id = meta_val.and_then(|v| first_nonempty_str(v, &["session_id"]));
    let sid = runtime_id.as_deref().unwrap_or(tid);
    if sid.is_empty() || sanitize_slug(sid) != sid {
        return (None, None);
    }
    let mut dir = wd.to_path_buf();
    for component in [".qioqio", "research", sid] {
        dir.push(component);
        if !regular_dir(&dir) {
            return (None, None);
        }
    }
    let report = dir.join("report.md");
    (Some(dir), regular_file(&report).then_some(report))
}

fn parse_verification_lookup(
    root: Option<&Value>,
) -> (HashMap<String, CitationVerificationStatus>, Option<String>) {
    let mut map = HashMap::new();
    let Some(val) = root else {
        return (map, None);
    };
    let summary = first_nonempty_str(val, &["summary", "status_summary", "message"]);
    let items = val
        .get("sources")
        .or_else(|| val.get("citations"))
        .or_else(|| val.get("entries"))
        .and_then(Value::as_array);
    if let Some(arr) = items {
        for item in arr {
            let status_raw = first_nonempty_str(item, &["status", "verification", "state"])
                .unwrap_or_default()
                .to_ascii_lowercase();
            let status = match status_raw.as_str() {
                "verified" | "pass" | "passed" | "ok" => CitationVerificationStatus::Verified,
                "contradicted" | "conflict" | "disputed" => {
                    CitationVerificationStatus::Contradicted
                }
                _ => CitationVerificationStatus::Unverified,
            };
            for field in ["source_id", "url", "final_url", "source_locator", "id"] {
                if let Some(k) = item
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    map.insert(k.to_owned(), status);
                }
            }
        }
    }
    if let Some(unverified) = val.get("unverified_urls").and_then(Value::as_array) {
        for u in unverified.iter().filter_map(Value::as_str) {
            map.insert(
                u.trim().to_owned(),
                CitationVerificationStatus::Unverified,
            );
        }
    }
    (map, summary)
}

fn lookup_verification_status(
    lookup: &HashMap<String, CitationVerificationStatus>,
    source_id: &str,
    url: &str,
    has_contradiction: bool,
) -> CitationVerificationStatus {
    if has_contradiction {
        return CitationVerificationStatus::Contradicted;
    }
    // A cached page or event is evidence of collection, not verification.
    use CitationVerificationStatus::{Contradicted, Unverified, Verified};
    match (lookup.get(source_id.trim()), lookup.get(url.trim())) {
        (Some(Contradicted), _) | (_, Some(Contradicted)) => Contradicted,
        (Some(Unverified), _) | (_, Some(Unverified)) => Unverified,
        (Some(Verified), _) | (_, Some(Verified)) => Verified,
        _ => Unverified,
    }
}

fn source_dedup_key(source_id: &str, url: &str) -> String {
    let url = url.trim();
    if url.is_empty() { source_id.trim() } else { url }.to_owned()
}

fn host_from_locator(locator: &str) -> String {
    let trimmed = locator.trim();
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let host = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .trim_start_matches("www.");
        if !host.is_empty() {
            return host.to_ascii_lowercase();
        }
    }
    if trimmed.is_empty() {
        "local".to_owned()
    } else {
        "local-repo".to_owned()
    }
}

fn resolve_path_relative(raw: &str, workdir: Option<&Path>) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    if p.is_absolute() {
        p
    } else if let Some(wd) = workdir {
        wd.join(p)
    } else {
        p
    }
}

fn resolve_snapshot_locator(raw: &str, workdir: Option<&Path>, dir: Option<&Path>) -> Option<PathBuf> {
    let stripped = raw
        .trim()
        .split_once(":L")
        .map_or(raw.trim(), |(path, _)| path);
    if stripped.is_empty() {
        return None;
    }
    let path = resolve_path_relative(stripped, workdir);
    let sources = dir?.join("sources");
    (path.parent() == Some(sources.as_path())
        && path.extension().is_some_and(|ext| ext == "md")
        && regular_dir(&sources)
        && regular_file(&path))
        .then_some(path)
}

fn read_snapshot_excerpt(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let excerpt: String = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(10)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(560)
        .collect();
    (!excerpt.is_empty()).then_some(excerpt)
}

fn file_modified_ms(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as u64)
}

fn sanitize_slug(raw: &str) -> String {
    let out: String = raw
        .chars()
        .take(96)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = out.trim_matches(['_', '.', '-']);
    if trimmed.is_empty() || trimmed.contains("..") {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn first_nonempty_str(val: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = val
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn str_vec(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Parses a `qioqio-cite://source/<n>` URI into its 1-based source index `n`.
#[must_use]
pub fn parse_citation_href(url: &str) -> Option<usize> {
    let rest = url.trim().strip_prefix(RESEARCH_CITE_SCHEME)?;
    let n = rest.trim().parse::<usize>().ok()?;
    (n >= 1).then_some(n)
}

/// Rewrites standalone numeric citations `[n]` (and comma-separated lists like `[1, 2]`)
/// into clickable `qioqio-cite://source/<n>` Markdown links when `1 <= n <= max_source_index`.
///
/// Preserves inline code spans, existing Markdown links `[label](url)`, reference definitions
/// `[1]: https://...`, and images `![alt](url)`.
#[must_use]
pub fn rewrite_research_citations(markdown: &str, max_source_index: usize) -> String {
    if max_source_index == 0 || !markdown.contains('[') {
        return markdown.to_owned();
    }
    let bytes = markdown.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    let mut in_code = false;
    let mut code_ticks = 0usize;

    while i < len {
        // Track inline backtick code spans
        if bytes[i] == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if !in_code {
                in_code = true;
                code_ticks = count;
            } else if count == code_ticks {
                in_code = false;
                code_ticks = 0;
            }
            out.push_str(&markdown[start..i]);
            continue;
        }
        if in_code {
            let ch = markdown[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'[' {
            // Skip image prefix `![` and escaped `\[`
            let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
            if matches!(prev, Some(b'!' | b'\\')) {
                out.push('[');
                i += 1;
                continue;
            }
            if let Some(rel_close) = markdown[i + 1..].find(']') {
                let close = i + 1 + rel_close;
                let inner = &markdown[i + 1..close];
                let next = bytes.get(close + 1).copied();
                // Do NOT rewrite existing `[n](...)`, `[n][...]`, or reference definition `[n]: ...`
                let followed_by_link_syntax = matches!(next, Some(b'(' | b'[' | b':'));
                if !followed_by_link_syntax
                    && let Some(nums) = parse_citation_bracket_list(inner, max_source_index)
                {
                    for (idx, num) in nums.iter().enumerate() {
                        if idx > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(&format!("[\\[{num}\\]]({RESEARCH_CITE_SCHEME}{num})"));
                    }
                    i = close + 1;
                    continue;
                }
            }
        }
        let ch = markdown[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_citation_bracket_list(inner: &str, max_source_index: usize) -> Option<Vec<usize>> {
    let trimmed = inner.trim();
    if trimmed.is_empty() || trimmed.len() > 24 {
        return None;
    }
    let mut nums = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = p.parse::<usize>().ok()?;
        if n == 0 || n > max_source_index {
            return None;
        }
        nums.push(n);
    }
    (!nums.is_empty()).then_some(nums)
}

/// Detects a non-blocking `human_action_required` browser verification notice from tool output.
#[must_use]
pub fn detect_human_action_required(tool_name: &str, output: &str) -> Option<(Option<String>, String)> {
    let lower_tool = tool_name.to_ascii_lowercase();
    if !lower_tool.contains("web") && !lower_tool.contains("browser") {
        return None;
    }
    if !output.contains("human_action_required") {
        return None;
    }
    let url = extract_first_http_url(output);
    Some((url, output.trim().chars().take(240).collect()))
}

fn extract_first_http_url(text: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        if let Some(pos) = text.find(prefix) {
            let slice = &text[pos..];
            let end = slice
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>' | ',' | ';')
                })
                .unwrap_or(slice.len());
            let clean = slice[..end].trim_end_matches('.');
            if clean.len() > prefix.len() {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "research_tests.rs"]
mod tests;
