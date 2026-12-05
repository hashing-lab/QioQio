import { describe, expect, test } from "bun:test";
import { followGlobalLabel, resolveAgentNativeModel, strategyTag } from "@/components/agents/strategyTag";
import type { Agent, Model, Provider, RequestLog, Rule, Settings } from "@/data/types";
import { DEFAULT_PORTS } from "@/lib/api/schema";

const baseSettings: Settings = {
  port: DEFAULT_PORTS.frontend,
  ports: { ...DEFAULT_PORTS },
  accessMode: "system-proxy",
  trafficMode: "normal_routing",
  upstreamProxy: "",
  upstreamAuth: false,
  httpsInspect: true,
  storeBodies: false,
  devMode: false,
  redact: true,
  fontSize: "standard",
  launchAtLogin: false,
  menuBar: true,
};

const models: Model[] = [
  {
    id: "claude-sonnet-4-5",
    label: "Claude Sonnet 4.5",
    alias: "sonnet-4.5",
    context: "200K",
    providers: ["anthropic"],
    enabled: true,
  },
  {
    id: "glm-5.3",
    label: "GLM 5.3",
    context: "128K",
    providers: ["zai"],
    enabled: true,
  },
];

const providers: Provider[] = [
  {
    id: "anthropic",
    name: "Anthropic",
    baseUrl: "https://api.anthropic.com",
    protocol: "anthropic",
    hosts: ["api.anthropic.com"],
    keyStored: true,
    enabled: true,
    health: "ok",
    p50: 120,
    errRate: 0,
    latency: [],
    lastCheckAt: 0,
    price: [3, 15],
  },
];

function makeAgent(patch: Partial<Agent> = {}): Agent {
  return {
    id: "claude-code",
    name: "Claude Code",
    kind: "cli",
    discovery: "cli-found",
    path: "/opt/homebrew/bin/claude",
    access: "system-proxy",
    running: true,
    pids: [101],
    attribution: "high",
    attributionMethod: "CLI Shell 集成",
    pinned: false,
    hiddenFromDock: false,
    endpoint: "api.anthropic.com",
    apiPath: "/v1/messages",
    nativeModels: [],
    weight: 0,
    ingressSources: ["cli_wrapper"],
    ...patch,
  };
}

function makeRequest(patch: Partial<RequestLog> = {}): RequestLog {
  return {
    id: "req-1",
    ts: 2_000,
    endAt: 2_200,
    app: "claude-code",
    processLabel: "claude",
    endpoint: "api.anthropic.com",
    path: "/v1/messages",
    originalModel: "glm-5.3-flash",
    actualModel: "glm-5.3-flash",
    provider: "anthropic",
    ruleId: "r-default",
    ruleName: "全局默认",
    action: "keep",
    status: "ok",
    latency: 100,
    ttft: 40,
    tokensIn: 10,
    tokensOut: 20,
    cached: 0,
    bytes: 128,
    trace: [],
    final: { status: "ok" },
    ...patch,
  };
}

describe("strategyTag and followGlobalLabel", () => {
  test("never emits 继承默认 or 未接入 and shows global routed model", () => {
    const rules: Rule[] = [
      {
        id: "r-default",
        name: "全局默认",
        enabled: true,
        origin: "default",
        match: {},
        action: { kind: "route", model: "claude-sonnet-4-5", provider: "anthropic" },
        hits24h: 0,
      },
    ];
    const agent = makeAgent({ ingressSources: [] });
    const cliOnlySettings: Settings = { ...baseSettings, accessMode: "cli-only" };
    const tag = strategyTag(agent, rules, models, cliOnlySettings);
    expect(tag.text).toBe("→ sonnet-4.5");
    expect(tag.text).not.toContain("继承默认");
    expect(tag.text).not.toContain("未接入");
    expect(tag.title).toContain("当前未经过系统代理");
  });

  test("shows local_config model when default action is keep", () => {
    const rules: Rule[] = [
      {
        id: "r-default",
        name: "全局默认",
        enabled: true,
        origin: "default",
        match: {},
        action: { kind: "keep" },
        hits24h: 0,
      },
    ];
    const agent = makeAgent({
      currentModel: "glm-5.3",
      currentModelSource: "local_config",
    });
    const tag = strategyTag(agent, rules, models, baseSettings);
    expect(tag.text).toBe("glm-5.3");
    expect(tag.title).toContain("本机配置");
  });

  test("prefers newer non-passthrough request over older local_config and ignores passthrough requests", () => {
    const rules: Rule[] = [
      {
        id: "r-default",
        name: "全局默认",
        enabled: true,
        origin: "default",
        match: {},
        action: { kind: "keep" },
        hits24h: 0,
      },
    ];
    const agent = makeAgent({
      lastUsedAt: 1_000,
      currentModel: "glm-5.3",
      currentModelSource: "local_config",
    });
    const requests: RequestLog[] = [
      makeRequest({ id: "req-pt", ts: 3_000, action: "passthrough", status: "tunnel", actualModel: "ignored-model" }),
      makeRequest({ id: "req-live", ts: 2_500, originalModel: "gpt-6.1-terra", actualModel: "gpt-6.1-terra" }),
    ];
    const resolved = resolveAgentNativeModel(agent, requests);
    expect(resolved).toEqual({ model: "gpt-6.1-terra", source: "observed" });

    const tag = strategyTag(agent, rules, models, baseSettings, requests);
    expect(tag.text).toBe("gpt-6.1-terra");
    expect(tag.title).toContain("最近请求实测");
  });

  test("honestly reports 未检测到模型 when keep has neither local config nor observed model", () => {
    const rules: Rule[] = [
      {
        id: "r-default",
        name: "全局默认",
        enabled: true,
        origin: "default",
        match: {},
        action: { kind: "keep" },
        hits24h: 0,
      },
    ];
    const tag = strategyTag(makeAgent(), rules, models, baseSettings, []);
    expect(tag.text).toBe("未检测到模型");
    expect(tag.tone).toBe("off");
  });

  test("shows model with 已绕过 for bypass and 透传 for passthrough", () => {
    const agent = makeAgent({
      stableKey: "exec:/opt/homebrew/bin/claude",
      currentModel: "glm-5.3",
      currentModelSource: "local_config",
    });
    const bypassRules: Rule[] = [
      {
        id: "r-agent-claude-code",
        name: "Agent · Claude Code",
        enabled: true,
        origin: "agent",
        match: { app: "claude-code" },
        action: { kind: "bypass" },
        hits24h: 0,
      },
    ];
    const bpTag = strategyTag(agent, bypassRules, models, baseSettings);
    expect(bpTag.text).toBe("glm-5.3 · 已绕过");
    expect(bpTag.tone).toBe("warn");

    const ptRules: Rule[] = [
      {
        id: "r-agent-claude-code",
        name: "Agent · Claude Code",
        enabled: true,
        origin: "agent",
        match: { app: "claude-code" },
        action: { kind: "passthrough" },
        hits24h: 0,
      },
    ];
    const ptTag = strategyTag(agent, ptRules, models, baseSettings);
    expect(ptTag.text).toBe("透传");
    expect(ptTag.tone).toBe("violet");
  });

  test("followGlobalLabel spells out the concrete model or action", () => {
    const agent = makeAgent({ currentModel: "glm-5.3", currentModelSource: "local_config" });
    expect(
      followGlobalLabel(
        { kind: "route", model: "claude-sonnet-4-5", provider: "anthropic" },
        agent,
        models,
        providers,
      ),
    ).toEqual({
      label: "跟随全局 · sonnet-4.5",
      desc: "全局规则指定：Claude Sonnet 4.5 · Anthropic",
    });

    expect(followGlobalLabel({ kind: "keep" }, agent, models, providers)).toEqual({
      label: "使用原模型 · glm-5.3",
      desc: "保持原模型 · 当前 glm-5.3",
    });

    expect(followGlobalLabel({ kind: "passthrough" }, agent, models, providers)).toEqual({
      label: "跟随全局 · 透传",
      desc: "全局规则透传，不解密不改写",
    });
  });

  test("web agents always use 原站模型 and never detect/override models", () => {
    const webAgent = makeAgent({
      id: "web-deepseek",
      name: "DeepSeek Web",
      kind: "web",
      siteUrl: "https://chat.deepseek.com",
      currentModel: "deepseek-chat",
      currentModelSource: "observed",
      nativeModels: ["deepseek-chat"],
    });
    const requests: RequestLog[] = [
      makeRequest({
        app: "web-deepseek",
        originalModel: "deepseek-reasoner",
        actualModel: "deepseek-reasoner",
      }),
    ];
    expect(resolveAgentNativeModel(webAgent, requests)).toBeNull();

    const routeRules: Rule[] = [
      {
        id: "r-default",
        name: "全局默认",
        enabled: true,
        origin: "default",
        match: {},
        action: { kind: "route", model: "claude-sonnet-4-5", provider: "anthropic" },
        hits24h: 0,
      },
      {
        id: "r-agent-web-deepseek",
        name: "Agent · DeepSeek Web",
        enabled: true,
        origin: "agent",
        match: { app: "web-deepseek" },
        action: { kind: "route", model: "glm-5.3", provider: "zai" },
        hits24h: 0,
      },
    ];
    expect(strategyTag(webAgent, routeRules, models, baseSettings, requests)).toEqual({
      text: "原站模型",
      tone: "off",
      title: "网页版站点使用原站模型，不支持切换模型",
    });
  });
});
