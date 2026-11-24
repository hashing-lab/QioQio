import { describe, expect, test } from "bun:test";
import {
  defaultActionForTrafficPolicy,
  deriveMenuBarSnapshot,
  trafficPolicyFromDefaultRule,
  type MenuBarDerivationInput,
} from "../src/core/menuBarState";
import type { Rule } from "../src/data/types";
import type { RuntimeStatus } from "../src/lib/api/schema";

const OK_RUNTIME: RuntimeStatus = {
  contractVersion: 1,
  gateway: { state: "ok", port: 18087, pid: 1001 },
  frontend: { state: "ok", port: 18080, pid: 1001 },
  socks: { state: "disabled", port: 18083 },
  mitm: { state: "ok", port: 18081 },
  systemProxy: { state: "ok", services: ["Wi-Fi"] },
  upstream: { state: "disabled" },
  internet: { state: "ok" },
  watchdog: { state: "ok", pid: 1001 },
  phase: "active",
};

const DEFAULT_KEEP_RULE: Rule = {
  id: "default",
  name: "默认规则",
  enabled: true,
  origin: "default",
  match: {},
  action: { kind: "keep" },
  hits24h: 0,
};

function baseInput(overrides: Partial<MenuBarDerivationInput> = {}): MenuBarDerivationInput {
  return {
    connection: "open",
    gateway: { status: "running" },
    proxy: { status: "active" },
    runtime: OK_RUNTIME,
    providers: [],
    agents: [],
    rules: [DEFAULT_KEEP_RULE],
    ...overrides,
  };
}

describe("menuBarState", () => {
  test("maps default rule action cleanly to/from GlobalTrafficPolicy", () => {
    expect(trafficPolicyFromDefaultRule([])).toBe("normal_routing");
    expect(trafficPolicyFromDefaultRule([DEFAULT_KEEP_RULE])).toBe("normal_routing");
    expect(
      trafficPolicyFromDefaultRule([{ ...DEFAULT_KEEP_RULE, action: { kind: "passthrough" } }]),
    ).toBe("llm_passthrough");
    expect(
      trafficPolicyFromDefaultRule([{ ...DEFAULT_KEEP_RULE, action: { kind: "bypass" } }]),
    ).toBe("full_bypass");

    expect(defaultActionForTrafficPolicy("normal_routing")).toEqual({ kind: "keep" });
    expect(defaultActionForTrafficPolicy("llm_passthrough")).toEqual({ kind: "passthrough" });
    expect(defaultActionForTrafficPolicy("full_bypass")).toEqual({ kind: "bypass" });
  });

  test("derives healthy emerald snapshot when gateway running and proxy active", () => {
    const snap = deriveMenuBarSnapshot(baseInput());
    expect(snap.iconState).toBe("gateway_ok_proxy_on");
    expect(snap.compactStatusTone).toBe("emerald");
    expect(snap.compactStatusSummary).toBe("运行中 · 网络正常");
    expect(snap.proxyTakenOver).toBe(true);
    expect(snap.incident).toBeNull();
  });

  test("derives offline incident when daemon disconnected", () => {
    const snap = deriveMenuBarSnapshot(
      baseInput({
        connection: "offline",
        gateway: { status: "stopped" },
        runtime: null,
        proxy: { status: "active" },
      }),
    );
    expect(snap.iconState).toBe("daemon_offline");
    expect(snap.compactStatusTone).toBe("zinc");
    expect(snap.incident?.isOffline).toBe(true);
    expect(snap.incident?.canIndependentRestore).toBe(true);
  });

  test("derives warning incident when system proxy externally modified", () => {
    const snap = deriveMenuBarSnapshot(
      baseInput({
        proxy: { status: "conflict" },
        runtime: {
          ...OK_RUNTIME,
          systemProxy: { state: "degraded", services: ["Wi-Fi"], externalChange: true },
        },
      }),
    );
    expect(snap.iconState).toBe("network_issue");
    expect(snap.compactStatusTone).toBe("amber");
    expect(snap.incident?.severity).toBe("warning");
    expect(snap.incident?.canIndependentRestore).toBe(true);
  });

  test("derives error incident when upstream proxy is down", () => {
    const snap = deriveMenuBarSnapshot(
      baseInput({
        runtime: {
          ...OK_RUNTIME,
          upstream: { state: "down", url: "http://127.0.0.1:7890" },
        },
      }),
    );
    expect(snap.iconState).toBe("network_issue");
    expect(snap.compactStatusTone).toBe("red");
    expect(snap.incident?.severity).toBe("error");
    expect(snap.incident?.detail).toContain("127.0.0.1:7890");
  });
});
