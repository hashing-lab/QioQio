import { describe, expect, it } from "vitest";
import {
  X25519_BASEPOINT_U,
  deriveChannel,
  generateKeypair,
  randomPeerId,
  x25519ScalarMult,
} from "../crypto/e2ee.js";
import {
  base64ToBytes,
  bytesToBase64,
  bytesToHex,
  hexToBytes,
  utf8Decode,
  utf8Encode,
} from "../crypto/encoding.js";
import { createRuntimeCryptoAdapter } from "./testHelpers.js";

describe("RFC 7748 X25519 & E2EE channel", () => {
  it("matches official RFC 7748 Section 5.2 & 6.1 X25519 test vectors", () => {
    // RFC 7748 §6.1 Alice/Bob key exchange test vector
    const alicePriv = hexToBytes(
      "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"
    );
    const aliceExpectedPub =
      "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
    const bobPriv = hexToBytes(
      "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb"
    );
    const bobExpectedPub =
      "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
    const expectedShared =
      "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

    const alicePub = x25519ScalarMult(alicePriv, X25519_BASEPOINT_U);
    const bobPub = x25519ScalarMult(bobPriv, X25519_BASEPOINT_U);
    expect(bytesToHex(alicePub)).toBe(aliceExpectedPub);
    expect(bytesToHex(bobPub)).toBe(bobExpectedPub);

    const sharedA = x25519ScalarMult(alicePriv, bobPub);
    const sharedB = x25519ScalarMult(bobPriv, alicePub);
    expect(bytesToHex(sharedA)).toBe(expectedShared);
    expect(bytesToHex(sharedB)).toBe(expectedShared);
  });

  it("performs bidirectional AES-256-GCM roundtrip with identical 6-digit SAS and rejects tamper/replay/reflection", async () => {
    const crypto = createRuntimeCryptoAdapter();
    const hostKp = generateKeypair(crypto);
    const clientKp = generateKeypair(crypto);
    const psk = await crypto.sha256(utf8Encode("device-secret-token-123"));

    const hostCh = await deriveChannel(crypto, hostKp, clientKp.publicB64, "host-room-1", "host", psk);
    const clientCh = await deriveChannel(
      crypto,
      clientKp,
      hostKp.publicB64,
      "host-room-1",
      "client",
      psk
    );

    expect(hostCh.sasCode).toMatch(/^\d{6}$/);
    expect(clientCh.sasCode).toBe(hostCh.sasCode);

    const env1 = await hostCh.encryptJson({ type: "auth_ok", role: "admin" });
    expect(env1.seq).toBe(1);
    expect(env1.sender).toBe("host");
    expect(env1.ciphertext_b64).not.toContain("auth_ok");
    await expect(clientCh.decryptJson(env1)).resolves.toEqual({ type: "auth_ok", role: "admin" });

    // Replay must fail
    await expect(clientCh.decryptJson(env1)).rejects.toThrow(/replay/i);

    // Role reflection must fail
    await expect(hostCh.decryptJson(env1)).rejects.toThrow(/reflection/i);

    // Room mismatch must fail
    await expect(
      clientCh.decryptJson({ ...env1, room_id: "other-room", seq: 2 })
    ).rejects.toThrow(/room_id/i);

    // Tampered ciphertext must fail AES-GCM auth tag
    const env2 = await clientCh.encryptJson({ type: "send_prompt", prompt: "hello" });
    const raw = base64ToBytes(env2.ciphertext_b64);
    raw[0] = raw[0]! ^ 0xff;
    await expect(
      hostCh.decryptJson({ ...env2, ciphertext_b64: bytesToBase64(raw) })
    ).rejects.toThrow();

    // Low-order all-zero public key must be rejected
    const zeroPub = bytesToBase64(new Uint8Array(32));
    await expect(
      deriveChannel(crypto, clientKp, zeroPub, "host-room-1", "client", psk)
    ).rejects.toThrow(/low-order/i);
  });

  it("handles UTF-8, Base64, Hex, and peerId encoding accurately", () => {
    const crypto = createRuntimeCryptoAdapter();
    const samples = ["hello", "中文测试 🚀", "line1\nline2\t\0"];
    for (const s of samples) {
      const encoded = utf8Encode(s);
      expect(utf8Decode(encoded)).toBe(s);
      expect(utf8Decode(base64ToBytes(bytesToBase64(encoded)))).toBe(s);
      expect(bytesToHex(hexToBytes(bytesToHex(encoded)))).toBe(bytesToHex(encoded));
    }
    expect(randomPeerId(crypto)).toMatch(/^p-[0-9a-f]{24}$/);
  });
});
