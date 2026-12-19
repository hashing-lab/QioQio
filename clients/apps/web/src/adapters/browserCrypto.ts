import type { CryptoAdapter } from "@qioqio/client-core";

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  return copy.buffer;
}

export function createBrowserCrypto(): CryptoAdapter {
  const webCrypto = globalThis.crypto;

  return {
    getRandomValues(target: Uint8Array): Uint8Array {
      return webCrypto.getRandomValues(target);
    },

    async sha256(data: Uint8Array): Promise<Uint8Array> {
      const digest = await webCrypto.subtle.digest("SHA-256", toArrayBuffer(data));
      return new Uint8Array(digest);
    },

    async hkdfSha256(
      ikm: Uint8Array,
      salt: Uint8Array,
      info: Uint8Array,
      lengthBytes: number
    ): Promise<Uint8Array> {
      const key = await webCrypto.subtle.importKey(
        "raw",
        toArrayBuffer(ikm),
        "HKDF",
        false,
        ["deriveBits"]
      );
      const bits = await webCrypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: toArrayBuffer(salt),
          info: toArrayBuffer(info),
        },
        key,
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
      const key = await webCrypto.subtle.importKey(
        "raw",
        toArrayBuffer(keyBytes),
        { name: "AES-GCM" },
        false,
        ["encrypt"]
      );
      const cipher = await webCrypto.subtle.encrypt(
        {
          name: "AES-GCM",
          iv: toArrayBuffer(iv),
          additionalData: toArrayBuffer(aad),
        },
        key,
        toArrayBuffer(plaintext)
      );
      return new Uint8Array(cipher);
    },

    async aesGcmDecrypt(
      keyBytes: Uint8Array,
      iv: Uint8Array,
      aad: Uint8Array,
      ciphertextAndTag: Uint8Array
    ): Promise<Uint8Array> {
      const key = await webCrypto.subtle.importKey(
        "raw",
        toArrayBuffer(keyBytes),
        { name: "AES-GCM" },
        false,
        ["decrypt"]
      );
      const plain = await webCrypto.subtle.decrypt(
        {
          name: "AES-GCM",
          iv: toArrayBuffer(iv),
          additionalData: toArrayBuffer(aad),
        },
        key,
        toArrayBuffer(ciphertextAndTag)
      );
      return new Uint8Array(plain);
    },
  };
}
