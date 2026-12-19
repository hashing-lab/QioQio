export interface SocketMessageEvent {
  readonly data: string;
}

export interface SocketCloseEvent {
  readonly code?: number;
  readonly reason?: string;
}

export interface SocketHandle {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  onmessage: ((event: SocketMessageEvent) => void) | null;
  onerror: ((event: unknown) => void) | null;
  onclose: ((event: SocketCloseEvent) => void) | null;
}

export const SOCKET_CONNECTING = 0;
export const SOCKET_OPEN = 1;
export const SOCKET_CLOSING = 2;
export const SOCKET_CLOSED = 3;

export interface HttpRequestInit {
  method?: string;
  headers?: Record<string, string>;
  body?: string;
}

export interface HttpResponse {
  readonly status: number;
  readonly ok: boolean;
  json(): Promise<unknown>;
  text(): Promise<string>;
}

export interface TransportAdapter {
  connectSocket(url: string): SocketHandle;
  fetchHttp(url: string, init?: HttpRequestInit): Promise<HttpResponse>;
}

export interface RtcIceServerInit {
  urls: string[];
  username?: string | null;
  credential?: string | null;
}

export interface RtcCandidatePayload {
  candidate: string;
  sdp_mid?: string | null;
  sdp_mline_index?: number | null;
}

export type RtcTransportPath = "p2p_stun" | "turn_relay";

export interface WebRtcPeerCallbacks {
  onIceCandidate(cand: RtcCandidatePayload): void;
  onOpen(path: RtcTransportPath): void;
  onMessage(data: string): void;
  onClose(): void;
}

export interface WebRtcPeerHandle {
  createOffer(): Promise<string>;
  applyAnswer(sdp: string): Promise<void>;
  addIceCandidate(cand: RtcCandidatePayload): Promise<void>;
  isOpen(): boolean;
  send(data: string): boolean;
  close(): void;
}

export interface WebRtcAdapter {
  createPeer(iceServers: RtcIceServerInit[], callbacks: WebRtcPeerCallbacks): WebRtcPeerHandle;
}

export interface CryptoAdapter {
  getRandomValues(target: Uint8Array): Uint8Array;
  sha256(data: Uint8Array): Promise<Uint8Array>;
  hkdfSha256(
    ikm: Uint8Array,
    salt: Uint8Array,
    info: Uint8Array,
    lengthBytes: number
  ): Promise<Uint8Array>;
  aesGcmEncrypt(
    keyBytes: Uint8Array,
    iv: Uint8Array,
    aad: Uint8Array,
    plaintext: Uint8Array
  ): Promise<Uint8Array>;
  aesGcmDecrypt(
    keyBytes: Uint8Array,
    iv: Uint8Array,
    aad: Uint8Array,
    ciphertextAndTag: Uint8Array
  ): Promise<Uint8Array>;
}

export interface StorageAdapter {
  getItem(key: string): string | null | Promise<string | null>;
  setItem(key: string, value: string): void | Promise<void>;
  removeItem(key: string): void | Promise<void>;
}

export interface NotificationMeta {
  threadId?: string;
  kind?: string;
}

export interface NotificationAdapter {
  notify(title: string, body: string, meta?: NotificationMeta): void | Promise<void>;
}

export interface TimerAdapter {
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(id: unknown): void;
  setInterval(fn: () => void, ms: number): unknown;
  clearInterval(id: unknown): void;
}

interface GlobalTimerFns {
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(id: unknown): void;
  setInterval(fn: () => void, ms: number): unknown;
  clearInterval(id: unknown): void;
}

export const defaultTimerAdapter: TimerAdapter = {
  setTimeout(fn: () => void, ms: number): unknown {
    return (globalThis as unknown as GlobalTimerFns).setTimeout(fn, ms);
  },
  clearTimeout(id: unknown): void {
    (globalThis as unknown as GlobalTimerFns).clearTimeout(id);
  },
  setInterval(fn: () => void, ms: number): unknown {
    return (globalThis as unknown as GlobalTimerFns).setInterval(fn, ms);
  },
  clearInterval(id: unknown): void {
    (globalThis as unknown as GlobalTimerFns).clearInterval(id);
  },
};

export const noopNotificationAdapter: NotificationAdapter = {
  notify(): void {
    // Intentionally empty default.
  },
};

export class MemoryStorageAdapter implements StorageAdapter {
  private readonly map = new Map<string, string>();

  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }

  removeItem(key: string): void {
    this.map.delete(key);
  }
}
