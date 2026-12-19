import { z } from "zod";

export const DeviceRoleSchema = z.enum(["viewer", "operator", "admin"]);
export type DeviceRole = z.infer<typeof DeviceRoleSchema>;

export const PairChallengeStatusSchema = z.enum([
  "waiting_for_claim",
  "pending_approval",
  "approved",
  "rejected",
  "expired",
]);
export type PairChallengeStatus = z.infer<typeof PairChallengeStatusSchema>;

export const RemoteApprovalDecisionSchema = z.enum([
  "allow_once",
  "allow_session",
  "deny",
]);
export type RemoteApprovalDecision = z.infer<typeof RemoteApprovalDecisionSchema>;

export const RemoteQueueActionSchema = z.enum(["remove", "send_now", "clear"]);
export type RemoteQueueAction = z.infer<typeof RemoteQueueActionSchema>;

export const RemoteSearchKindSchema = z.enum(["file", "skill", "all"]);
export type RemoteSearchKind = z.infer<typeof RemoteSearchKindSchema>;

export const RemoteWorkspaceEntryKindSchema = z.enum(["file", "skill"]);
export type RemoteWorkspaceEntryKind = z.infer<typeof RemoteWorkspaceEntryKindSchema>;

export const E2eeRoleSchema = z.enum(["host", "client"]);
export type E2eeRole = z.infer<typeof E2eeRoleSchema>;

export const PairChallengeViewSchema = z.object({
  pair_id: z.string(),
  confirm_code: z.string(),
  status: PairChallengeStatusSchema,
  device_name: z.string().nullish(),
  requested_role: DeviceRoleSchema,
  created_at_ms: z.number().int().nonnegative(),
  expires_at_ms: z.number().int().nonnegative(),
});
export type PairChallengeView = z.infer<typeof PairChallengeViewSchema>;

export const PairedDeviceViewSchema = z.object({
  device_id: z.string(),
  name: z.string(),
  role: DeviceRoleSchema,
  created_at_ms: z.number().int().nonnegative(),
  last_seen_ms: z.number().int().nonnegative(),
  revoked: z.boolean(),
});
export type PairedDeviceView = z.infer<typeof PairedDeviceViewSchema>;

export const PairPollOutcomeSchema = z.discriminatedUnion("status", [
  z.object({
    status: z.literal("pending"),
    confirm_code: z.string(),
    expires_at_ms: z.number().int().nonnegative(),
  }),
  z.object({
    status: z.literal("approved"),
    device_id: z.string(),
    device_token: z.string(),
    role: DeviceRoleSchema,
  }),
  z.object({
    status: z.literal("rejected"),
  }),
  z.object({
    status: z.literal("expired"),
  }),
  z.object({
    status: z.literal("not_found"),
  }),
]);
export type PairPollOutcome = z.infer<typeof PairPollOutcomeSchema>;
