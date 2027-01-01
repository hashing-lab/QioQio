import { z } from "zod";

export const RemoteContextChipSchema = z.object({
  id: z.string(),
  kind: z.string(),
  label: z.string(),
  detail: z.string().optional(),
});
export type RemoteContextChip = z.infer<typeof RemoteContextChipSchema>;

export const RemotePlanStepSchema = z.object({
  id: z.string(),
  title: z.string(),
  completed: z.boolean().optional(),
});
export type RemotePlanStep = z.infer<typeof RemotePlanStepSchema>;

export const RemoteQueuedMessageSchema = z.object({
  id: z.string(),
  text: z.string(),
  created_at: z.string().optional(),
  chip_count: z.number().int().nonnegative().optional(),
  is_scheduled: z.boolean().optional(),
});
export type RemoteQueuedMessage = z.infer<typeof RemoteQueuedMessageSchema>;

export const RemotePendingApprovalSummarySchema = z.object({
  thread_id: z.string(),
  thread_title: z.string(),
  card_id: z.string(),
  high_risk: z.boolean(),
  tool_name: z.string(),
  target: z.string().optional(),
  reason: z.string().optional(),
  supports_session: z.boolean().optional(),
});
export type RemotePendingApprovalSummary = z.infer<typeof RemotePendingApprovalSummarySchema>;

export const RemoteThreadSummarySchema = z.object({
  id: z.string(),
  project_id: z.string(),
  project_name: z.string(),
  title: z.string(),
  status: z.string(),
  model_id: z.string(),
  agent_backend: z.string(),
  work_mode: z.string(),
  updated_at: z.string(),
  last_activity_ms: z.number().int(),
  pending_approval_count: z.number().int().nonnegative(),
  diff_added: z.number().int().nonnegative(),
  diff_removed: z.number().int().nonnegative(),
  is_streaming: z.boolean(),
  revision: z.number().int().nonnegative(),
  scenario: z.string().optional(),
  pinned: z.boolean().optional(),
  archived: z.boolean().optional(),
  unread: z.boolean().optional(),
  reasoning_effort: z.string().optional(),
  workspace_strategy: z.string().optional(),
  worktree_branch: z.string().nullish(),
  project_branch: z.string().optional(),
  context_used_tokens: z.number().int().nonnegative().optional(),
  context_limit_tokens: z.number().int().nonnegative().optional(),
  last_input_tokens: z.number().int().nonnegative().nullish(),
  active_context_tokens_est: z.number().int().nonnegative().nullish(),
  compaction_supported: z.boolean().optional(),
  compaction_in_flight: z.boolean().optional(),
  queued_count: z.number().int().nonnegative().optional(),
  task_done: z.number().int().nonnegative().optional(),
  task_total: z.number().int().nonnegative().optional(),
  participant_count: z.number().int().nonnegative().optional(),
});
export type RemoteThreadSummary = z.infer<typeof RemoteThreadSummarySchema>;

export const RemoteWorkLogEntrySchema = z.object({
  id: z.string(),
  kind: z.string(),
  title: z.string(),
  target: z.string(),
  status: z.string(),
  duration_ms: z.number().int().nonnegative(),
  summary: z.string(),
  detail_output: z.string(),
  diff_stats: z
    .tuple([z.number().int().nonnegative(), z.number().int().nonnegative()])
    .nullish(),
});
export type RemoteWorkLogEntry = z.infer<typeof RemoteWorkLogEntrySchema>;

export const RemoteQuestionOptionSchema = z.object({
  id: z.string(),
  label: z.string(),
  description: z.string(),
});
export type RemoteQuestionOption = z.infer<typeof RemoteQuestionOptionSchema>;

export const RemoteTimelineItemSchema = z.discriminatedUnion("kind", [
  z.object({
    kind: z.literal("user_message"),
    id: z.string(),
    text: z.string(),
    chips: z.array(RemoteContextChipSchema).optional(),
    timestamp: z.string(),
    target_member_handles: z.array(z.string()).optional(),
  }),
  z.object({
    kind: z.literal("assistant_turn"),
    id: z.string(),
    model_id: z.string(),
    agent_backend: z.string().nullish(),
    thinking_text: z.string().nullish(),
    thinking_duration_ms: z.number().int().nonnegative().optional(),
    thinking_active: z.boolean().optional(),
    work_log: z.array(RemoteWorkLogEntrySchema).optional(),
    markdown: z.string(),
    is_streaming: z.boolean(),
    duration_ms: z.number().int().nonnegative(),
    tokens_in: z.number().int().nonnegative(),
    tokens_out: z.number().int().nonnegative(),
    cached_tokens: z.number().int().nonnegative().optional(),
    cost_usd: z.number().optional(),
    participant_handle: z.string().nullish(),
    participant_member_id: z.string().nullish(),
    participant_display_name: z.string().nullish(),
    participant_accent_slot: z.number().int().nonnegative().nullish(),
    task_worktree_id: z.string().nullish(),
  }),
  z.object({
    kind: z.literal("approval_card"),
    id: z.string(),
    high_risk: z.boolean(),
    tool_name: z.string(),
    target: z.string(),
    preview: z.string(),
    reason: z.string(),
    supports_session: z.boolean(),
    resolution: z.string().nullish(),
    participant_handle: z.string().nullish(),
  }),
  z.object({
    kind: z.literal("ask_user_card"),
    id: z.string(),
    question: z.string(),
    options: z.array(RemoteQuestionOptionSchema),
    multi_select: z.boolean(),
    selected_ids: z.array(z.string()),
    custom_note: z.string(),
    submitted: z.boolean(),
    participant_handle: z.string().nullish(),
  }),
  z.object({
    kind: z.literal("proposed_plan_card"),
    id: z.string(),
    title: z.string(),
    markdown: z.string(),
    steps: z.array(RemotePlanStepSchema).optional(),
    status: z.string(),
  }),
  z.object({
    kind: z.literal("checkpoint_marker"),
    id: z.string(),
    turn_index: z.number().int().nonnegative(),
    git_ref: z.string(),
    files_changed: z.number().int().nonnegative(),
    added: z.number().int().nonnegative(),
    removed: z.number().int().nonnegative(),
    summary: z.string().optional(),
  }),
  z.object({
    kind: z.literal("session_handoff"),
    id: z.string(),
    from_backend: z.string(),
    to_backend: z.string(),
    source_title: z.string(),
    message_count: z.number().int().nonnegative().optional(),
    turn_count: z.number().int().nonnegative().optional(),
    summary: z.string().optional(),
    status: z.string().optional(),
    timestamp: z.string().optional(),
  }),
  z.object({
    kind: z.literal("context_compaction"),
    id: z.string(),
    summary: z.string(),
    before_messages: z.number().int().nonnegative(),
    after_messages: z.number().int().nonnegative(),
    timestamp: z.string(),
  }),
  z.object({
    kind: z.literal("error_banner"),
    id: z.string(),
    title: z.string(),
    detail: z.string(),
    dismissed: z.boolean(),
  }),
]);
export type RemoteTimelineItem = z.infer<typeof RemoteTimelineItemSchema>;

export const RemoteDiffLineSchema = z.object({
  kind: z.string(),
  old_line: z.number().int().nonnegative().nullish(),
  new_line: z.number().int().nonnegative().nullish(),
  content: z.string(),
});
export type RemoteDiffLine = z.infer<typeof RemoteDiffLineSchema>;

export const RemoteDiffHunkSchema = z.object({
  header: z.string(),
  lines: z.array(RemoteDiffLineSchema),
});
export type RemoteDiffHunk = z.infer<typeof RemoteDiffHunkSchema>;

export const RemoteDiffFileSchema = z.object({
  id: z.string(),
  path: z.string(),
  status: z.string(),
  staged: z.boolean().optional(),
  added: z.number().int().nonnegative(),
  removed: z.number().int().nonnegative(),
  hunks: z.array(RemoteDiffHunkSchema),
});
export type RemoteDiffFile = z.infer<typeof RemoteDiffFileSchema>;

export const RoomMemberSpecSchema = z.object({
  id: z.string(),
  handle: z.string(),
  display_name: z.string(),
  executor: z.string(),
  provider: z.string().nullish(),
  model_id: z.string().nullish(),
  effort: z.string().nullish(),
  role_prompt: z.string().nullish(),
  read_only: z.boolean().optional(),
  is_lead: z.boolean().optional(),
  context_window: z.number().int().nonnegative().nullish(),
});
export type RoomMemberSpec = z.infer<typeof RoomMemberSpecSchema>;

export const RoomTaskWorktreeSchema = z.object({
  task_id: z.string(),
  branch: z.string(),
  path: z.string(),
  member_id: z.string().nullish(),
  member_handle: z.string().nullish(),
  summary: z.string().optional(),
});
export type RoomTaskWorktree = z.infer<typeof RoomTaskWorktreeSchema>;

export const RemoteRoomMemberRuntimeSchema = z.object({
  member_id: z.string(),
  state: z.string(),
  active_tool: z.string().nullish(),
  active_turn_id: z.string().nullish(),
});
export type RemoteRoomMemberRuntime = z.infer<typeof RemoteRoomMemberRuntimeSchema>;

export const RemoteThreadSnapshotSchema = z.object({
  thread: RemoteThreadSummarySchema,
  timeline: z.array(RemoteTimelineItemSchema),
  diffs: z.array(RemoteDiffFileSchema),
  queued_messages: z.array(RemoteQueuedMessageSchema).optional(),
  next_suggestion: z.string().nullish(),
  room_members: z.array(RoomMemberSpecSchema).optional(),
  default_target_member_id: z.string().nullish(),
  task_worktrees: z.array(RoomTaskWorktreeSchema).optional(),
  member_runtime: z.array(RemoteRoomMemberRuntimeSchema).optional(),
});
export type RemoteThreadSnapshot = z.infer<typeof RemoteThreadSnapshotSchema>;

export const RemoteBridgeEventSchema = z.discriminatedUnion("event", [
  z.object({
    event: z.literal("threads_list_changed"),
  }),
  z.object({
    event: z.literal("thread_updated"),
    thread_id: z.string(),
    revision: z.number().int().nonnegative(),
    has_pending_approval: z.boolean().optional(),
  }),
]);
export type RemoteBridgeEvent = z.infer<typeof RemoteBridgeEventSchema>;
