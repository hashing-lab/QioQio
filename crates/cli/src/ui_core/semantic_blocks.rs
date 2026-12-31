//! Structured semantic blocks: the immutable, rendering-free units a frontend
//! commits to its scrollback (user prompts, tool cards, file diffs, assistant
//! markdown, system notices).
//!
//! All preview truncation, hidden-line accounting, and diff modeling happens
//! HERE so frontends never re-parse raw tool JSON or patch text.

use qioqio_core::{EventEnvelope, EventPayload};

use crate::interactive::history::TranscriptEntry;
use crate::interactive::history::TranscriptKind;
use crate::ui_core::protocol::{ApprovalTier, NoticeLevel};

/// Hard cap on preview lines rendered inline in a tool-call card.
pub const MAX_PREVIEW_LINES: usize = 8;
/// Soft per-line character cap before a preview line is ellipsized.
const MAX_PREVIEW_LINE_CHARS: usize = 240;

/// Severity for [`SemanticBlock::SystemNoticeBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCallStatus {
    Success,
    Error,
}

/// A single line inside a [`DiffHunk`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Added,
    Removed,
    Context,
}

/// One unified-diff hunk for a [`SemanticBlock::FileDiffBlock`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunk {
    /// Hunk header rendered above the body (e.g. `@@ -12,3 +12,5 @@`).
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// Fixed semantic blocks committed to the scrollback once their content is
/// final. Emitted via `UiEvent::CommitBlock`.
#[derive(Clone, Debug, PartialEq)]
pub enum SemanticBlock {
    /// The user's prompt as displayed (paste capsules kept folded).
    UserPromptBlock {
        display_text: String,
        /// Capsule labels folded into `display_text`, e.g.
        /// `[Pasted text #1 · 50 lines]`.
        pasted_summaries: Vec<String>,
    },
    /// Model reasoning surfaced separately from the answer.
    ThinkingBlock {
        content: String,
        elapsed_ms: Option<u64>,
        collapsed_by_default: bool,
    },
    /// A finalized tool-call card with truncated preview and hidden-line count.
    ToolCallBlock {
        call_id: String,
        tool_name: String,
        concise_title: String,
        status: ToolCallStatus,
        elapsed_ms: Option<u64>,
        preview_lines: Vec<String>,
        hidden_line_count: usize,
        is_error: bool,
    },
    /// Structured line-level red/green diff for file-modifying tools
    /// (`write` / `apply_patch` / `hashline_edit`).
    FileDiffBlock {
        file_path: String,
        additions: usize,
        deletions: usize,
        hunks: Vec<DiffHunk>,
    },
    /// Completed assistant answer as raw markdown.
    AssistantMarkdownBlock { markdown_raw: String },
    /// Structured `/context` prompt budget distribution & breakdown inspector.
    ContextInspectorBlock(Box<crate::ui_core::context_inspector::ContextInspectorData>),
    /// Startup welcome banner (logo, app name, version, active model/scenario, workdir).
    WelcomeBannerBlock {
        app_name: String,
        version: String,
        workdir: String,
        model_id: String,
        scenario_id: String,
    },
    /// System / error / warning notice.
    SystemNoticeBlock { level: NoticeLevel, message: String },
}

/// Maps a transcript entry (already derived from the event log) into semantic
/// blocks. `User`, `ToolCall` and `ToolResult` variants return empty: user
/// prompts are emitted by the controller at submit time (with paste summaries)
/// and tool cards are aggregated from raw envelopes.
pub fn transcript_to_block(entry: &TranscriptEntry) -> Vec<SemanticBlock> {
    let notice = |lvl| SemanticBlock::SystemNoticeBlock { level: lvl, message: entry.content.clone() };
    match &entry.kind {
        TranscriptKind::User | TranscriptKind::ToolCall { .. } | TranscriptKind::ToolResult { .. } => Vec::new(),
        TranscriptKind::Assistant { reasoning, .. } => {
            let mut blocks = Vec::new();
            if let Some(r) = reasoning.as_ref().filter(|r| !r.trim().is_empty()) {
                blocks.push(SemanticBlock::ThinkingBlock {
                    content: r.clone(),
                    elapsed_ms: None,
                    collapsed_by_default: true,
                });
            }
            if !entry.content.trim().is_empty() {
                blocks.push(SemanticBlock::AssistantMarkdownBlock {
                    markdown_raw: entry.content.clone(),
                });
            }
            blocks
        }
        TranscriptKind::Steering { source } => vec![SemanticBlock::SystemNoticeBlock {
            level: NoticeLevel::Info,
            message: format!("[steering:{source}] {}", entry.content),
        }],
        TranscriptKind::Verification { passed, .. } => vec![notice(if *passed { NoticeLevel::Info } else { NoticeLevel::Warn })],
        TranscriptKind::HookDecision { decision, .. } => {
            vec![notice(if decision == "block" { NoticeLevel::Warn } else { NoticeLevel::Info })]
        }
        TranscriptKind::Blackboard { op, key } => vec![SemanticBlock::SystemNoticeBlock {
            level: NoticeLevel::Info,
            message: format!("[blackboard] {op} {key}"),
        }],
        TranscriptKind::Compaction { .. } => vec![notice(NoticeLevel::Info)],
        TranscriptKind::ExternalOutput { executor_id, stream } => {
            vec![SemanticBlock::SystemNoticeBlock {
                level: NoticeLevel::Info,
                message: format!("[{executor_id}/{stream}] {}", entry.content),
            }]
        }
        TranscriptKind::System => vec![notice(NoticeLevel::Info)],
        TranscriptKind::Error => vec![notice(NoticeLevel::Error)],
    }
}

/// Truncates raw tool output into `(preview_lines, hidden_line_count)`.
/// Keeps the first [`MAX_PREVIEW_LINES`] lines and counts the rest; each line
/// is capped at [`MAX_PREVIEW_LINE_CHARS`] chars with an ellipsis.
pub fn truncate_preview(content: &str) -> (Vec<String>, usize) {
    let all_lines: Vec<String> = content
        .lines()
        .map(|line| {
            let trimmed_end = line.trim_end();
            if trimmed_end.chars().count() > MAX_PREVIEW_LINE_CHARS {
                let cut: String = trimmed_end.chars().take(MAX_PREVIEW_LINE_CHARS).collect();
                format!("{cut}…")
            } else {
                trimmed_end.to_owned()
            }
        })
        .collect();
    let hidden = all_lines.len().saturating_sub(MAX_PREVIEW_LINES);
    (all_lines.into_iter().take(MAX_PREVIEW_LINES).collect(), hidden)
}

/// Builds a compact, human title for a tool-call card from its name/args.
pub fn concise_tool_title(tool_name: &str, args: &serde_json::Value) -> String {
    let arg_str = |key: &str| args.get(key).and_then(serde_json::Value::as_str).unwrap_or_default();
    match tool_name {
        "read" => format!("Read {}", arg_str("path")),
        "write" => format!("Write {}", arg_str("path")),
        "edit" => format!("Edit {}", arg_str("path")),
        "glob" => format!("Glob {}", arg_str("pattern")),
        "ls" => {
            let p = arg_str("path");
            if p.is_empty() {
                "List .".to_owned()
            } else {
                format!("List {p}")
            }
        }
        "web_search" => format!("Search {}", arg_str("query")),
        "web_fetch" => format!("Fetch {}", arg_str("url")),
        "screenshot" => {
            let url = arg_str("url");
            if !url.is_empty() {
                format!("Screenshot {url}")
            } else {
                let target = arg_str("target");
                if target.is_empty() || target == "auto" {
                    "Screenshot screen".to_owned()
                } else {
                    format!("Screenshot {target}")
                }
            }
        }
        "apply_patch" => format!("Patch {}", first_patch_file(arg_str("patch")).unwrap_or_default()),
        "bash_pty" => {
            let cmd = arg_str("command");
            let short: String = cmd.chars().take(48).collect();
            if cmd.chars().count() > 48 {
                format!("Bash {short}…")
            } else {
                format!("Bash {short}")
            }
        }
        other => other.to_owned(),
    }
}

/// Extracts a non-empty command, path, URL, or title from generic/ACP approval arguments
/// (`{"title", "tool_kind", "locations", "raw_input": { ... }}`).
fn extract_nested_tool_target(args: &serde_json::Value) -> String {
    let first_non_empty = |obj: &serde_json::Value, keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|key| {
            obj.get(*key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
    };

    const DIRECT_KEYS: &[&str] = &[
        "command",
        "cmd",
        "CommandLine",
        "path",
        "Path",
        "file_path",
        "AbsolutePath",
        "TargetFile",
        "url",
        "Url",
        "query",
        "Query",
        "pattern",
    ];
    if let Some(found) = first_non_empty(args, DIRECT_KEYS) {
        return found;
    }
    if let Some(raw_input) = args.get("raw_input") {
        if let Some(found) = first_non_empty(raw_input, DIRECT_KEYS) {
            return found;
        }
        if let Some(s) = raw_input.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return s.to_owned();
        }
    }
    if let Some(locations) = args.get("locations").and_then(serde_json::Value::as_array) {
        for loc in locations {
            if let Some(s) = loc.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return s.to_owned();
            }
            if let Some(s) = loc
                .get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return s.to_owned();
            }
        }
    }
    args.get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_default()
}

/// One-line summary of what a tool call targets, used in approval prompts.
pub fn summarize_tool_target(tool_name: &str, args: &serde_json::Value) -> String {
    let arg_str = |key: &str| args.get(key).and_then(serde_json::Value::as_str).unwrap_or_default();
    match tool_name {
        "bash_pty" | "sandbox_bypass" => {
            let cmd = arg_str("command");
            if !cmd.is_empty() {
                cmd.to_owned()
            } else {
                extract_nested_tool_target(args)
            }
        }
        "switch_scenario" => {
            let from = arg_str("from");
            let to = arg_str("scenario");
            if from.is_empty() { to.to_owned() } else { format!("{from} -> {to}") }
        }
        // The patch header itself (`--- /dev/null` for creations) carries no
        // readable target; surface the affected file instead.
        "glob" => arg_str("pattern").to_owned(),
        "ls" => {
            let p = arg_str("path");
            if p.is_empty() {
                ".".to_owned()
            } else {
                p.to_owned()
            }
        }
        "web_search" => arg_str("query").to_owned(),
        "web_fetch" => arg_str("url").to_owned(),
        "screenshot" => {
            let url = arg_str("url");
            if !url.is_empty() {
                url.to_owned()
            } else {
                let target = arg_str("target");
                if target.is_empty() || target == "auto" {
                    "screen".to_owned()
                } else {
                    target.to_owned()
                }
            }
        }
        "apply_patch" => first_patch_file(arg_str("patch"))
            .map(|f| format!("patch {f}"))
            .unwrap_or_default(),
        "manage_room_member_memory" => {
            let member = arg_str("member").trim_start_matches('@');
            let action = arg_str("action");
            match (member.is_empty(), action.is_empty()) {
                (false, false) => format!("@{member} · {action}"),
                (false, true) => format!("@{member}"),
                (true, false) => action.to_owned(),
                (true, true) => String::new(),
            }
        }
        _ => extract_nested_tool_target(args),
    }
}

/// Session-scope label shown for `ApprovalDecision::AllowSession`.
pub fn session_scope_label(tool_name: &str) -> String {
    match tool_name {
        "sandbox_bypass" => "unsandboxed host retry for the rest of this session".to_owned(),
        "switch_scenario" => "scenario switches for the rest of this session".to_owned(),
        _ => format!("{tool_name} for the rest of this session"),
    }
}

/// Heuristically classifies an approval request into a UI risk tier.
///
/// This is a *presentation* classification only — the enforcement boundary
/// stays inside `m10_safety_guard`. Destructive shell commands and file
/// deletions surface as `HighRisk` (frontend default-focuses "deny" with a
/// second-confirm); everything else is `Standard`.
pub fn classify_approval_tier(tool_name: &str, args: &serde_json::Value) -> ApprovalTier {
    let arg_str = |key: &str| args.get(key).and_then(serde_json::Value::as_str).unwrap_or_default();
    let is_exec_tool = matches!(tool_name, "bash_pty" | "sandbox_bypass" | "run_command")
        || args
            .get("tool_kind")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|k| k.eq_ignore_ascii_case("execute"));
    if is_exec_tool {
        let cmd = {
            let direct = arg_str("command");
            if !direct.is_empty() {
                direct.to_owned()
            } else {
                extract_nested_tool_target(args)
            }
        };
        const HIGH_RISK_PATTERNS: &[&str] = &[
            "rm -rf", "rm -fr", "sudo ", "mkfs", "dd if=", "shutdown", "reboot",
            "git push --force", "git push -f", "chmod -R 777", "curl | sh", "drop table",
        ];
        if HIGH_RISK_PATTERNS.iter().any(|p| cmd.contains(p)) {
            return ApprovalTier::HighRisk;
        }
    }
    if tool_name == "apply_patch" {
        // Only file deletion (`+++ /dev/null`, the new side being absent) is
        // high-risk; creation patches (`--- /dev/null`) stay Standard, matching
        // the equivalent full-file `write` tool.
        let deletes_file = arg_str("patch").lines().any(|l| {
            l.split('\t').next().is_some_and(|h| h.trim() == "+++ /dev/null")
        });
        if deletes_file {
            return ApprovalTier::HighRisk;
        }
    }
    ApprovalTier::Standard
}

pub(crate) fn classify_hitl_approval(
    request: &qioqio_plugins::m10_safety_guard::ApprovalRequest,
) -> ApprovalTier {
    if request.arguments.get("downgrade").and_then(serde_json::Value::as_bool) == Some(true)
        || request.reason.starts_with("High-risk action")
    {
        ApprovalTier::HighRisk
    } else if request.tool_name == "sandbox_bypass" {
        // Classify sandbox bypass by the underlying command risk instead of forcing a
        // HighRisk alert for benign commands in Auto mode.
        classify_approval_tier("bash_pty", &request.arguments)
    } else {
        classify_approval_tier(&request.tool_name, &request.arguments)
    }
}

/// Extracts structured red/green diff blocks for file-modifying tools.
///
/// * `write` — full-content write: every line lands as an addition.
/// * `edit` — maps each `{old_text, new_text}` replacement into removed/added lines.
/// * `apply_patch` — parses external unified diff patch text into real hunks.
pub fn extract_file_diffs(tool_name: &str, args: &serde_json::Value) -> Vec<SemanticBlock> {
    let arg_str = |key: &str| args.get(key).and_then(serde_json::Value::as_str).unwrap_or_default();
    match tool_name {
        "write" => {
            let (path, content) = (arg_str("path"), arg_str("content"));
            if path.is_empty() {
                return Vec::new();
            }
            let lines: Vec<DiffLine> = content
                .lines()
                .map(|l| DiffLine { kind: DiffLineKind::Added, text: l.to_owned() })
                .collect();
            vec![SemanticBlock::FileDiffBlock {
                file_path: path.to_owned(),
                additions: lines.len(),
                deletions: 0,
                hunks: vec![DiffHunk { header: "@@ full write @@".to_owned(), lines }],
            }]
        }
        "apply_patch" => parse_unified_diff_blocks(arg_str("patch")),
        "edit" => {
            let path = arg_str("path");
            if path.is_empty() {
                return Vec::new();
            }
            let mut hunks = Vec::new();
            if let Some(edits) = args.get("edits").and_then(serde_json::Value::as_array) {
                for (idx, edit) in edits.iter().enumerate() {
                    let old_txt = edit
                        .get("old_text")
                        .or_else(|| edit.get("oldText"))
                        .or_else(|| edit.get("old_string"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let new_txt = edit
                        .get("new_text")
                        .or_else(|| edit.get("newText"))
                        .or_else(|| edit.get("new_string"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let mut lines = Vec::new();
                    lines.extend(old_txt.lines().map(|l| DiffLine {
                        kind: DiffLineKind::Removed,
                        text: l.to_owned(),
                    }));
                    lines.extend(new_txt.lines().map(|l| DiffLine {
                        kind: DiffLineKind::Added,
                        text: l.to_owned(),
                    }));
                    if !lines.is_empty() {
                        hunks.push(DiffHunk {
                            header: format!("@@ edit {} @@", idx + 1),
                            lines,
                        });
                    }
                }
            } else {
                let old_txt = args
                    .get("old_text")
                    .or_else(|| args.get("oldText"))
                    .or_else(|| args.get("old_string"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let new_txt = args
                    .get("new_text")
                    .or_else(|| args.get("newText"))
                    .or_else(|| args.get("new_string"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let mut lines = Vec::new();
                lines.extend(old_txt.lines().map(|l| DiffLine {
                    kind: DiffLineKind::Removed,
                    text: l.to_owned(),
                }));
                lines.extend(new_txt.lines().map(|l| DiffLine {
                    kind: DiffLineKind::Added,
                    text: l.to_owned(),
                }));
                if !lines.is_empty() {
                    hunks.push(DiffHunk {
                        header: "@@ edit 1 @@".to_owned(),
                        lines,
                    });
                }
            }
            if hunks.is_empty() {
                return Vec::new();
            }
            let (additions, deletions) = count_diff(&hunks);
            vec![SemanticBlock::FileDiffBlock { file_path: path.to_owned(), additions, deletions, hunks }]
        }
        _ => Vec::new(),
    }
}

/// Parses unified diff text (`--- a/x` / `+++ b/x` / `@@` / +/-/space lines)
/// into one [`SemanticBlock::FileDiffBlock`] per file section.
pub fn parse_unified_diff_blocks(patch: &str) -> Vec<SemanticBlock> {
    let mut blocks = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_hunks: Vec<DiffHunk> = Vec::new();
    let mut open_hunk: Option<DiffHunk> = None;

    let flush_hunk = |open: &mut Option<DiffHunk>, hunks: &mut Vec<DiffHunk>| {
        if let Some(h) = open.take()
            && !h.lines.is_empty()
        {
            hunks.push(h);
        }
    };
    let flush_file = |path: &mut Option<String>,
                      hunks: &mut Vec<DiffHunk>,
                      blocks: &mut Vec<SemanticBlock>| {
        if let Some(p) = path.take()
            && !hunks.is_empty()
        {
            let (additions, deletions) = count_diff(hunks);
            blocks.push(SemanticBlock::FileDiffBlock {
                file_path: p,
                additions,
                deletions,
                hunks: std::mem::take(hunks),
            });
        } else if path.is_none() {
            // Orphan hunks from a path-less section (e.g. a malformed header):
            // drop them instead of leaking them into the next file's block.
            hunks.clear();
        }
    };

    // Remaining old/new line budget of the open hunk (from the `@@` counts).
    // While the budget lasts, prefix-looking lines are hunk *body* content
    // (e.g. an added line whose text starts with `++`); file headers are only
    // recognized between hunks — mirroring the tool-side parser.
    let mut old_left = 0usize;
    let mut new_left = 0usize;

    for raw in patch.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.starts_with("@@") {
            flush_hunk(&mut open_hunk, &mut current_hunks);
            open_hunk = Some(DiffHunk { header: line.to_owned(), lines: Vec::new() });
            let (old, new) = parse_hunk_counts(line);
            old_left = old;
            new_left = new;
            continue;
        }
        if old_left > 0 || new_left > 0 {
            // Inside a hunk body: classify by diff marker against the counts.
            let Some(hunk) = open_hunk.as_mut() else {
                old_left = 0;
                new_left = 0;
                continue;
            };
            if let Some(text) = line.strip_prefix('+')
                && new_left > 0
            {
                hunk.lines.push(DiffLine { kind: DiffLineKind::Added, text: text.to_owned() });
                new_left -= 1;
            } else if let Some(text) = line.strip_prefix('-')
                && old_left > 0
            {
                hunk.lines.push(DiffLine { kind: DiffLineKind::Removed, text: text.to_owned() });
                old_left -= 1;
            } else if let Some(text) = line.strip_prefix(' ')
                && old_left > 0
                && new_left > 0
            {
                hunk.lines.push(DiffLine { kind: DiffLineKind::Context, text: text.to_owned() });
                old_left -= 1;
                new_left -= 1;
            } else {
                // "\ No newline at end of file" or a malformed tail: end the
                // body so the next section header parses as a header.
                old_left = 0;
                new_left = 0;
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("--- ") {
            // New file section begins; commit the previous one. `/dev/null`
            // on the old side (file creation) leaves the path open for the
            // `+++ b/<new>` side to fill in.
            flush_hunk(&mut open_hunk, &mut current_hunks);
            flush_file(&mut current_path, &mut current_hunks, &mut blocks);
            current_path = clean_header_path(path);
            continue;
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            // The new side names the file the patch writes (rename target or
            // creation); `/dev/null` (deletion) keeps the old side.
            if let Some(new_path) = clean_header_path(path) {
                current_path = Some(new_path);
            }
            continue;
        }
        if line.starts_with("Index: ") || line.starts_with("diff ") {
            continue;
        }
        // Unknown prelude lines are ignored.
    }
    flush_hunk(&mut open_hunk, &mut current_hunks);
    flush_file(&mut current_path, &mut current_hunks, &mut blocks);
    blocks
}

/// Parses `@@ -a,b +c,d @@` into its remaining `(old, new)` line counts
/// (each defaulting to 1 when the count is omitted).
fn parse_hunk_counts(header: &str) -> (usize, usize) {
    let body = header.trim_start_matches("@@").trim().trim_end_matches("@@").trim();
    let mut old = 1usize;
    let mut new = 1usize;
    for token in body.split_whitespace() {
        if let Some(range) = token.strip_prefix('-') {
            old = range.split_once(',').map_or(1, |(_, n)| n.parse().unwrap_or(1));
        } else if let Some(range) = token.strip_prefix('+') {
            new = range.split_once(',').map_or(1, |(_, n)| n.parse().unwrap_or(1));
        }
    }
    (old, new)
}

fn strip_diff_path(path: &str) -> String {
    let cleaned = path.split('\t').next().unwrap_or(path).trim();
    cleaned
        .strip_prefix("b/")
        .or_else(|| cleaned.strip_prefix("a/"))
        .unwrap_or(cleaned)
        .to_owned()
}

/// Cleans one `---`/`+++` header side: strips timestamps/tabs and prefixes,
/// mapping `/dev/null` (absent side) to `None`.
fn clean_header_path(path: &str) -> Option<String> {
    let cleaned = path.split('\t').next().unwrap_or(path).trim();
    if cleaned == "/dev/null" {
        return None;
    }
    Some(strip_diff_path(cleaned))
}

fn first_patch_file(patch: &str) -> Option<String> {
    let mut old_side: Option<String> = None;
    for line in patch.lines() {
        if let Some(p) = line.strip_prefix("--- ")
            && let Some(clean) = clean_header_path(p)
        {
            old_side = Some(clean);
        } else if let Some(p) = line.strip_prefix("+++ ") {
            // Prefer the new side; a `+++ /dev/null` (file deletion) falls
            // back to the recorded old side.
            return clean_header_path(p).or(old_side);
        }
    }
    old_side
}

fn count_diff(hunks: &[DiffHunk]) -> (usize, usize) {
    let mut additions = 0;
    let mut deletions = 0;
    for hunk in hunks {
        for line in &hunk.lines {
            match line.kind {
                DiffLineKind::Added => additions += 1,
                DiffLineKind::Removed => deletions += 1,
                DiffLineKind::Context => {}
            }
        }
    }
    (additions, deletions)
}

/// Aggregates raw `ToolCall` / `ToolResult` envelopes into finalized
/// [`SemanticBlock`]s. Pending calls are keyed by `call_id`; a result finalizes
/// its card (and any file-diff siblings) exactly once.
#[derive(Default)]
pub struct ToolCallAggregator {
    pending: std::collections::BTreeMap<String, PendingToolCall>,
}

struct PendingToolCall {
    args: serde_json::Value,
}

impl ToolCallAggregator {
    /// Registers an observed `ToolCall` envelope. Returns the streaming
    /// progress title for the call.
    pub fn observe_tool_call(&mut self, env: &EventEnvelope) -> Option<String> {
        let EventPayload::ToolCall { call_id, tool_name, arguments } = &env.payload else {
            return None;
        };
        let title = concise_tool_title(tool_name, arguments);
        self.pending
            .insert(call_id.as_str().to_owned(), PendingToolCall { args: arguments.clone() });
        Some(title)
    }

    /// Consumes an observed `ToolResult` envelope into finalized blocks: the
    /// tool-call card first, then any extracted file-diff siblings.
    pub fn observe_tool_result(&mut self, env: &EventEnvelope) -> Vec<SemanticBlock> {
        let EventPayload::ToolResult { call_id, tool_name, output, duration_ms } = &env.payload
        else {
            return Vec::new();
        };
        let call_key = call_id.as_str().to_owned();
        let pending = self
            .pending
            .remove(&call_key)
            .unwrap_or(PendingToolCall { args: serde_json::Value::Null });
        let (preview_lines, hidden_line_count) = truncate_preview(&output.content);
        let is_error = output.is_error;
        let mut blocks = vec![SemanticBlock::ToolCallBlock {
            call_id: call_key,
            tool_name: tool_name.clone(),
            concise_title: concise_tool_title(tool_name, &pending.args),
            status: if is_error { ToolCallStatus::Error } else { ToolCallStatus::Success },
            elapsed_ms: Some(*duration_ms),
            preview_lines,
            hidden_line_count,
            is_error,
        }];
        let skipped = output.content.trim().starts_with("Skipped due to steering");
        if !is_error && !skipped {
            blocks.extend(extract_file_diffs(tool_name, &pending.args));
        }
        blocks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truncate_preview_counts_hidden_lines_and_caps_width() {
        let content = (0..12).map(|i| format!("line-{i}")).collect::<Vec<_>>().join("\n");
        let (preview, hidden) = truncate_preview(&content);
        assert_eq!(preview.len(), MAX_PREVIEW_LINES);
        assert_eq!(hidden, 4);
        assert_eq!(preview[0], "line-0");

        let long_line = "x".repeat(400);
        let (preview, _) = truncate_preview(&long_line);
        assert_eq!(preview[0].chars().count(), MAX_PREVIEW_LINE_CHARS + 1);
    }

    #[test]
    fn concise_titles_and_tiers() {
        assert_eq!(
            concise_tool_title("write", &json!({"path": "a.txt", "content": "x"})),
            "Write a.txt"
        );
        assert_eq!(
            classify_approval_tier("bash_pty", &json!({"command": "rm -rf build"})),
            ApprovalTier::HighRisk
        );
        assert_eq!(
            classify_approval_tier("bash_pty", &json!({"command": "cargo test"})),
            ApprovalTier::Standard
        );
        assert_eq!(
            classify_approval_tier("apply_patch", &json!({"patch": "--- a/x\n+++ /dev/null"})),
            ApprovalTier::HighRisk
        );
        assert_eq!(classify_approval_tier("write", &json!({"path": "a.txt"})), ApprovalTier::Standard);
    }

    #[test]
    fn parses_apply_patch_diff_into_blocks() {
        let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,4 @@\n fn main() {\n-old();\n+new();\n+extra();\n }\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, hunks } = &blocks[0] else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(file_path, "src/lib.rs");
        assert_eq!(*additions, 2);
        assert_eq!(*deletions, 1);
        assert_eq!(hunks.len(), 1);
        // 2 context + 1 deletion + 2 additions.
        assert_eq!(hunks[0].lines.len(), 5);
    }

    #[test]
    fn creation_patch_maps_to_new_file_path() {
        // Pure creation (`--- /dev/null`): the block belongs to the new file.
        let patch = "--- /dev/null\n+++ b/created.txt\n@@ -0,0 +1,2 @@\n+alpha\n+beta\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, .. } = &blocks[0] else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(file_path, "created.txt");
        assert_eq!((*additions, *deletions), (2, 0));
    }

    #[test]
    fn mixed_creation_and_modify_patch_keeps_sections_apart() {
        // Creation section first, then a modify section: hunks must not leak
        // across file boundaries.
        let patch = "--- /dev/null\n+++ b/created.txt\n@@ -0,0 +1,2 @@\n+alpha\n+beta\n\
                     --- a/obsolete.txt\n+++ b/obsolete.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 2);
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, .. } = &blocks[0] else {
            panic!("expected FileDiffBlock for created.txt");
        };
        assert_eq!((file_path.as_str(), *additions, *deletions), ("created.txt", 2, 0));
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, .. } = &blocks[1] else {
            panic!("expected FileDiffBlock for obsolete.txt");
        };
        assert_eq!((file_path.as_str(), *additions, *deletions), ("obsolete.txt", 1, 1));
    }

    #[test]
    fn deletion_patch_parses_with_old_path() {
        let patch = "--- a/gone.txt\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-line one\n-line two\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, deletions, .. } = &blocks[0] else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!((file_path.as_str(), *deletions), ("gone.txt", 2));
    }

    #[test]
    fn edit_diff_uses_real_tool_schema() {
        let args = json!({
            "path": "src/lib.rs",
            "edits": [
                { "old_text": "old 1\nold 2\nold 3", "new_text": "fresh line\nsecond" },
                { "old_text": "anchor", "new_text": "anchor\ninserted" },
                { "old_text": "delete me", "new_text": "" }
            ]
        });
        let blocks = extract_file_diffs("edit", &args);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, hunks } = &blocks[0]
        else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(file_path, "src/lib.rs");
        assert_eq!((*additions, *deletions), (4, 5));
        assert_eq!(hunks.len(), 3);
        assert_eq!(hunks[0].header, "@@ edit 1 @@");
        assert_eq!(hunks[0].lines[0].text, "old 1");
    }

    #[test]
    fn approval_tier_only_flags_patch_deletion_side() {
        // Creation patches (`--- /dev/null`) are Standard, matching `write`.
        assert_eq!(
            classify_approval_tier(
                "apply_patch",
                &json!({"patch": "--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+x\n"})
            ),
            ApprovalTier::Standard
        );
        // Deletion patches (`+++ /dev/null`) stay HighRisk — also with a
        // timestamp suffix on the header.
        assert_eq!(
            classify_approval_tier(
                "apply_patch",
                &json!({"patch": "--- a/gone.txt\n+++ /dev/null\t2026-12-01\n@@ -1 +0,0 @@\n-x\n"})
            ),
            ApprovalTier::HighRisk
        );
    }

    #[test]
    fn hunk_body_lines_starting_with_diff_markers_stay_content() {
        // An added line whose text starts with "++" (and a removed "-- …"
        // comment) must be classified as hunk *body* against the @@ counts,
        // not mistaken for a `+++ ` file header mid-hunk.
        let patch = "--- a/notes.txt\n+++ b/notes.txt\n@@ -1,2 +1,3 @@\n keep\n-- gone note\n++ plus note\n++another plus\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, additions, deletions, hunks, .. } = &blocks[0]
        else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(file_path, "notes.txt");
        assert_eq!((*additions, *deletions), (2, 1));
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].lines.len(), 4, "1 context + 1 removed + 2 added");
        assert_eq!(hunks[0].lines[2].text, "+ plus note");
    }

    #[test]
    fn rename_patch_block_belongs_to_new_path() {
        // Renames: the tool writes the new path, so the block must too (same
        // convention as `first_patch_file`).
        let patch = "--- a/old_name.txt\n+++ b/new_name.txt\n@@ -1 +1 @@\n-x\n+y\n";
        let blocks = parse_unified_diff_blocks(patch);
        assert_eq!(blocks.len(), 1);
        let SemanticBlock::FileDiffBlock { file_path, .. } = &blocks[0] else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(file_path, "new_name.txt");
    }

    #[test]
    fn patch_targets_surface_file_path_not_dev_null() {
        let creation = json!({"patch": "--- /dev/null\n+++ b/brand/new.txt\n@@ -0,0 +1 @@\n+x\n"});
        assert_eq!(
            summarize_tool_target("apply_patch", &creation),
            "patch brand/new.txt"
        );
        assert_eq!(concise_tool_title("apply_patch", &creation), "Patch brand/new.txt");
    }

    #[test]
    fn write_diff_lists_all_lines_as_additions() {
        let blocks = extract_file_diffs("write", &json!({"path": "n.txt", "content": "a\nb\n"}));
        let SemanticBlock::FileDiffBlock { additions, deletions, .. } = &blocks[0] else {
            panic!("expected FileDiffBlock");
        };
        assert_eq!(*additions, 2);
        assert_eq!(*deletions, 0);
    }

    #[test]
    fn steering_skipped_write_omits_file_diff_block() {
        use qioqio_core::{AgentId, ExecutorKind, ToolCallId, ToolOutput};

        let mut agg = ToolCallAggregator::default();
        let call_env = EventEnvelope::new(
            None,
            AgentId::from_string("worker".to_owned()),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("w_skip".to_owned()),
                tool_name: "write".to_owned(),
                arguments: json!({"path": "after_steer.txt", "content": "wave2\n"}),
            },
        );
        let _ = agg.observe_tool_call(&call_env);
        let res_env = EventEnvelope::new(
            None,
            AgentId::from_string("worker".to_owned()),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("w_skip".to_owned()),
                tool_name: "write".to_owned(),
                output: ToolOutput::ok("Skipped due to steering injection"),
                duration_ms: 0,
            },
        );
        let blocks = agg.observe_tool_result(&res_env);
        assert_eq!(blocks.len(), 1, "skipped write must not emit FileDiffBlock");
        assert!(matches!(blocks[0], SemanticBlock::ToolCallBlock { .. }));
    }

    #[test]
    fn concise_titles_and_targets_cover_glob_ls_and_web_tools() {
        assert_eq!(
            concise_tool_title("glob", &json!({"pattern": "**/*.rs"})),
            "Glob **/*.rs"
        );
        assert_eq!(
            summarize_tool_target("glob", &json!({"pattern": "**/*.rs"})),
            "**/*.rs"
        );
        assert_eq!(concise_tool_title("ls", &json!({})), "List .");
        assert_eq!(concise_tool_title("ls", &json!({"path": "crates"})), "List crates");
        assert_eq!(summarize_tool_target("ls", &json!({})), ".");
        assert_eq!(
            concise_tool_title("web_search", &json!({"query": "rust 2024 edition"})),
            "Search rust 2024 edition"
        );
        assert_eq!(
            concise_tool_title("web_fetch", &json!({"url": "https://example.com/docs"})),
            "Fetch https://example.com/docs"
        );
    }

    #[test]
    fn summarize_and_classify_acp_run_command_approvals() {
        let acp_curl = json!({
            "title": "curl -sS https://example.com/api",
            "tool_kind": "execute",
            "locations": [],
            "raw_input": {
                "CommandLine": "curl -sS https://example.com/api | head -c 100"
            }
        });
        assert_eq!(
            summarize_tool_target("run_command", &acp_curl),
            "curl -sS https://example.com/api | head -c 100"
        );
        assert_eq!(
            classify_approval_tier("run_command", &acp_curl),
            ApprovalTier::Standard
        );

        let acp_title_fallback = json!({
            "title": "git status -sb",
            "tool_kind": "execute",
            "locations": [],
            "raw_input": null
        });
        assert_eq!(
            summarize_tool_target("run_command", &acp_title_fallback),
            "git status -sb"
        );

        let acp_destructive = json!({
            "title": "rm -rf /tmp/demo",
            "tool_kind": "execute",
            "raw_input": { "CommandLine": "rm -rf /tmp/demo" }
        });
        assert_eq!(
            classify_approval_tier("run_command", &acp_destructive),
            ApprovalTier::HighRisk
        );
    }
}
