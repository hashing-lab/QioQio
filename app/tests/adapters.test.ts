import { describe, expect, test } from "bun:test";
import {
  agentFromCanonical,
  hostEntriesToBypass,
} from "../src/lib/api/adapters";
import { actionLabel, agentStrategy, findAgentRule } from "../src/lib/routing";

describe("adapters & routing helpers", () => {
  test("agentFromCanonical preserves installState, executableExists, configHealth", () => {
    const mapped = agentFromCanonical({
      id: "codex-cli",
      stableKey: "exec:/Users/test/.codex",
      name: "Codex CLI",
      kind: "cli",
      path: "/Users/test/.codex",
      running: false,
      pids: [],
      attribution: { confidence: "best_effort", source: "cli_wrapper" },
      pinned: false,
      hiddenFromDock: false,
      ingressSources: ["cli_wrapper"],
      configSource: "config_dir_detected",
      configHealth: "config_only",
      executableExists: false,
      installState: "config_only",
    });

    expect(mapped.installState).toBe("config_only");
    expect(mapped.executableExists).toBe(false);
    expect(mapped.configHealth).toBe("config_only");
    expect(mapped.configSource).toBe("config_dir_detected");
  });

  test("hostEntriesToBypass preserves previous endpoint metadata while updating edits", () => {
    const next = hostEntriesToBypass(
      [
        {
          id: "global:corp.internal",
          host: "corp.internal",
          enabled: true,
          builtin: false,
        },
        {
          id: "bp-ep-1",
          host: "pinned-updated.example.com",
          enabled: false,
          builtin: false,
          note: "updated note",
        },
      ],
      {
        global: ["corp.internal"],
        endpoints: [
          {
            id: "bp-ep-1",
            scope: "endpoint",
            host: "pinned.example.com",
            paths: ["/v1/messages"],
            policy: "bypass",
            enabled: true,
            reason: "old note",
          },
        ],
        apps: [
          {
            id: "bp-app-1",
            scope: "app",
            appStableKey: "bundle:com.example.App",
            policy: "bypass",
            enabled: true,
          },
        ],
      },
    );

    expect(next.global).toEqual(["corp.internal"]);
    expect(next.apps.length).toBe(1);
    expect(next.endpoints[0]?.host).toBe("pinned-updated.example.com");
    expect(next.endpoints[0]?.enabled).toBe(false);
    expect(next.endpoints[0]?.reason).toBe("updated note");
    expect(next.endpoints[0]?.paths).toEqual(["/v1/messages"]);
  });

  test("actionLabel formats group:<id> and intent:auto without dangling separator", () => {
    expect(
      actionLabel({ kind: "route", model: "", provider: "group:grp-fast" }, [], []),
    ).toBe("路由组 grp-fast");
    expect(
      actionLabel({ kind: "route", model: "", provider: "intent:auto" }, [], []),
    ).toBe("自动意图路由 (intent:auto)");
  });

  test("agentFromCanonical maps Web Agent and findAgentRule matches daemon stableKey agent rules", () => {
    const webAgent = agentFromCanonical({
      id: "app-deepseek1234",
      stableKey: "web:chat.deepseek.com",
      name: "DeepSeek Web",
      kind: "web",
      path: "https://chat.deepseek.com",
      running: false,
      pids: [],
      attribution: { confidence: "best_effort", source: "site_adapter" },
      pinned: false,
      hiddenFromDock: false,
      ingressSources: ["system_proxy"],
      installState: "web",
      siteUrl: "https://chat.deepseek.com",
      siteDomains: ["chat.deepseek.com", "api.deepseek.com"],
      siteAdapterId: "deepseek_web",
      protocolCapability: "site_adapter_enhanced",
      mitmAuthorized: false,
      capabilityPolicy: "inherit",
    });

    expect(webAgent.kind).toBe("web");
    expect(webAgent.discovery).toBe("web-site");
    expect(webAgent.mitmAuthorized).toBe(false);
    expect(webAgent.protocolCapability).toBe("site_adapter_enhanced");

    const daemonRules = [
      {
        id: "agent:998877665544",
        name: "Agent DeepSeek Web",
        enabled: true,
        origin: "agent" as const,
        match: { app: "web:chat.deepseek.com" },
        action: { kind: "keep" as const },
        hits24h: 3,
      },
      {
        id: "r-default",
        name: "默认",
        enabled: true,
        origin: "default" as const,
        match: {},
        action: { kind: "keep" as const },
        hits24h: 0,
      },
    ];
    expect(findAgentRule(webAgent, daemonRules)?.id).toBe("agent:998877665544");
    expect(agentStrategy(webAgent, daemonRules)).toEqual({ kind: "keep" });
  });
});
