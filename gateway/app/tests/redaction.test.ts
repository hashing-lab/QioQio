import { describe, expect, test } from "bun:test";
import {
  buildRedactedRequestExport,
  redactHeaderPairs,
  redactQueryString,
  redactSecretValue,
  redactTextSecrets,
} from "../src/core/redaction";
import type { RequestLog } from "../src/data/types";

describe("redaction", () => {
  test("masks authorization bearer and api key headers when enabled", () => {
    const headers = [
      { name: "Authorization", value: "Bearer sk-proj-1234567890wxyz" },
      { name: "x-api-key", value: "sk-ant-abcdef123456" },
      { name: "Content-Type", value: "application/json" },
    ];
    const out = redactHeaderPairs(headers, true);
    expect(out[0]?.value).toBe("Bearer sk-p…wxyz");
    expect(out[1]?.value).toBe("sk-a…3456");
    expect(out[2]?.value).toBe("application/json");
  });

  test("preserves headers when redactEnabled is false", () => {
    const headers = [{ name: "Authorization", value: "Bearer sk-raw-secret" }];
    expect(redactHeaderPairs(headers, false)).toEqual(headers);
  });

  test("masks sensitive query parameters", () => {
    expect(redactQueryString("model=gpt&api_key=sk-secret-998877", true)).toBe(
      "model=gpt&api_key=sk-s…8877",
    );
    expect(redactSecretValue("Bearer sk-a…7890")).toBe("Bearer sk-a…7890");
  });

  test("redacts inline secrets and exported payloads while refusing fabricated tunnel bodies", () => {
    const raw = 'Authorization: Bearer sk-proj-secret123456 {"api_key":"sk-ant-secret9876"}';
    const masked = redactTextSecrets(raw, true);
    expect(masked).not.toContain("secret123456");
    expect(masked).not.toContain("secret9876");

    const tun: RequestLog = {
      id: "req-9",
      ts: 1000,
      endAt: 1010,
      app: "codex",
      processLabel: "codex",
      endpoint: "pinned.example.com",
      path: "",
      originalModel: null,
      actualModel: null,
      provider: "direct",
      ruleId: "-",
      ruleName: "passthrough",
      action: "passthrough",
      status: "tunnel",
      latency: 10,
      ttft: 0,
      tokensIn: 0,
      tokensOut: 0,
      cached: 0,
      bytes: 100,
      trace: [],
      final: { status: "tunnel" },
    };
    const exp = buildRedactedRequestExport(tun, {
      id: "req-9",
      state: "loaded",
      requestBody: "should not appear",
    });
    expect(exp.payloadSummary).toBe("unobservable_tunnel_or_passthrough");
  });
});
