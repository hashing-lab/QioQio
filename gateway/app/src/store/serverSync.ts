/**
 * serverState 同步层：REST 拉取 + SSE 失效重取（00-ui-migration-map.md §3）。
 *
 * - 后端是唯一事实来源：本层只做「canonical → store 缓存」与「事件 → 精准刷新」，不做推断；
 * - SSE 断线时退化为 8s 轻量轮询（status/requests）+ 60s 全量，保证冷启动无 SSE 时
 *   显示「未连接」而不是假数据（migration map §2.3 判收）；
 * - `pausedAt` 时暂停 requests 刷新（页面「暂停实时」语义）。
 */

import { evaluateDaemonCompatibility } from "@/core/versionCompat";
import { ApiError, api } from "@/lib/api/client";
import {
  controlOrigin,
  fetchAppInfoFromHost,
  isMenubarWindow,
  notifyTrayEventFromHost,
  notifyTrayTrafficFromHost,
  refreshBridgeFromHost,
} from "@/lib/api/bridge";
import {
  bypassToHostEntries,
  diagFromCanonical,
  gatewayFromRuntime,
  proxyFromRuntime,
  proxyRows,
  requestFromCanonical,
  rulesFromCanonical,
  settingsFromCanonical,
  unknownFromCanonical,
  agentFromCanonical,
  endpointToHostEntry,
  providerFromCanonical,
} from "@/lib/api/adapters";
import type { ProxySnapshot, RuntimeEvent } from "@/lib/api/schema";
import { RuntimeEventChannel, type EventChannelState } from "@/lib/api/sse";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { fetchCapabilitySnapshot } from "@/lib/capabilities/service";
import { agentRuleId } from "@/lib/routing";
import { useQio } from "./useQio";

const REQUEST_LIMIT = 400;
const EVENT_LIMIT = 100;
const POLL_MS = 8_000;
const FULL_POLL_MS = 60_000;

async function swallow(label: string, fn: () => Promise<void>): Promise<boolean> {
  try {
    await fn();
    if (useQio.getState().apiCapabilities[label] !== "ok") {
      useQio.setState((prev) => ({
        apiCapabilities: { ...prev.apiCapabilities, [label]: "ok" },
      }));
    }
    return true;
  } catch (e) {
    if (e instanceof ApiError && e.kind === "aborted") return true;
    const capState = e instanceof ApiError && e.status === 501 ? "not_implemented" : "error";
    if (useQio.getState().apiCapabilities[label] !== capState) {
      useQio.setState((prev) => ({
        apiCapabilities: { ...prev.apiCapabilities, [label]: capState },
      }));
    }
    // 拉取失败不弹 Toast（避免轮询风暴）；连接状态条与 apiCapabilities 如实反映状态。
    console.warn(`[qioqio] refresh ${label} failed:`, e);
    return false;
  }
}

export async function refreshStatus(): Promise<boolean> {
  const prev = useQio.getState();
  const [hostInfo, healthRes] = await Promise.all([
    fetchAppInfoFromHost().catch(() => null),
    api.health().catch((e) => e),
  ]);
  const appBuildInfo = hostInfo
    ? {
        ...prev.appBuildInfo,
        name: hostInfo.name,
        version: hostInfo.version,
        gitSha: hostInfo.gitSha,
        buildId: hostInfo.buildId,
        buildProfile: hostInfo.buildProfile,
        expectedApiRevision: hostInfo.apiRevision,
        controlPort: hostInfo.controlPort,
        hasToken: hostInfo.hasToken,
        appHomeDir: hostInfo.appHomeDir,
      }
    : prev.appBuildInfo;
  const daemonHealth =
    healthRes && !(healthRes instanceof Error) ? healthRes : prev.daemonHealth;
  const healthContractErr =
    healthRes instanceof ApiError && healthRes.kind === "contract"
      ? healthRes.userMessage
      : null;

  try {
    const rt = await api.status();
    const curState = useQio.getState();
    let current: ProxySnapshot | null = curState.proxyCurrentSnapshot;
    let backup: ProxySnapshot | null = curState.proxyBackupSnapshot;
    // current/backup 是可选增强：失败不阻塞状态。
    await swallow("proxy/current", async () => {
      current = await api.proxyCurrent();
    });
    await swallow("proxy/backup", async () => {
      backup = await api.proxyBackup();
      if (backup) {
        useQio.setState({
          proxyBackupSnapshot: backup,
          proxyBackupAt: Date.parse(backup.capturedAt) || curState.proxyBackupAt,
        });
      }
    });
    const compat = evaluateDaemonCompatibility({
      app: appBuildInfo,
      health: daemonHealth,
      runtime: rt,
      controlOrigin: controlOrigin(),
      authRejected: false,
      contractError: healthContractErr,
    });
    useQio.setState((s) => ({
      runtime: rt,
      daemonHealth,
      appBuildInfo,
      daemonCompatibility: compat,
      gateway: gatewayFromRuntime(rt, s.gatewayRunningAt),
      proxy: proxyFromRuntime(rt, proxyRows(current), proxyRows(backup), s.proxyBackupAt),
      proxyCurrentSnapshot: current,
      proxyBackupSnapshot: backup,
      apiCapabilities:
        s.apiCapabilities["status"] === "ok"
          ? s.apiCapabilities
          : { ...s.apiCapabilities, status: "ok" },
    }));
    if (rt.gateway.state === "ok" && curState.gatewayRunningAt === 0) {
      useQio.setState({ gatewayRunningAt: Date.now() });
    }
    return true;
  } catch (e) {
    if (e instanceof ApiError && e.kind === "aborted") return true;
    const capState = e instanceof ApiError && e.status === 501 ? "not_implemented" : "error";
    const authRejected = e instanceof ApiError && e.status === 401;
    const contractError =
      e instanceof ApiError && e.kind === "contract" ? e.userMessage : healthContractErr;
    const clearHealth = !(healthRes instanceof Error) ? healthRes : null;
    const compat = evaluateDaemonCompatibility({
      app: appBuildInfo,
      health: clearHealth,
      runtime: null,
      controlOrigin: controlOrigin(),
      authRejected,
      contractError,
    });
    useQio.setState((s) => ({
      daemonHealth: clearHealth,
      appBuildInfo,
      daemonCompatibility: compat,
      apiCapabilities:
        s.apiCapabilities["status"] === capState
          ? s.apiCapabilities
          : { ...s.apiCapabilities, status: capState },
    }));
    console.warn("[qioqio] refresh status failed:", e);
    return false;
  }
}

export function refreshDiscovery(): Promise<boolean> {
  return swallow("discovery", async () => {
    const { applications } = await api.discovery();
    useQio.setState({ agents: applications.map(agentFromCanonical) });
  });
}

export function refreshUnknown(): Promise<boolean> {
  return swallow("unknown", async () => {
    const list = await api.unknownAgents();
    useQio.setState({ unknown: list.map(unknownFromCanonical) });
  });
}

export function refreshAgentProfiles(): Promise<boolean> {
  return swallow("agentProfiles", async () => {
    const { profiles } = await api.agentProfiles();
    useQio.setState({ agentProfiles: profiles });
  });
}

export function refreshRules(): Promise<boolean> {
  return swallow("rules", async () => {
    const { rules } = await api.rules();
    useQio.setState({ rules: rulesFromCanonical(rules) });
  });
}

export function refreshRouting(): Promise<boolean> {
  return swallow("routing", async () => {
    const [gRes, iRes, hRes] = await Promise.all([
      api.routingGroups(),
      api.intentConfig(),
      api.routingHealth(),
    ]);
    useQio.setState({
      routingGroups: gRes.groups,
      routingVersion: Math.max(gRes.version, iRes.version),
      intentConfig: iRes.intent,
      routingCircuits: hRes.circuits,
      activeAffinitySessions: hRes.activeSessions,
    });
  });
}

export function refreshExtensions(): Promise<boolean> {
  return swallow("extensions", async () => {
    const [mRes, hRes] = await Promise.all([api.middlewares(), api.hooks()]);
    useQio.setState({
      middlewareVersion: mRes.version,
      middlewares: mRes.middlewares,
      hooks: hRes.hooks,
      hookDeliveries: hRes.recentDeliveries,
      hookStats: hRes.stats,
    });
  });
}

export function refreshPlugins(): Promise<boolean> {
  return swallow("plugins", async () => {
    const res = await api.plugins();
    useQio.setState({
      pluginApiVersion: res.apiVersion,
      plugins: res.plugins,
      externalMcpServers: res.externalMcpServers,
    });
  });
}

export function refreshCapabilityUpdates(): Promise<boolean> {
  if (DEMO_MODE) return Promise.resolve(true);
  return swallow("capabilityUpdates", async () => {
    const upd = await api.capabilityUpdates();
    useQio.setState({ capabilityUpdates: upd });
  });
}

export function refreshCapabilities(): Promise<boolean> {
  return swallow("capabilities", async () => {
    const st = useQio.getState();
    const res = await fetchCapabilitySnapshot(st.plugins, st.externalMcpServers);
    useQio.setState({
      capabilities: res.snapshot,
      capabilitiesSource: res.dataSource,
    });
    if (!DEMO_MODE) {
      void api
        .capabilityUpdates()
        .then((upd) => useQio.setState({ capabilityUpdates: upd }))
        .catch(() => undefined);
    }
  });
}

export function refreshToolExecutions(): Promise<boolean> {
  if (DEMO_MODE) return Promise.resolve(true);
  return swallow("toolExecutions", async () => {
    const res = await api.toolExecutions(50);
    useQio.setState({ toolExecutions: res });
  });
}

export function refreshCapabilityApprovals(): Promise<boolean> {
  if (DEMO_MODE) return Promise.resolve(true);
  return swallow("capabilityApprovals", async () => {
    const res = await api.capabilityApprovals();
    useQio.setState({ capabilityApprovals: res });
  });
}

export function refreshProviders(): Promise<boolean> {
  return swallow("providers", async () => {
    const { providers } = await api.providers();
    useQio.setState({ providers: providers.map(providerFromCanonical) });
  });
}

export function refreshModels(): Promise<boolean> {
  return swallow("models", async () => {
    const { models } = await api.modelCatalog();
    useQio.setState({ models });
  });
}

export function refreshSubscriptions(): Promise<boolean> {
  return swallow("subscriptions", async () => {
    const [{ subscriptions }, adaptersResp] = await Promise.all([
      api.subscriptions(),
      api.subscriptionAdapters().catch(() => ({ adapters: [] })),
    ]);
    useQio.setState((prev) => ({
      subscriptions,
      subscriptionAdapters:
        adaptersResp.adapters.length > 0 ? adaptersResp.adapters : prev.subscriptionAdapters,
    }));
  });
}

export function refreshEndpoints(): Promise<boolean> {
  return swallow("endpoints", async () => {
    const { endpoints } = await api.endpoints();
    useQio.setState({
      endpointsCanonical: endpoints,
      endpoints: endpoints.map(endpointToHostEntry),
    });
  });
}

export function refreshCustomProtocols(): Promise<boolean> {
  return swallow("customProtocols", async () => {
    const res = await api.customProtocols();
    useQio.setState({
      customProtocols: res.protocols ?? [],
      customProtocolTemplate: res.template ?? null,
    });
  });
}

export function refreshBypass(): Promise<boolean> {
  return swallow("bypass", async () => {
    const snapshot = await api.bypass();
    useQio.setState({ bypassSnapshot: snapshot, bypass: bypassToHostEntries(snapshot) });
  });
}

export function refreshRequests(): Promise<boolean> {
  return swallow("requests", async () => {
    const s = useQio.getState();
    if (s.pausedAt) return; // 「暂停实时」：冻结本地表
    const page = await api.requests({ limit: REQUEST_LIMIT });
    useQio.setState((prev) => ({
      requests: page.requests.map(requestFromCanonical),
      requestsVersion: prev.requestsVersion + 1,
    }));
  });
}

export function refreshEvents(): Promise<boolean> {
  return swallow("events", async () => {
    const events = await api.diagnosticsEvents({ limit: EVENT_LIMIT });
    useQio.setState({ events: events.map(diagFromCanonical) });
  });
}

export function refreshLaunch(): Promise<boolean> {
  return swallow("launch", async () => {
    const { sessions } = await api.launchSessions();
    useQio.setState({ launchSessions: sessions });
  });
}

export function refreshSettings(): Promise<boolean> {
  return swallow("settings", async () => {
    const s = await api.settings();
    useQio.setState({ settingsApi: s, settings: settingsFromCanonical(s) });
  });
}

export function refreshIngress(): Promise<boolean> {
  return swallow("ingress", async () => {
    const { ingress } = await api.ingress();
    const cur = useQio.getState().settings;
    useQio.setState({
      ingress,
      settings: { ...cur, ingress, accessMode: ingress.some((i) => i.mode === "system_proxy" && i.enabled) ? "system" : "cli" },
    });
  });
}

export async function refreshAll(): Promise<void> {
  await refreshBridgeFromHost();
  await Promise.allSettled([
    refreshStatus(),
    refreshDiscovery(),
    refreshUnknown(),
    refreshAgentProfiles(),
    refreshRules(),
    refreshRouting(),
    refreshExtensions(),
    refreshPlugins().then(() => refreshCapabilities()),
    refreshToolExecutions(),
    refreshCapabilityApprovals(),
    refreshProviders(),
    refreshModels(),
    refreshSubscriptions(),
    refreshEndpoints(),
    refreshCustomProtocols(),
    refreshBypass(),
    refreshRequests(),
    refreshEvents(),
    refreshLaunch(),
    refreshSettings(),
    refreshIngress(),
  ]);
}

let activeChannel: RuntimeEventChannel | null = null;

export function reconnectRuntime(): void {
  void refreshBridgeFromHost().then(() => {
    activeChannel?.reconnectNow();
    void refreshAll();
  });
}

/* ------------------------------------------------------------------ */
/* SSE 事件 → 精准刷新 + 「已保存→已验证」闭环                          */
/* ------------------------------------------------------------------ */

const BATCH_MS = 250;
const TRAY_TRAFFIC_THROTTLE_MS = 1_500;

export function connectRuntime(): () => void {
  const pending = new Map<string, () => Promise<unknown>>();
  let timer: number | undefined;
  let lastTrayTrafficAt = 0;
  const emitTraySignals = isMenubarWindow();
  const schedule = (topic: string, run: () => Promise<unknown>) => {
    pending.set(topic, run);
    if (timer !== undefined) return;
    timer = window.setTimeout(() => {
      timer = undefined;
      const jobs = [...pending.values()];
      pending.clear();
      for (const job of jobs) void job();
    }, BATCH_MS);
  };

  const handle = (ev: RuntimeEvent) => {
    const s = useQio.getState();
    if (emitTraySignals) {
      if (ev.type === "request.started" || ev.type === "request.completed") {
        const now = Date.now();
        if (now - lastTrayTrafficAt >= TRAY_TRAFFIC_THROTTLE_MS) {
          lastTrayTrafficAt = now;
          void notifyTrayTrafficFromHost();
        }
      } else if (
        ev.type === "agent.seen" ||
        ev.type === "launch.updated" ||
        ev.type === "rules.updated" ||
        ev.type === "routing.updated" ||
        ev.type === "endpoints.updated" ||
        ev.type === "capabilities.updated" ||
        ev.type === "ingress.updated"
      ) {
        void notifyTrayEventFromHost(ev.type);
      }
    }
    switch (ev.type) {
      case "request.started":
      case "request.completed":
        schedule("requests", refreshRequests);
        verifyCommit(ev, s.requests);
        break;
      case "agent.seen":
        schedule("discovery", refreshDiscovery);
        schedule("unknown", refreshUnknown);
        schedule("agentProfiles", refreshAgentProfiles);
        break;
      case "launch.updated":
        schedule("launch", refreshLaunch);
        schedule("discovery", refreshDiscovery);
        break;
      case "proxy.changed":
      case "proxy.external_change":
        schedule("status", refreshStatus);
        schedule("events", refreshEvents);
        break;
      case "health.changed":
        schedule("status", refreshStatus);
        schedule("providers", refreshProviders);
        break;
      case "provider.updated":
      case "provider.tested":
        schedule("providers", refreshProviders);
        schedule("models", refreshModels);
        schedule("routing", refreshRouting);
        schedule("rules", refreshRules);
        break;
      case "models.updated":
        schedule("models", refreshModels);
        schedule("routing", refreshRouting);
        break;
      case "subscription.updated":
        schedule("subscriptions", refreshSubscriptions);
        schedule("models", refreshModels);
        schedule("routing", refreshRouting);
        break;
      case "rules.updated":
        schedule("rules", refreshRules);
        break;
      case "routing.updated":
        schedule("routing", refreshRouting);
        break;
      case "middleware.updated":
      case "hooks.updated":
        schedule("extensions", refreshExtensions);
        break;
      case "plugins.updated":
        schedule("plugins", () => refreshPlugins().then(() => refreshCapabilities()));
        schedule("extensions", refreshExtensions);
        break;
      case "capabilities.updated":
      case "capabilities.delta":
        schedule("capabilities", refreshCapabilities);
        break;
      case "capability.tool_executed":
        schedule("toolExecutions", refreshToolExecutions);
        break;
      case "capability.approval_requested":
      case "capability.approval_resolved":
        schedule("capabilityApprovals", refreshCapabilityApprovals);
        schedule("toolExecutions", refreshToolExecutions);
        if (ev.type === "capability.approval_requested") {
          void notifyTrayEventFromHost(ev.type);
        }
        break;
      case "endpoints.updated":
        schedule("endpoints", refreshEndpoints);
        break;
      case "custom_protocols.updated":
        schedule("customProtocols", refreshCustomProtocols);
        schedule("endpoints", refreshEndpoints);
        break;
      case "bypass.updated":
        schedule("bypass", refreshBypass);
        break;
      case "ingress.updated":
        schedule("ingress", refreshIngress);
        schedule("status", refreshStatus);
        break;
      case "settings.updated":
        schedule("settings", refreshSettings);
        break;
      case "fingerprint_binding_updated":
      case "fingerprint_binding_removed":
        schedule("events", refreshEvents);
        break;
      case "recovery.phase":
        schedule("status", refreshStatus);
        schedule("events", refreshEvents);
        break;
      case "extension.pair.requested":
        window.dispatchEvent(
          new CustomEvent("qioqio:extension-pair-requested", { detail: ev.payload }),
        );
        break;
      case "extension.pair.resolved":
        window.dispatchEvent(
          new CustomEvent("qioqio:extension-pair-resolved", { detail: ev.payload }),
        );
        break;
      default:
        break; // 未知事件类型：忽略（前端不猜测语义）
    }
  };

  const onState = (st: EventChannelState) => {
    const s = useQio.getState();
    if (st === "idle") return;
    if (s.connection === st) return;
    useQio.setState({ connection: st, lastSyncAt: st === "open" ? Date.now() : s.lastSyncAt });
    if (st === "open") void refreshAll();
  };

  const channel = new RuntimeEventChannel({ onEvent: handle, onState });
  activeChannel = channel;
  channel.start();
  void refreshAll();

  // SSE 不可用时的轮询兜底（8s 轻 + 60s 全量）。
  const poll = window.setInterval(() => {
    const st = useQio.getState().connection;
    if (st === "open") return;
    void refreshBridgeFromHost().then(() => {
      void refreshStatus();
      void refreshRequests();
    });
  }, POLL_MS);
  const fullPoll = window.setInterval(() => {
    if (useQio.getState().connection === "open") return;
    void refreshAll();
  }, FULL_POLL_MS);

  return () => {
    if (activeChannel === channel) activeChannel = null;
    channel.stop();
    window.clearInterval(poll);
    window.clearInterval(fullPoll);
    if (timer !== undefined) window.clearTimeout(timer);
  };
}

/**
 * 「已保存 → 已验证」闭环（DESIGN.md §5.3）：真实请求命中后端规则后，
 * 用事件 payload（requestId/ruleId/ruleName/agentId）兑现该 Agent 的待验证 commit。
 * payload 字段缺失时保守放弃（不伪造验证）。
 */
function verifyCommit(ev: RuntimeEvent, requests: import("@/data/types").RequestLog[]) {
  if (ev.type !== "request.completed") return;
  const p = ev.payload ?? {};
  const agentId = typeof p["agentId"] === "string" ? p["agentId"] : ev.agentId;
  const requestId = typeof p["requestId"] === "string" ? p["requestId"] : ev.requestId;
  if (!agentId || !requestId) return;
  const s = useQio.getState();
  const c = s.commits[agentId];
  if (!c || c.verifiedReqId) return;
  const req = requests.find((r) => r.id === requestId);
  const ownRuleId = agentRuleId(agentId);
  const hitRuleId = typeof p["ruleId"] === "string" ? p["ruleId"] : (req?.ruleId ?? "");
  const hitRuleName =
    typeof p["ruleName"] === "string" ? p["ruleName"] : (req?.ruleName ?? "未知规则");
  useQio.setState({
    commits: {
      ...s.commits,
      [agentId]: {
        ...c,
        verifiedReqId: requestId,
        verifiedAt: ev.at,
        verifiedRule: hitRuleName,
        expected: hitRuleId === ownRuleId || (req?.ruleId ?? "") === ownRuleId,
      },
    },
  });
}
