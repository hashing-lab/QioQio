import { describe, expect, test } from "bun:test";
import {
  defaultActionForTrafficPolicy,
  deriveMenuBarSnapshot,
  deriveTrayMode,
  trafficPolicyFromDefaultRule,
  type MenuBarDerivationInput,
} from "../src/core/menuBarState";
import type { Agent, Rule } from "../src/data/types";
import type { IngressState, RuntimeStatus } from "../src/lib/api/schema";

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

  test("deriveTrayMode distinguishes connecting, alert, sleeping, and active cleanly", () => {
    const okIngress: IngressState[] = [
      { mode: "system_proxy", enabled: true, active: true },
    ];
    expect(deriveTrayMode({ ...baseInput(), ingress: okIngress })).toBe("active");

    // 零流量下若 CLI / Agent 接入启用也应保持清醒 (active)，不应误判休眠
    expect(
      deriveTrayMode({
        ...baseInput({ proxy: { status: "inactive" } }),
        ingress: [{ mode: "cli_wrapper", enabled: true, active: false }],
      }),
    ).toBe("active");
    expect(
      deriveTrayMode({
        ...baseInput({
          proxy: { status: "inactive" },
          agents: [{ id: "a1", running: true } as Agent],
        }),
        ingress: [{ mode: "system_proxy", enabled: false, active: false }],
      }),
    ).toBe("active");

    // 停用接管且无活跃入口、策略全绕过、或网关停止 -> 休眠
    expect(
      deriveTrayMode({
        ...baseInput({ proxy: { status: "inactive" } }),
        ingress: [{ mode: "system_proxy", enabled: false, active: false }],
      }),
    ).toBe("sleeping");
    expect(
      deriveTrayMode({
        ...baseInput({ rules: [{ ...DEFAULT_KEEP_RULE, action: { kind: "bypass" } }] }),
        ingress: okIngress,
      }),
    ).toBe("sleeping");
    expect(
      deriveTrayMode({
        ...baseInput({ gateway: { status: "stopped" }, runtime: { ...OK_RUNTIME, phase: "stopped" } }),
        ingress: okIngress,
      }),
    ).toBe("sleeping");

    // 连接与过渡状态 -> connecting（优先级最高）
    expect(deriveTrayMode({ ...baseInput({ connection: "connecting" }), ingress: okIngress })).toBe("connecting");
    expect(deriveTrayMode({ ...baseInput({ connection: "reconnecting" }), ingress: okIngress })).toBe("connecting");
    expect(deriveTrayMode({ ...baseInput({ gateway: { status: "starting" } }), ingress: okIngress })).toBe("connecting");
    expect(deriveTrayMode({ ...baseInput({ proxy: { status: "temp-restored" } }), ingress: okIngress })).toBe("connecting");
    expect(deriveTrayMode({ ...baseInput({ runtime: { ...OK_RUNTIME, phase: "applied" } }), ingress: okIngress })).toBe("connecting");
    expect(deriveTrayMode({ ...baseInput(), ingress: okIngress, reconnecting: true })).toBe("connecting");

    // 严重故障 -> alert（普通供应商健康异常不误触 alert）
    expect(deriveTrayMode({ ...baseInput({ connection: "offline" }), ingress: okIngress })).toBe("alert");
    expect(deriveTrayMode({ ...baseInput({ proxy: { status: "conflict" } }), ingress: okIngress })).toBe("alert");
    expect(
      deriveTrayMode({
        ...baseInput({ runtime: { ...OK_RUNTIME, mitm: { state: "down", port: 18081 } } }),
        ingress: okIngress,
      }),
    ).toBe("alert");
    expect(
      deriveTrayMode({
        ...baseInput({
          providers: [
            {
              id: "p1",
              name: "DownProvider",
              health: "down",
              enabled: true,
              models: [],
              endpoint: "https://example.com",
              latencyMs: 0,
              req24h: 0,
            },
          ],
        }),
        ingress: okIngress,
      }),
    ).toBe("active");
  });
});
