//! Pure Desktop-to-Remote wire projection helpers (timeline items, diffs, fingerprints, slugs).

use std::hash::{Hash, Hasher};
use std::path::Path;

use qioqio_daemon::{
    RemoteBlackboardEntry, RemoteContextChip, RemoteDiffFile, RemoteDiffHunk, RemoteDiffLine,
    RemoteGitCommitSummary, RemoteMilestoneItem, RemotePlanStep, RemoteQuestionOption,
    RemoteQueuedMessage, RemoteSessionEventNode, RemoteTaskItem, RemoteThreadGitStatus,
    RemoteTimelineItem, RemoteWorkLogEntry,
};

use crate::domain::{
    ApprovalTier, ContextChip, ContextChipKind, DiffFile, DiffLineKind, MilestoneStatus,
    QueuedMessage, ReasoningEffort, SessionStatus, TaskStepStatus, Thread, ThreadMilestone,
    ThreadTaskItem, TimelineItem, WorkMode,
};
use crate::infra::git::{WorkspaceGitSnapshot, git_list_branches, git_recent_commits};
use crate::state::DesktopStore;
use crate::state::live_turn::{BlackboardEntrySummary, SessionEventSummary};

pub(super) fn status_slug(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Thinking => "thinking",
        SessionStatus::Streaming => "streaming",
        SessionStatus::RunningTools => "running_tools",
        SessionStatus::PendingApproval => "pending_approval",
        SessionStatus::WaitingUserInput => "waiting_user_input",
        SessionStatus::PlanReview => "plan_review",
        SessionStatus::Error => "error",
        SessionStatus::Completed => "completed",
    }
}

pub(super) fn work_mode_slug(mode: WorkMode) -> &'static str {
    match mode {
        WorkMode::Act => "act",
        WorkMode::Plan => "plan",
        WorkMode::Auto => "auto",
        WorkMode::FullAccess => "full_access",
    }
}

pub(super) fn reasoning_effort_slug(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Max => "max",
    }
}

pub(super) fn project_context_chip(chip: &ContextChip) -> RemoteContextChip {
    let kind = match chip.kind {
        ContextChipKind::File => "file",
        ContextChipKind::Image => "image",
        ContextChipKind::Skill => "skill",
        ContextChipKind::PullRequest => "pull_request",
        ContextChipKind::Paste => "paste",
        ContextChipKind::Agent => "agent",
        ContextChipKind::Asset => "asset",
        ContextChipKind::WebPage => "web_page",
    };
    RemoteContextChip {
        id: chip.id.clone(),
        kind: kind.to_owned(),
        label: chip.label.clone(),
        detail: chip.detail.clone(),
    }
}

pub(super) fn project_queued_message(msg: &QueuedMessage) -> RemoteQueuedMessage {
    RemoteQueuedMessage {
        id: msg.id.clone(),
        text: msg.text.clone(),
        created_at: msg.created_at.clone(),
        chip_count: msg.chips.len(),
        is_scheduled: msg.schedule_id.is_some(),
    }
}

pub(super) fn project_timeline_item(
    store: &DesktopStore,
    item: &TimelineItem,
) -> Option<RemoteTimelineItem> {
    match item {
        TimelineItem::UserMessage {
            id,
            text,
            chips,
            timestamp,
            target_member_handles,
        } => Some(RemoteTimelineItem::UserMessage {
            id: id.clone(),
            text: text.clone(),
            chips: chips.iter().map(project_context_chip).collect(),
            timestamp: timestamp.clone(),
            target_member_handles: target_member_handles.clone(),
        }),
        TimelineItem::AssistantTurn {
            id,
            model_id,
            agent_backend,
            thinking,
            work_log,
            markdown,
            is_streaming,
            duration_ms,
            tokens_in,
            tokens_out,
            cached_tokens,
            cost_usd,
            participant,
            task_worktree_id,
            ..
        } => Some(RemoteTimelineItem::AssistantTurn {
            id: id.clone(),
            model_id: model_id.clone(),
            agent_backend: agent_backend.map(|b| b.display_name().to_owned()),
            thinking_text: thinking.as_ref().map(|t| t.text.clone()),
            thinking_duration_ms: thinking.as_ref().map_or(0, |t| t.duration_ms),
            thinking_active: thinking.as_ref().is_some_and(|t| t.is_active),
            work_log: work_log
                .iter()
                .map(|w| RemoteWorkLogEntry {
                    id: w.id.clone(),
                    kind: format!("{:?}", w.kind).to_ascii_lowercase(),
                    title: w.title.clone(),
                    target: w.target.clone(),
                    status: format!("{:?}", w.status).to_ascii_lowercase(),
                    duration_ms: w.duration_ms,
                    summary: w.summary.clone(),
                    detail_output: truncate_str(&w.detail_output, 8_192),
                    diff_stats: w.diff_stats,
                })
                .collect(),
            markdown: markdown.clone(),
            is_streaming: *is_streaming,
            duration_ms: *duration_ms,
            tokens_in: *tokens_in,
            tokens_out: *tokens_out,
            cached_tokens: *cached_tokens,
            cost_usd: *cost_usd,
            participant_handle: participant.as_ref().map(|p| p.handle.clone()),
            participant_member_id: participant.as_ref().map(|p| p.member_id.clone()),
            participant_display_name: participant.as_ref().map(|p| p.display_name.clone()),
            participant_accent_slot: participant.as_ref().map(|p| p.accent_slot),
            task_worktree_id: task_worktree_id.clone(),
        }),
        TimelineItem::ApprovalCard {
            id,
            tier,
            tool_name,
            target,
            preview,
            reason,
            resolution,
            participant,
        } => Some(RemoteTimelineItem::ApprovalCard {
            id: id.clone(),
            high_risk: *tier == ApprovalTier::HighRisk,
            tool_name: tool_name.clone(),
            target: target.clone(),
            preview: truncate_str(preview, 2_048),
            reason: reason.clone(),
            supports_session: store.supports_session_approval(id),
            resolution: resolution.map(|r| format!("{r:?}").to_ascii_lowercase()),
            participant_handle: participant.as_ref().map(|p| p.handle.clone()),
        }),
        TimelineItem::AskUserCard {
            id,
            question,
            options,
            multi_select,
            selected_ids,
            custom_note,
            submitted,
            participant,
        } => Some(RemoteTimelineItem::AskUserCard {
            id: id.clone(),
            question: question.clone(),
            options: options
                .iter()
                .map(|o| RemoteQuestionOption {
                    id: o.id.clone(),
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
            multi_select: *multi_select,
            selected_ids: selected_ids.clone(),
            custom_note: custom_note.clone(),
            submitted: *submitted,
            participant_handle: participant.as_ref().map(|p| p.handle.clone()),
        }),
        TimelineItem::ProposedPlanCard {
            id,
            title,
            markdown,
            steps,
            status,
        } => Some(RemoteTimelineItem::ProposedPlanCard {
            id: id.clone(),
            title: title.clone(),
            markdown: markdown.clone(),
            steps: steps
                .iter()
                .map(|s| RemotePlanStep {
                    id: s.id.clone(),
                    title: s.title.clone(),
                    completed: s.completed,
                })
                .collect(),
            status: format!("{status:?}").to_ascii_lowercase(),
        }),
        TimelineItem::ScheduleProposalCard {
            id,
            draft,
            status,
            ..
        } => Some(RemoteTimelineItem::ProposedPlanCard {
            id: id.clone(),
            title: draft.title.clone(),
            markdown: format!(
                "{} (`{}`)\n\n{}",
                draft.trigger_kind, draft.trigger_expr, draft.prompt
            ),
            steps: Vec::new(),
            status: format!("{status:?}").to_ascii_lowercase(),
        }),
        TimelineItem::CheckpointMarker {
            files_changed: 0,
            added: 0,
            removed: 0,
            ..
        } => None,
        TimelineItem::CheckpointMarker {
            id,
            turn_index,
            git_ref,
            files_changed,
            added,
            removed,
            summary,
        } => Some(RemoteTimelineItem::CheckpointMarker {
            id: id.clone(),
            turn_index: *turn_index,
            git_ref: git_ref.clone(),
            files_changed: *files_changed,
            added: *added,
            removed: *removed,
            summary: summary.clone(),
        }),
        TimelineItem::SessionHandoff {
            id,
            from_backend,
            to_backend,
            source_title,
            message_count,
            turn_count,
            payload,
            status,
            timestamp,
            ..
        } => Some(RemoteTimelineItem::SessionHandoff {
            id: id.clone(),
            from_backend: from_backend.display_name().to_owned(),
            to_backend: to_backend.display_name().to_owned(),
            source_title: source_title.clone(),
            message_count: *message_count,
            turn_count: *turn_count,
            summary: truncate_str(payload, 1_024),
            status: format!("{status:?}").to_ascii_lowercase(),
            timestamp: timestamp.clone(),
        }),
        TimelineItem::ContextCompaction {
            id,
            summary,
            before_messages,
            after_messages,
            timestamp,
            ..
        } => Some(RemoteTimelineItem::ContextCompaction {
            id: id.clone(),
            summary: summary.clone(),
            before_messages: *before_messages,
            after_messages: *after_messages,
            timestamp: timestamp.clone(),
        }),
        TimelineItem::ErrorBanner {
            id,
            title,
            detail,
            dismissed,
            ..
        } => Some(RemoteTimelineItem::ErrorBanner {
            id: id.clone(),
            title: title.clone(),
            detail: detail.clone(),
            dismissed: *dismissed,
        }),
    }
}

pub(super) fn project_diff_file(file: &DiffFile) -> RemoteDiffFile {
    RemoteDiffFile {
        id: file.id.clone(),
        path: file.path.clone(),
        status: file.status.badge().to_owned(),
        staged: file.staged,
        added: file.added,
        removed: file.removed,
        hunks: file
            .hunks
            .iter()
            .take(32)
            .map(|h| RemoteDiffHunk {
                header: h.header.clone(),
                lines: h
                    .lines
                    .iter()
                    .take(200)
                    .map(|l| RemoteDiffLine {
                        kind: match l.kind {
                            DiffLineKind::Added => "add".to_owned(),
                            DiffLineKind::Removed => "del".to_owned(),
                            DiffLineKind::Context => "ctx".to_owned(),
                        },
                        old_line: l.old_line,
                        new_line: l.new_line,
                        content: l.content.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

pub(super) fn compute_thread_fingerprint(
    thread: &Thread,
    scenario: &str,
    timeline: &[RemoteTimelineItem],
    diffs: &[RemoteDiffFile],
    queued: &[RemoteQueuedMessage],
    next_suggestion: Option<&str>,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    thread.title.hash(&mut h);
    thread.pinned.hash(&mut h);
    thread.archived.hash(&mut h);
    thread.unread.hash(&mut h);
    status_slug(thread.status).hash(&mut h);
    thread.model_id.hash(&mut h);
    thread.agent_backend.display_name().hash(&mut h);
    work_mode_slug(thread.work_mode).hash(&mut h);
    reasoning_effort_slug(thread.reasoning_effort).hash(&mut h);
    scenario.hash(&mut h);
    thread.context_used_tokens.hash(&mut h);
    thread.context_limit_tokens.hash(&mut h);
    thread.last_input_tokens.hash(&mut h);
    thread.active_context_tokens_est.hash(&mut h);
    thread.diff_added.hash(&mut h);
    thread.diff_removed.hash(&mut h);
    thread.last_activity_ms.hash(&mut h);
    next_suggestion.hash(&mut h);
    if let Ok(q_bytes) = serde_json::to_vec(queued) {
        q_bytes.hash(&mut h);
    }
    if let Ok(tl_bytes) = serde_json::to_vec(timeline) {
        tl_bytes.hash(&mut h);
    }
    if let Ok(diff_bytes) = serde_json::to_vec(diffs) {
        diff_bytes.hash(&mut h);
    }
    h.finish()
}

fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", &s[..end])
}

pub(crate) fn project_task_item(item: &ThreadTaskItem) -> RemoteTaskItem {
    let status = match item.status {
        TaskStepStatus::Pending => "pending",
        TaskStepStatus::InProgress => "in_progress",
        TaskStepStatus::Completed => "completed",
    };
    RemoteTaskItem {
        id: item.id.clone(),
        title: item.title.clone(),
        status: status.to_owned(),
        source: format!("{:?}", item.source).to_ascii_lowercase(),
        detail: item.detail.clone(),
    }
}

pub(crate) fn project_milestone_item(item: &ThreadMilestone) -> RemoteMilestoneItem {
    let status = match item.status {
        MilestoneStatus::Planned => "planned",
        MilestoneStatus::Active => "active",
        MilestoneStatus::Reached => "reached",
    };
    RemoteMilestoneItem {
        id: item.id.clone(),
        title: item.title.clone(),
        status: status.to_owned(),
        source: format!("{:?}", item.source).to_ascii_lowercase(),
        checkpoint_git_ref: item.checkpoint_git_ref.clone(),
    }
}

pub(super) fn project_blackboard_entry(entry: &BlackboardEntrySummary) -> RemoteBlackboardEntry {
    RemoteBlackboardEntry {
        key: entry.key.clone(),
        owner: entry.owner.clone(),
        status: entry.status.clone(),
        kind: entry
            .kind
            .map(|k| format!("{k:?}").to_ascii_lowercase())
            .unwrap_or_else(|| "note".to_owned()),
        preview: truncate_str(&entry.preview, 2_048),
    }
}

pub(super) fn project_session_event_node(ev: &SessionEventSummary) -> RemoteSessionEventNode {
    RemoteSessionEventNode {
        event_id: ev.event_id.clone(),
        parent_id: ev.parent_id.clone(),
        kind: ev.kind.clone(),
        preview: truncate_str(&ev.preview, 512),
        is_head: ev.is_head,
        depth: ev.depth,
    }
}

pub(crate) fn build_git_status_for_dir(
    dir: &Path,
    snap: &WorkspaceGitSnapshot,
) -> RemoteThreadGitStatus {
    if !snap.is_git_repo {
        return RemoteThreadGitStatus::default();
    }
    let branches = git_list_branches(dir);
    let staged_paths = snap
        .files
        .iter()
        .filter(|f| f.staged)
        .map(|f| f.path.clone())
        .collect();
    let recent_commits = git_recent_commits(dir, 10)
        .into_iter()
        .map(|(hash, subject)| RemoteGitCommitSummary { hash, subject })
        .collect();
    RemoteThreadGitStatus {
        is_git_repo: true,
        branch: snap.branch.clone(),
        branches,
        staged_paths,
        recent_commits,
        total_added: snap.total_added,
        total_removed: snap.total_removed,
    }
}
