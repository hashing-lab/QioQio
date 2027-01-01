(() => {
  "use strict";

  const E2EE_VERSION = 1;
  const ROLE_HOST = "host";
  const ROLE_CLIENT = "client";
  const textEncoder = new TextEncoder();
  const textDecoder = new TextDecoder();

  // RFC 7748 X25519 over GF(2^255 - 19): works identically across all modern browsers
  // (including Safari, Android WebViews, and Bun where WebCrypto X25519 may be absent).
  const P25519 = (1n << 255n) - 19n;
  const A24 = 121665n;
  const BASEPOINT_U = (() => {
    const b = new Uint8Array(32);
    b[0] = 9;
    return b;
  })();

  function modP(x) {
    const r = x % P25519;
    return r < 0n ? r + P25519 : r;
  }

  function modPow(base, exp) {
    let result = 1n;
    let b = modP(base);
    let e = exp;
    while (e > 0n) {
      if (e & 1n) result = (result * b) % P25519;
      b = (b * b) % P25519;
      e >>= 1n;
    }
    return result;
  }

  function decodeLittleEndian256(bytes, maskTopBit) {
    let acc = 0n;
    for (let i = 31; i >= 0; i--) {
      let b = bytes[i];
      if (maskTopBit && i === 31) b &= 0x7f;
      acc = (acc << 8n) | BigInt(b);
    }
    return acc;
  }

  function encodeLittleEndian256(val) {
    const out = new Uint8Array(32);
    let v = modP(val);
    for (let i = 0; i < 32; i++) {
      out[i] = Number(v & 0xffn);
      v >>= 8n;
    }
    return out;
  }

  function x25519ScalarMult(scalarBytes, uBytes) {
    const kBytes = new Uint8Array(scalarBytes);
    kBytes[0] &= 248;
    kBytes[31] &= 127;
    kBytes[31] |= 64;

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
      if (swap) {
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

    if (swap) {
      [x2, x3] = [x3, x2];
      [z2, z3] = [z3, z2];
    }
    return encodeLittleEndian256(modP(x2 * modPow(z2, P25519 - 2n)));
  }

  function roleDomainByte(role) {
    if (role === ROLE_HOST) return 0x01;
    if (role === ROLE_CLIENT) return 0x02;
    throw new Error(`Invalid E2EE role: ${role}`);
  }

  function peerRoleOf(role) {
    return role === ROLE_HOST ? ROLE_CLIENT : ROLE_HOST;
  }

  function writeU64Be(buf, offset, value) {
    const big = BigInt(value);
    const view = new DataView(buf.buffer, buf.byteOffset + offset, 8);
    view.setBigUint64(0, big, false);
  }

  function buildNonce(senderRole, seq) {
    const out = new Uint8Array(12);
    out[0] = E2EE_VERSION;
    out[1] = roleDomainByte(senderRole);
    writeU64Be(out, 4, seq);
    return out;
  }

  function buildAad(roomId, senderRole, seq) {
    const roomBytes = textEncoder.encode(roomId);
    const out = new Uint8Array(10 + roomBytes.length);
    out[0] = E2EE_VERSION;
    out[1] = roleDomainByte(senderRole);
    writeU64Be(out, 2, seq);
    out.set(roomBytes, 10);
    return out;
  }

  function bytesToBase64(bytes) {
    let bin = "";
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
    }
    return btoa(bin);
  }

  function base64ToBytes(b64) {
    const bin = atob(b64.trim());
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) {
      out[i] = bin.charCodeAt(i);
    }
    return out;
  }

  function hexToBytes(hex) {
    const clean = hex.trim();
    if (clean.length % 2 !== 0) {
      throw new Error("Invalid hex length");
    }
    const out = new Uint8Array(clean.length / 2);
    for (let i = 0; i < out.length; i++) {
      const byte = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
      if (Number.isNaN(byte)) {
        throw new Error("Invalid hex byte");
      }
      out[i] = byte;
    }
    return out;
  }

  function ensureWebCrypto() {
    if (!globalThis.crypto || !globalThis.crypto.subtle) {
      throw new Error(
        "WebCrypto (crypto.subtle) is unavailable. Open QioQio Companion over HTTPS or localhost."
      );
    }
    return globalThis.crypto.subtle;
  }

  async function sha256Bytes(input) {
    const subtle = ensureWebCrypto();
    const data = typeof input === "string" ? textEncoder.encode(input) : input;
    return new Uint8Array(await subtle.digest("SHA-256", data));
  }

  async function generateKeypair() {
    const privateBytes = new Uint8Array(32);
    globalThis.crypto.getRandomValues(privateBytes);
    const publicBytes = x25519ScalarMult(privateBytes, BASEPOINT_U);
    return {
      privateBytes,
      publicBytes,
      publicB64: bytesToBase64(publicBytes),
    };
  }

  const REPLAY_WINDOW_SIZE = 64n;

  class E2eeChannel {
    constructor(roomId, role, txKey, rxKey, sasCode) {
      this.roomId = roomId;
      this.role = role;
      this.txKey = txKey;
      this.rxKey = rxKey;
      this.sasCode = sasCode;
      this.txSeq = 0;
      this.rxMaxSeq = 0n;
      this.rxBitmap = 0n;
      this.sendChain = Promise.resolve();
      this.recvChain = Promise.resolve();
    }

    _checkReplay(seqNum) {
      if (typeof seqNum !== "number" || !Number.isSafeInteger(seqNum) || seqNum <= 0) {
        throw new Error(`E2EE invalid seq: ${seqNum}`);
      }
      const seq = BigInt(seqNum);
      if (this.rxMaxSeq === 0n) return seq;
      if (seq > this.rxMaxSeq) return seq;
      const diff = this.rxMaxSeq - seq;
      if (diff >= REPLAY_WINDOW_SIZE) {
        throw new Error(`E2EE replay rejected (seq=${seqNum} too old behind ${this.rxMaxSeq})`);
      }
      if ((this.rxBitmap & (1n << diff)) !== 0n) {
        throw new Error(`E2EE replay rejected (duplicate seq=${seqNum})`);
      }
      return seq;
    }

    _markReceived(seq) {
      if (this.rxMaxSeq === 0n) {
        this.rxMaxSeq = seq;
        this.rxBitmap = 1n;
        return;
      }
      if (seq > this.rxMaxSeq) {
        const shift = seq - this.rxMaxSeq;
        if (shift >= REPLAY_WINDOW_SIZE) {
          this.rxBitmap = 1n;
        } else {
          this.rxBitmap = ((this.rxBitmap << shift) | 1n) & ((1n << REPLAY_WINDOW_SIZE) - 1n);
        }
        this.rxMaxSeq = seq;
      } else {
        const diff = this.rxMaxSeq - seq;
        if (diff < REPLAY_WINDOW_SIZE) {
          this.rxBitmap |= 1n << diff;
        }
      }
    }

    encryptBytes(plaintextBytes) {
      const task = this.sendChain.then(async () => {
        const subtle = ensureWebCrypto();
        const seq = ++this.txSeq;
        const nonce = buildNonce(this.role, seq);
        const aad = buildAad(this.roomId, this.role, seq);
        const cipherBuf = await subtle.encrypt(
          { name: "AES-GCM", iv: nonce, additionalData: aad, tagLength: 128 },
          this.txKey,
          plaintextBytes
        );
        return {
          version: E2EE_VERSION,
          room_id: this.roomId,
          sender: this.role,
          seq,
          ciphertext_b64: bytesToBase64(new Uint8Array(cipherBuf)),
        };
      });
      this.sendChain = task.then(
        () => undefined,
        () => undefined
      );
      return task;
    }

    async encryptJson(obj) {
      const bytes = textEncoder.encode(JSON.stringify(obj));
      return this.encryptBytes(bytes);
    }

    decryptBytes(envelope) {
      const task = this.recvChain.then(async () => {
        const subtle = ensureWebCrypto();
        if (!envelope || envelope.version !== E2EE_VERSION) {
          throw new Error(`Unsupported E2EE version: ${envelope && envelope.version}`);
        }
        if (envelope.room_id !== this.roomId) {
          throw new Error("E2EE room_id mismatch");
        }
        if (envelope.sender !== peerRoleOf(this.role)) {
          throw new Error("E2EE sender role reflection rejected");
        }
        const seq = this._checkReplay(envelope.seq);
        const cipherBytes = base64ToBytes(envelope.ciphertext_b64);
        const nonce = buildNonce(envelope.sender, envelope.seq);
        const aad = buildAad(this.roomId, envelope.sender, envelope.seq);
        const plainBuf = await subtle.decrypt(
          { name: "AES-GCM", iv: nonce, additionalData: aad, tagLength: 128 },
          this.rxKey,
          cipherBytes
        );
        // Update sliding window only after AES-GCM authentication succeeds.
        this._markReceived(seq);
        return new Uint8Array(plainBuf);
      });
      this.recvChain = task.then(
        () => undefined,
        () => undefined
      );
      return task;
    }

    async decryptJson(envelope) {
      const bytes = await this.decryptBytes(envelope);
      return JSON.parse(textDecoder.decode(bytes));
    }
  }

  async function deriveChannel(keypair, peerPublicB64, roomId, role, pskBytes = null) {
    const subtle = ensureWebCrypto();
    if (!roomId || !roomId.trim()) {
      throw new Error("E2EE roomId must not be empty");
    }
    const peerRaw = base64ToBytes(peerPublicB64);
    if (peerRaw.length !== 32) {
      throw new Error("Peer X25519 public key must be 32 bytes");
    }
    const sharedBytes = x25519ScalarMult(keypair.privateBytes, peerRaw);
    let nonZero = 0;
    for (let i = 0; i < sharedBytes.length; i++) nonZero |= sharedBytes[i];
    if (nonZero === 0) {
      throw new Error("X25519 rejected low-order peer public key");
    }

    const roomBytes = textEncoder.encode(roomId);
    let salt;
    if (pskBytes && pskBytes.length > 0) {
      salt = new Uint8Array(roomBytes.length + 1 + pskBytes.length);
      salt.set(roomBytes, 0);
      salt[roomBytes.length] = 0x3a; // ':'
      salt.set(pskBytes, roomBytes.length + 1);
    } else {
      salt = roomBytes;
    }

    const ikmKey = await subtle.importKey("raw", sharedBytes, "HKDF", false, [
      "deriveKey",
      "deriveBits",
    ]);
    const h2cKey = await subtle.deriveKey(
      {
        name: "HKDF",
        hash: "SHA-256",
        salt,
        info: textEncoder.encode("qioqio-e2ee-v1-host-to-client"),
      },
      ikmKey,
      { name: "AES-GCM", length: 256 },
      false,
      ["encrypt", "decrypt"]
    );
    const c2hKey = await subtle.deriveKey(
      {
        name: "HKDF",
        hash: "SHA-256",
        salt,
        info: textEncoder.encode("qioqio-e2ee-v1-client-to-host"),
      },
      ikmKey,
      { name: "AES-GCM", length: 256 },
      false,
      ["encrypt", "decrypt"]
    );
    const sasBuf = new Uint8Array(
      await subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt,
          info: textEncoder.encode("qioqio-e2ee-v2-sas"),
        },
        ikmKey,
        32
      )
    );
    const sasVal =
      (((sasBuf[0] << 24) | (sasBuf[1] << 16) | (sasBuf[2] << 8) | sasBuf[3]) >>> 0) %
      1_000_000;
    const sasCode = String(sasVal).padStart(6, "0");

    const txKey = role === ROLE_HOST ? h2cKey : c2hKey;
    const rxKey = role === ROLE_HOST ? c2hKey : h2cKey;
    return new E2eeChannel(roomId, role, txKey, rxKey, sasCode);
  }

  function randomPeerId() {
    const bytes = new Uint8Array(12);
    globalThis.crypto.getRandomValues(bytes);
    let hex = "p-";
    for (const b of bytes) {
      hex += b.toString(16).padStart(2, "0");
    }
    return hex;
  }

  globalThis.QioE2ee = {
    E2EE_VERSION,
    ROLE_HOST,
    ROLE_CLIENT,
    x25519ScalarMult,
    generateKeypair,
    deriveChannel,
    E2eeChannel,
    sha256Bytes,
    hexToBytes,
    bytesToBase64,
    base64ToBytes,
    randomPeerId,
  };
})();
