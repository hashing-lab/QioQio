import { z } from "zod";

export const TerminalAndRtcClientVariants = [
  z.object({
    type: z.literal("terminal_open"),
    req_id: z.string().optional(),
    thread_id: z.string(),
    cols: z.number().int().positive(),
    rows: z.number().int().positive(),
  }),
  z.object({
    type: z.literal("terminal_input"),
    req_id: z.string().optional(),
    terminal_id: z.string(),
    data: z.string(),
  }),
  z.object({
    type: z.literal("terminal_resize"),
    req_id: z.string().optional(),
    terminal_id: z.string(),
    cols: z.number().int().positive(),
    rows: z.number().int().positive(),
  }),
  z.object({
    type: z.literal("terminal_close"),
    req_id: z.string().optional(),
    terminal_id: z.string(),
  }),
  z.object({
    type: z.literal("rtc_offer"),
    req_id: z.string().optional(),
    sdp: z.string(),
  }),
  z.object({
    type: z.literal("rtc_ice_candidate"),
    candidate: z.string(),
    sdp_mid: z.string().nullish(),
    sdp_mline_index: z.number().int().nonnegative().nullish(),
  }),
] as const;

export const TerminalAndRtcServerVariants = [
  z.object({
    type: z.literal("terminal_opened"),
    req_id: z.string().optional(),
    terminal_id: z.string(),
    thread_id: z.string(),
    cwd: z.string(),
    shell: z.string(),
  }),
  z.object({
    type: z.literal("terminal_output"),
    terminal_id: z.string(),
    data: z.string(),
  }),
  z.object({
    type: z.literal("terminal_exited"),
    terminal_id: z.string(),
    exit_code: z.number().int().nullish(),
    reason: z.string().optional(),
  }),
  z.object({
    type: z.literal("rtc_answer"),
    req_id: z.string().optional(),
    sdp: z.string(),
  }),
  z.object({
    type: z.literal("rtc_ice_candidate"),
    candidate: z.string(),
    sdp_mid: z.string().nullish(),
    sdp_mline_index: z.number().int().nonnegative().nullish(),
  }),
] as const;
