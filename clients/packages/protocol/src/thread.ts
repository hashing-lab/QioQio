import { z } from "zod";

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
    timestamp: z.string(),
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
  }),
  z.object({
    kind: z.literal("proposed_plan_card"),
    id: z.string(),
    title: z.string(),
    markdown: z.string(),
    status: z.string(),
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
  added: z.number().int().nonnegative(),
  removed: z.number().int().nonnegative(),
  hunks: z.array(RemoteDiffHunkSchema),
});
export type RemoteDiffFile = z.infer<typeof RemoteDiffFileSchema>;

export const RemoteThreadSnapshotSchema = z.object({
  thread: RemoteThreadSummarySchema,
  timeline: z.array(RemoteTimelineItemSchema),
  diffs: z.array(RemoteDiffFileSchema),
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
