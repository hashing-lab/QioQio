import { z } from "zod";
import {
  DeviceRoleSchema,
  PairPollOutcomeSchema,
  RemoteApprovalDecisionSchema,
  RemoteSearchKindSchema,
} from "./enums.js";
import { RemoteThreadSnapshotSchema, RemoteThreadSummarySchema } from "./thread.js";
import {
  RemoteBrowseDirEntrySchema,
  RemoteHostCatalogSchema,
  RemoteProjectSummarySchema,
  RemoteWorkspaceEntrySchema,
} from "./workspace.js";

export const RemoteMuxClientMsgSchema = z.discriminatedUnion("type", [
  z.object({
    type: z.literal("auth_verify"),
    device_token: z.string(),
  }),
  z.object({
    type: z.literal("pair_claim"),
    pair_id: z.string(),
    device_name: z.string().optional(),
    requested_role: DeviceRoleSchema.optional(),
  }),
  z.object({
    type: z.literal("pair_poll"),
    pair_id: z.string(),
    poll_secret: z.string(),
  }),
  z.object({
    type: z.literal("list_projects"),
    req_id: z.string().optional(),
  }),
  z.object({
    type: z.literal("list_workspaces"),
    req_id: z.string().optional(),
  }),
  z.object({
    type: z.literal("browse_host_dir"),
    req_id: z.string().optional(),
    path: z.string().nullish(),
  }),
  z.object({
    type: z.literal("search_workspace_entries"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    query: z.string().optional(),
    kind: RemoteSearchKindSchema.optional(),
    limit: z.number().int().nonnegative().optional(),
  }),
  z.object({
    type: z.literal("get_host_catalog"),
    req_id: z.string().optional(),
  }),
  z.object({
    type: z.literal("list_threads"),
    req_id: z.string().optional(),
  }),
  z.object({
    type: z.literal("subscribe_thread"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    last_revision: z.number().int().nonnegative().optional(),
  }),
  z.object({
    type: z.literal("unsubscribe_thread"),
  }),
  z.object({
    type: z.literal("create_thread"),
    req_id: z.string().optional(),
    project_id: z.string().nullish(),
    title: z.string().nullish(),
    initial_prompt: z.string().nullish(),
    scenario: z.string().nullish(),
    work_mode: z.string().nullish(),
    model_id: z.string().nullish(),
    agent_backend: z.string().nullish(),
    use_git_worktree: z.boolean().optional(),
    workdir_override: z.string().nullish(),
  }),
  z.object({
    type: z.literal("send_prompt"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    prompt: z.string(),
  }),
  z.object({
    type: z.literal("set_thread_config"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    scenario: z.string().nullish(),
    work_mode: z.string().nullish(),
    model_id: z.string().nullish(),
    agent_backend: z.string().nullish(),
  }),
  z.object({
    type: z.literal("resolve_approval"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    card_id: z.string(),
    decision: RemoteApprovalDecisionSchema,
  }),
  z.object({
    type: z.literal("answer_question"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    card_id: z.string(),
    selected_ids: z.array(z.string()).optional(),
    custom_note: z.string().optional(),
  }),
  z.object({
    type: z.literal("resolve_plan"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    card_id: z.string(),
    approve: z.boolean(),
  }),
  z.object({
    type: z.literal("rewind_thread"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    target_message_id: z.string(),
    revert_files: z.boolean().optional(),
  }),
  z.object({
    type: z.literal("cancel_turn"),
    req_id: z.string().optional(),
    thread_id: z.string(),
  }),
  z.object({
    type: z.literal("compact_thread"),
    req_id: z.string().optional(),
    thread_id: z.string(),
  }),
  z.object({
    type: z.literal("ping"),
    ts_ms: z.number().int().nonnegative(),
  }),
]);
export type RemoteMuxClientMsg = z.infer<typeof RemoteMuxClientMsgSchema>;

export const RemoteMuxServerMsgSchema = z.discriminatedUnion("type", [
  z.object({
    type: z.literal("auth_ok"),
    device_id: z.string(),
    role: DeviceRoleSchema,
    host_name: z.string(),
  }),
  z.object({
    type: z.literal("pair_claimed"),
    pair_id: z.string(),
    poll_secret: z.string(),
    confirm_code: z.string(),
  }),
  z.object({
    type: z.literal("pair_poll_result"),
    outcome: PairPollOutcomeSchema,
  }),
  z.object({
    type: z.literal("projects"),
    req_id: z.string().optional(),
    projects: z.array(RemoteProjectSummarySchema),
  }),
  z.object({
    type: z.literal("workspaces"),
    req_id: z.string().optional(),
    recent_projects: z.array(RemoteProjectSummarySchema),
    allowed_roots: z.array(z.string()),
  }),
  z.object({
    type: z.literal("host_dir_listing"),
    req_id: z.string().optional(),
    current_path: z.string(),
    parent_path: z.string().nullish(),
    entries: z.array(RemoteBrowseDirEntrySchema),
  }),
  z.object({
    type: z.literal("workspace_entries"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    entries: z.array(RemoteWorkspaceEntrySchema),
  }),
  z.object({
    type: z.literal("host_catalog"),
    req_id: z.string().optional(),
    catalog: RemoteHostCatalogSchema,
  }),
  z.object({
    type: z.literal("threads"),
    req_id: z.string().optional(),
    threads: z.array(RemoteThreadSummarySchema),
  }),
  z.object({
    type: z.literal("thread_snapshot"),
    req_id: z.string().optional(),
    snapshot: RemoteThreadSnapshotSchema,
  }),
  z.object({
    type: z.literal("thread_created"),
    req_id: z.string().optional(),
    thread: RemoteThreadSummarySchema,
  }),
  z.object({
    type: z.literal("ack"),
    req_id: z.string().optional(),
    ok: z.boolean(),
  }),
  z.object({
    type: z.literal("notice"),
    kind: z.string(),
    message: z.string(),
    thread_id: z.string().nullish(),
  }),
  z.object({
    type: z.literal("error"),
    req_id: z.string().optional(),
    code: z.string(),
    message: z.string(),
  }),
  z.object({
    type: z.literal("pong"),
    ts_ms: z.number().int().nonnegative(),
  }),
]);
export type RemoteMuxServerMsg = z.infer<typeof RemoteMuxServerMsgSchema>;
