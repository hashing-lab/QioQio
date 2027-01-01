import { E2EE_VERSION, E2eeEnvelopeSchema, type E2eeEnvelope, type E2eeRole } from "@qioqio/protocol";
import type { CryptoAdapter } from "../adapters/types.js";
import { base64ToBytes, bytesToBase64, bytesToHex, utf8Decode, utf8Encode } from "./encoding.js";

const P25519 = (1n << 255n) - 19n;
const A24 = 121665n;

export const X25519_BASEPOINT_U: Uint8Array = (() => {
  const b = new Uint8Array(32);
  b[0] = 9;
  return b;
})();

const INFO_HOST_TO_CLIENT = utf8Encode("qioqio-e2ee-v1-host-to-client");
const INFO_CLIENT_TO_HOST = utf8Encode("qioqio-e2ee-v1-client-to-host");
const INFO_SAS = utf8Encode("qioqio-e2ee-v2-sas");

function modP(x: bigint): bigint {
  const r = x % P25519;
  return r < 0n ? r + P25519 : r;
}

function modPow(base: bigint, exp: bigint): bigint {
  let result = 1n;
  let b = modP(base);
  let e = exp;
  while (e > 0n) {
    if ((e & 1n) !== 0n) result = (result * b) % P25519;
    b = (b * b) % P25519;
    e >>= 1n;
  }
  return result;
}

function decodeLittleEndian256(bytes: Uint8Array, maskTopBit: boolean): bigint {
  let acc = 0n;
  for (let i = 31; i >= 0; i--) {
    let b = bytes[i]!;
    if (maskTopBit && i === 31) b &= 0x7f;
    acc = (acc << 8n) | BigInt(b);
  }
  return acc;
}

function encodeLittleEndian256(val: bigint): Uint8Array {
  const out = new Uint8Array(32);
  let v = modP(val);
  for (let i = 0; i < 32; i++) {
    out[i] = Number(v & 0xffn);
    v >>= 8n;
  }
  return out;
}

export function x25519ScalarMult(scalarBytes: Uint8Array, uBytes: Uint8Array): Uint8Array {
  if (scalarBytes.length !== 32 || uBytes.length !== 32) {
    throw new Error("X25519 inputs must be 32 bytes");
  }
  const kBytes = new Uint8Array(scalarBytes);
  kBytes[0] = (kBytes[0]! & 248);
  kBytes[31] = (kBytes[31]! & 127) | 64;

  const k = decodeLittleEndian256(kBytes, false);
  const x1 = modP(decodeLittleEndian256(uBytes, true));
  let x2 = 1n;
  let z2 = 0n;
  let x3 = x1;
  let z3 = 1n;
  let swap = 0n;

  for (let t = 254; t >= 0; t--) {
    const kt = (k >> BigInt(t)) & 1n;
    swap ^= kt;
    if (swap !== 0n) {
      [x2, x3] = [x3, x2];
      [z2, z3] = [z3, z2];
    }
    swap = kt;

    const A = modP(x2 + z2);
    const AA = modP(A * A);
    const B = modP(x2 - z2);
    const BB = modP(B * B);
    const E = modP(AA - BB);
    const C = modP(x3 + z3);
    const D = modP(x3 - z3);
    const DA = modP(D * A);
    const CB = modP(C * B);
    const sum = modP(DA + CB);
    const diff = modP(DA - CB);
    x3 = modP(sum * sum);
    z3 = modP(x1 * modP(diff * diff));
    x2 = modP(AA * BB);
    z2 = modP(E * modP(AA + A24 * E));
  }

  if (swap !== 0n) {
    [x2, x3] = [x3, x2];
    [z2, z3] = [z3, z2];
  }
  return encodeLittleEndian256(modP(x2 * modPow(z2, P25519 - 2n)));
}

export function roleDomainByte(role: E2eeRole): number {
  return role === "host" ? 0x01 : 0x02;
}

export function peerRoleOf(role: E2eeRole): E2eeRole {
  return role === "host" ? "client" : "host";
}

function writeU64Be(buf: Uint8Array, offset: number, value: number): void {
  const big = BigInt(value);
  const view = new DataView(buf.buffer, buf.byteOffset + offset, 8);
  view.setBigUint64(0, big, false);
}

export function buildNonce(senderRole: E2eeRole, seq: number): Uint8Array {
  const out = new Uint8Array(12);
  out[0] = E2EE_VERSION;
  out[1] = roleDomainByte(senderRole);
  writeU64Be(out, 4, seq);
  return out;
}

export function buildAad(roomId: string, senderRole: E2eeRole, seq: number): Uint8Array {
  const roomBytes = utf8Encode(roomId);
  const out = new Uint8Array(10 + roomBytes.length);
  out[0] = E2EE_VERSION;
  out[1] = roleDomainByte(senderRole);
  writeU64Be(out, 2, seq);
  out.set(roomBytes, 10);
  return out;
}

export interface E2eeKeypair {
  readonly privateBytes: Uint8Array;
  readonly publicBytes: Uint8Array;
  readonly publicB64: string;
}

export function generateKeypair(crypto: CryptoAdapter): E2eeKeypair {
  const privateBytes = new Uint8Array(32);
  crypto.getRandomValues(privateBytes);
  const publicBytes = x25519ScalarMult(privateBytes, X25519_BASEPOINT_U);
  return {
    privateBytes,
    publicBytes,
    publicB64: bytesToBase64(publicBytes),
  };
}

export function randomPeerId(crypto: CryptoAdapter): string {
  const bytes = new Uint8Array(12);
  crypto.getRandomValues(bytes);
  return `p-${bytesToHex(bytes)}`;
}

export function formatSasCode(sasBytes: Uint8Array): string {
  if (sasBytes.length < 4) {
    throw new Error("SAS derivation must yield at least 4 bytes");
  }
  const val =
    (((sasBytes[0]! << 24) |
      (sasBytes[1]! << 16) |
      (sasBytes[2]! << 8) |
      sasBytes[3]!) >>>
      0) %
    1_000_000;
  return String(val).padStart(6, "0");
}

export class E2eeChannel {
  readonly roomId: string;
  readonly role: E2eeRole;
  readonly sasCode: string;
  private readonly crypto: CryptoAdapter;
  private readonly txKey: Uint8Array;
  private readonly rxKey: Uint8Array;
  private txSeq = 0;
  private lastRxSeq = 0;
  private rxBitmap = 0n;
  private sendChain: Promise<unknown> = Promise.resolve();
  private recvChain: Promise<unknown> = Promise.resolve();

  constructor(
    crypto: CryptoAdapter,
    roomId: string,
    role: E2eeRole,
    txKey: Uint8Array,
    rxKey: Uint8Array,
    sasCode: string
  ) {
    this.crypto = crypto;
    this.roomId = roomId;
    this.role = role;
    this.txKey = txKey;
    this.rxKey = rxKey;
    this.sasCode = sasCode;
  }

  encryptBytes(plaintext: Uint8Array): Promise<E2eeEnvelope> {
    const run = async () => {
      const seq = ++this.txSeq;
      const nonce = buildNonce(this.role, seq);
      const aad = buildAad(this.roomId, this.role, seq);
      const cipherBytes = await this.crypto.aesGcmEncrypt(this.txKey, nonce, aad, plaintext);
      return {
        version: E2EE_VERSION,
        room_id: this.roomId,
        sender: this.role,
        seq,
        ciphertext_b64: bytesToBase64(cipherBytes),
      };
    };
    const next = this.sendChain.then(run, run);
    this.sendChain = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }

  async encryptJson(obj: unknown): Promise<E2eeEnvelope> {
    return this.encryptBytes(utf8Encode(JSON.stringify(obj)));
  }

  private checkReplayWindow(seq: number): void {
    if (!Number.isSafeInteger(seq) || seq <= 0) {
      throw new Error(`E2EE invalid seq rejected (seq=${seq})`);
    }
    if (seq > this.lastRxSeq) {
      return;
    }
    const diff = this.lastRxSeq - seq;
    if (diff >= 64) {
      throw new Error(`E2EE replay rejected (seq=${seq} older than window max ${this.lastRxSeq})`);
    }
    if ((this.rxBitmap & (1n << BigInt(diff))) !== 0n) {
      throw new Error(`E2EE duplicate replay rejected (seq=${seq})`);
    }
  }

  private recordReplayWindow(seq: number): void {
    if (seq > this.lastRxSeq) {
      const shift = seq - this.lastRxSeq;
      this.rxBitmap = shift >= 64 ? 1n : ((this.rxBitmap << BigInt(shift)) | 1n);
      this.lastRxSeq = seq;
    } else {
      const diff = this.lastRxSeq - seq;
      if (diff < 64) {
        this.rxBitmap |= 1n << BigInt(diff);
      }
    }
  }

  decryptBytes(rawEnvelope: unknown): Promise<Uint8Array> {
    const run = async () => {
      const parsed = E2eeEnvelopeSchema.safeParse(rawEnvelope);
      if (!parsed.success) {
        throw new Error(`Invalid E2EE envelope: ${parsed.error.message}`);
      }
      const envelope = parsed.data;
      if (envelope.version !== E2EE_VERSION) {
        throw new Error(`Unsupported E2EE version: ${envelope.version}`);
      }
      if (envelope.room_id !== this.roomId) {
        throw new Error("E2EE room_id mismatch");
      }
      if (envelope.sender !== peerRoleOf(this.role)) {
        throw new Error("E2EE sender role reflection rejected");
      }
      this.checkReplayWindow(envelope.seq);
      const cipherBytes = base64ToBytes(envelope.ciphertext_b64);
      const nonce = buildNonce(envelope.sender, envelope.seq);
      const aad = buildAad(this.roomId, envelope.sender, envelope.seq);
      const plainBytes = await this.crypto.aesGcmDecrypt(this.rxKey, nonce, aad, cipherBytes);
      this.checkReplayWindow(envelope.seq);
      this.recordReplayWindow(envelope.seq);
      return plainBytes;
    };
    const next = this.recvChain.then(run, run);
    this.recvChain = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  }

  async decryptJson(rawEnvelope: unknown): Promise<unknown> {
    const bytes = await this.decryptBytes(rawEnvelope);
    return JSON.parse(utf8Decode(bytes));
  }
}

export async function deriveChannel(
  crypto: CryptoAdapter,
  keypair: E2eeKeypair,
  peerPublicB64: string,
  roomId: string,
  role: E2eeRole,
  pskBytes: Uint8Array | null = null
): Promise<E2eeChannel> {
  if (!roomId || !roomId.trim()) {
    throw new Error("E2EE roomId must not be empty");
  }
  const peerRaw = base64ToBytes(peerPublicB64);
  if (peerRaw.length !== 32) {
    throw new Error("Peer X25519 public key must be 32 bytes");
  }
  const sharedBytes = x25519ScalarMult(keypair.privateBytes, peerRaw);
  let nonZero = 0;
  for (let i = 0; i < sharedBytes.length; i++) {
    nonZero |= sharedBytes[i]!;
  }
  if (nonZero === 0) {
    throw new Error("X25519 rejected low-order peer public key");
  }

  const roomBytes = utf8Encode(roomId);
  let salt: Uint8Array;
  if (pskBytes && pskBytes.length > 0) {
    salt = new Uint8Array(roomBytes.length + 1 + pskBytes.length);
    salt.set(roomBytes, 0);
    salt[roomBytes.length] = 0x3a;
    salt.set(pskBytes, roomBytes.length + 1);
  } else {
    salt = roomBytes;
  }

  const [h2cKey, c2hKey, sasBytes] = await Promise.all([
    crypto.hkdfSha256(sharedBytes, salt, INFO_HOST_TO_CLIENT, 32),
    crypto.hkdfSha256(sharedBytes, salt, INFO_CLIENT_TO_HOST, 32),
    crypto.hkdfSha256(sharedBytes, salt, INFO_SAS, 4),
  ]);
  const sasCode = formatSasCode(sasBytes);
  const txKey = role === "host" ? h2cKey : c2hKey;
  const rxKey = role === "host" ? c2hKey : h2cKey;
  return new E2eeChannel(crypto, roomId, role, txKey, rxKey, sasCode);
}
