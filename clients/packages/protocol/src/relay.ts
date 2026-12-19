import { z } from "zod";
import { E2eeRoleSchema } from "./enums.js";

export const E2EE_VERSION = 1 as const;

export const E2eeEnvelopeSchema = z.object({
  version: z.number().int().nonnegative(),
  room_id: z.string(),
  sender: E2eeRoleSchema,
  seq: z.number().int().nonnegative(),
  ciphertext_b64: z.string(),
});
export type E2eeEnvelope = z.infer<typeof E2eeEnvelopeSchema>;

export const IceServerConfigSchema = z.object({
  urls: z.array(z.string()),
  username: z.string().nullish(),
  credential: z.string().nullish(),
});
export type IceServerConfig = z.infer<typeof IceServerConfigSchema>;

export const RelayV2WireSchema = z.discriminatedUnion("relay", [
  z.object({
    relay: z.literal("forward"),
    peer_id: z.string().optional(),
    payload: z.unknown(),
  }),
  z.object({
    relay: z.literal("kick"),
    peer_id: z.string(),
  }),
  z.object({
    relay: z.literal("peer_joined"),
    peer_id: z.string(),
    ice_servers: z.array(IceServerConfigSchema).optional(),
  }),
  z.object({
    relay: z.literal("peer_left"),
    peer_id: z.string(),
  }),
  z.object({
    relay: z.literal("host_online"),
    host_id: z.string(),
    ice_servers: z.array(IceServerConfigSchema).optional(),
  }),
  z.object({
    relay: z.literal("host_offline"),
    host_id: z.string(),
  }),
  z.object({
    relay: z.literal("error"),
    code: z.string(),
    message: z.string(),
  }),
]);
export type RelayV2Wire = z.infer<typeof RelayV2WireSchema>;

export const RelayHandshakeMsgSchema = z.discriminatedUnion("e2ee_handshake", [
  z.object({
    e2ee_handshake: z.literal("client_hello"),
    mode: z.string(),
    client_pub_b64: z.string(),
    pair_id: z.string().nullish(),
    device_id: z.string().nullish(),
  }),
  z.object({
    e2ee_handshake: z.literal("host_hello"),
    host_pub_b64: z.string(),
    mode: z.string(),
  }),
  z.object({
    e2ee_handshake: z.literal("reject"),
    code: z.string(),
    message: z.string(),
  }),
]);
export type RelayHandshakeMsg = z.infer<typeof RelayHandshakeMsgSchema>;
