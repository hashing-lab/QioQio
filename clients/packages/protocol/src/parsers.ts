import { z } from "zod";
import { PairPollOutcomeSchema } from "./enums.js";
import { RemoteMuxClientMsgSchema, RemoteMuxServerMsgSchema } from "./mux.js";
import { E2eeEnvelopeSchema, RelayHandshakeMsgSchema, RelayV2WireSchema } from "./relay.js";
import {
  RemoteBridgeEventSchema,
  RemoteDiffFileSchema,
  RemoteThreadSnapshotSchema,
  RemoteThreadSummarySchema,
  RemoteTimelineItemSchema,
} from "./thread.js";
import {
  HostDirListingSchema,
  RemoteBrowseDirEntrySchema,
  RemoteCreateThreadRequestSchema,
  RemoteHostCatalogSchema,
  RemoteProjectSummarySchema,
  RemoteWorkspaceEntrySchema,
} from "./workspace.js";

export type ParseResult<T> =
  | { ok: true; data: T }
  | { ok: false; error: z.ZodError };

function safeParseWith<T>(schema: z.ZodType<T>, input: unknown): ParseResult<T> {
  const result = schema.safeParse(input);
  if (result.success) {
    return { ok: true, data: result.data };
  }
  return { ok: false, error: result.error };
}

export function parseClientMuxMsg(input: unknown): ParseResult<z.infer<typeof RemoteMuxClientMsgSchema>> {
  return safeParseWith(RemoteMuxClientMsgSchema, input);
}

export function parseServerMuxMsg(input: unknown): ParseResult<z.infer<typeof RemoteMuxServerMsgSchema>> {
  return safeParseWith(RemoteMuxServerMsgSchema, input);
}

export function parseRelayV2Wire(input: unknown): ParseResult<z.infer<typeof RelayV2WireSchema>> {
  return safeParseWith(RelayV2WireSchema, input);
}

export function parseRelayHandshakeMsg(input: unknown): ParseResult<z.infer<typeof RelayHandshakeMsgSchema>> {
  return safeParseWith(RelayHandshakeMsgSchema, input);
}

export function parseE2eeEnvelope(input: unknown): ParseResult<z.infer<typeof E2eeEnvelopeSchema>> {
  return safeParseWith(E2eeEnvelopeSchema, input);
}

export function parsePairPollOutcome(input: unknown): ParseResult<z.infer<typeof PairPollOutcomeSchema>> {
  return safeParseWith(PairPollOutcomeSchema, input);
}

export function isE2eeEnvelope(input: unknown): input is z.infer<typeof E2eeEnvelopeSchema> {
  return E2eeEnvelopeSchema.safeParse(input).success;
}

export function isRelayHandshakeMsg(input: unknown): input is z.infer<typeof RelayHandshakeMsgSchema> {
  return RelayHandshakeMsgSchema.safeParse(input).success;
}

export const GOLDEN_SCHEMA_REGISTRY: Record<string, z.ZodTypeAny> = {
  RemoteMuxClientMsg: RemoteMuxClientMsgSchema,
  RemoteMuxServerMsg: RemoteMuxServerMsgSchema,
  RemoteTimelineItem: RemoteTimelineItemSchema,
  RemoteThreadSummary: RemoteThreadSummarySchema,
  RemoteThreadSnapshot: RemoteThreadSnapshotSchema,
  RemoteDiffFile: RemoteDiffFileSchema,
  RemoteHostCatalog: RemoteHostCatalogSchema,
  RemoteWorkspaceEntry: RemoteWorkspaceEntrySchema,
  RemoteBrowseDirEntry: RemoteBrowseDirEntrySchema,
  HostDirListing: HostDirListingSchema,
  RemoteProjectSummary: RemoteProjectSummarySchema,
  RemoteCreateThreadRequest: RemoteCreateThreadRequestSchema,
  RemoteBridgeEvent: RemoteBridgeEventSchema,
  PairPollOutcome: PairPollOutcomeSchema,
  RelayV2Wire: RelayV2WireSchema,
  RelayHandshakeMsg: RelayHandshakeMsgSchema,
  E2eeEnvelope: E2eeEnvelopeSchema,
};

export function validateGoldenFrame(schemaName: string, payload: unknown): ParseResult<unknown> {
  const schema = GOLDEN_SCHEMA_REGISTRY[schemaName];
  if (!schema) {
    throw new Error(`Unknown golden frame schema: ${schemaName}`);
  }
  return safeParseWith(schema, payload);
}
