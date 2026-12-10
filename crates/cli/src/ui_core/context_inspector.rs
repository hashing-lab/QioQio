//! Pure-data prompt budget distribution model for `/context`
//! (`SemanticBlock::ContextInspectorBlock`), plus plain-text formatting for
//! `PlainFrontend` and non-ANSI consumers.
//!
//! Strictly rendering-free: never imports `iocraft` or emits ANSI codes.

use std::fmt::Write as _;

use crate::policy::telemetry::{HarnessTelemetrySnapshot, format_compact_tokens};

/// The five proportional budget categories rendered in `/context`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextSegmentKind {
    SystemRules,
    ToolsMcp,
    SkillsBlackboard,
    MessagesIo,
    FreeHeadroom,
}

impl ContextSegmentKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemRules => "System & Rules",
            Self::ToolsMcp => "Tools & MCP",
            Self::SkillsBlackboard => "Skills & Blackboard",
            Self::MessagesIo => "Messages & Tool IO",
            Self::FreeHeadroom => "Free Headroom",
        }
    }

    pub fn plain_glyph(self) -> char {
        match self {
            Self::SystemRules => 'S',
            Self::ToolsMcp => 'T',
            Self::SkillsBlackboard => 'K',
            Self::MessagesIo => 'M',
            Self::FreeHeadroom => '.',
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextSegment {
    pub kind: ContextSegmentKind,
    pub label: String,
    pub tokens: u64,
    pub pct: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextToolRank {
    pub name: String,
    pub server: Option<String>,
    pub tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMcpGroup {
    pub server: String,
    pub status: String,
    pub tool_count: usize,
    pub tokens: u64,
}

/// Pure semantic payload carried by `SemanticBlock::ContextInspectorBlock`.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextInspectorData {
    pub model_id: String,
    pub used_tokens: u64,
    pub window_tokens: u64,
    pub used_pct: f64,
    pub output_ceiling_tokens: u32,
    pub output_ceiling_source: String,
    pub free_headroom_tokens: u64,
    /// Always five segments in canonical order:
    /// `System & Rules`, `Tools & MCP`, `Skills & Blackboard`,
    /// `Messages & Tool IO`, `Free Headroom`.
    pub segments: Vec<ContextSegment>,
    pub static_system_prefix_tokens: u64,
    pub project_rules_tokens: u64,
    pub prefix_cache_stable: bool,
    pub visible_tool_count: usize,
    pub builtin_tools_tokens: u64,
    pub mcp_tools_tokens: u64,
    pub mcp_groups: Vec<ContextMcpGroup>,
    pub top_tools: Vec<ContextToolRank>,
    pub skill_index_tokens: u64,
    pub loaded_skills_tokens: u64,
    pub loaded_skills_count: usize,
    pub available_skills_count: usize,
    pub blackboard_projection_tokens: u64,
    pub blackboard_facts_count: usize,
    pub user_assistant_tokens: u64,
    pub tool_io_tokens: u64,
    pub spill_saved_bytes: u64,
    pub compaction_message_count: usize,
    pub compaction_message_threshold: Option<usize>,
    pub autocompact_trigger_pct: u8,
    pub autocompact_trigger_tokens: u64,
    pub headroom_to_autocompact_tokens: u64,
    pub compaction_target_tokens: usize,
}

impl ContextInspectorData {
    /// Builds a pure UI-layer `/context` model from a live [`HarnessTelemetrySnapshot`].
    pub fn from_telemetry(snap: &HarnessTelemetrySnapshot) -> Self {
        let ctx = &snap.context;
        let denom = ctx.window_tokens.max(1) as f64;
        let pct_of = |tokens: u64| ((tokens as f64 / denom) * 100.0).clamp(0.0, 100.0);

        let segments = vec![
            ContextSegment {
                kind: ContextSegmentKind::SystemRules,
                label: ContextSegmentKind::SystemRules.label().to_owned(),
                tokens: ctx.system_rules_tokens,
                pct: pct_of(ctx.system_rules_tokens),
            },
            ContextSegment {
                kind: ContextSegmentKind::ToolsMcp,
                label: ContextSegmentKind::ToolsMcp.label().to_owned(),
                tokens: ctx.tools_mcp_tokens,
                pct: pct_of(ctx.tools_mcp_tokens),
            },
            ContextSegment {
                kind: ContextSegmentKind::SkillsBlackboard,
                label: ContextSegmentKind::SkillsBlackboard.label().to_owned(),
                tokens: ctx.skills_blackboard_tokens,
                pct: pct_of(ctx.skills_blackboard_tokens),
            },
            ContextSegment {
                kind: ContextSegmentKind::MessagesIo,
                label: ContextSegmentKind::MessagesIo.label().to_owned(),
                tokens: ctx.messages_io_tokens,
                pct: pct_of(ctx.messages_io_tokens),
            },
            ContextSegment {
                kind: ContextSegmentKind::FreeHeadroom,
                label: ContextSegmentKind::FreeHeadroom.label().to_owned(),
                tokens: ctx.free_headroom_tokens,
                pct: pct_of(ctx.free_headroom_tokens),
            },
        ];

        let mcp_groups = snap
            .tools_and_mcp
            .mcp_servers
            .iter()
            .map(|srv| ContextMcpGroup {
                server: srv.name.clone(),
                status: srv.status.clone(),
                tool_count: srv.tool_count,
                tokens: srv.estimated_tokens,
            })
            .collect();

        let top_tools = ctx
            .top_tools
            .iter()
            .map(|t| ContextToolRank {
                name: t.name.clone(),
                server: t.server.clone(),
                tokens: t.tokens,
            })
            .collect();

        Self {
            model_id: ctx.model_id.clone(),
            used_tokens: ctx.used_tokens,
            window_tokens: ctx.window_tokens,
            used_pct: ctx.used_pct,
            output_ceiling_tokens: ctx.output_ceiling_tokens,
            output_ceiling_source: ctx.output_ceiling_source.clone(),
            free_headroom_tokens: ctx.free_headroom_tokens,
            segments,
            static_system_prefix_tokens: ctx.static_system_prefix_tokens,
            project_rules_tokens: ctx.project_rules_tokens,
            prefix_cache_stable: ctx.prefix_cache_stable,
            visible_tool_count: snap.tools_and_mcp.visible_tool_count,
            builtin_tools_tokens: ctx.builtin_tools_tokens,
            mcp_tools_tokens: ctx.mcp_tools_tokens,
            mcp_groups,
            top_tools,
            skill_index_tokens: ctx.skill_index_tokens,
            loaded_skills_tokens: ctx.loaded_skills_tokens,
            loaded_skills_count: snap.skills.loaded_count,
            available_skills_count: snap.skills.available_count,
            blackboard_projection_tokens: ctx.blackboard_projection_tokens,
            blackboard_facts_count: snap.modules.blackboard_facts_count,
            user_assistant_tokens: ctx.user_assistant_tokens,
            tool_io_tokens: ctx.tool_io_tokens,
            spill_saved_bytes: ctx.spill_saved_bytes,
            compaction_message_count: ctx.compaction_message_count,
            compaction_message_threshold: ctx.compaction_message_threshold,
            autocompact_trigger_pct: ctx.autocompact_trigger_pct,
            autocompact_trigger_tokens: ctx.autocompact_trigger_tokens,
            headroom_to_autocompact_tokens: ctx.headroom_to_autocompact_tokens,
            compaction_target_tokens: ctx.compaction_target_tokens,
        }
    }

    pub fn cost_rows(&self) -> [(&'static str, u64, f64); 4] {
        let prefix_label = if self.prefix_cache_stable {
            "Static System Prefix (cache stable)"
        } else {
            "Static System Prefix"
        };
        [
            (prefix_label, self.static_system_prefix_tokens),
            ("Active Skills & Tools", self.skill_index_tokens + self.loaded_skills_tokens
                + self.builtin_tools_tokens + self.mcp_tools_tokens),
            ("Conversation History", self.user_assistant_tokens + self.tool_io_tokens),
            ("Blackboard / Frontier Summary", self.blackboard_projection_tokens),
        ].map(|(label, tokens)| (label, tokens, tokens as f64 * 100.0 / self.window_tokens.max(1) as f64))
    }
}

/// Formats an integer with ASCII thousands separators (`42810` -> `"42,810"`).
pub fn format_thousands(n: u64) -> String {
    let raw = n.to_string();
    let len = raw.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in raw.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Allocates `bar_width` character cells proportionally across the 5 segments
/// so every non-zero occupied segment gets at least 1 cell and total cells equal `bar_width`.
pub fn allocate_bar_cells(segments: &[ContextSegment], window_tokens: u64, bar_width: usize) -> Vec<usize> {
    if segments.is_empty() || bar_width == 0 {
        return Vec::new();
    }
    let denom = window_tokens.max(1) as f64;
    let mut cells: Vec<usize> = segments
        .iter()
        .map(|seg| {
            if seg.tokens == 0 {
                0
            } else {
                let raw = ((seg.tokens as f64 / denom) * bar_width as f64).round() as usize;
                raw.max(1)
            }
        })
        .collect();

    let free_idx = segments
        .iter()
        .position(|s| s.kind == ContextSegmentKind::FreeHeadroom)
        .unwrap_or(segments.len() - 1);

    let sum: usize = cells.iter().sum();
    if sum > bar_width {
        let mut excess = sum - bar_width;
        // Trim free headroom first, then largest segments down to 1.
        let trim_free = cells[free_idx].min(excess);
        cells[free_idx] -= trim_free;
        excess -= trim_free;
        while excess > 0 {
            if let Some((idx, _)) = cells
                .iter()
                .enumerate()
                .filter(|&(_, &c)| c > 1)
                .max_by_key(|&(_, &c)| c)
            {
                cells[idx] -= 1;
                excess -= 1;
            } else {
                break;
            }
        }
    } else if sum < bar_width {
        cells[free_idx] += bar_width - sum;
    }
    cells
}

/// Renders a clean plain-text `/context` report for `PlainFrontend` and logs.
pub fn format_context_inspector_plain(data: &ContextInspectorData) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Context Usage · {} · {} / {} tokens ({:.1}%)",
        data.model_id,
        format_thousands(data.used_tokens),
        format_thousands(data.window_tokens),
        data.used_pct,
    );
    let _ = writeln!(
        out,
        "Output ceiling: {} ({}) · Free headroom: {} tokens",
        format_compact_tokens(u64::from(data.output_ceiling_tokens)),
        data.output_ceiling_source,
        format_thousands(data.free_headroom_tokens),
    );

    let bar_width = 40usize;
    let cells = allocate_bar_cells(&data.segments, data.window_tokens, bar_width);
    let mut bar = String::with_capacity(bar_width);
    for (seg, count) in data.segments.iter().zip(cells.iter()) {
        for _ in 0..*count {
            bar.push(seg.kind.plain_glyph());
        }
    }
    let _ = writeln!(out, "[{bar}]");
    let _ = writeln!(out, "  Legend: [S] System & Rules  [T] Tools & MCP  [K] Skills & Blackboard  [M] Messages & Tool IO  [.] Free");

    for seg in &data.segments {
        let _ = writeln!(
            out,
            "  {:<20} {:>10} tokens ({:>5.1}%)",
            seg.label,
            format_thousands(seg.tokens),
            seg.pct,
        );
    }
    for (label, tokens, pct) in data.cost_rows() {
        let _ = writeln!(out, "  {label:<34} {:>10} tokens ({pct:>5.1}%)", format_thousands(tokens));
    }
    let _ = writeln!(out, "  .spills saved {} bytes of tool output this session", format_thousands(data.spill_saved_bytes));

    let cache_lbl = if data.prefix_cache_stable {
        "stable (0 resets)"
    } else {
        "reset observed"
    };
    let _ = writeln!(
        out,
        "\nSystem Prefix: static={} + rules={} tokens · KV-cache: {cache_lbl}",
        format_thousands(data.static_system_prefix_tokens),
        format_thousands(data.project_rules_tokens),
    );
    let _ = writeln!(
        out,
        "Tools & MCP:   {} visible · built-in={} + mcp={} tokens",
        data.visible_tool_count,
        format_thousands(data.builtin_tools_tokens),
        format_thousands(data.mcp_tools_tokens),
    );
    if !data.mcp_groups.is_empty() {
        for grp in &data.mcp_groups {
            let _ = writeln!(
                out,
                "  - MCP {}: {} ({} tools, {} tokens)",
                grp.server,
                grp.status,
                grp.tool_count,
                format_thousands(grp.tokens),
            );
        }
    }
    if !data.top_tools.is_empty() {
        let top_list: Vec<String> = data
            .top_tools
            .iter()
            .map(|t| match &t.server {
                Some(srv) => format!("{}@{srv}({})", t.name, format_thousands(t.tokens)),
                None => format!("{}({})", t.name, format_thousands(t.tokens)),
            })
            .collect();
        let _ = writeln!(out, "  Top tools: {}", top_list.join(", "));
    }
    let _ = writeln!(
        out,
        "Skills & State: M02 index={} + loaded={} ({} loaded / {} available) · M04 blackboard={} ({} facts)",
        format_thousands(data.skill_index_tokens),
        format_thousands(data.loaded_skills_tokens),
        data.loaded_skills_count,
        data.available_skills_count,
        format_thousands(data.blackboard_projection_tokens),
        data.blackboard_facts_count,
    );
    let msg_thresh = data
        .compaction_message_threshold
        .map_or_else(|| "off".to_owned(), |n| n.to_string());
    let _ = write!(
        out,
        "History & M05: user/asst={} + tool_io={} · msgs={}/{msg_thresh} · autocompact at {}% ({} headroom) · tip: /compact [{}]",
        format_thousands(data.user_assistant_tokens),
        format_thousands(data.tool_io_tokens),
        data.compaction_message_count,
        data.autocompact_trigger_pct,
        format_thousands(data.headroom_to_autocompact_tokens),
        data.compaction_target_tokens,
    );
    out
}
