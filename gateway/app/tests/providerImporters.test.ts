import { describe, expect, test } from "bun:test";
import {
  candidateToProviderPayload,
  maskApiKey,
  parseProviderImportText,
} from "../src/core/providerImporters";

describe("providerImporters", () => {
  test("parses CPA JSON without leaking raw keys in masked field", () => {
    const raw = JSON.stringify({
      "openai-compatibility": [
        {
          name: "CPA Pool",
          "base-url": "https://api.cpa.example/v1",
          "api-key-entries": [{ "api-key": "sk-secret-1234567890abcd" }],
        },
      ],
    });
    const res = parseProviderImportText(raw, "auto", "cpa.json");
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.format).toBe("cpa");
    expect(res.items[0]?.protocol).toBe("openai-compat");
    expect(res.items[0]?.apiKeyMasked).toBe("sk-s••••••••abcd");
    const payload = candidateToProviderPayload(res.items[0]!);
    expect(payload.keyStored).toBe(false);
    expect(payload.health).toBe("unknown");
  });

  test("parses codex auth.json", () => {
    const raw = JSON.stringify({
      auth_mode: "apikey",
      OPENAI_API_KEY: "sk-proj-test-9999",
      OPENAI_BASE_URL: "https://api.openai.com/v1",
    });
    const res = parseProviderImportText(raw, "auto", "auth.json");
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.format).toBe("codex-auth");
    expect(res.items[0]?.protocol).toBe("openai-responses");
  });

  test("returns readable error on malformed JSON", () => {
    const res = parseProviderImportText("{bad", "auto", "bad.json");
    expect(res.ok).toBe(false);
  });

  test("masks keys safely", () => {
    expect(maskApiKey("sk-1234567890abcdef")).toBe("sk-1••••••••cdef");
    expect(maskApiKey("short")).toBe("sh••••••••");
    expect(maskApiKey("")).toBe("未提供密钥");
  });
});
