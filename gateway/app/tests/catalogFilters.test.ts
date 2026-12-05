import { describe, expect, test } from "bun:test";
import {
  filterModels,
  formatContextLabel,
  formatProviderPrice,
  paginateItems,
} from "../src/core/catalogFilters";
import type { Model, Provider } from "../src/data/types";

const PROVIDERS: Provider[] = [
  {
    id: "openai",
    name: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    protocol: "openai-responses",
    hosts: ["api.openai.com"],
    keyStored: true,
    enabled: true,
    health: "ok",
    p50: 120,
    errRate: 0,
    latency: [],
    lastCheckAt: 0,
    price: [2.5, 10],
  },
  {
    id: "anthropic",
    name: "Anthropic",
    baseUrl: "https://api.anthropic.com",
    protocol: "anthropic",
    hosts: ["api.anthropic.com"],
    keyStored: true,
    enabled: true,
    health: "ok",
    p50: 140,
    errRate: 0,
    latency: [],
    lastCheckAt: 0,
    price: [0, 0],
  },
];

const MODELS: Model[] = [
  {
    id: "gpt-5.4",
    label: "GPT-5.4",
    alias: "fast",
    context: "1M",
    providers: ["openai"],
    enabled: true,
  },
  {
    id: "claude-sonnet-4-6",
    label: "Claude Sonnet 4.6",
    context: "200K",
    providers: ["anthropic"],
    enabled: false,
  },
];

describe("catalogFilters", () => {
  test("filters by search, provider, and enabled state", () => {
    expect(
      filterModels(MODELS, PROVIDERS, { search: "sonnet", providerId: "all", onlyEnabled: false }),
    ).toHaveLength(1);
    expect(
      filterModels(MODELS, PROVIDERS, { search: "", providerId: "all", onlyEnabled: true }),
    ).toHaveLength(1);
    expect(
      filterModels(MODELS, PROVIDERS, { search: "", providerId: "openai", onlyEnabled: false }),
    ).toHaveLength(1);
  });

  test("paginates cleanly and clamps out-of-range pages", () => {
    const page = paginateItems([1, 2, 3, 4, 5], 99, 2);
    expect(page.page).toBe(3);
    expect(page.totalPages).toBe(3);
    expect(page.items).toEqual([5]);
    expect(page.startIndex).toBe(5);
    expect(page.endIndex).toBe(5);
  });

  test("formats missing prices and context honestly as Unknown", () => {
    expect(formatProviderPrice([0, 0])).toBe("Unknown");
    expect(formatProviderPrice(undefined)).toBe("Unknown");
    expect(formatProviderPrice([2.5, 10])).toBe("$2.5 / $10 per 1M");
    expect(formatContextLabel("")).toBe("Unknown");
    expect(formatContextLabel("200K")).toBe("200K");
  });
});
