import type {
  CryptoAdapter,
  HttpRequestInit,
  HttpResponse,
  NotificationAdapter,
  NotificationMeta,
  SocketCloseEvent,
  SocketHandle,
  SocketMessageEvent,
  TransportAdapter,
} from "../adapters/types.js";
import { SOCKET_CLOSED, SOCKET_OPEN } from "../adapters/types.js";

interface MinimalWebCrypto {
  getRandomValues(arr: Uint8Array): Uint8Array;
  subtle: {
    digest(alg: string, data: Uint8Array): Promise<ArrayBuffer>;
    importKey(
      format: string,
      keyData: Uint8Array,
      algorithm: string | { name: string },
      extractable: boolean,
      keyUsages: string[]
    ): Promise<unknown>;
    deriveBits(
      algorithm: {
        name: string;
        hash: string;
        salt: Uint8Array;
        info: Uint8Array;
      },
      baseKey: unknown,
      lengthBits: number
    ): Promise<ArrayBuffer>;
    encrypt(
      algorithm: {
        name: string;
        iv: Uint8Array;
        additionalData: Uint8Array;
        tagLength: number;
      },
      key: unknown,
      data: Uint8Array
    ): Promise<ArrayBuffer>;
    decrypt(
      algorithm: {
        name: string;
        iv: Uint8Array;
        additionalData: Uint8Array;
        tagLength: number;
      },
      key: unknown,
      data: Uint8Array
    ): Promise<ArrayBuffer>;
  };
}

export function createRuntimeCryptoAdapter(): CryptoAdapter {
  const webCrypto = (globalThis as unknown as { crypto: MinimalWebCrypto }).crypto;
  const subtle = webCrypto.subtle;

  return {
    getRandomValues(target: Uint8Array): Uint8Array {
      return webCrypto.getRandomValues(target);
    },
    async sha256(data: Uint8Array): Promise<Uint8Array> {
      return new Uint8Array(await subtle.digest("SHA-256", data));
    },
    async hkdfSha256(
      ikm: Uint8Array,
      salt: Uint8Array,
      info: Uint8Array,
      lengthBytes: number
    ): Promise<Uint8Array> {
      const baseKey = await subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
      const bits = await subtle.deriveBits(
        { name: "HKDF", hash: "SHA-256", salt, info },
        baseKey,
        lengthBytes * 8
      );
      return new Uint8Array(bits);
    },
    async aesGcmEncrypt(
      keyBytes: Uint8Array,
      iv: Uint8Array,
      aad: Uint8Array,
      plaintext: Uint8Array
    ): Promise<Uint8Array> {
      const key = await subtle.importKey("raw", keyBytes, { name: "AES-GCM" }, false, ["encrypt"]);
      const buf = await subtle.encrypt(
        { name: "AES-GCM", iv, additionalData: aad, tagLength: 128 },
        key,
        plaintext
      );
      return new Uint8Array(buf);
    },
    async aesGcmDecrypt(
      keyBytes: Uint8Array,
      iv: Uint8Array,
      aad: Uint8Array,
      ciphertextAndTag: Uint8Array
    ): Promise<Uint8Array> {
      const key = await subtle.importKey("raw", keyBytes, { name: "AES-GCM" }, false, ["decrypt"]);
      const buf = await subtle.decrypt(
        { name: "AES-GCM", iv, additionalData: aad, tagLength: 128 },
        key,
        ciphertextAndTag
      );
      return new Uint8Array(buf);
    },
  };
}

export class FakeSocket implements SocketHandle {
  readyState = SOCKET_OPEN;
  sent: string[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: SocketMessageEvent) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onclose: ((event: SocketCloseEvent) => void) | null = null;
  private readonly onClientSend: (data: string, sock: FakeSocket) => void;

  constructor(
    readonly url: string,
    onClientSend: (data: string, sock: FakeSocket) => void
  ) {
    this.onClientSend = onClientSend;
  }

  send(data: string): void {
    this.sent.push(data);
    this.onClientSend(data, this);
  }

  emitOpen(): void {
    this.readyState = SOCKET_OPEN;
    this.onopen?.();
  }

  emitServerMessage(obj: unknown): void {
    this.onmessage?.({ data: typeof obj === "string" ? obj : JSON.stringify(obj) });
  }

  close(code = 1000, reason = "closed"): void {
    if (this.readyState === SOCKET_CLOSED) return;
    this.readyState = SOCKET_CLOSED;
    this.onclose?.({ code, reason });
  }
}

export class FakeTransportAdapter implements TransportAdapter {
  sockets: FakeSocket[] = [];
  httpCalls: Array<{ url: string; init?: HttpRequestInit }> = [];
  onSocketConnect?: (sock: FakeSocket) => void;
  onSocketSend?: (data: string, sock: FakeSocket) => void;
  httpHandler?: (url: string, init?: HttpRequestInit) => Promise<HttpResponse>;

  connectSocket(url: string): SocketHandle {
    const sock = new FakeSocket(url, (data, s) => {
      this.onSocketSend?.(data, s);
    });
    this.sockets.push(sock);
    this.onSocketConnect?.(sock);
    return sock;
  }

  async fetchHttp(url: string, init?: HttpRequestInit): Promise<HttpResponse> {
    this.httpCalls.push({ url, init });
    if (!this.httpHandler) {
      throw new Error(`No HTTP handler configured for ${url}`);
    }
    return this.httpHandler(url, init);
  }
}

export class RecordingNotificationAdapter implements NotificationAdapter {
  events: Array<{ title: string; body: string; meta?: NotificationMeta }> = [];

  notify(title: string, body: string, meta?: NotificationMeta): void {
    this.events.push({ title, body, meta });
  }
}

export function jsonResponse(status: number, body: unknown): HttpResponse {
  const textBody = JSON.stringify(body);
  return {
    status,
    ok: status >= 200 && status < 300,
    async json(): Promise<unknown> {
      return body;
    },
    async text(): Promise<string> {
      return textBody;
    },
  };
}
