import { describe, expect, test } from "bun:test";
import type { ObservedSiteCandidate } from "@/lib/api/schema";
import { formatErrorDetail, redactDiagnosticText } from "@/lib/diagnostics/appLogger";

describe("ObservedSiteCandidate defensive handling & runtime logger", () => {
  test("handles missing browsers and siteDomains arrays without throwing", () => {
    const partialPayload = {
      host: "open.bigmodel.cn",
      canonicalHost: "open.bigmodel.cn",
      name: "open.bigmodel.cn",
      siteUrl: "https://open.bigmodel.cn",
      protocolCapability: "observed_traffic_only",
      requests: 1,
      lastSeenAt: 1795521117296,
      alreadyRegistered: false,
    } as ObservedSiteCandidate;

    const browsers = Array.isArray(partialPayload.browsers) ? partialPayload.browsers : [];
    const domains = Array.isArray(partialPayload.siteDomains) ? partialPayload.siteDomains : [];
    expect(browsers).toEqual([]);
    expect(domains).toEqual([]);
    expect(browsers.length > 0 ? ` · ${browsers.join("、")}` : "").toBe("");
  });

  test("redactDiagnosticText strips Bearer tokens, API keys, and bridge tokens", () => {
    const g = globalThis as unknown as { window?: { __QIOQIO_BRIDGE__?: { token?: string } } };
    const prevWindow = g.window;
    g.window = { __QIOQIO_BRIDGE__: { token: "bridge-cap-secret-999" } };
    try {
      const text =
        "Authorization: Bearer tok-abc-12345 failed for key sk-proj123456 with bridge-cap-secret-999";
      const redacted = redactDiagnosticText(text);
      expect(redacted).not.toContain("tok-abc-12345");
      expect(redacted).not.toContain("sk-proj123456");
      expect(redacted).not.toContain("bridge-cap-secret-999");
      expect(redacted).toContain("Bearer [REDACTED]");
      expect(redacted).toContain("sk-[REDACTED]");
      expect(redacted).toContain("[REDACTED_TOKEN]");
    } finally {
      g.window = prevWindow;
    }
  });

  test("formatErrorDetail handles Error and non-Error inputs cleanly", () => {
    const err = new TypeError("undefined is not an object");
    const formatted = formatErrorDetail(err, { scope: "page:agents", hash: "#agents" });
    expect(formatted).toContain("TypeError: undefined is not an object");
    expect(formatted).toContain("scope=page:agents");
    expect(formatted).toContain("hash=#agents");

    const strFormatted = formatErrorDetail("network failure", { retry: 2 });
    expect(strFormatted).toContain("network failure");
    expect(strFormatted).toContain("retry=2");
  });
});
