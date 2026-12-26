//! In-conversation full-text search state, Unicode-safe matcher, and visible timeline scanner.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, TagEnd};

use crate::domain::{TimelineItem, TurnSegment, parse_scheduled_trigger_prompt};
use crate::infra::markdown::{
    MarkdownOutlineNode, MarkdownSegment, split_markdown_outline,
};
use crate::state::{rewrite_research_citations, sanitize_thinking_text};
use crate::ui::messages_timeline::is_timeline_visible_item;
use crate::ui::messages_timeline::path_links::rewrite_markdown_path_links;

use super::DesktopStore;

/// Live UI state for `Ctrl+F` / `Cmd+F` in-conversation search inside `PrimaryMode::Workspace`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadSearchState {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    /// 0-based index into the computed match list.
    pub active_match_index: usize,
    /// Monotonic counter incremented on query changes, case toggles, or Prev/Next stepping
    /// so the shell scrolls to the active match once without fighting manual scroll.
    pub scroll_request_seq: u64,
    /// Monotonic counter incremented when store state programmatically clears/changes `query`
    /// so `DesktopShell` synchronizes `thread_search_input`.
    pub input_sync_seq: u64,
}

/// Identifies the exact rendered sub-region of a `TimelineItem` containing a match.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ThreadSearchTarget {
    UserBody,
    AssistantMarkdownChunk {
        seg_idx: Option<usize>,
        chunk_idx: usize,
    },
    AssistantCodeBlock {
        seg_idx: Option<usize>,
        chunk_idx: usize,
    },
    AssistantThinking {
        seg_idx: Option<usize>,
    },
    CardBody,
}

/// A single visible search match in the active conversation timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSearchMatch {
    pub item_id: String,
    pub visible_scroll_idx: usize,
    pub target: ThreadSearchTarget,
    /// 0-based occurrence index inside the target's rendered text.
    pub occurrence_in_target: usize,
}

impl ThreadSearchMatch {
    /// Returns `true` when the match lives inside a `BaseTextView` that supports fine-grained
    /// line-level `reveal_range` scrolling.
    pub fn supports_range_reveal(&self) -> bool {
        !matches!(self.target, ThreadSearchTarget::CardBody)
    }
}

/// Computed search matches for the current thread and query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadSearchResults {
    pub matches: Vec<ThreadSearchMatch>,
    pub active_index: Option<usize>,
}

impl ThreadSearchResults {
    pub fn total(&self) -> usize {
        self.matches.len()
    }

    pub fn active_match(&self) -> Option<&ThreadSearchMatch> {
        self.active_index.and_then(|idx| self.matches.get(idx))
    }

    pub fn active_occurrence_for(
        &self,
        item_id: &str,
        target: &ThreadSearchTarget,
    ) -> Option<usize> {
        let active = self.active_match()?;
        (active.item_id == item_id && active.target == *target)
            .then_some(active.occurrence_in_target)
    }

    pub fn item_has_match(&self, item_id: &str) -> bool {
        self.matches.iter().any(|m| m.item_id == item_id)
    }
}

/// Finds all non-overlapping UTF-8 byte ranges in `haystack` matching `needle`.
///
/// Guarantees every returned range satisfies `start < end` and lies on valid UTF-8 character
/// boundaries in `haystack`, even for Unicode case-folding sequences whose byte lengths differ.
pub fn find_match_byte_ranges(
    haystack: &str,
    needle: &str,
    case_sensitive: bool,
) -> Vec<Range<usize>> {
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        return haystack
            .match_indices(needle)
            .map(|(start, matched)| start..start + matched.len())
            .collect();
    }
    if needle.is_ascii() {
        let needle_lower: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let bytes = haystack.as_bytes();
        let n_len = needle_lower.len();
        if n_len > bytes.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i + n_len <= bytes.len() {
            if bytes[i..i + n_len]
                .iter()
                .zip(needle_lower.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
            {
                let end = i + n_len;
                if haystack.is_char_boundary(i) && haystack.is_char_boundary(end) {
                    out.push(i..end);
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
        return out;
    }

    let needle_lower = needle.to_lowercase();
    if needle_lower.is_empty() {
        return Vec::new();
    }
    let mut lowered = String::with_capacity(haystack.len());
    // Maps each byte index in `lowered` to the start byte index of its source char in `haystack`,
    // plus one sentinel entry at `haystack.len()` for end-of-match lookup.
    let mut lower_to_orig_start: Vec<usize> = Vec::with_capacity(haystack.len() + 1);
    let mut lower_to_orig_end: Vec<usize> = Vec::with_capacity(haystack.len() + 1);
    for (orig_start, ch) in haystack.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lower_ch in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let enc = lower_ch.encode_utf8(&mut buf);
            lowered.push_str(enc);
            for _ in 0..enc.len() {
                lower_to_orig_start.push(orig_start);
                lower_to_orig_end.push(orig_end);
            }
        }
    }
    lower_to_orig_start.push(haystack.len());
    lower_to_orig_end.push(haystack.len());

    let mut out = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = lowered[search_from..].find(&needle_lower) {
        let match_start = search_from + rel;
        let match_end = match_start + needle_lower.len();
        let orig_start = lower_to_orig_start[match_start];
        let orig_end = lower_to_orig_end[match_end.saturating_sub(1)];
        if orig_start < orig_end
            && haystack.is_char_boundary(orig_start)
            && haystack.is_char_boundary(orig_end)
        {
            out.push(orig_start..orig_end);
        }
        search_from = match_end.max(match_start + 1);
    }
    out
}

/// Extracts the visible plain text rendered from a Markdown fragment, matching `BaseTextView`
/// plain text (without link URLs or Markdown syntax markers).
pub fn markdown_visible_text(markdown: &str) -> String {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut out = String::with_capacity(markdown.len());
    for event in Parser::new_ext(markdown, opts) {
        match event {
            Event::Text(s) | Event::Code(s) => out.push_str(&s),
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::Item
                | TagEnd::TableRow
                | TagEnd::BlockQuote(_),
            ) => out.push('\n'),
            Event::End(TagEnd::TableCell) => out.push(' '),
            _ => {}
        }
    }
    out
}

fn push_matches(
    out: &mut Vec<ThreadSearchMatch>,
    item_id: &str,
    visible_scroll_idx: usize,
    target: ThreadSearchTarget,
    haystack: &str,
    query: &str,
    case_sensitive: bool,
) {
    let count = find_match_byte_ranges(haystack, query, case_sensitive).len();
    for occurrence_in_target in 0..count {
        out.push(ThreadSearchMatch {
            item_id: item_id.to_owned(),
            visible_scroll_idx,
            target: target.clone(),
            occurrence_in_target,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_assistant_markdown(
    out: &mut Vec<ThreadSearchMatch>,
    item_id: &str,
    visible_scroll_idx: usize,
    seg_idx: Option<usize>,
    markdown: &str,
    known_source_count: usize,
    project_root: Option<&str>,
    workspace_files: &[String],
    query: &str,
    case_sensitive: bool,
) {
    let mut chunk_idx = 0usize;
    for node in split_markdown_outline(markdown) {
        match node {
            MarkdownOutlineNode::Heading { markdown: heading_md, .. } => {
                let with_citations = rewrite_research_citations(&heading_md, known_source_count);
                let rendered =
                    rewrite_markdown_path_links(&with_citations, project_root, workspace_files);
                let plain = markdown_visible_text(&rendered);
                push_matches(
                    out,
                    item_id,
                    visible_scroll_idx,
                    ThreadSearchTarget::AssistantMarkdownChunk { seg_idx, chunk_idx },
                    &plain,
                    query,
                    case_sensitive,
                );
                chunk_idx += 1;
            }
            MarkdownOutlineNode::HorizontalRule => {}
            MarkdownOutlineNode::SectionBody { segments, .. } => {
                for seg in segments {
                    match seg {
                        MarkdownSegment::Prose(chunk) => {
                            let with_citations =
                                rewrite_research_citations(&chunk, known_source_count);
                            let rendered = rewrite_markdown_path_links(
                                &with_citations,
                                project_root,
                                workspace_files,
                            );
                            let plain = markdown_visible_text(&rendered);
                            push_matches(
                                out,
                                item_id,
                                visible_scroll_idx,
                                ThreadSearchTarget::AssistantMarkdownChunk { seg_idx, chunk_idx },
                                &plain,
                                query,
                                case_sensitive,
                            );
                        }
                        MarkdownSegment::CodeBlock { code, .. } => {
                            let body = code.strip_suffix('\n').unwrap_or(&code);
                            push_matches(
                                out,
                                item_id,
                                visible_scroll_idx,
                                ThreadSearchTarget::AssistantCodeBlock { seg_idx, chunk_idx },
                                body,
                                query,
                                case_sensitive,
                            );
                        }
                        MarkdownSegment::Image { .. } | MarkdownSegment::Table { .. } => {}
                    }
                    chunk_idx += 1;
                }
            }
        }
    }
}

/// Computes all visible matches across `timeline` in chronological top-to-bottom order.
pub fn compute_thread_search_results(
    timeline: &[TimelineItem],
    search: &ThreadSearchState,
    known_source_count: usize,
    project_root: Option<&str>,
    workspace_files: &[String],
) -> ThreadSearchResults {
    let query = search.query.as_str();
    if !search.open || query.is_empty() {
        return ThreadSearchResults::default();
    }

    let case_sensitive = search.case_sensitive;
    let mut matches = Vec::new();
    let mut visible_scroll_idx = 0usize;

    for item in timeline {
        if !is_timeline_visible_item(item) {
            continue;
        }
        let idx = visible_scroll_idx;
        visible_scroll_idx += 1;

        match item {
            TimelineItem::UserMessage { id, text, .. } => {
                let display_body = parse_scheduled_trigger_prompt(text)
                    .map(|p| p.body)
                    .unwrap_or_else(|| text.clone());
                let plain = markdown_visible_text(&display_body);
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::UserBody,
                    &plain,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::AssistantTurn {
                id,
                thinking,
                work_log,
                work_log_collapsed,
                markdown,
                segments,
                ..
            } => {
                if !segments.is_empty() {
                    for (seg_idx, seg) in segments.iter().enumerate() {
                        match seg {
                            TurnSegment::Thinking(tb) => {
                                if tb.expanded {
                                    let clean = sanitize_thinking_text(&tb.text);
                                    if !clean.is_empty() {
                                        let plain = markdown_visible_text(clean);
                                        push_matches(
                                            &mut matches,
                                            id,
                                            idx,
                                            ThreadSearchTarget::AssistantThinking {
                                                seg_idx: Some(seg_idx),
                                            },
                                            &plain,
                                            query,
                                            case_sensitive,
                                        );
                                    }
                                }
                            }
                            TurnSegment::ToolGroup {
                                entry_ids,
                                collapsed,
                                ..
                            } => {
                                if !*collapsed {
                                    let mut joined = String::new();
                                    for eid in entry_ids {
                                        if let Some(entry) =
                                            work_log.iter().find(|e| e.id == *eid)
                                        {
                                            joined.push_str(&entry.title);
                                            joined.push(' ');
                                            joined.push_str(&entry.summary);
                                            joined.push('\n');
                                        }
                                    }
                                    if !joined.is_empty() {
                                        push_matches(
                                            &mut matches,
                                            id,
                                            idx,
                                            ThreadSearchTarget::CardBody,
                                            &joined,
                                            query,
                                            case_sensitive,
                                        );
                                    }
                                }
                            }
                            TurnSegment::Markdown { text, .. } => {
                                if !text.trim().is_empty() {
                                    scan_assistant_markdown(
                                        &mut matches,
                                        id,
                                        idx,
                                        Some(seg_idx),
                                        text,
                                        known_source_count,
                                        project_root,
                                        workspace_files,
                                        query,
                                        case_sensitive,
                                    );
                                }
                            }
                            TurnSegment::Interaction { .. } => {}
                        }
                    }
                } else {
                    if let Some(tb) = thinking
                        && tb.expanded
                    {
                        let clean = sanitize_thinking_text(&tb.text);
                        if !clean.is_empty() {
                            let plain = markdown_visible_text(clean);
                            push_matches(
                                &mut matches,
                                id,
                                idx,
                                ThreadSearchTarget::AssistantThinking { seg_idx: None },
                                &plain,
                                query,
                                case_sensitive,
                            );
                        }
                    }
                    if !work_log_collapsed && !work_log.is_empty() {
                        let mut joined = String::new();
                        for entry in work_log {
                            joined.push_str(&entry.title);
                            joined.push(' ');
                            joined.push_str(&entry.summary);
                            joined.push('\n');
                        }
                        push_matches(
                            &mut matches,
                            id,
                            idx,
                            ThreadSearchTarget::CardBody,
                            &joined,
                            query,
                            case_sensitive,
                        );
                    }
                    if !markdown.trim().is_empty() {
                        scan_assistant_markdown(
                            &mut matches,
                            id,
                            idx,
                            None,
                            markdown,
                            known_source_count,
                            project_root,
                            workspace_files,
                            query,
                            case_sensitive,
                        );
                    }
                }
            }
            TimelineItem::SessionHandoff {
                id,
                source_title,
                payload,
                expanded,
                ..
            } => {
                let text = if *expanded {
                    format!("{source_title}\n{}", markdown_visible_text(payload))
                } else {
                    source_title.clone()
                };
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    &text,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::CheckpointMarker { id, summary, .. } => {
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    summary,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ApprovalCard {
                id,
                tool_name,
                target,
                preview,
                reason,
                ..
            } => {
                let text = format!("{tool_name}\n{target}\n{preview}\n{reason}");
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    &text,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::AskUserCard { id, question, .. } => {
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    question,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ProposedPlanCard {
                id,
                title,
                markdown,
                ..
            } => {
                let text = format!("{title}\n{}", markdown_visible_text(markdown));
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    &text,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ScheduleProposalCard { id, draft, .. } => {
                let text = format!("{}\n{}", draft.title, draft.prompt);
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    &text,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ContextCompaction { id, summary, .. } => {
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    summary,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ErrorBanner {
                id,
                title,
                detail,
                dismissed: false,
                ..
            } => {
                let text = format!("{title}\n{detail}");
                push_matches(
                    &mut matches,
                    id,
                    idx,
                    ThreadSearchTarget::CardBody,
                    &text,
                    query,
                    case_sensitive,
                );
            }
            TimelineItem::ErrorBanner {
                dismissed: true, ..
            } => {}
        }
    }

    let active_index = (!matches.is_empty()).then(|| search.active_match_index.min(matches.len() - 1));
    ThreadSearchResults {
        matches,
        active_index,
    }
}

impl DesktopStore {
    pub fn open_thread_search(&mut self) {
        self.thread_search.open = true;
        if !self.thread_search.query.is_empty() {
            let total = self.active_thread_search_results().total();
            if total > 0 {
                self.thread_search.active_match_index =
                    self.thread_search.active_match_index.min(total - 1);
                self.thread_search.scroll_request_seq =
                    self.thread_search.scroll_request_seq.wrapping_add(1);
            } else {
                self.thread_search.active_match_index = 0;
            }
        }
    }

    pub fn close_thread_search(&mut self, clear_query: bool) {
        self.thread_search.open = false;
        if clear_query && !self.thread_search.query.is_empty() {
            self.thread_search.query.clear();
            self.thread_search.active_match_index = 0;
            self.thread_search.input_sync_seq =
                self.thread_search.input_sync_seq.wrapping_add(1);
        }
    }

    pub fn set_thread_search_query(&mut self, query: String) {
        if self.thread_search.query == query {
            return;
        }
        self.thread_search.query = query;
        self.thread_search.active_match_index = 0;
        if self.thread_search.open && !self.thread_search.query.is_empty() {
            self.thread_search.scroll_request_seq =
                self.thread_search.scroll_request_seq.wrapping_add(1);
        }
    }

    pub fn toggle_thread_search_case(&mut self) {
        self.thread_search.case_sensitive = !self.thread_search.case_sensitive;
        self.thread_search.active_match_index = 0;
        if self.thread_search.open && !self.thread_search.query.is_empty() {
            self.thread_search.scroll_request_seq =
                self.thread_search.scroll_request_seq.wrapping_add(1);
        }
    }

    pub fn step_thread_search(&mut self, delta: isize) {
        if !self.thread_search.open || self.thread_search.query.is_empty() {
            return;
        }
        let total = self.active_thread_search_results().total();
        if total == 0 {
            self.thread_search.active_match_index = 0;
            return;
        }
        let cur = self.thread_search.active_match_index.min(total - 1) as isize;
        self.thread_search.active_match_index = (cur + delta).rem_euclid(total as isize) as usize;
        self.thread_search.scroll_request_seq =
            self.thread_search.scroll_request_seq.wrapping_add(1);
    }

    pub fn active_thread_search_results(&self) -> ThreadSearchResults {
        if !self.thread_search.open || self.thread_search.query.is_empty() {
            return ThreadSearchResults::default();
        }
        let research_source_count = if self.active_research_tier().is_active() {
            self.active_research_snapshot().sources.len()
        } else {
            0
        };
        let project_root = self
            .active_workdir()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| self.active_project().map(|p| p.root_path.clone()));
        compute_thread_search_results(
            self.active_timeline(),
            &self.thread_search,
            research_source_count,
            project_root.as_deref(),
            &self.workspace_files,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ThinkingBlock, TimelineItem, TurnSegment};

    #[test]
    fn find_match_byte_ranges_handles_ascii_cjk_and_unicode_case() {
        let ranges = find_match_byte_ranges("Foo bar FOO baz foo", "foo", false);
        assert_eq!(ranges, vec![0..3, 8..11, 16..19]);

        let exact = find_match_byte_ranges("Foo bar FOO baz foo", "FOO", true);
        assert_eq!(exact, vec![8..11]);

        let text = "全面做安全审计：安全审计报告";
        let cjk = find_match_byte_ranges(text, "安全审计", false);
        assert_eq!(cjk.len(), 2);
        for r in &cjk {
            assert_eq!(&text[r.clone()], "安全审计");
        }

        // Non-overlapping matches on repeated pattern
        assert_eq!(find_match_byte_ranges("aaaa", "aa", false), vec![0..2, 2..4]);

        // Unicode accented case-folding preserves valid UTF-8 boundaries
        let accented = "Café au lait and CAFÉ";
        let acc_hits = find_match_byte_ranges(accented, "café", false);
        assert_eq!(acc_hits.len(), 2);
        assert_eq!(&accented[acc_hits[0].clone()], "Café");
        assert_eq!(&accented[acc_hits[1].clone()], "CAFÉ");
    }

    #[test]
    fn compute_results_matches_user_prose_inline_code_code_blocks_and_expanded_thinking() {
        let items = vec![
            TimelineItem::UserMessage {
                id: "u1".into(),
                text: "Audit `nonReentrant` and SwapCall".into(),
                chips: vec![],
                timestamp: "10:00".into(),
                target_member_handles: vec![],
            },
            TimelineItem::AssistantTurn {
                id: "a1".into(),
                model_id: "test".into(),
                agent_backend: None,
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: vec![],
                work_log_collapsed: true,
                markdown: String::new(),
                segments: vec![
                    TurnSegment::Thinking(ThinkingBlock {
                        text: "Checking nonReentrant guard".into(),
                        expanded: false,
                        is_active: false,
                        duration_ms: 0,
                    }),
                    TurnSegment::Markdown {
                        id: "seg-1".into(),
                        text: "Found `nonReentrant` here:\n\n```solidity\nfunction swap() external nonReentrant {}\n```\n".into(),
                    },
                ],
                is_streaming: false,
                duration_ms: 0,
                tokens_in: 0,
                tokens_out: 0,
                cached_tokens: 0,
                cost_usd: 0.0,
            },
        ];

        // Collapsed thinking is excluded so every counted match is visible on screen
        let state = ThreadSearchState {
            open: true,
            query: "nonreentrant".into(),
            case_sensitive: false,
            active_match_index: 1,
            scroll_request_seq: 1,
            input_sync_seq: 0,
        };
        let res = compute_thread_search_results(&items, &state, 0, None, &[]);
        assert_eq!(res.total(), 3);
        assert_eq!(res.matches[0].item_id, "u1");
        assert_eq!(res.matches[0].target, ThreadSearchTarget::UserBody);
        assert_eq!(
            res.matches[1].target,
            ThreadSearchTarget::AssistantMarkdownChunk {
                seg_idx: Some(1),
                chunk_idx: 0,
            }
        );
        assert_eq!(
            res.matches[2].target,
            ThreadSearchTarget::AssistantCodeBlock {
                seg_idx: Some(1),
                chunk_idx: 1,
            }
        );
        assert_eq!(res.active_index, Some(1));

        // Case-sensitive miss when query casing differs
        let strict = ThreadSearchState {
            case_sensitive: true,
            ..state
        };
        assert_eq!(
            compute_thread_search_results(&items, &strict, 0, None, &[]).total(),
            0
        );
    }
}
