/**
 * canonical API 类型 → UI view-model 兼容适配层。
 *
 * 页面文件本步不改：仍读取原型时代的 `Agent.access`、`RequestLog.app/action/final`、
 * `Settings.port/accessMode`、`Provider.latency`、`HostEntry` 等字段。本文件把 daemon
 * 返回的 canonical 结构（schema.ts）映射成这些 view-model，并尽量携带 canonical
 * 原始字段（ingressSources/stableKey/usage/…）供下一步页面接入直接消费。
 *
 * 原则（00-ui-migration-map.md §2）：
 * - `access="system-proxy"` ⇐ ingressSources 含 system_proxy；`"env-proxy"` ⇐ 含 cli_wrapper|console_launch；
 * - `Settings.accessMode` 由 ingress 派生；`Settings.port` 由 ports.frontend 派生（7890 语义已删除）；
 * - 不伪造任何观测数据：无数据的数值字段填 0/空数组，而不是编造样本。
 */

import {
  DEFAULT_PORTS,
  type AppSettings,
  type BypassSnapshot,
  type BypassRule,
  type CanonicalAgent,
  type Endpoint,
  type IngressState,
  type Provider,
  type RequestLog as CanonicalRequestLog,
  type Rule,
  type RuntimeStatus,
  type UnknownProcess,
} from "./schema";
import type {
  Agent,
  Attribution,
  DiagEvent,
  Discovery,
  HostEntry,
  ProxyService,
  RequestLog,
  Settings,
  Strategy,
} from "@/data/types";

/* ---------------------------------- Agent --------------------------------- */

const ATTRIBUTION_SOURCE_LABEL: Record<string, string> = {
  console_launch: "控制台启动（权威）",
  cli_wrapper: "CLI Shell 集成",
  network_extension: "Network Extension",
  network_extension_audit_token: "Network Extension 审计",
  socket_attribution: "连接四元组归因（尽力）",
  site_adapter: "站点域名归因（尽力）",
  manual: "手动登记",
  unknown: "无可靠信号",
};

function discoveryOf(a: CanonicalAgent): Discovery {
  if (a.kind === "web") return "web-site";
  if (a.attribution.source === "manual" || a.kind === "custom") return "manual";
  if (a.kind === "unknown") return "unattributed";
  if (a.kind === "app") return "installed-app";
  return "cli-found";
}

function attributionConfidence(c: CanonicalAgent["attribution"]["confidence"]): Attribution {
  if (c === "authoritative") return "high";
  if (c === "best_effort") return "medium";
  return "unknown";
}

/** canonical → UI view-model（demo 数据不含 canonical 字段时各适配函数同样适用其子集）。 */
export function agentFromCanonical(a: CanonicalAgent): Agent {
  const hasSystemProxy = a.ingressSources.includes("system_proxy");
  const hasLauncher = a.ingressSources.includes("cli_wrapper") || a.ingressSources.includes("console_launch");
  return {
    id: a.id,
    name: a.name,
    kind: a.kind,
    discovery: discoveryOf(a),
    path: a.path,
    bundleId: a.bundleId,
    // 兼容字段（deprecated）：由 ingressSources 派生；无任何入口时按系统代理展示。
    access: hasSystemProxy ? "system-proxy" : hasLauncher ? "env-proxy" : "system-proxy",
    running: a.running,
    pids: a.pids,
    lastUsedAt: a.lastUsedAt,
    attribution: attributionConfidence(a.attribution.confidence),
    attributionMethod: ATTRIBUTION_SOURCE_LABEL[a.attribution.source] ?? a.attribution.source,
    pinned: a.pinned,
    hiddenFromDock: a.hiddenFromDock,
    endpoint: a.endpoint ?? "",
    apiPath: a.apiPath ?? "",
    nativeModels: a.nativeModels ?? [],
    currentModel: a.currentModel,
    currentModelSource: a.currentModelSource,
    // 模拟器专用权重：真实 Agent 恒 0（生产路径不参与任何随机生成）。
    weight: 0,
    // canonical 透传，供页面接入步直接使用。
    stableKey: a.stableKey,
    ingressSources: [...a.ingressSources],
    strategyOverride: a.strategyOverride,
    lastSeenAt: a.lastSeenAt,
    activeProfileId: a.activeProfileId,
    configSource: a.configSource,
    configHealth: a.configHealth,
    executableExists: a.executableExists,
    installState: a.installState,
    accessNote: a.accessNote,
    instances: a.instances,
    observedEndpoints: a.observedEndpoints,
    siteUrl: a.siteUrl,
    siteDomains: a.siteDomains,
    faviconUrl: a.faviconUrl,
    siteAdapterId: a.siteAdapterId,
    protocolCapability: a.protocolCapability,
    mitmAuthorized: a.mitmAuthorized,
    capabilityPolicy: a.capabilityPolicy,
  };
}

export function unknownFromCanonical(u: UnknownProcess): import("@/data/types").UnknownProcess {
  return {
    id: u.id,
    process: u.process,
    pid: u.pid,
    path: u.path,
    requests: u.requests,
    hosts: u.hosts,
    lastSeenAt: u.lastSeenAt,
    ignored: u.ignored,
    verificationLevel: u.verificationLevel,
    attributionSource: u.attributionSource,
    processStartTime: u.processStartTime,
    parentPid: u.parentPid,
    stableKey: u.stableKey,
    evidence: u.evidence,
  };
}

/* --------------------------------- Request -------------------------------- */

export function requestFromCanonical(r: CanonicalRequestLog): RequestLog {
  const streaming = r.status === "streaming";
  return {
    id: r.id,
    ts: r.ts,
    endAt: r.endAt ?? (streaming ? r.ts + 30_000 : r.ts),
    app: r.agentId ?? "unknown",
    processLabel: r.agentLabel,
    endpoint: r.host,
    path: r.path,
    originalModel: r.originalModel,
    actualModel: r.actualModel,
    provider: r.provider,
    ruleId: r.ruleId ?? "-",
    ruleName: r.ruleName ?? "未匹配",
    action: r.strategy,
    status: r.status,
    code: r.code,
    latency: r.latency ?? 0,
    ttft: r.ttft ?? 0,
    tokensIn: r.usage?.tokensIn ?? 0,
    tokensOut: r.usage?.tokensOut ?? 0,
    cached: r.usage?.cached ?? 0,
    bytes: r.bytes ?? 0,
    error: r.error,
    fallback: r.fallback,
    trace: r.trace,
    final: streaming
      ? { status: "streaming" }
      : { status: r.status, code: r.code, error: r.error },
    // canonical 透传。
    usage: r.usage,
    usageQuality: r.usage?.quality,
    hasUsage: r.usage != null,
    latencyMeasured: r.latency != null && r.latency > 0,
    ttftMeasured: r.ttft != null && r.ttft > 0,
    requestModified: r.requestModified,
    launchSessionId: r.launchSessionId,
    method: r.method,
    endpointId: r.endpointId,
    babelTele: r.babelTele,
    ingressTls: r.ingressTls,
    egressTlsProfile: r.egressTlsProfile,
    applicationAttribution: r.applicationAttribution,
    affinityInfo: r.affinityInfo,
    retryAttempts: r.retryAttempts,
    middlewareTrace: r.middlewareTrace,
    upstreamPath: r.upstreamPath,
    upstreamEpoch: r.upstreamEpoch,
    protocol: r.protocol,
    streaming: r.streaming,
    errorCategory: r.errorCategory,
    costEstimate: r.costEstimate,
    sessionId: r.sessionId,
    sessionSource: r.sessionSource,
    routingExplanation: r.routingExplanation,
    events: r.events,
  };
}

/* --------------------------------- Provider ------------------------------- */

export function providerFromCanonical(p: Provider) {
  return {
    ...p,
    // UI 必填数值字段：后端未上报时如实为 0；延迟历史序列后端暂不提供，保持空数组（不编造样本）。
    p50: p.p50 ?? 0,
    errRate: p.errRate ?? 0,
    latency: [] as number[],
    lastCheckAt: p.lastCheckAt ?? 0,
    price: p.price ?? ([0, 0] as [number, number]),
  };
}

export type UiProvider = ReturnType<typeof providerFromCanonical>;

/* --------------------------- Endpoint / Bypass ---------------------------- */

/**
 * UI 协议词表（data/types.ts Protocol）↔ 后端 adapter 词表（endpoints.py
 * ADAPTER_PROTOCOLS：openai_responses/openai_chat/openai_compat/
 * anthropic_messages/gemini）。两个方向都必须落在合法词表上：产出非法
 * adapter 会被 PUT /api/endpoints 以 400 "unsupported adapter" 拒绝。
 */
const ADAPTER_TO_PROTOCOL: Record<string, import("@/data/types").Protocol | undefined> = {
  anthropic_messages: "anthropic",
  anthropic: "anthropic",
  openai_chat: "openai-chat",
  openai_responses: "openai-responses",
  openai_compat: "openai-compat",
  gemini: "gemini",
  custom_web: "custom-web",
};

const PROTOCOL_TO_ADAPTER: Record<import("@/data/types").Protocol, string> = {
  anthropic: "anthropic_messages",
  "openai-chat": "openai_chat",
  "openai-responses": "openai_responses",
  "openai-compat": "openai_compat",
  gemini: "gemini",
  "custom-web": "custom_web",
};

export function endpointToHostEntry(e: Endpoint): HostEntry {
  return {
    id: e.id,
    host: e.hosts.join(","),
    protocol: ADAPTER_TO_PROTOCOL[e.adapter],
    enabled: e.enabled,
    builtin: !e.custom,
    note: e.provider,
  };
}

export function hostEntriesToEndpoints(entries: HostEntry[], previous: Endpoint[]): Endpoint[] {
  return entries.map((entry) => {
    const prev = previous.find((p) => p.id === entry.id);
    const adapterKey = entry.protocol ? PROTOCOL_TO_ADAPTER[entry.protocol] : undefined;
    return {
      id: entry.id,
      hosts: entry.host.split(",").map((h) => h.trim()).filter(Boolean),
      ports: prev?.ports ?? [],
      protocols: prev?.protocols ?? ["https"],
      adapter: adapterKey ?? prev?.adapter ?? "openai_chat",
      routes: prev?.routes ?? [],
      enabled: entry.enabled,
      custom: entry.builtin ? false : (prev?.custom ?? true),
    };
  });
}

const GLOBAL_BYPASS_PREFIX = "global:";

export function bypassToHostEntries(snapshot: BypassSnapshot): HostEntry[] {
  const globals: HostEntry[] = snapshot.global.map((host) => ({
    id: `${GLOBAL_BYPASS_PREFIX}${host}`,
    host,
    enabled: true,
    builtin: false,
    note: "全局绕过（pre-TLS）",
  }));
  const endpoints: HostEntry[] = snapshot.endpoints.map((r) => ({
    id: r.id,
    host: r.host ?? "",
    enabled: r.enabled,
    builtin: false,
    note: r.reason ?? (r.paths?.length ? `路径：${r.paths.join(" ")}` : undefined),
  }));
  return [...globals, ...endpoints];
}

export function hostEntriesToBypass(entries: HostEntry[], previous: BypassSnapshot): BypassSnapshot {
  const globals = entries
    .filter((e) => e.id.startsWith(GLOBAL_BYPASS_PREFIX))
    .map((e) => (e.enabled ? e.host : ""))
    .filter(Boolean);
  const seenGlobal = new Set(globals);
  const endpointEntries = entries.filter((e) => !e.id.startsWith(GLOBAL_BYPASS_PREFIX));
  const endpoints: BypassRule[] = endpointEntries.map((e) => {
    const prev = previous.endpoints.find((p) => p.id === e.id);
    return prev
      ? {
          ...prev,
          host: e.host,
          enabled: e.enabled,
          reason: e.note ?? prev.reason,
        }
      : {
          id: e.id,
          scope: "endpoint" as const,
          host: e.host,
          policy: "bypass" as const,
          enabled: e.enabled,
          reason: e.note,
        };
  });
  return {
    global: [...new Set([...globals, ...previous.global.filter((h) => seenGlobal.has(h))])],
    endpoints,
    apps: previous.apps,
  };
}

/* ---------------------------------- Rules --------------------------------- */

export function rulesFromCanonical(rules: Rule[]) {
  // 后端按 order 升序返回；UI 数组顺序即优先级（default 固定最后）。
  const sorted = [...rules].sort((a, b) => a.order - b.order);
  return sorted.map((r) => ({
    id: r.id,
    name: r.name,
    enabled: r.enabled,
    origin: r.origin,
    match: r.match,
    action: r.action,
    hits24h: r.hits24h,
    lastHitAt: r.lastHitAt,
    updatedAt: r.updatedAt,
  }));
}

export function ruleToCreatePayload(r: Omit<import("@/data/types").Rule, "order" | "updatedAt">) {
  return {
    id: r.id,
    name: r.name,
    enabled: r.enabled,
    origin: r.origin,
    match: r.match,
    action: r.action,
  };
}

/* --------------------------------- Settings ------------------------------- */

export const LEGACY_DEFAULT_SETTINGS: Omit<
  Settings,
  "port" | "accessMode" | "ports" | "ingress"
> = {
  launchAtLogin: true,
  closeBehavior: "hide",
  appearance: "system",
  menubarIcon: true,
  storeBodies: false,
  logRetention: 7,
  logStorageLimitMb: 5120,
  redact: true,
  devMode: false,
  timeout: 120,
  retries: 1,
  concurrency: 16,
  telemetry: false,
  httpsInspection: true,
  trafficMode: "normal_routing" as const,
};

/** canonical AppSettings → UI 兼容 Settings（accessMode/port 为派生的 deprecated 字段）。 */
export function settingsFromCanonical(s: AppSettings | null): Settings {
  const ports = s?.ports ?? DEFAULT_PORTS;
  const ingress = s?.ingress ?? [];
  return {
    ...(s
      ? {
          launchAtLogin: s.launchAtLogin,
          closeBehavior: s.closeBehavior,
          appearance: s.appearance,
          menubarIcon: s.menubarIcon,
          storeBodies: s.storeBodies,
          logRetention: s.logRetention,
          logStorageLimitMb: s.logStorageLimitMb ?? 5120,
          redact: s.redact,
          // 旧版 daemon 不回显 devMode → 视为关闭。
          devMode: s.devMode ?? false,
          timeout: s.timeout,
          retries: s.retries,
          concurrency: s.concurrency,
          telemetry: s.telemetry,
          httpsInspection: s.httpsInspection,
          trafficMode: s.trafficMode ?? "normal_routing",
        }
      : LEGACY_DEFAULT_SETTINGS),
    // deprecated 兼容派生：接入方式可并存，单选值仅供旧页面展示。
    accessMode: ingress.some((i) => i.mode === "system_proxy" && i.enabled) ? "system" : "cli",
    port: ports.frontend,
    ports,
    ingress,
    babelTeleAgents: s?.babelTeleAgents ?? {},
    babelTeleOptions: s?.babelTeleOptions ?? {
      compressionBackend: "deterministic",
      llmMinSegmentTokens: 2000,
    },
  };
}

/** canonical /api/config → UI 兼容 Settings（仅端口与接入部分）。 */
export function mergeConfigIntoSettings(s: Settings, config: { ports?: AppSettings["ports"]; ingress?: IngressState[] }): Settings {
  return {
    ...s,
    ports: config.ports ?? s.ports,
    ingress: config.ingress ?? s.ingress,
    port: (config.ports ?? s.ports).frontend,
    accessMode: (config.ingress ?? s.ingress).some((i) => i.mode === "system_proxy" && i.enabled)
      ? "system"
      : "cli",
  };
}

/* ------------------------- Runtime / proxy 派生状态 ------------------------ */

export type UiGatewayState = {
  status: "running" | "starting" | "unresponsive" | "stopped";
  startedAt: number;
  step?: string;
};

export type UiProxyState = {
  status: "active" | "inactive" | "conflict" | "temp-restored";
  current: ProxyService[];
  backup: ProxyService[];
  backupAt: number;
  changedAt?: number;
};

export function gatewayFromRuntime(rt: RuntimeStatus | null, lastStartedAt: number): UiGatewayState {
  if (!rt) return { status: "stopped", startedAt: 0 };
  const listening = rt.gateway.state === "ok" || rt.gateway.state === "degraded";
  if (!listening) {
    return {
      status: rt.phase === "stopping" ? "starting" : "stopped",
      startedAt: 0,
      step: rt.gateway.state === "degraded" ? "Gateway 降级" : undefined,
    };
  }
  return {
    status: "running",
    startedAt: lastStartedAt || 0,
    step: rt.gateway.state === "degraded" ? "Gateway 降级（部分功能不可用）" : undefined,
  };
}

/** Snapshot.services → 原型 ProxyService 行（http/https/socks/pac/bypass 展示字符串）。 */
export function proxyRows(snapshot: { services: { name: string; config: Record<string, unknown> }[] } | null): ProxyService[] {
  if (!snapshot) return [];
  const fmt = (v: unknown): string => {
    if (v == null || v === false || v === "") return "关闭";
    if (typeof v === "string") return v;
    try {
      return JSON.stringify(v);
    } catch {
      return String(v);
    }
  };
  // services 缺席（如后端降级形状）按空快照处理，不抛异常。
  return (snapshot.services ?? []).map((svc) => {
    const cfg = svc.config ?? {};
    const httpEnable = cfg["HTTPEnable"] ?? cfg["httpEnable"];
    const httpsEnable = cfg["HTTPSEnable"] ?? cfg["httpsEnable"];
    const httpPort = cfg["HTTPPort"] ?? cfg["httpPort"];
    const httpsPort = cfg["HTTPSPort"] ?? cfg["httpsPort"];
    const socksPort = cfg["SOCKSPort"] ?? cfg["socksPort"];
    const pac = cfg["ProxyAutoConfigEnable"] ?? cfg["proxyAutoConfigEnable"] ? (cfg["ProxyAutoConfigURL"] as string) : null;
    return {
      name: svc.name,
      http: httpEnable ? `127.0.0.1:${fmt(httpPort)}` : "关闭",
      https: httpsEnable ? `127.0.0.1:${fmt(httpsPort)}` : "关闭",
      socks: socksPort ? `127.0.0.1:${fmt(socksPort)}` : "关闭",
      pac: pac ? fmt(pac) : "关闭",
      bypass: fmt(cfg["ExceptionsList"] ?? cfg["exceptionsList"] ?? "—"),
    };
  });
}

export function proxyFromRuntime(
  rt: RuntimeStatus | null,
  current: ProxyService[] | null,
  backup: ProxyService[] | null,
  backupAt: number,
): UiProxyState {
  const externalChange = rt?.systemProxy.externalChange || rt?.phase === "external_change";
  const status: UiProxyState["status"] = externalChange
    ? "conflict"
    : rt?.systemProxy.state === "ok"
      ? "active"
      : "inactive";
  return {
    status,
    current: current ?? [],
    backup: backup ?? [],
    backupAt,
    changedAt: externalChange ? Date.now() : undefined,
  };
}

/* ------------------------------ Diagnostic -------------------------------- */

export function diagFromCanonical(e: import("./schema").DiagnosticEvent): DiagEvent {
  return { id: e.id, at: e.at, level: e.level, kind: e.kind, title: e.title, detail: e.detail };
}

/* ---------------------------- strategy helpers ---------------------------- */

export function strategyEqual(a: Strategy, b: Strategy): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "route" && b.kind === "route") {
    return (
      a.model === b.model && a.provider === b.provider && a.fallbackProvider === b.fallbackProvider
    );
  }
  return true;
}
