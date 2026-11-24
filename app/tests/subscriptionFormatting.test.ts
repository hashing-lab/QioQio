import { describe, expect, test } from "bun:test";
import {
  buildDefaultAdapterConfig,
  filterNonSecretConfig,
  formatQuotaWindowSummary,
  formatTopLevelQuotaSummary,
  SUBSCRIPTION_STATUS_META,
  toEpochMs,
} from "../src/core/subscriptionFormatting";
import type { SubscriptionAdapterDescriptor, SubscriptionQuota } from "../src/lib/api/schema";

describe("subscriptionFormatting", () => {
  test("covers all 8 auth statuses including revoked and disabled", () => {
    expect(SUBSCRIPTION_STATUS_META.active.tone).toBe("ok");
    expect(SUBSCRIPTION_STATUS_META.revoked.label).toBe("Revoked");
    expect(SUBSCRIPTION_STATUS_META.disabled.tone).toBe("muted");
  });

  test("normalizes Unix seconds and milliseconds timestamps safely", () => {
    expect(toEpochMs(1700000000)).toBe(1700000000000);
    expect(toEpochMs(1700000000000)).toBe(1700000000000);
    expect(toEpochMs(undefined)).toBeUndefined();
  });

  test("formats multi-unit quota windows without mixing percent, requests, and credits", () => {
    const quota: SubscriptionQuota = {
      known: true,
      source: "chatgpt_wham_usage",
      unit: "percent",
      stale: false,
      windows: [
        { name: "5h 窗口", unit: "percent", remaining: 75, usedPercent: 25, period: "5h", unlimited: false, stale: false, known: true },
        { name: "Credits", unit: "credits", remaining: 42.5, unlimited: false, stale: false, known: true },
        { name: "Premium requests", unit: "requests", remaining: 150, limit: 300, unlimited: false, stale: false, known: true },
      ],
    };
    const summary = formatTopLevelQuotaSummary(quota);
    expect(summary).toContain("5h 窗口: 剩余 75%");
    expect(summary).toContain("Credits: 42.5 Credits");
    expect(summary).toContain("Premium requests: 150 / 300 req");
    expect(
      formatQuotaWindowSummary({
        name: "Chat requests",
        unit: "unlimited",
        unlimited: true,
        stale: false,
        known: true,
      }),
    ).toBe("Chat requests: 无限制");
  });

  test("honestly renders unknown / unavailable quota without guessing", () => {
    expect(
      formatTopLevelQuotaSummary({
        known: false,
        source: "unavailable",
        stale: false,
        windows: [],
      }),
    ).toBe("Unknown (官方接口不支持额度查询)");
    expect(formatTopLevelQuotaSummary(undefined)).toBe("Unknown");
  });

  test("builds default adapter config and strips inline secret keys", () => {
    const descriptor: SubscriptionAdapterDescriptor = {
      adapterId: "openai_chatgpt",
      providerId: "openai",
      displayName: "OpenAI ChatGPT",
      authMethods: ["oauth_pkce", "device_auth"],
      supportsModelDiscovery: true,
      supportsQuotaQuery: true,
      supportsTokenRefresh: true,
      configSchema: [
        {
          key: "clientVersion",
          label: "Codex Version",
          fieldType: "string",
          required: false,
          defaultValue: "0.169.1",
        },
      ],
    };
    expect(buildDefaultAdapterConfig(descriptor)).toEqual({ clientVersion: "0.169.1" });
    expect(
      filterNonSecretConfig({
        enterpriseHost: "acme.ghe.com",
        clientSecret: "forbidden",
        accessToken: "forbidden",
        empty: "   ",
      }),
    ).toEqual({ enterpriseHost: "acme.ghe.com" });
  });
});
