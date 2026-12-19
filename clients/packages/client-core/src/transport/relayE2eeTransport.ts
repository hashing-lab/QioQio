import {
  type DeviceRole,
  type RemoteMuxClientMsg,
  parseRelayHandshakeMsg,
  parseRelayV2Wire,
  parseServerMuxMsg,
} from "@qioqio/protocol";
import {
  type CryptoAdapter,
  type RtcIceServerInit,
  SOCKET_OPEN,
  type SocketHandle,
  type TimerAdapter,
  type TransportAdapter,
  type WebRtcAdapter,
  defaultTimerAdapter,
} from "../adapters/types.js";
import { E2eeChannel, deriveChannel, generateKeypair, randomPeerId } from "../crypto/e2ee.js";
import { hexToBytes, utf8Encode } from "../crypto/encoding.js";
import { computeBackoffDelayMs, normalizeWsBaseUrl } from "./backoff.js";
import { RelayRtcUpgrade } from "./relayRtcUpgrade.js";
import type { MuxTransportCallbacks, MuxTransportHandle, RelayPairCallbacks } from "./types.js";

export interface RelayDeviceTransportOptions {
  baseUrl: string;
  hostId: string;
  deviceId: string;
  deviceToken: string;
  transport: TransportAdapter;
  crypto: CryptoAdapter;
  webrtc?: WebRtcAdapter;
  timers?: TimerAdapter;
  callbacks: MuxTransportCallbacks;
  random?: () => number;
}

export interface RelayPairOptions {
  baseUrl: string;
  hostId: string;
  pairId: string;
  bootstrapSecretHex: string;
  deviceName: string;
  requestedRole: DeviceRole;
  transport: TransportAdapter;
  crypto: CryptoAdapter;
  timers?: TimerAdapter;
  callbacks: RelayPairCallbacks;
}

export class RelayE2eeTransport implements MuxTransportHandle {
  private readonly opts: RelayDeviceTransportOptions;
  private readonly timers: TimerAdapter;
  private socket: SocketHandle | null = null;
  private channel: E2eeChannel | null = null;
  private rtcUpgrade: RelayRtcUpgrade | null = null;
  private latestIceServers: RtcIceServerInit[] = [];
  private reconnectTimer: unknown = null;
  private attempt = 0;
  private closed = false;
  private revoked = false;
  private connected = false;

  constructor(opts: RelayDeviceTransportOptions) {
    this.opts = opts;
    this.timers = opts.timers ?? defaultTimerAdapter;
  }

  start(): void {
    this.closed = false;
    this.revoked = false;
    this.connectOnce();
  }

  isConnected(): boolean {
    return this.connected && this.socket !== null && this.socket.readyState === SOCKET_OPEN;
  }

  reconnectNow(): void {
    if (this.closed || this.revoked) return;
    this.clearReconnectTimer();
    this.attempt = 0;
    this.connectOnce();
  }

  close(): void {
    this.closed = true;
    this.clearReconnectTimer();
    this.tearDownSocket();
  }

  async sendMux(msg: RemoteMuxClientMsg): Promise<boolean> {
    if (!this.channel) return false;
    const envelope = await this.channel.encryptJson(msg);
    if (
      msg.type !== "rtc_offer" &&
      msg.type !== "rtc_ice_candidate" &&
      this.rtcUpgrade?.trySendEncrypted(JSON.stringify(envelope))
    ) {
      return true;
    }
    if (!this.socket || this.socket.readyState !== SOCKET_OPEN) {
      return false;
    }
    this.socket.send(JSON.stringify({ relay: "forward", payload: envelope }));
    return true;
  }

  private async sendMuxWsOnly(msg: RemoteMuxClientMsg): Promise<boolean> {
    if (!this.socket || this.socket.readyState !== SOCKET_OPEN || !this.channel) {
      return false;
    }
    const envelope = await this.channel.encryptJson(msg);
    this.socket.send(JSON.stringify({ relay: "forward", payload: envelope }));
    return true;
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      this.timers.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private tearDownSocket(): void {
    if (this.rtcUpgrade) {
      this.rtcUpgrade.close();
      this.rtcUpgrade = null;
    }
    if (this.socket) {
      this.socket.onopen = null;
      this.socket.onmessage = null;
      this.socket.onerror = null;
      this.socket.onclose = null;
      try {
        this.socket.close();
      } catch {
        // Ignore close errors during teardown.
      }
      this.socket = null;
    }
    this.channel = null;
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
      this.connectOnce();
    }, delayMs);
  }

  private connectOnce(): void {
    this.tearDownSocket();
    this.opts.callbacks.onConnecting?.();

    const wsBase = normalizeWsBaseUrl(this.opts.baseUrl);
    const peerId = randomPeerId(this.opts.crypto);
    const url = `${wsBase}/relay/v2/${encodeURIComponent(this.opts.hostId)}?role=client&peer_id=${encodeURIComponent(peerId)}`;
    const sock = this.opts.transport.connectSocket(url);
    this.socket = sock;

    let keypair = generateKeypair(this.opts.crypto);

    sock.onmessage = async (event) => {
      let rawJson: unknown;
      try {
        rawJson = JSON.parse(event.data);
      } catch {
        return;
      }
      const parsedWire = parseRelayV2Wire(rawJson);
      if (!parsedWire.ok) return;
      const wire = parsedWire.data;

      if (wire.relay === "host_online") {
        this.latestIceServers = wire.ice_servers ?? [];
        this.opts.callbacks.onHostOnline?.();
        this.opts.callbacks.onHandshaking?.();
        keypair = generateKeypair(this.opts.crypto);
        sock.send(
          JSON.stringify({
            relay: "forward",
            payload: {
              e2ee_handshake: "client_hello",
              mode: "device",
              device_id: this.opts.deviceId,
              client_pub_b64: keypair.publicB64,
            },
          })
        );
        return;
      }
      if (wire.relay === "host_offline") {
        if (this.rtcUpgrade) {
          this.rtcUpgrade.close();
          this.rtcUpgrade = null;
        }
        this.channel = null;
        this.connected = false;
        this.opts.callbacks.onHostOffline?.();
        return;
      }
      if (wire.relay === "error") {
        this.opts.callbacks.onError?.(`${wire.code}: ${wire.message}`);
        return;
      }
      if (wire.relay !== "forward") return;

      const handshake = parseRelayHandshakeMsg(wire.payload);
      if (handshake.ok) {
        const hs = handshake.data;
        if (hs.e2ee_handshake === "reject") {
          this.revoked = true;
          this.tearDownSocket();
          this.opts.callbacks.onAuthRevoked?.(hs.message || hs.code);
          return;
        }
        if (hs.e2ee_handshake === "host_hello") {
          try {
            const psk = await this.opts.crypto.sha256(utf8Encode(this.opts.deviceToken));
            this.channel = await deriveChannel(
              this.opts.crypto,
              keypair,
              hs.host_pub_b64,
              this.opts.hostId,
              "client",
              psk
            );
            this.opts.callbacks.onSasCode?.(this.channel.sasCode);
            this.connected = true;
            this.attempt = 0;
            this.opts.callbacks.onConnected?.();
            await this.sendMux({
              type: "auth_verify",
              device_token: this.opts.deviceToken,
            });
          } catch (err) {
            const msg = err instanceof Error ? err.message : String(err);
            this.opts.callbacks.onError?.(`E2EE key derivation failed: ${msg}`);
            this.tearDownSocket();
            this.scheduleReconnect(msg);
          }
        }
        return;
      }

      await this.handleEncryptedEnvelope(wire.payload);
    };

    sock.onerror = () => {
      this.opts.callbacks.onError?.("Relay socket error");
    };

    sock.onclose = (ev) => {
      if (this.rtcUpgrade) {
        this.rtcUpgrade.close();
        this.rtcUpgrade = null;
      }
      this.channel = null;
      this.connected = false;
      this.socket = null;
      if (!this.closed && !this.revoked) {
        this.scheduleReconnect(ev.reason || "socket_closed");
      }
    };
  }

  private async handleEncryptedEnvelope(payload: unknown): Promise<void> {
    if (!this.channel) return;
    try {
      const plain = await this.channel.decryptJson(payload);
      const parsedMux = parseServerMuxMsg(plain);
      if (!parsedMux.ok) return;
      if (this.rtcUpgrade && (await this.rtcUpgrade.handleSignal(parsedMux.data))) {
        return;
      }
      if (parsedMux.data.type === "auth_ok" && this.opts.webrtc && !this.rtcUpgrade) {
        this.rtcUpgrade = new RelayRtcUpgrade({
          adapter: this.opts.webrtc,
          sendSignal: (m) => this.sendMuxWsOnly(m),
          onEncryptedFrame: (env) => this.handleEncryptedEnvelope(env),
          onPathChange: (path) => this.opts.callbacks.onTransportPath?.(path),
        });
        void this.rtcUpgrade.start(this.latestIceServers);
      }
      this.opts.callbacks.onServerMsg(parsedMux.data);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      this.opts.callbacks.onError?.(`E2EE frame verification failed: ${msg}`);
      this.tearDownSocket();
      this.scheduleReconnect(msg);
    }
  }
}

export function startRelayPairingSession(opts: RelayPairOptions): () => void {
  const timers = opts.timers ?? defaultTimerAdapter;
  let bsBytes: Uint8Array;
  try {
    bsBytes = hexToBytes(opts.bootstrapSecretHex);
    if (bsBytes.length !== 32) {
      throw new Error("Bootstrap secret must be 64 hex characters");
    }
  } catch (err) {
    opts.callbacks.onError(err instanceof Error ? err.message : String(err));
    return () => {};
  }

  const wsBase = normalizeWsBaseUrl(opts.baseUrl);
  const peerId = randomPeerId(opts.crypto);
  const url = `${wsBase}/relay/v2/${encodeURIComponent(opts.hostId)}?role=client&peer_id=${encodeURIComponent(peerId)}`;
  const sock = opts.transport.connectSocket(url);

  let closed = false;
  let pollTimer: unknown = null;
  let channel: E2eeChannel | null = null;
  let pollSecret: string | null = null;
  let keypair = generateKeypair(opts.crypto);

  const cleanup = (): void => {
    closed = true;
    if (pollTimer !== null) {
      timers.clearInterval(pollTimer);
      pollTimer = null;
    }
    sock.onmessage = null;
    sock.onerror = null;
    sock.onclose = null;
    try {
      sock.close();
    } catch {
      // Ignore close errors.
    }
    channel = null;
  };

  sock.onmessage = async (event) => {
    if (closed) return;
    let rawJson: unknown;
    try {
      rawJson = JSON.parse(event.data);
    } catch {
      return;
    }
    const parsedWire = parseRelayV2Wire(rawJson);
    if (!parsedWire.ok) return;
    const wire = parsedWire.data;

    if (wire.relay === "host_offline") {
      opts.callbacks.onHostOffline?.();
      return;
    }
    if (wire.relay === "host_online") {
      opts.callbacks.onStatus?.("Negotiating E2EE pairing keys...");
      keypair = generateKeypair(opts.crypto);
      sock.send(
        JSON.stringify({
          relay: "forward",
          payload: {
            e2ee_handshake: "client_hello",
            mode: "pair",
            pair_id: opts.pairId,
            client_pub_b64: keypair.publicB64,
          },
        })
      );
      return;
    }
    if (wire.relay === "error") {
      opts.callbacks.onError(`${wire.code}: ${wire.message}`);
      return;
    }
    if (wire.relay !== "forward") return;

    const handshake = parseRelayHandshakeMsg(wire.payload);
    if (handshake.ok) {
      const hs = handshake.data;
      if (hs.e2ee_handshake === "reject") {
        cleanup();
        opts.callbacks.onError(hs.message || hs.code);
        return;
      }
      if (hs.e2ee_handshake === "host_hello") {
        try {
          channel = await deriveChannel(
            opts.crypto,
            keypair,
            hs.host_pub_b64,
            opts.hostId,
            "client",
            bsBytes
          );
          opts.callbacks.onSasCode?.(channel.sasCode);
          const claimEnv = await channel.encryptJson({
            type: "pair_claim",
            pair_id: opts.pairId,
            device_name: opts.deviceName,
            requested_role: opts.requestedRole,
          });
          sock.send(JSON.stringify({ relay: "forward", payload: claimEnv }));
        } catch (err) {
          cleanup();
          opts.callbacks.onError(err instanceof Error ? err.message : String(err));
        }
      }
      return;
    }

    if (!channel) return;
    try {
      const plain = await channel.decryptJson(wire.payload);
      const parsedMux = parseServerMuxMsg(plain);
      if (!parsedMux.ok) return;
      const msg = parsedMux.data;
      if (msg.type === "pair_claimed") {
        pollSecret = msg.poll_secret;
        opts.callbacks.onPairClaimed?.(msg.confirm_code, msg.poll_secret);
        if (pollTimer === null) {
          pollTimer = timers.setInterval(async () => {
            if (closed || !channel || !pollSecret || sock.readyState !== SOCKET_OPEN) return;
            const pollEnv = await channel.encryptJson({
              type: "pair_poll",
              pair_id: opts.pairId,
              poll_secret: pollSecret,
            });
            sock.send(JSON.stringify({ relay: "forward", payload: pollEnv }));
          }, 1200);
        }
      } else if (msg.type === "pair_poll_result") {
        const out = msg.outcome;
        if (out.status === "approved" || out.status === "rejected" || out.status === "expired") {
          cleanup();
        }
        opts.callbacks.onOutcome(out);
      } else if (msg.type === "error") {
        cleanup();
        opts.callbacks.onError(msg.message);
      }
    } catch (err) {
      cleanup();
      opts.callbacks.onError(err instanceof Error ? err.message : String(err));
    }
  };

  sock.onerror = () => {
    if (!closed) {
      opts.callbacks.onError("Failed to connect to Relay socket");
    }
  };

  return cleanup;
}
