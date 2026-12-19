import { z } from "zod";
import { PairChallengeViewSchema, PairedDeviceViewSchema } from "./enums.js";
import { RemoteAgentOptionSchema } from "./workspace.js";

export const RemoteScheduleItemSchema = z.object({
  id: z.string(),
  title: z.string(),
  prompt: z.string(),
  trigger_kind: z.string(),
  trigger_expr: z.string(),
  project_id: z.string().optional(),
  thread_id: z.string().nullish(),
  work_mode: z.string().optional(),
  enabled: z.boolean().optional(),
  last_status: z.string().optional(),
  last_error: z.string().nullish(),
  run_count: z.number().int().nonnegative().optional(),
  max_runs: z.number().int().nonnegative().nullish(),
  next_run_at_ms: z.number().int().nullish(),
  last_run_at_ms: z.number().int().nullish(),
});
export type RemoteScheduleItem = z.infer<typeof RemoteScheduleItemSchema>;

export const RemoteScheduleRunItemSchema = z.object({
  run_id: z.string(),
  schedule_id: z.string(),
  schedule_title: z.string().optional(),
  status: z.string(),
  started_at_ms: z.number().int().optional(),
  finished_at_ms: z.number().int().nullish(),
  summary: z.string().optional(),
  error: z.string().nullish(),
});
export type RemoteScheduleRunItem = z.infer<typeof RemoteScheduleRunItemSchema>;

export const RemoteUpsertScheduleRequestSchema = z.object({
  id: z.string().nullish(),
  title: z.string(),
  prompt: z.string(),
  trigger_kind: z.string(),
  trigger_expr: z.string(),
  project_id: z.string().nullish(),
  thread_id: z.string().nullish(),
  work_mode: z.string().nullish(),
  enabled: z.boolean().optional(),
  max_runs: z.number().int().nonnegative().nullish(),
});
export type RemoteUpsertScheduleRequest = z.infer<typeof RemoteUpsertScheduleRequestSchema>;

export const RemoteScheduleActionSchema = z.enum(["toggle_enabled", "run_now", "delete"]);
export type RemoteScheduleAction = z.infer<typeof RemoteScheduleActionSchema>;

export const RemoteProviderSummarySchema = z.object({
  id: z.string(),
  name: z.string(),
  protocol: z.string().optional(),
  base_url: z.string().optional(),
  enabled: z.boolean().optional(),
  key_stored: z.boolean().optional(),
  health: z.string().optional(),
  model_count: z.number().int().nonnegative().optional(),
});
export type RemoteProviderSummary = z.infer<typeof RemoteProviderSummarySchema>;

export const RemoteSkillSummarySchema = z.object({
  name: z.string(),
  description: z.string().optional(),
  source: z.string().optional(),
});
export type RemoteSkillSummary = z.infer<typeof RemoteSkillSummarySchema>;

export const RemoteModuleSummarySchema = z.object({
  id: z.string(),
  label: z.string(),
  description: z.string().optional(),
  enabled: z.boolean().optional(),
  overridden: z.boolean().optional(),
});
export type RemoteModuleSummary = z.infer<typeof RemoteModuleSummarySchema>;

export const RemoteEnvCheckItemSchema = z.object({
  id: z.string(),
  category: z.string(),
  title: z.string(),
  severity: z.string(),
  detail: z.string().optional(),
});
export type RemoteEnvCheckItem = z.infer<typeof RemoteEnvCheckItemSchema>;

export const RemoteSettingsOverviewSchema = z.object({
  providers: z.array(RemoteProviderSummarySchema).optional(),
  agents: z.array(RemoteAgentOptionSchema).optional(),
  skills: z.array(RemoteSkillSummarySchema).optional(),
  modules: z.array(RemoteModuleSummarySchema).optional(),
  env_checked_at: z.string().optional(),
  env_checks: z.array(RemoteEnvCheckItemSchema).optional(),
  paired_devices: z.array(PairedDeviceViewSchema).optional(),
  pending_pairings: z.array(PairChallengeViewSchema).optional(),
});
export type RemoteSettingsOverview = z.infer<typeof RemoteSettingsOverviewSchema>;

export const RemoteDeviceAdminActionSchema = z.enum([
  "approve_pairing",
  "reject_pairing",
  "revoke_device",
]);
export type RemoteDeviceAdminAction = z.infer<typeof RemoteDeviceAdminActionSchema>;
