//! Presentation-layer folding for multi-step assistant turns:
//! 1. Consecutive `Thinking` / `ToolGroup` chains between prose blocks coalesce into a single
//!    collapsible process disclosure row (keeping live trailing steps visible while streaming).
//! 2. Completed turns ending in a final result `Markdown` collapse all preceding reasoning,
//!    tool executions, and intermediate progress notes into one top-level disclosure row so only
//!    that compact summary line and the final result text remain visible.

use std::collections::HashSet;

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SegmentDisplayItem {
    /// Render one visible segment directly by its index inside `visible_segments`.
    Single(usize),
    /// Render a contiguous run of `>= 2` inactive `Thinking`/`ToolGroup` segments as one fold.
    ProcessCluster {
        fold_key: String,
        first_orig_seg_idx: usize,
        visible_indices: Vec<usize>,
        label: String,
        has_error: bool,
    },
    /// Completed turn full fold covering all segments preceding the final result `Markdown`.
    FullTurnFold {
        fold_key: String,
        prefix_indices: Vec<usize>,
        label: String,
        has_error: bool,
    },
}

#[must_use]
pub(super) fn turn_full_fold_key(turn_id: &str) -> String {
    format!("{turn_id}:full")
}

#[must_use]
pub(super) fn process_cluster_fold_key(turn_id: &str, first_orig_seg_idx: usize) -> String {
    format!("{turn_id}:cluster:{first_orig_seg_idx}")
}

fn is_process_segment(seg: &TurnSegment) -> bool {
    matches!(
        seg,
        TurnSegment::Thinking(_) | TurnSegment::ToolGroup { .. }
    )
}

fn is_active_process_segment(seg: &TurnSegment, work_log: &[WorkLogEntry]) -> bool {
    match seg {
        TurnSegment::Thinking(tb) => tb.is_active,
        TurnSegment::ToolGroup { entry_ids, .. } => entry_ids
            .iter()
            .any(|eid| work_log.iter().any(|e| e.id == *eid && e.status == ToolStatus::Running)),
        _ => false,
    }
}

fn is_open_tool_group(seg: &TurnSegment) -> bool {
    matches!(seg, TurnSegment::ToolGroup { collapsed: false, .. })
}

fn is_open_process_segment(seg: &TurnSegment) -> bool {
    match seg {
        TurnSegment::Thinking(tb) => tb.expanded,
        TurnSegment::ToolGroup { collapsed, .. } => !*collapsed,
        _ => false,
    }
}

/// Builds a concise, localized summary for a folded run of segments (thinking + tools + notes).
#[must_use]
pub(super) fn format_process_fold_summary(
    visible: &[(usize, &TurnSegment)],
    indices: &[usize],
    work_log: &[WorkLogEntry],
    locale: Locale,
) -> (String, bool) {
    let mut thinking_count = 0usize;
    let mut note_count = 0usize;
    let mut tool_entries: Vec<&WorkLogEntry> = Vec::new();
    let mut seen_tool_ids: HashSet<&str> = HashSet::new();
    let work_log_by_id: std::collections::HashMap<&str, &WorkLogEntry> = work_log
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();

    for &vi in indices {
        let Some((_, seg)) = visible.get(vi) else {
            continue;
        };
        match seg {
            TurnSegment::Thinking(_) => thinking_count += 1,
            TurnSegment::ToolGroup { entry_ids, .. } => {
                for eid in entry_ids {
                    if seen_tool_ids.insert(eid.as_str())
                        && let Some(entry) = work_log_by_id.get(eid.as_str()).copied()
                    {
                        tool_entries.push(entry);
                    }
                }
            }
            TurnSegment::Markdown { .. } => note_count += 1,
            TurnSegment::Interaction { .. } => {}
        }
    }

    let has_error = tool_entries.iter().any(|e| e.status == ToolStatus::Failed);
    let label = if !tool_entries.is_empty() {
        let (tool_summary, _, _) = work_log::summarize_tool_group(&tool_entries, locale);
        if thinking_count > 0 {
            match locale {
                Locale::ZhCn => format!("已思考 · {tool_summary}"),
                Locale::EnUs => format!("Thought · {tool_summary}"),
            }
        } else {
            tool_summary
        }
    } else if thinking_count > 0 {
        if thinking_count == 1 && note_count == 0 {
            tr(locale, "Reasoning", "思考过程").to_owned()
        } else {
            match locale {
                Locale::ZhCn => format!("思考过程（{thinking_count} 段）"),
                Locale::EnUs => format!("Reasoning ({thinking_count} steps)"),
            }
        }
    } else {
        match locale {
            Locale::ZhCn => format!("执行过程（{note_count} 段）"),
            Locale::EnUs => format!("Process ({note_count} notes)"),
        }
    };
    (label, has_error)
}

/// Plans top-level display blocks for visible segments in an `AssistantTurn`.
#[must_use]
pub(crate) fn plan_turn_segment_display(
    turn_id: &str,
    visible: &[(usize, &TurnSegment)],
    work_log: &[WorkLogEntry],
    is_streaming: bool,
    expanded_folds: &HashSet<String>,
    locale: Locale,
) -> Vec<SegmentDisplayItem> {
    if visible.is_empty() {
        return Vec::new();
    }

    // Rule 1: Completed turn ending with final result `Markdown` and `>= 2` preceding segments
    // containing reasoning/tool work folds the entire prefix into ONE single disclosure bar.
    let full_key = turn_full_fold_key(turn_id);
    if !is_streaming
        && visible.len() >= 3
        && matches!(visible.last().map(|(_, s)| s), Some(TurnSegment::Markdown { .. }))
    {
        let last_vi = visible.len() - 1;
        let prefix = &visible[..last_vi];
        let prefix_has_process = prefix.iter().any(|(_, s)| is_process_segment(s));
        // Only defer folding when a fixture/user explicitly left a `ToolGroup` expanded (`collapsed: false`);
        // `ThinkingBlock.expanded` defaults to `true` on the final reasoning step before final Markdown
        // (`auto_collapse_aged_thinking` only collapses once >=2 items follow) and MUST still fold on completion.
        let prefix_has_open_tool_group = prefix.iter().any(|(_, s)| is_open_tool_group(s));
        if prefix_has_process && (!prefix_has_open_tool_group || expanded_folds.contains(&full_key))
        {
            let prefix_indices: Vec<usize> = (0..last_vi).collect();
            let (label, has_error) =
                format_process_fold_summary(visible, &prefix_indices, work_log, locale);
            return vec![
                SegmentDisplayItem::FullTurnFold {
                    fold_key: full_key,
                    prefix_indices,
                    label,
                    has_error,
                },
                SegmentDisplayItem::Single(last_vi),
            ];
        }
    }

    // Rule 2: Coalesce contiguous runs of `>= 2` inactive `Thinking`/`ToolGroup` segments.
    let all_indices: Vec<usize> = (0..visible.len()).collect();
    plan_cluster_run(turn_id, visible, &all_indices, work_log, expanded_folds, locale)
}

/// Coalesces contiguous runs of `>= 2` inactive `Thinking`/`ToolGroup` segments within `indices`.
#[must_use]
pub(super) fn plan_cluster_run(
    turn_id: &str,
    visible: &[(usize, &TurnSegment)],
    indices: &[usize],
    work_log: &[WorkLogEntry],
    expanded_folds: &HashSet<String>,
    locale: Locale,
) -> Vec<SegmentDisplayItem> {
    let mut out = Vec::with_capacity(indices.len());
    let mut pos = 0usize;
    while pos < indices.len() {
        let vi = indices[pos];
        if !is_process_segment(visible[vi].1) {
            out.push(SegmentDisplayItem::Single(vi));
            pos += 1;
            continue;
        }
        let run_start = pos;
        while pos < indices.len() && is_process_segment(visible[indices[pos]].1) {
            pos += 1;
        }
        let run = &indices[run_start..pos];
        if run.len() < 2 {
            out.push(SegmentDisplayItem::Single(run[0]));
            continue;
        }
        // Keep any active/streaming tail visible; within the completed prefix, fold maximal
        // contiguous runs of `>= 2` collapsed process segments even when the trailing thinking
        // block is still open (`expanded: true, is_active: false`).
        let first_active = run
            .iter()
            .position(|&idx| is_active_process_segment(visible[idx].1, work_log))
            .unwrap_or(run.len());
        let inactive = &run[..first_active];
        if !inactive.is_empty() {
            let run_first_orig = visible[inactive[0]].0;
            let run_fold_key = process_cluster_fold_key(turn_id, run_first_orig);
            if inactive.len() >= 2 && expanded_folds.contains(&run_fold_key) {
                let (label, has_error) =
                    format_process_fold_summary(visible, inactive, work_log, locale);
                out.push(SegmentDisplayItem::ProcessCluster {
                    fold_key: run_fold_key,
                    first_orig_seg_idx: run_first_orig,
                    visible_indices: inactive.to_vec(),
                    label,
                    has_error,
                });
            } else {
                let mut sub_pos = 0usize;
                while sub_pos < inactive.len() {
                    let sub_start = sub_pos;
                    while sub_pos < inactive.len()
                        && !is_open_process_segment(visible[inactive[sub_pos]].1)
                    {
                        sub_pos += 1;
                    }
                    let closed_slice = &inactive[sub_start..sub_pos];
                    if closed_slice.len() >= 2 {
                        let first_orig = visible[closed_slice[0]].0;
                        let fold_key = process_cluster_fold_key(turn_id, first_orig);
                        let (label, has_error) =
                            format_process_fold_summary(visible, closed_slice, work_log, locale);
                        out.push(SegmentDisplayItem::ProcessCluster {
                            fold_key,
                            first_orig_seg_idx: first_orig,
                            visible_indices: closed_slice.to_vec(),
                            label,
                            has_error,
                        });
                    } else {
                        for &idx in closed_slice {
                            out.push(SegmentDisplayItem::Single(idx));
                        }
                    }
                    // Emit any open segment(s) directly (e.g. currently open trailing thinking block).
                    while sub_pos < inactive.len()
                        && is_open_process_segment(visible[inactive[sub_pos]].1)
                    {
                        out.push(SegmentDisplayItem::Single(inactive[sub_pos]));
                        sub_pos += 1;
                    }
                }
            }
        }
        for &idx in &run[first_active..] {
            out.push(SegmentDisplayItem::Single(idx));
        }
    }
    out
}

/// Renders one calm, minimal collapsible process disclosure header + indented expanded body.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_process_fold_disclosure(
    app_state: &Entity<AppState>,
    turn_id: &str,
    element_id: SharedString,
    fold_key: String,
    is_full_turn_fold: bool,
    is_expanded: bool,
    label: String,
    has_error: bool,
    children: Vec<AnyElement>,
    palette: &DesktopPalette,
) -> AnyElement {
    let st_toggle = app_state.clone();
    let tid = turn_id.to_owned();
    let key = fold_key;

    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .child(
            h_flex().child(
                h_flex()
                    .id(ElementId::Name(element_id))
                    .cursor_pointer()
                    .items_center()
                    .gap_1p5()
                    .px_1()
                    .py_0p5()
                    .rounded_md()
                    .text_size(palette.fonts.sm)
                    .font_weight(gpui_kit::FontWeight::NORMAL)
                    .text_color(palette.text_muted)
                    .hover(|s| {
                        s.bg(palette.bg_row_hover.opacity(0.65))
                            .text_color(palette.text_secondary)
                    })
                    .on_click(move |_, _, cx| {
                        let k = key.clone();
                        let t = tid.clone();
                        st_toggle.update(cx, |s, cx| {
                            if is_full_turn_fold {
                                s.store.toggle_turn_process_fold(&t, &k);
                            } else {
                                s.store.toggle_process_fold(&k);
                            }
                            cx.notify();
                        });
                    })
                    .when(has_error, |row| {
                        row.child(
                            div()
                                .size(px(5.5))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(palette.danger.opacity(0.8)),
                        )
                    })
                    .child(inline_label(label, palette.fonts.sm, palette))
                    .child(
                        Icon::new(if is_expanded {
                            LucideIcon::ChevronDown
                        } else {
                            LucideIcon::ChevronRight
                        })
                        .size(palette.icon(11.0))
                        .text_color(palette.text_muted.opacity(0.75)),
                    )
                    .test_support(),
            ),
        )
        .when(is_expanded && !children.is_empty(), |col| {
            col.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .ml(px(8.0))
                    .pl_3()
                    .py_0p5()
                    .border_l_1()
                    .border_color(palette.border_subtle)
                    .gap_1p5()
                    .children(children),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_thinking(active: bool) -> TurnSegment {
        TurnSegment::Thinking(ThinkingBlock {
            text: "analyze step".into(),
            duration_ms: 500,
            expanded: false,
            is_active: active,
        })
    }

    fn mk_tool_group(id: &str, entry_id: &str) -> TurnSegment {
        TurnSegment::ToolGroup {
            id: id.into(),
            entry_ids: vec![entry_id.into()],
            collapsed: true,
        }
    }

    fn mk_entry(id: &str, status: ToolStatus) -> WorkLogEntry {
        WorkLogEntry {
            id: id.into(),
            kind: ToolKind::Bash,
            status,
            title: "Bash".into(),
            target: "cast call".into(),
            duration_ms: 120,
            summary: String::new(),
            detail_output: String::new(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        }
    }

    #[test]
    fn streaming_turn_coalesces_consecutive_thinking_and_tools_while_keeping_live_tail() {
        let visible = [
            (0, mk_thinking(false)),
            (1, mk_tool_group("g1", "e1")),
            (2, mk_thinking(false)),
            (3, mk_tool_group("g2", "e2")),
            (
                4,
                TurnSegment::Markdown {
                    id: "m1".into(),
                    text: "Intermediate update".into(),
                },
            ),
            (5, mk_thinking(false)),
            (6, mk_tool_group("g3", "e3")),
            (7, mk_tool_group("g4", "e4")),
        ];
        let work_log = vec![
            mk_entry("e1", ToolStatus::Success),
            mk_entry("e2", ToolStatus::Success),
            mk_entry("e3", ToolStatus::Success),
            mk_entry("e4", ToolStatus::Running),
        ];

        let visible_refs: Vec<(usize, &TurnSegment)> =
            visible.iter().map(|(i, s)| (*i, s)).collect();
        let plan = plan_turn_segment_display(
            "t-1",
            &visible_refs,
            &work_log,
            true,
            &HashSet::new(),
            Locale::ZhCn,
        );
        assert_eq!(plan.len(), 4, "expected [cluster1, markdown, cluster2, live_tool]: {plan:?}");
        assert!(matches!(
            &plan[0],
            SegmentDisplayItem::ProcessCluster { visible_indices, label, .. }
                if visible_indices == &vec![0, 1, 2, 3] && label.contains("已思考") && label.contains("2 条命令")
        ));
        assert_eq!(plan[1], SegmentDisplayItem::Single(4));
        assert!(matches!(
            &plan[2],
            SegmentDisplayItem::ProcessCluster { visible_indices, .. } if visible_indices == &vec![5, 6]
        ));
        assert_eq!(plan[3], SegmentDisplayItem::Single(7));
    }

    #[test]
    fn completed_turn_folds_all_pre_result_steps_and_notes_leaving_only_final_markdown() {
        let visible = [
            (0, mk_thinking(false)),
            (1, mk_tool_group("g1", "e1")),
            (
                2,
                TurnSegment::Markdown {
                    id: "m1".into(),
                    text: "Intermediate progress note".into(),
                },
            ),
            (3, mk_thinking(false)),
            (4, mk_tool_group("g2", "e2")),
            (
                5,
                TurnSegment::Markdown {
                    id: "m-final".into(),
                    text: "Final post-mortem report".into(),
                },
            ),
        ];
        let work_log = vec![
            mk_entry("e1", ToolStatus::Success),
            mk_entry("e2", ToolStatus::Success),
        ];

        let visible_refs: Vec<(usize, &TurnSegment)> =
            visible.iter().map(|(i, s)| (*i, s)).collect();
        let plan = plan_turn_segment_display(
            "t-done",
            &visible_refs,
            &work_log,
            false,
            &HashSet::new(),
            Locale::ZhCn,
        );
        assert_eq!(plan.len(), 2, "completed turn must emit [FullTurnFold, final Markdown]: {plan:?}");
        assert!(matches!(
            &plan[0],
            SegmentDisplayItem::FullTurnFold { prefix_indices, label, .. }
                if prefix_indices == &vec![0, 1, 2, 3, 4] && label.contains("已思考") && label.contains("2 条命令")
        ));
        assert_eq!(plan[1], SegmentDisplayItem::Single(5));
    }

    #[test]
    fn open_trailing_thinking_does_not_prevent_folding_preceding_steps_or_completed_turn() {
        let open_finished_thinking = TurnSegment::Thinking(ThinkingBlock {
            text: "Curve API endpoint returned 0 pools...".into(),
            duration_ms: 800,
            expanded: true,
            is_active: false,
        });
        let visible_streaming = vec![
            (0, mk_tool_group("g0", "e1")),
            (1, mk_thinking(false)),
            (2, mk_tool_group("g1", "e2")),
            (3, mk_thinking(false)),
            (4, mk_tool_group("g2", "e3")),
            (5, open_finished_thinking.clone()),
        ];
        let work_log = vec![
            mk_entry("e1", ToolStatus::Success),
            mk_entry("e2", ToolStatus::Success),
            mk_entry("e3", ToolStatus::Success),
        ];

        let streaming_refs: Vec<(usize, &TurnSegment)> =
            visible_streaming.iter().map(|(i, s)| (*i, s)).collect();
        // While streaming: all 5 preceding collapsed items fold into ONE cluster, leaving only the open tail!
        let streaming_plan = plan_turn_segment_display(
            "t-live",
            &streaming_refs,
            &work_log,
            true,
            &HashSet::new(),
            Locale::ZhCn,
        );
        assert_eq!(streaming_plan.len(), 2, "{streaming_plan:?}");
        assert!(matches!(
            &streaming_plan[0],
            SegmentDisplayItem::ProcessCluster { visible_indices, .. } if visible_indices == &vec![0, 1, 2, 3, 4]
        ));
        assert_eq!(streaming_plan[1], SegmentDisplayItem::Single(5));

        // Once completed with final Markdown: even though segment 5 still had `expanded: true`,
        // the ENTIRE prefix (0..6) collapses into ONE single FullTurnFold above the final result!
        let mut visible_done = visible_streaming;
        visible_done.push((
            6,
            TurnSegment::Markdown {
                id: "m-final".into(),
                text: "Final result".into(),
            },
        ));
        let done_refs: Vec<(usize, &TurnSegment)> =
            visible_done.iter().map(|(i, s)| (*i, s)).collect();
        let done_plan = plan_turn_segment_display(
            "t-live",
            &done_refs,
            &work_log,
            false,
            &HashSet::new(),
            Locale::ZhCn,
        );
        assert_eq!(done_plan.len(), 2, "{done_plan:?}");
        assert!(matches!(
            &done_plan[0],
            SegmentDisplayItem::FullTurnFold { prefix_indices, .. } if prefix_indices == &vec![0, 1, 2, 3, 4, 5]
        ));
        assert_eq!(done_plan[1], SegmentDisplayItem::Single(6));
    }
}
