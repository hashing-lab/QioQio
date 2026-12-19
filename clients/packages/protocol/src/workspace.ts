import { z } from "zod";
import { RemoteWorkspaceEntryKindSchema } from "./enums.js";

export const RemoteProjectSummarySchema = z.object({
  id: z.string(),
  name: z.string(),
  root_path: z.string(),
  default_branch: z.string(),
  is_remote: z.boolean().optional(),
});
export type RemoteProjectSummary = z.infer<typeof RemoteProjectSummarySchema>;

export const RemoteWorkspaceEntrySchema = z.object({
  kind: RemoteWorkspaceEntryKindSchema,
  name: z.string(),
  description: z.string().optional(),
  source: z.string().optional(),
});
export type RemoteWorkspaceEntry = z.infer<typeof RemoteWorkspaceEntrySchema>;

export const RemoteBrowseDirEntrySchema = z.object({
  name: z.string(),
  path: z.string(),
  is_dir: z.boolean(),
  is_git_repo: z.boolean().optional(),
});
export type RemoteBrowseDirEntry = z.infer<typeof RemoteBrowseDirEntrySchema>;

export const HostDirListingSchema = z.object({
  current_path: z.string(),
  parent_path: z.string().nullish(),
  entries: z.array(RemoteBrowseDirEntrySchema),
});
export type HostDirListing = z.infer<typeof HostDirListingSchema>;

export const RemoteModelOptionSchema = z.object({
  id: z.string(),
  label: z.string(),
  provider: z.string().optional(),
  agent_backend: z.string().nullish(),
});
export type RemoteModelOption = z.infer<typeof RemoteModelOptionSchema>;

export const RemoteAgentOptionSchema = z.object({
  id: z.string(),
  label: z.string(),
  available: z.boolean(),
});
export type RemoteAgentOption = z.infer<typeof RemoteAgentOptionSchema>;

export const RemoteScenarioOptionSchema = z.object({
  id: z.string(),
  label: z.string(),
  description: z.string().optional(),
});
export type RemoteScenarioOption = z.infer<typeof RemoteScenarioOptionSchema>;

export const RemoteHostCatalogSchema = z.object({
  models: z.array(RemoteModelOptionSchema),
  agents: z.array(RemoteAgentOptionSchema),
  scenarios: z.array(RemoteScenarioOptionSchema),
  work_modes: z.array(z.string()),
  default_scenario: z.string().optional(),
  reasoning_efforts: z.array(z.string()).optional(),
  desktop_theme: z.string().optional(),
  desktop_locale: z.string().optional(),
  desktop_font_size_ui: z.number().int().nonnegative().optional(),
  desktop_density: z.string().optional(),
});
export type RemoteHostCatalog = z.infer<typeof RemoteHostCatalogSchema>;

export const RemoteCreateThreadRequestSchema = z.object({
  project_id: z.string().nullish(),
  title: z.string().nullish(),
  initial_prompt: z.string().nullish(),
  scenario: z.string().nullish(),
  work_mode: z.string().nullish(),
  model_id: z.string().nullish(),
  agent_backend: z.string().nullish(),
  use_git_worktree: z.boolean().optional(),
  workdir_override: z.string().nullish(),
});
export type RemoteCreateThreadRequest = z.infer<typeof RemoteCreateThreadRequestSchema>;
