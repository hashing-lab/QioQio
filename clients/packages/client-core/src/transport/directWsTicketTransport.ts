import {
  type DeviceRole,
  type PairPollOutcome,
  type RemoteMuxClientMsg,
  parsePairPollOutcome,
  parseServerMuxMsg,
} from "@qioqio/protocol";
import { z } from "zod";
import {
  SOCKET_OPEN,
  type SocketHandle,
  type TimerAdapter,
  type TransportAdapter,
  defaultTimerAdapter,
} from "../adapters/types.js";
import { encodeQueryString } from "../crypto/encoding.js";
import { computeBackoffDelayMs, normalizeHttpBaseUrl, normalizeWsBaseUrl } from "./backoff.js";
import type { MuxTransportCallbacks, MuxTransportHandle } from "./types.js";

const DirectClaimResponseSchema = z.object({
  pair_id: z.string(),
  poll_secret: z.string(),
  confirm_code: z.string(),
});

const WsTicketResponseSchema = z.object({
  ticket: z.string(),
  expires_in_secs: z.number().optional(),
  device_id: z.string().optional(),
  role: z.string().optional(),
});

export interface DirectWsTransportOptions {
  baseUrl: string;
  deviceToken: string;
  transport: TransportAdapter;
  timers?: TimerAdapter;
  callbacks: MuxTransportCallbacks;
  random?: () => number;
}

export async function claimDirectPairing(
  transport: TransportAdapter,
  baseUrl: string,
  pairId: string,
  deviceName: string,
  requestedRole: DeviceRole
): Promise<{ pairId: string; pollSecret: string; confirmCode: string }> {
  const httpBase = normalizeHttpBaseUrl(baseUrl);
  const res = await transport.fetchHttp(`${httpBase}/api/remote/pair/claim`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      pair_id: pairId,
      device_name: deviceName,
      requested_role: requestedRole,
    }),
  });
  const payload = await res.json();
  if (!res.ok) {
    const errObj = payload as { error?: string };
    throw new Error(errObj?.error || `HTTP ${res.status}`);
  }
  const parsed = DirectClaimResponseSchema.parse(payload);
  return {
    pairId: parsed.pair_id,
    pollSecret: parsed.poll_secret,
    confirmCode: parsed.confirm_code,
  };
}

export async function pollDirectPairing(
  transport: TransportAdapter,
  baseUrl: string,
  pairId: string,
  pollSecret: string
): Promise<PairPollOutcome> {
  const httpBase = normalizeHttpBaseUrl(baseUrl);
  const qs = encodeQueryString({ pair_id: pairId, poll_secret: pollSecret });
  const res = await transport.fetchHttp(`${httpBase}/api/remote/pair/poll?${qs}`, {
    method: "GET",
  });
  if (!res.ok) {
    throw new Error(`Pairing poll failed: HTTP ${res.status}`);
  }
  const raw = await res.json();
  const parsed = parsePairPollOutcome(raw);
  if (!parsed.ok) {
    throw new Error(`Invalid PairPollOutcome: ${parsed.error.message}`);
  }
  return parsed.data;
}

export class DirectWsTicketTransport implements MuxTransportHandle {
  private readonly opts: DirectWsTransportOptions;
  private readonly timers: TimerAdapter;
  private socket: SocketHandle | null = null;
  private reconnectTimer: unknown = null;
  private attempt = 0;
  private closed = false;
  private revoked = false;
  private connected = false;

  constructor(opts: DirectWsTransportOptions) {
    this.opts = opts;
    this.timers = opts.timers ?? defaultTimerAdapter;
  }

  start(): void {
    this.closed = false;
    this.revoked = false;
    void this.connectOnce();
  }

  isConnected(): boolean {
    return this.connected && this.socket !== null && this.socket.readyState === SOCKET_OPEN;
  }

  reconnectNow(): void {
    if (this.closed || this.revoked) return;
    this.clearReconnectTimer();
    this.attempt = 0;
    void this.connectOnce();
  }

  close(): void {
    this.closed = true;
    this.clearReconnectTimer();
    this.tearDownSocket();
  }

  async sendMux(msg: RemoteMuxClientMsg): Promise<boolean> {
    if (!this.socket || this.socket.readyState !== SOCKET_OPEN) {
      return false;
    }
    this.socket.send(JSON.stringify(msg));
    return true;
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      this.timers.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private tearDownSocket(): void {
    if (this.socket) {
      this.socket.onopen = null;
      this.socket.onmessage = null;
      this.socket.onerror = null;
      this.socket.onclose = null;
      try {
        this.socket.close();
      } catch {
        // Ignore close errors.
      }
      this.socket = null;
    }
    this.connected = false;
  }

  private scheduleReconnect(reason: string): void {
    if (this.closed || this.revoked || this.reconnectTimer !== null) {
      return;
    }
    const delayMs = computeBackoffDelayMs(this.attempt, { random: this.opts.random });
    this.attempt += 1;
    this.opts.callbacks.onReconnecting?.(this.attempt, delayMs, reason);
    this.reconnectTimer = this.timers.setTimeout(() => {
      this.reconnectTimer = null;
      void this.connectOnce();
    }, delayMs);
  }

  private async connectOnce(): Promise<void> {
    this.tearDownSocket();
    this.opts.callbacks.onConnecting?.();

    const httpBase = normalizeHttpBaseUrl(this.opts.baseUrl);
    const wsBase = normalizeWsBaseUrl(this.opts.baseUrl);

    try {
      const res = await this.opts.transport.fetchHttp(`${httpBase}/api/remote/ws-ticket`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${this.opts.deviceToken}`,
        },
      });
      if (this.closed) return;
      if (res.status === 401) {
        this.revoked = true;
        this.opts.callbacks.onAuthRevoked?.("Device token is invalid or revoked");
        return;
      }
      if (!res.ok) {
        throw new Error(`HTTP ${res.status}`);
      }
      const ticketJson = WsTicketResponseSchema.parse(await res.json());
      if (this.closed) return;

      const wsUrl = `${wsBase}/api/remote/v2/ws?ticket=${encodeURIComponent(ticketJson.ticket)}`;
      const sock = this.opts.transport.connectSocket(wsUrl);
      this.socket = sock;

      sock.onopen = () => {
        this.connected = true;
        this.attempt = 0;
        this.opts.callbacks.onConnected?.();
      };

      sock.onmessage = (ev) => {
        let rawJson: unknown;
        try {
          rawJson = JSON.parse(ev.data);
        } catch {
          return;
        }
        const parsed = parseServerMuxMsg(rawJson);
        if (parsed.ok) {
          this.opts.callbacks.onServerMsg(parsed.data);
        }
      };

      sock.onerror = () => {
        this.opts.callbacks.onError?.("Direct socket error");
      };

      sock.onclose = (ev) => {
        this.connected = false;
        this.socket = null;
        if (!this.closed && !this.revoked) {
          this.scheduleReconnect(ev.reason || "socket_closed");
        }
      };
    } catch (err) {
      if (this.closed || this.revoked) return;
      const msg = err instanceof Error ? err.message : String(err);
      this.opts.callbacks.onError?.(`Direct connection failed: ${msg}`);
      this.scheduleReconnect(msg);
    }
  }
}
