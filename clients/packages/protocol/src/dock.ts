import { z } from "zod";

export const RemoteThreadFileEntrySchema = z.object({
  name: z.string(),
  rel_path: z.string(),
  is_dir: z.boolean(),
  size_bytes: z.number().int().nonnegative().optional(),
});
export type RemoteThreadFileEntry = z.infer<typeof RemoteThreadFileEntrySchema>;

export const RemoteThreadFileContentSchema = z.object({
  rel_path: z.string(),
  content: z.string(),
  truncated: z.boolean().optional(),
  size_bytes: z.number().int().nonnegative().optional(),
  language: z.string().optional(),
});
export type RemoteThreadFileContent = z.infer<typeof RemoteThreadFileContentSchema>;

export const RemoteGitCommitSummarySchema = z.object({
  hash: z.string(),
  subject: z.string(),
});
export type RemoteGitCommitSummary = z.infer<typeof RemoteGitCommitSummarySchema>;

export const RemoteThreadGitStatusSchema = z.object({
  is_git_repo: z.boolean(),
  branch: z.string().optional(),
  branches: z.array(z.string()).optional(),
  staged_paths: z.array(z.string()).optional(),
  recent_commits: z.array(RemoteGitCommitSummarySchema).optional(),
  total_added: z.number().int().nonnegative().optional(),
  total_removed: z.number().int().nonnegative().optional(),
});
export type RemoteThreadGitStatus = z.infer<typeof RemoteThreadGitStatusSchema>;

export const RemoteGitActionSchema = z.enum([
  "refresh",
  "stage_file",
  "unstage_file",
  "commit",
  "checkout_branch",
  "create_branch",
]);
export type RemoteGitAction = z.infer<typeof RemoteGitActionSchema>;

export const RemoteBlackboardEntrySchema = z.object({
  key: z.string(),
  owner: z.string().optional(),
  status: z.string().optional(),
  kind: z.string().optional(),
  preview: z.string().optional(),
});
export type RemoteBlackboardEntry = z.infer<typeof RemoteBlackboardEntrySchema>;

export const RemoteTaskItemSchema = z.object({
  id: z.string(),
  title: z.string(),
  status: z.string(),
  source: z.string().optional(),
  detail: z.string().optional(),
});
export type RemoteTaskItem = z.infer<typeof RemoteTaskItemSchema>;

export const RemoteMilestoneItemSchema = z.object({
  id: z.string(),
  title: z.string(),
  status: z.string(),
  source: z.string().optional(),
  checkpoint_git_ref: z.string().nullish(),
});
export type RemoteMilestoneItem = z.infer<typeof RemoteMilestoneItemSchema>;

export const RemoteTaskActionSchema = z.enum([
  "add_task",
  "toggle_task",
  "promote_task",
  "remove_task",
  "clear_completed_tasks",
  "add_milestone",
  "cycle_milestone",
  "remove_milestone",
]);
export type RemoteTaskAction = z.infer<typeof RemoteTaskActionSchema>;

export const RemoteSessionEventNodeSchema = z.object({
  event_id: z.string(),
  parent_id: z.string().nullish(),
  kind: z.string(),
  preview: z.string().optional(),
  is_head: z.boolean().optional(),
  depth: z.number().int().nonnegative().optional(),
});
export type RemoteSessionEventNode = z.infer<typeof RemoteSessionEventNodeSchema>;
