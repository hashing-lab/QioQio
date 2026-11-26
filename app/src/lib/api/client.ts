/**
 * 统一 typed API client（08_STAGE_7 D / docs/implementation/00-api-contract.md §3）。
 *
 * 统一处理：错误分类（ApiError）、超时（AbortController）、取消（外部 signal）、
 * 重试（仅幂等 GET，网络/超时/503）、契约版本校验、loading 由调用方（store/server slice）管理。
 * 后端是唯一事实来源：本 client 不做任何本地推断，不缓存权威状态。
 */

import { buildRequest, getBridge, refreshBridgeFromHost } from "./bridge";
import {
  CONTRACT_VERSION,
  type AgentProfile,
  type AgentTemplateRecord,
  type ApiErrorBody,
  type CanonicalAgent,
  type AppConfig,
  type AppSettings,
  type BypassRule,
  type BypassSnapshot,
  type ConflictAction,
  type DiagnosticsCheckResult,
  type DiagnosticEvent,
  type DryRunInput,
  type Endpoint,
  type EnvCheckResult,
  type GatewayTestRequestResult,
  type IngressMode,
  type LaunchSession,
  type LegacyHealth,
  type Model,
  type ObservedSiteCandidate,
  type OnboardingBackupResult,
  type PathInspectResult,
  type PolicyDecision,
  type ProxySnapshot,
  type Provider,
  type ProviderTestResult,
  type RecoverySnapshot,
  type RequestsPage,
  type RequestsQuery,
  type Rule,
  type RuntimeStatus,
  type StorageClearResult,
  type StorageStats,
  type TakeoverResult,
  type UnknownProcess,
  type UsageQuery,
  type UsageReport,
  type WebProtocolCapability,
} from "./schema";

export type ApiErrorKind =
  | "network"
  | "timeout"
  | "http"
  | "contract"
  | "aborted"
  | "invalid_response";

export class ApiError extends Error {
  readonly kind: ApiErrorKind;
  readonly status?: number;
  /** 后端 `{error, detail}` 中的机器码，如 "restart_required"、"launch_pool_exhausted"。 */
  readonly code?: string;
  readonly detail?: string;

  constructor(kind: ApiErrorKind, message: string, opts?: { status?: number; code?: string; detail?: string }) {
    super(message);
    this.name = "ApiError";
    this.kind = kind;
    this.status = opts?.status;
    this.code = opts?.code;
    this.detail = opts?.detail;
  }

  get userMessage(): string {
    if (this.kind === "network") return "无法连接本机后台服务（127.0.0.1）";
    if (this.kind === "timeout") return "后台服务响应超时";
    if (this.kind === "aborted") return "请求已取消";
    if (this.detail) return `${this.message}${this.detail ? `：${this.detail}` : ""}`;
    return this.message;
  }
}

type RequestOptions = {
  method?: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  body?: unknown;
  query?: Record<string, string | number | boolean | undefined>;
  /** 单次请求超时（ms）；默认 10s，SSE/长操作自行覆盖。 */
  timeoutMs?: number;
  signal?: AbortSignal;
  /** 幂等请求失败时可重试；非幂等（POST/PATCH/…）一律不重试。 */
  retry?: number;
};

const DEFAULT_TIMEOUT_MS = 10_000;
const RETRYABLE_STATUS = new Set([502, 503, 504]);

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const t = setTimeout(resolve, ms);
    signal?.addEventListener(
      "abort",
      () => {
        clearTimeout(t);
        reject(new DOMException("Aborted", "AbortError"));
      },
      { once: true },
    );
  });
}

function buildUrl(path: string, query?: RequestOptions["query"]): string {
  if (!query) return path;
  const search = new URLSearchParams();
  for (const [k, v] of Object.entries(query)) {
    if (v !== undefined) search.set(k, String(v));
  }
  const qs = search.toString();
  return qs ? `${path}?${qs}` : path;
}

export async function apiRequest<T = unknown>(path: string, opts: RequestOptions = {}): Promise<T> {
  const method = opts.method ?? "GET";
  const idempotent = method === "GET";
  const maxRetry = opts.retry ?? (idempotent ? 2 : 0);
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS;

  let lastError: ApiError | undefined;
  let bridgeRefreshedOn401 = false;
  for (let attempt = 0; attempt <= maxRetry; attempt++) {
    const composite = new AbortController();
    const timer = setTimeout(() => composite.abort(), timeoutMs);
    const onOuterAbort = () => composite.abort();
    if (opts.signal?.aborted) {
      clearTimeout(timer);
      throw new ApiError("aborted", "请求已取消");
    }
    opts.signal?.addEventListener("abort", onOuterAbort, { once: true });
    try {
      const { url, init } = buildRequest(buildUrl(path, opts.query), {
        method,
        headers: opts.body !== undefined ? { "Content-Type": "application/json" } : undefined,
        body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
        signal: composite.signal,
      });
      const doFetch = getBridge().fetch;
      const res = doFetch
        ? await doFetch({ url, init })
        : await fetch(url, init);

      if (!res.ok) {
        if (res.status === 401 && !bridgeRefreshedOn401) {
          bridgeRefreshedOn401 = true;
          if (await refreshBridgeFromHost()) {
            attempt--;
            continue;
          }
        }
        let errBody: ApiErrorBody = {};
        try {
          errBody = (await res.json()) as ApiErrorBody;
        } catch {
          /* 非 JSON 错误体 */
        }
        const err = new ApiError("http", errBody.error || `HTTP ${res.status}`, {
          status: res.status,
          code: errBody.error,
          detail: errBody.detail,
        });
        if (idempotent && RETRYABLE_STATUS.has(res.status) && attempt < maxRetry) {
          lastError = err;
          continue;
        }
        throw err;
      }

      if (res.status === 204) return undefined as T;
      const text = await res.text();
      if (!text) return undefined as T;
      let json: unknown;
      try {
        json = JSON.parse(text);
      } catch {
        throw new ApiError("invalid_response", "后台返回了非 JSON 响应");
      }
      // 契约版本校验（允许 legacy 端点暂缺该字段；显式存在且 ≠1 才拒绝）。
      if (json && typeof json === "object" && "contractVersion" in json) {
        const v = (json as { contractVersion: unknown }).contractVersion;
        if (v !== CONTRACT_VERSION) {
          throw new ApiError("contract", `契约版本不匹配：期望 ${CONTRACT_VERSION}，收到 ${String(v)}`);
        }
      }
      return json as T;
    } catch (e) {
      if (e instanceof ApiError) {
        if (e.kind === "contract" || e.kind === "invalid_response") throw e;
        lastError = e;
      } else if (e instanceof DOMException && e.name === "AbortError") {
        if (opts.signal?.aborted) throw new ApiError("aborted", "请求已取消");
        lastError = new ApiError("timeout", `后台响应超过 ${timeoutMs}ms`);
      } else if (e instanceof TypeError) {
        // fetch 网络层失败（连接拒绝/DNS）。
        lastError = new ApiError("network", e.message || "网络错误");
      } else {
        throw e;
      }
      if (attempt >= maxRetry) break;
      await sleep(300 * 2 ** attempt, opts.signal);
    } finally {
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", onOuterAbort);
    }
  }
  throw lastError ?? new ApiError("network", "请求失败");
}

/* ------------------------------------------------------------------ */
/* §3.1 系统 / 状态 / 配置                                             */
/* ------------------------------------------------------------------ */

export const api = {
  health: (signal?: AbortSignal) => apiRequest<LegacyHealth>("/api/health", { signal }),

  status: (signal?: AbortSignal) => apiRequest<RuntimeStatus>("/api/status", { signal }),

  getConfig: (signal?: AbortSignal) => apiRequest<AppConfig>("/api/config", { signal }),

  patchConfig: (patch: Partial<AppConfig>) => apiRequest<AppConfig>("/api/config", { method: "PATCH", body: patch }),

  /** socksEnabled 后端接受（control.py _patch_config），UI 暂无开关入口；文档经
   *  config.json / PATCH /api/config 说明。 */
  patchPorts: (ports: Partial<{ frontend: number; gateway: number; socks: number; socksEnabled: boolean; launchPool: [number, number]; upstream: string }>) =>
    apiRequest<AppConfig>("/api/config", { method: "PATCH", body: { ports } }),

  shutdown: () => apiRequest<{ status: "shutting_down" }>("/api/shutdown", { method: "POST", timeoutMs: 3000 }),

  /* §3.2 接入 / 系统代理 */

  ingress: (signal?: AbortSignal) =>
    apiRequest<{ ingress: import("./schema").IngressState[] }>("/api/ingress", { signal }),

  patchIngress: (mode: IngressMode, enabled: boolean) =>
    apiRequest<import("./schema").IngressState[]>(`/api/ingress/${mode}`, { method: "PATCH", body: { enabled } }),

  takeover: (dryRun?: boolean) =>
    apiRequest<TakeoverResult>("/api/takeover", { method: "POST", body: { dryRun }, timeoutMs: 30_000 }),

  proxyRestore: () =>
    apiRequest<{ restored: boolean; network: string[] }>("/api/proxy/restore", { method: "POST", timeoutMs: 30_000 }),

  proxyRetake: () =>
    apiRequest<RuntimeStatus["systemProxy"]>("/api/proxy/retake", { method: "POST", timeoutMs: 30_000 }),

  // daemon（与归档 control.py `_proxy_current/_proxy_backup` 语义一致）返回
  // 信封 `{"current": …}` / `{"backup": …, "journalPhase": …}`；无值时归一为
  // null——直接把信封当快照会让 proxyRows 在 `.services` 上抛 TypeError，
  // 把整个 refreshStatus 炸掉（runtime 写不进 store，状态胶囊恒「已停止」）。
  proxyCurrent: async (signal?: AbortSignal): Promise<ProxySnapshot | null> => {
    const payload = await apiRequest<{ current: ProxySnapshot | null }>("/api/proxy/current", { signal });
    return payload.current ?? null;
  },

  proxyBackup: async (signal?: AbortSignal): Promise<ProxySnapshot | null> => {
    const payload = await apiRequest<{ backup: ProxySnapshot | null }>("/api/proxy/backup", { signal });
    return payload.backup ?? null;
  },

  resolveConflict: (action: ConflictAction, confirm?: boolean) =>
    apiRequest<{ ok: boolean }>("/api/proxy/conflict/resolve", {
      method: "POST",
      body: confirm === undefined ? { action } : { action, confirm },
      timeoutMs: 30_000,
    }),

  /* §3.3 Agent / 发现 / 应用 */

  discovery: (signal?: AbortSignal) =>
    apiRequest<{ applications: CanonicalAgent[] }>("/api/discovery", { signal, retry: 1 }),

  agentTemplates: (signal?: AbortSignal) =>
    apiRequest<{ templates: AgentTemplateRecord[] }>("/api/agents/templates", { signal, retry: 1 }),

  observedSites: (signal?: AbortSignal) =>
    apiRequest<{ sites: ObservedSiteCandidate[] }>("/api/agents/observed-sites", { signal, retry: 1 }),

  ignoreObservedSite: (canonicalHost: string, ignored = true) =>
    apiRequest<{ ok: true; canonicalHost: string; ignored: boolean }>(
      "/api/agents/observed-sites/ignore",
      { method: "POST", body: { canonicalHost, ignored } },
    ),

  inspectAgentPath: (path: string) =>
    apiRequest<PathInspectResult>("/api/agents/inspect-path", { method: "POST", body: { path } }),

  createApplication: (body: {
    name: string;
    kind: "app" | "cli" | "web" | "custom";
    path: string;
    bundleId?: string;
    endpoint?: string;
    siteUrl?: string;
    siteDomains?: string[];
    faviconUrl?: string;
    siteAdapterId?: string;
    protocolCapability?: WebProtocolCapability;
    mitmAuthorized?: boolean;
    capabilityPolicy?: string;
    templateId?: string;
  }) => apiRequest<{ application: CanonicalAgent }>("/api/applications", { method: "POST", body }),

  application: (id: string) => apiRequest<{ application: CanonicalAgent }>(`/api/applications/${encodeURIComponent(id)}`),

  /**
   * 契约请求体为 `{strategy}`（canonical）；迁移期也接受 legacy `{policy}`。
   * `pinned` / `hiddenFromDock` / `name` / `capabilityPolicy` / `mitmAuthorized` 等为 Agent 扩展字段。
   */
  patchApplication: (
    id: string,
    patch: {
      strategy?: import("./schema").Strategy;
      policy?: "inherit" | "bypass_llm" | "bypass_all";
      pinned?: boolean;
      hiddenFromDock?: boolean;
      name?: string;
      capabilityPolicy?: string;
      mitmAuthorized?: boolean;
      siteUrl?: string;
      siteDomains?: string[];
    },
  ) => apiRequest<{ application: CanonicalAgent }>(`/api/applications/${encodeURIComponent(id)}`, { method: "PATCH", body: patch }),

  deleteApplication: (id: string) =>
    apiRequest<{ deleted: boolean }>(`/api/applications/${encodeURIComponent(id)}`, { method: "DELETE" }),

  agentProfiles: (signal?: AbortSignal) =>
    apiRequest<{ profiles: AgentProfile[] }>("/api/agents/profiles", { signal }),

  saveAgentProfile: (body: { id?: string; name: string; agentId?: string; strategy: import("./schema").Strategy; description?: string }) =>
    apiRequest<{ profile: AgentProfile }>("/api/agents/profiles", { method: "POST", body }),

  deleteAgentProfile: (id: string) =>
    apiRequest<{ deleted: boolean }>(`/api/agents/profiles/${encodeURIComponent(id)}`, { method: "DELETE" }),

  applyAgentProfile: (agentId: string, profileId: string | null) =>
    apiRequest<{ application: CanonicalAgent }>(`/api/applications/${encodeURIComponent(agentId)}/profile`, {
      method: "POST",
      body: { profileId },
    }),

  unknownAgents: (signal?: AbortSignal) => apiRequest<UnknownProcess[]>("/api/agents/unknown", { signal }),

  /** 默认 ignored=true；{"ignored": false} 为「取消忽略」（control.py 支持双向）。 */
  ignoreUnknown: (id: string, ignored = true) =>
    apiRequest<{ ok: true }>(`/api/agents/unknown/${encodeURIComponent(id)}/ignore`, {
      method: "POST",
      body: { ignored },
    }),

  convertUnknown: (id: string, body: { name?: string; kind?: "app" | "cli" | "custom"; bypass?: boolean }) =>
    apiRequest<{ application: CanonicalAgent }>(`/api/agents/unknown/${encodeURIComponent(id)}/convert`, { method: "POST", body }),

  /* §3.4 Launch Session */

  launchSessions: (signal?: AbortSignal) => apiRequest<{ sessions: LaunchSession[] }>("/api/launch", { signal }),

  launchSession: (id: string) => apiRequest<LaunchSession>(`/api/launch/${encodeURIComponent(id)}`),

  launch: (body: { executable: string; args?: string[]; cwd?: string; environment?: Record<string, string>; name?: string }) =>
    apiRequest<LaunchSession>("/api/launch", { method: "POST", body, timeoutMs: 30_000 }),

  stopLaunch: (id: string) =>
    apiRequest<LaunchSession>(`/api/launch/${encodeURIComponent(id)}/stop`, { method: "POST", timeoutMs: 30_000 }),

  /* §3.5 Endpoint Registry */

  endpoints: (signal?: AbortSignal) =>
    apiRequest<{ endpoints: Endpoint[]; version: number }>("/api/endpoints", { signal }),

  putEndpoints: (endpoints: Endpoint[]) => apiRequest<unknown>("/api/endpoints", { method: "PUT", body: { endpoints } }),

  createEndpoint: (endpoint: Endpoint) => apiRequest<Endpoint>("/api/endpoints", { method: "POST", body: endpoint }),

  patchEndpoint: (id: string, patch: Partial<Endpoint>) =>
    apiRequest<Endpoint>(`/api/endpoints/${encodeURIComponent(id)}`, { method: "PATCH", body: patch }),

  deleteEndpoint: (id: string) =>
    apiRequest<unknown>(`/api/endpoints/${encodeURIComponent(id)}`, { method: "DELETE" }),

  /* §3.5.1 Custom Web/LLM Protocols */

  customProtocols: (signal?: AbortSignal) =>
    apiRequest<import("./schema").CustomProtocolsResponse>("/api/custom-protocols", { signal }),

  upsertCustomProtocol: (protocol: import("./schema").CustomProtocolSpec, syncEndpoint = true) =>
    apiRequest<{
      version: number;
      protocol: import("./schema").CustomProtocolSpec;
      endpointsSynced: number;
    }>("/api/custom-protocols", {
      method: "POST",
      body: { protocol, syncEndpoint },
    }),

  importCustomProtocols: (payload: string | Record<string, unknown> | unknown[], syncEndpoints = true) =>
    apiRequest<{
      version: number;
      imported: number;
      protocols: import("./schema").CustomProtocolSpec[];
      endpointsSynced: number;
    }>("/api/custom-protocols/import", {
      method: "POST",
      body:
        typeof payload === "string"
          ? { json: payload, syncEndpoints }
          : Array.isArray(payload)
            ? { protocols: payload, syncEndpoints }
            : { ...payload, syncEndpoints },
    }),

  deleteCustomProtocol: (id: string, removeEndpoint = true) =>
    apiRequest<{ deleted: boolean; endpointRemoved: boolean }>(
      `/api/custom-protocols/${encodeURIComponent(id)}${removeEndpoint ? "?removeEndpoint=true" : ""}`,
      { method: "DELETE" },
    ),

  /* §3.6 Bypass Rules */

  bypass: (signal?: AbortSignal) => apiRequest<BypassSnapshot>("/api/bypass", { signal }),

  putBypass: (snapshot: BypassSnapshot) => apiRequest<unknown>("/api/bypass", { method: "PUT", body: snapshot }),

  createBypassRule: (rule: BypassRule) => apiRequest<BypassRule>("/api/bypass", { method: "POST", body: rule }),

  patchBypass: (id: string, patch: Partial<BypassRule>) =>
    apiRequest<BypassRule>(`/api/bypass/${encodeURIComponent(id)}`, { method: "PATCH", body: patch }),

  deleteBypass: (id: string) =>
    apiRequest<unknown>(`/api/bypass/${encodeURIComponent(id)}`, { method: "DELETE" }),

  /* §3.7 有序路由规则 + dry-run */

  rules: (signal?: AbortSignal) => apiRequest<{ rules: Rule[] }>("/api/rules", { signal }),

  /** 后端回 {"rule": …}（201）；契约 §3.7。 */
  createRule: (rule: Pick<Rule, "id" | "name" | "enabled" | "origin" | "match" | "action">) =>
    apiRequest<{ rule: Rule }>("/api/rules", { method: "POST", body: rule }),

  /** 后端回 {"rule": …}；删除回 {"rule": null, "deleted": true}。 */
  patchRule: (id: string, patch: Partial<Omit<Rule, "order">>) =>
    apiRequest<{ rule: Rule }>(`/api/rules/${encodeURIComponent(id)}`, { method: "PATCH", body: patch }),

  deleteRule: (id: string) => apiRequest<unknown>(`/api/rules/${encodeURIComponent(id)}`, { method: "DELETE" }),

  reorderRules: (ids: string[]) => apiRequest<{ rules: Rule[] }>("/api/rules/reorder", { method: "POST", body: { ids } }),

  dryRun: (input: DryRunInput) => apiRequest<PolicyDecision>("/api/rules/dry-run", { method: "POST", body: input }),

  routingGroups: (signal?: AbortSignal) =>
    apiRequest<{ version: number; groups: import("./schema").RoutingGroup[] }>("/api/routing/groups", {
      signal,
    }),

  createRoutingGroup: (group: import("./schema").RoutingGroup) =>
    apiRequest<{ version: number; group: import("./schema").RoutingGroup }>("/api/routing/groups", {
      method: "POST",
      body: group,
    }),

  patchRoutingGroup: (id: string, patch: Partial<import("./schema").RoutingGroup>) =>
    apiRequest<{ version: number; group: import("./schema").RoutingGroup }>(
      `/api/routing/groups/${encodeURIComponent(id)}`,
      { method: "PATCH", body: patch },
    ),

  deleteRoutingGroup: (id: string, force?: boolean) =>
    apiRequest<{ ok: true; version: number }>(
      `/api/routing/groups/${encodeURIComponent(id)}${force ? "?force=true" : ""}`,
      { method: "DELETE" },
    ),

  intentConfig: (signal?: AbortSignal) =>
    apiRequest<{ version: number; intent: import("./schema").IntentRouterConfig }>("/api/routing/intent", {
      signal,
    }),

  putIntentConfig: (intent: import("./schema").IntentRouterConfig) =>
    apiRequest<{ version: number; intent: import("./schema").IntentRouterConfig }>("/api/routing/intent", {
      method: "PUT",
      body: { intent },
    }),

  explainRouting: (input: {
    groupId?: string;
    matchedRuleId?: string;
    agentId?: string;
    endpointId?: string;
    requestedModel?: string;
    requiredApiFamily?: string;
    requiredContextTokens?: number;
    reasoningEffort?: string;
    promptSnippet?: string;
    sessionId?: string;
    useIntent?: boolean;
  }) =>
    apiRequest<import("./schema").RoutingExplanation>("/api/routing/explain", {
      method: "POST",
      body: input,
    }),

  routingHealth: (signal?: AbortSignal) =>
    apiRequest<import("./schema").RoutingHealthResponse>("/api/routing/health", { signal }),

  clearRoutingSessions: (sessionId?: string) =>
    apiRequest<{ cleared: number; activeSessions: number }>("/api/routing/sessions/clear", {
      method: "POST",
      body: sessionId ? { sessionId } : {},
    }),

  simulateFailover: (input: {
    groupId: string;
    sessionId?: string;
    sourceAdapter?: string;
    hasToolCalls?: boolean;
    isIdempotent?: boolean;
    bytesDelivered?: number;
    simulatedFailures?: import("./schema").FailureKind[];
  }) =>
    apiRequest<import("./schema").RoutingExplanation>("/api/routing/simulate-failover", {
      method: "POST",
      body: input,
    }),

  middlewares: (signal?: AbortSignal) =>
    apiRequest<{ version: number; middlewares: import("./schema").MiddlewareSpec[] }>(
      "/api/middleware",
      { signal },
    ),

  upsertMiddleware: (spec: import("./schema").MiddlewareSpec) =>
    apiRequest<{ version: number; middleware: import("./schema").MiddlewareSpec }>(
      "/api/middleware",
      { method: "POST", body: spec },
    ),

  patchMiddleware: (id: string, patch: Partial<import("./schema").MiddlewareSpec>) =>
    apiRequest<{ version: number; middleware: import("./schema").MiddlewareSpec }>(
      `/api/middleware/${encodeURIComponent(id)}`,
      { method: "PATCH", body: patch },
    ),

  deleteMiddleware: (id: string) =>
    apiRequest<{ ok: true; version: number }>(
      `/api/middleware/${encodeURIComponent(id)}`,
      { method: "DELETE" },
    ),

  reorderMiddleware: (ids: string[]) =>
    apiRequest<{ version: number; middlewares: import("./schema").MiddlewareSpec[] }>(
      "/api/middleware/reorder",
      { method: "POST", body: { ids } },
    ),

  previewMiddleware: (input: {
    adapter?: string;
    headers?: Record<string, string>;
    body?: Record<string, unknown>;
  }) =>
    apiRequest<import("./schema").MiddlewarePreviewResult>("/api/middleware/preview", {
      method: "POST",
      body: input,
    }),

  hooks: (signal?: AbortSignal) =>
    apiRequest<{
      hooks: import("./schema").GatewayHookSpec[];
      recentDeliveries: import("./schema").HookDeliveryRecord[];
      stats: Record<string, import("./schema").HookStats>;
    }>("/api/hooks", { signal }),

  upsertHook: (spec: import("./schema").GatewayHookSpec) =>
    apiRequest<{ hook: import("./schema").GatewayHookSpec }>("/api/hooks", {
      method: "POST",
      body: spec,
    }),

  patchHook: (id: string, patch: Partial<import("./schema").GatewayHookSpec>) =>
    apiRequest<{ hook: import("./schema").GatewayHookSpec }>(
      `/api/hooks/${encodeURIComponent(id)}`,
      { method: "PATCH", body: patch },
    ),

  deleteHook: (id: string) =>
    apiRequest<{ ok: true }>(`/api/hooks/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  testHook: (input?: {
    event?: import("./schema").GatewayHookEvent;
    connectionId?: string;
    metadata?: Record<string, unknown>;
  }) =>
    apiRequest<{ deliveries: import("./schema").HookDeliveryRecord[] }>("/api/hooks/test", {
      method: "POST",
      body: input ?? {},
    }),

  plugins: (signal?: AbortSignal) =>
    apiRequest<{
      apiVersion: number;
      qioqioVersion: string;
      plugins: import("./schema").PluginRecord[];
      externalMcpServers: import("./schema").ExternalMcpServerConfig[];
      mcpBoundaryNote: string;
    }>("/api/plugins", { signal }),

  validatePlugin: (manifest: import("./schema").PluginManifest) =>
    apiRequest<import("./schema").PluginValidationResult>("/api/plugins/validate", {
      method: "POST",
      body: { manifest },
    }),

  installPlugin: (manifest: import("./schema").PluginManifest, config?: Record<string, unknown>) =>
    apiRequest<{ plugin: import("./schema").PluginRecord }>("/api/plugins/install", {
      method: "POST",
      body: { manifest, config: config ?? {} },
    }),

  enablePlugin: (id: string) =>
    apiRequest<{ plugin: import("./schema").PluginRecord }>(
      `/api/plugins/${encodeURIComponent(id)}/enable`,
      { method: "POST" },
    ),

  disablePlugin: (id: string) =>
    apiRequest<{ plugin: import("./schema").PluginRecord }>(
      `/api/plugins/${encodeURIComponent(id)}/disable`,
      { method: "POST" },
    ),

  configurePlugin: (id: string, config: Record<string, unknown>) =>
    apiRequest<{ plugin: import("./schema").PluginRecord }>(
      `/api/plugins/${encodeURIComponent(id)}/config`,
      { method: "PATCH", body: { config } },
    ),

  updatePlugin: (
    id: string,
    body: {
      manifest: import("./schema").PluginManifest;
      config?: Record<string, unknown>;
      simulateFailure?: boolean;
    },
  ) =>
    apiRequest<import("./schema").PluginUpdateOutcome>(
      `/api/plugins/${encodeURIComponent(id)}/update`,
      {
        method: "POST",
        body,
      },
    ),

  rollbackPlugin: (id: string) =>
    apiRequest<{ plugin: import("./schema").PluginRecord }>(
      `/api/plugins/${encodeURIComponent(id)}/rollback`,
      { method: "POST" },
    ),

  uninstallPlugin: (id: string) =>
    apiRequest<{ ok: true }>(`/api/plugins/${encodeURIComponent(id)}`, { method: "DELETE" }),

  upsertExternalMcp: (server: import("./schema").ExternalMcpServerConfig) =>
    apiRequest<{ server: import("./schema").ExternalMcpServerConfig }>(
      "/api/plugins/external-mcp",
      { method: "POST", body: server },
    ),

  deleteExternalMcp: (id: string) =>
    apiRequest<{ ok: true }>(`/api/plugins/external-mcp/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  policySnapshot: (signal?: AbortSignal) => apiRequest<Record<string, unknown>>("/api/policy", { signal }),

  /* §3.8 Provider / Model */

  models: (signal?: AbortSignal) => apiRequest<Record<string, unknown>>("/api/models", { signal }),

  putModels: (snapshot: Record<string, unknown>) => apiRequest<Record<string, unknown>>("/api/models", { method: "PUT", body: snapshot }),

  modelCatalog: (signal?: AbortSignal) => apiRequest<{ models: Model[] }>("/api/models/catalog", { signal }),

  patchModelCatalog: (models: Model[]) =>
    apiRequest<{ models: Model[] }>("/api/models/catalog", { method: "PATCH", body: { models } }),

  upsertModelCatalog: (model: Model) =>
    apiRequest<{ model: Model }>("/api/models/catalog", { method: "POST", body: model }),

  deleteModelCatalog: (id: string) =>
    apiRequest<{ ok: true }>(`/api/models/catalog/${encodeURIComponent(id)}`, { method: "DELETE" }),

  providers: (signal?: AbortSignal) => apiRequest<{ providers: Provider[] }>("/api/providers", { signal }),

  createProvider: (provider: Provider) => apiRequest<Provider>("/api/providers", { method: "POST", body: provider }),

  patchProvider: (id: string, patch: Partial<Provider>) =>
    apiRequest<Provider>(`/api/providers/${encodeURIComponent(id)}`, { method: "PATCH", body: patch }),

  deleteProvider: (id: string, force?: boolean) =>
    apiRequest<{ ok: true }>(
      `/api/providers/${encodeURIComponent(id)}${force ? "?force=true" : ""}`,
      { method: "DELETE" },
    ),

  /** Key 写入 macOS Keychain；204；不回显、不落盘、不进日志。 */
  putProviderKey: (id: string, key: string) =>
    apiRequest<undefined>(`/api/providers/${encodeURIComponent(id)}/key`, { method: "PUT", body: { key } }),

  deleteProviderKey: (id: string) =>
    apiRequest<undefined>(`/api/providers/${encodeURIComponent(id)}/key`, { method: "DELETE" }),

  testProvider: (id: string, model?: string) =>
    apiRequest<ProviderTestResult>(`/api/providers/${encodeURIComponent(id)}/test`, { method: "POST", body: { model }, timeoutMs: 30_000 }),

  discoverProviderModels: (id: string) =>
    apiRequest<ProviderTestResult>(`/api/providers/${encodeURIComponent(id)}/discover-models`, { method: "POST", body: {}, timeoutMs: 30_000 }),

  scanLocalProviders: () =>
    apiRequest<import("./schema").LocalProviderScanResult>("/api/providers/scan-local", {
      method: "POST",
      body: {},
      timeoutMs: 15_000,
    }),

  importLocalProviders: (payload: { scanId: string; itemIds: string[] }) =>
    apiRequest<import("./schema").LocalProviderImportResult>("/api/providers/scan-local/import", {
      method: "POST",
      body: payload,
      timeoutMs: 15_000,
    }),

  /* §3.8.1 Official Subscriptions (OAuth PKCE / Device Auth) */

  subscriptionAdapters: (signal?: AbortSignal) =>
    apiRequest<{ adapters: import("./schema").SubscriptionAdapterDescriptor[] }>(
      "/api/subscriptions/adapters",
      { signal },
    ),

  subscriptions: (signal?: AbortSignal) =>
    apiRequest<{ subscriptions: import("./schema").SubscriptionAccount[] }>("/api/subscriptions", { signal }),

  createSubscription: (body: {
    providerId?: string;
    adapterId?: string;
    label: string;
    enabled?: boolean;
    authMethod: import("./schema").SubscriptionAuthMethod;
    adapterConfig?: Record<string, string>;
    oauthAuthorizeUrl?: string;
    oauthTokenUrl?: string;
    deviceAuthUrl?: string;
    clientId?: string;
    scopes?: string[];
    availableModels?: string[];
  }) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>("/api/subscriptions", {
      method: "POST",
      body,
    }),

  patchSubscription: (
    id: string,
    patch: {
      label?: string;
      enabled?: boolean;
      availableModels?: string[];
      planType?: string;
      accountIdentity?: string;
      adapterConfig?: Record<string, string>;
    },
  ) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>(
      `/api/subscriptions/${encodeURIComponent(id)}`,
      { method: "PATCH", body: patch },
    ),

  deleteSubscription: (id: string) =>
    apiRequest<{ ok: true }>(`/api/subscriptions/${encodeURIComponent(id)}`, { method: "DELETE" }),

  startSubscriptionAuth: (id: string) =>
    apiRequest<import("./schema").DeviceAuthStartResponse>(
      `/api/subscriptions/${encodeURIComponent(id)}/auth/start`,
      { method: "POST", body: {}, timeoutMs: 30_000 },
    ),

  completeSubscriptionAuth: (
    id: string,
    body: {
      state?: string;
      code?: string;
      redirectUri?: string;
      deviceCode?: string;
      issuedClientId?: string;
      accountIdentity?: string;
      planType?: string;
    },
  ) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>(
      `/api/subscriptions/${encodeURIComponent(id)}/auth/complete`,
      { method: "POST", body, timeoutMs: 30_000 },
    ),

  refreshSubscription: (id: string) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>(
      `/api/subscriptions/${encodeURIComponent(id)}/refresh`,
      { method: "POST", body: {}, timeoutMs: 30_000 },
    ),

  discoverSubscriptionModels: (id: string) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>(
      `/api/subscriptions/${encodeURIComponent(id)}/models/discover`,
      { method: "POST", body: {}, timeoutMs: 30_000 },
    ),

  refreshSubscriptionQuota: (id: string) =>
    apiRequest<{ subscription: import("./schema").SubscriptionAccount }>(
      `/api/subscriptions/${encodeURIComponent(id)}/quota/refresh`,
      { method: "POST", body: {}, timeoutMs: 30_000 },
    ),

  /* §3.9 Requests / Usage */

  requests: (query: RequestsQuery, signal?: AbortSignal) =>
    apiRequest<RequestsPage>("/api/requests", { query: query as Record<string, string | number | boolean | undefined>, signal }),

  request: (id: string) => apiRequest<import("./schema").RequestLog>(`/api/requests/${encodeURIComponent(id)}`),

  usage: (query: UsageQuery, signal?: AbortSignal) =>
    apiRequest<UsageReport>("/api/usage", { query: query as Record<string, string | number | boolean | undefined>, signal }),

  sessions: (
    query?: { from?: number; to?: number; agentId?: string; q?: string; limit?: number },
    signal?: AbortSignal,
  ) =>
    apiRequest<import("./schema").SessionsPage>("/api/sessions", {
      query: query as Record<string, string | number | boolean | undefined>,
      signal,
    }),

  session: (id: string, signal?: AbortSignal) =>
    apiRequest<import("./schema").SessionDetail>(`/api/sessions/${encodeURIComponent(id)}`, {
      signal,
    }),

  /* §3.9.1 Storage */

  storage: (signal?: AbortSignal) => apiRequest<StorageStats>("/api/storage", { signal }),

  clearMedia: () => apiRequest<StorageClearResult>("/api/storage/clear-media", { method: "POST" }),

  clearBodies: () => apiRequest<StorageClearResult>("/api/storage/clear-bodies", { method: "POST" }),

  clearAllStorage: () => apiRequest<StorageClearResult>("/api/storage/clear-all", { method: "POST" }),

  /* §3.10 Diagnostics */

  diagnosticsChecks: (checks?: string[]) =>
    apiRequest<{ results: DiagnosticsCheckResult[] }>("/api/diagnostics/checks", { method: "POST", body: checks ? { checks } : {}, timeoutMs: 60_000 }),

  diagnosticsEvents: (query?: { limit?: number; level?: string }, signal?: AbortSignal) =>
    apiRequest<DiagnosticEvent[]>("/api/diagnostics/events", { query, signal }),

  recovery: (signal?: AbortSignal) => apiRequest<RecoverySnapshot>("/api/recovery", { signal }),

  /* §3.11 Settings */

  settings: (signal?: AbortSignal) => apiRequest<AppSettings>("/api/settings", { signal }),

  patchSettings: (patch: Partial<Omit<AppSettings, "ingress" | "ports">>) =>
    apiRequest<AppSettings>("/api/settings", { method: "PATCH", body: patch }),

  /* §3.13 Onboarding */

  onboardingEnvCheck: () =>
    apiRequest<EnvCheckResult>("/api/onboarding/env-check", { method: "POST", timeoutMs: 30_000 }),

  daemonHealth: (signal?: AbortSignal) => apiRequest<RuntimeStatus>("/api/daemon/health", { signal }),

  onboardingBackup: () =>
    apiRequest<OnboardingBackupResult>("/api/onboarding/backup", { method: "POST", timeoutMs: 30_000 }),

  onboardingProvider: (body: { provider: Provider; key?: string }) =>
    apiRequest<Provider>("/api/onboarding/provider", { method: "POST", body, timeoutMs: 30_000 }),

  gatewayTestRequest: (
    opts?: string | { model?: string; providerId?: string; dryRun?: boolean },
  ) =>
    apiRequest<GatewayTestRequestResult>("/api/gateway/test-request", {
      method: "POST",
      body: typeof opts === "string" ? { model: opts } : (opts ?? {}),
      timeoutMs: 60_000,
    }),

  /* 实验性 BabelTele 上下文优化（默认 Off） */

  babelTele: (signal?: AbortSignal) =>
    apiRequest<import("./schema").BabelTeleConfigSnapshot>("/api/experimental/babeltele", { signal }),

  patchBabelTele: (patch: import("./schema").BabelTeleConfigPatch) =>
    apiRequest<import("./schema").BabelTeleConfigSnapshot>("/api/experimental/babeltele", {
      method: "PATCH",
      body: patch,
    }),

  /* TLS 指纹画像与 Egress Profile */

  fingerprintProfiles: (signal?: AbortSignal) =>
    apiRequest<import("./schema").FingerprintProfilesSnapshot>("/api/fingerprints/profiles", {
      signal,
    }),

  upsertFingerprintBinding: (body: import("./schema").ManualBindingUpsert) =>
    apiRequest<import("./schema").FingerprintProfilesSnapshot>("/api/fingerprints/bindings", {
      method: "PUT",
      body,
    }),

  deleteFingerprintBinding: (ja4: string) =>
    apiRequest<import("./schema").FingerprintProfilesSnapshot>(
      `/api/fingerprints/bindings/${encodeURIComponent(ja4)}`,
      { method: "DELETE" },
    ),

  egressTlsConfig: (signal?: AbortSignal) =>
    apiRequest<import("./schema").EgressTlsConfigSnapshot>("/api/fingerprints/egress", { signal }),

  patchEgressTlsConfig: (patch: import("./schema").EgressTlsConfigPatch) =>
    apiRequest<import("./schema").EgressTlsConfigSnapshot>("/api/fingerprints/egress", {
      method: "PATCH",
      body: patch,
    }),

  /* Stage 08 网络兼容性 / QUIC / Watchdog / 上游探测 */

  getNetworkCompatibility: (signal?: AbortSignal) =>
    apiRequest<import("./schema").NetworkCompatibilitySnapshot>("/api/network/compatibility", {
      signal,
    }),

  inspectQuicDatagrams: (datagramsHex: string[]) =>
    apiRequest<import("./schema").QuicInspectResponse>("/api/network/quic/inspect", {
      method: "POST",
      body: { datagramsHex },
    }),

  probeUpstream: (upstream?: string) =>
    apiRequest<import("./schema").UpstreamProbeDiagnostic>("/api/network/upstream/probe", {
      method: "POST",
      body: upstream ? { upstream } : {},
      timeoutMs: 15_000,
    }),

  /* Capability Center 扫描、治理与 Stage 12 Dynamic Runtime */

  capabilitiesSnapshot: (signal?: AbortSignal) =>
    apiRequest<import("@/lib/capabilities/types").CapabilitySnapshot>("/api/capabilities/snapshot", {
      signal,
    }),

  scanCapabilities: () =>
    apiRequest<import("@/lib/capabilities/types").CapabilitySnapshot>("/api/capabilities/scan", {
      method: "POST",
      body: {},
      timeoutMs: 30_000,
    }),

  putCapabilitiesGovernance: (
    governance: import("@/lib/capabilities/types").CapabilityGovernanceState,
    event?: import("@/lib/capabilities/types").CapabilityActivityEvent,
    expectedRevision?: number,
  ) =>
    apiRequest<{
      governance: import("@/lib/capabilities/types").CapabilityGovernanceState;
      capabilityRevision?: number;
      catalogChanged?: boolean;
      snapshot?: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>("/api/capabilities/governance", {
      method: "PUT",
      body: {
        governance,
        ...(event ? { event } : {}),
        ...(expectedRevision !== undefined ? { expectedRevision } : {}),
      },
    }),

  toggleCapabilityItem: (kind: string, id: string, enabled: boolean) =>
    apiRequest<{
      governance: import("@/lib/capabilities/types").CapabilityGovernanceState;
      capabilityRevision: number;
      catalogChanged: boolean;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>("/api/capabilities/toggle", {
      method: "POST",
      body: { kind, id, enabled },
    }),

  capabilityDeltas: (since = 0) =>
    apiRequest<{
      capabilityRevision: number;
      deltas: import("@/lib/capabilities/types").CapabilityDelta[];
    }>("/api/capabilities/deltas", {
      query: { since },
    }),

  searchSkills: (input: { query?: string; limit?: number; callableOnly?: boolean }) =>
    apiRequest<{ skills: import("@/lib/capabilities/types").DiscoveredSkillRecord[] }>(
      "/api/capabilities/skills/search",
      {
        method: "POST",
        body: input,
      },
    ),

  describeSkill: (skillId: string) =>
    apiRequest<{ skill: import("@/lib/capabilities/types").SkillDescription }>(
      "/api/capabilities/skills/describe",
      {
        method: "POST",
        body: { skillId },
      },
    ),

  loadSkill: (input: {
    skillId: string;
    referencePath?: string;
    agentId?: string;
    siteDomain?: string;
    sessionId?: string;
    waitForApproval?: boolean;
  }) =>
    apiRequest<{ loaded: import("@/lib/capabilities/types").LoadedSkillResult }>(
      "/api/capabilities/skills/load",
      {
        method: "POST",
        body: input,
        timeoutMs: 65_000,
      },
    ),

  upsertQioqioSkill: (input: import("@/lib/capabilities/types").QioqioSkillWriteInput) =>
    apiRequest<{
      ok: true;
      path: string;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>("/api/capabilities/skills/qioqio", {
      method: "POST",
      body: input,
    }),

  deleteQioqioSkill: (slug: string) =>
    apiRequest<{
      ok: true;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>(`/api/capabilities/skills/qioqio/${encodeURIComponent(slug)}`, {
      method: "DELETE",
    }),

  searchTools: (input: { query?: string; callableOnly?: boolean; limit?: number }) =>
    apiRequest<{ tools: import("@/lib/capabilities/types").DiscoveredToolRecord[] }>(
      "/api/capabilities/tools/search",
      {
        method: "POST",
        body: input,
      },
    ),

  toolSchema: (toolId: string) =>
    apiRequest<{ tool: import("@/lib/capabilities/types").DiscoveredToolRecord }>(
      "/api/capabilities/tools/schema",
      {
        method: "POST",
        body: { toolId },
      },
    ),

  executeTool: (input: {
    toolId: string;
    args?: unknown;
    sessionId?: string;
    agentId?: string;
    siteDomain?: string;
    timeoutMs?: number;
    waitForApproval?: boolean;
  }) =>
    apiRequest<{ result: import("@/lib/capabilities/types").ToolExecutionResult }>(
      "/api/capabilities/tools/execute",
      {
        method: "POST",
        body: input,
        timeoutMs: 65_000,
      },
    ),

  cancelToolExecution: (executionId: string) =>
    apiRequest<{ cancelled: boolean }>("/api/capabilities/tools/cancel", {
      method: "POST",
      body: { executionId },
    }),

  toolExecutions: (limit = 50) =>
    apiRequest<{
      active: import("@/lib/capabilities/types").ActiveToolSummary[];
      recent: import("@/lib/capabilities/types").ToolExecutionRecord[];
    }>("/api/capabilities/tools/executions", {
      query: { limit },
    }),

  capabilityApprovals: () =>
    apiRequest<import("@/lib/capabilities/types").ApprovalsSnapshot>(
      "/api/capabilities/approvals",
    ),

  decideCapabilityApproval: (
    approvalId: string,
    decision: import("@/lib/capabilities/types").ApprovalDecisionKind,
    reason?: string,
  ) =>
    apiRequest<{
      approval: import("@/lib/capabilities/types").PendingApprovalRecord;
      snapshot: import("@/lib/capabilities/types").ApprovalsSnapshot;
    }>(`/api/capabilities/approvals/${encodeURIComponent(approvalId)}/decide`, {
      method: "POST",
      body: { decision, reason },
    }),

  cancelCapabilityApproval: (approvalId: string, reason?: string) =>
    apiRequest<{
      approval: import("@/lib/capabilities/types").PendingApprovalRecord;
      snapshot: import("@/lib/capabilities/types").ApprovalsSnapshot;
    }>(`/api/capabilities/approvals/${encodeURIComponent(approvalId)}/cancel`, {
      method: "POST",
      body: { reason },
    }),

  authorizeMcpServer: (serverId: string, authorized: boolean) =>
    apiRequest<{
      ok: true;
      authorized: boolean;
      capabilityRevision: number;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>(`/api/capabilities/mcp/${encodeURIComponent(serverId)}/authorize`, {
      method: "POST",
      body: { authorized },
    }),

  connectMcpServer: (serverId: string) =>
    apiRequest<{
      ok: true;
      server: import("@/lib/capabilities/types").DiscoveredMcpRecord;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>(`/api/capabilities/mcp/${encodeURIComponent(serverId)}/connect`, {
      method: "POST",
      body: {},
      timeoutMs: 35_000,
    }),

  disconnectMcpServer: (serverId: string) =>
    apiRequest<{
      ok: true;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>(`/api/capabilities/mcp/${encodeURIComponent(serverId)}/disconnect`, {
      method: "POST",
      body: {},
    }),

  refreshMcpServer: (serverId: string) =>
    apiRequest<{
      ok: true;
      server: import("@/lib/capabilities/types").DiscoveredMcpRecord;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
    }>(`/api/capabilities/mcp/${encodeURIComponent(serverId)}/refresh`, {
      method: "POST",
      body: {},
      timeoutMs: 35_000,
    }),

  getMcpSecrets: (serverId: string) =>
    apiRequest<{ summary: import("@/lib/capabilities/types").McpSecretsSummary }>(
      `/api/capabilities/mcp/${encodeURIComponent(serverId)}/secrets`,
    ),

  putMcpSecrets: (
    serverId: string,
    entry: {
      env?: Record<string, string>;
      headers?: Record<string, string>;
      urlOverride?: string;
      argsOverride?: string[];
    },
  ) =>
    apiRequest<{ summary: import("@/lib/capabilities/types").McpSecretsSummary }>(
      `/api/capabilities/mcp/${encodeURIComponent(serverId)}/secrets`,
      {
        method: "PUT",
        body: entry,
      },
    ),

  mcpClientSnippets: () =>
    apiRequest<import("@/lib/capabilities/types").McpClientSnippets>("/api/mcp/client-snippets"),

  capabilityUpdates: (signal?: AbortSignal) =>
    apiRequest<import("@/lib/capabilities/types").CapabilityUpdatesSnapshot>(
      "/api/capabilities/updates",
      { signal },
    ),

  checkCapabilityUpdates: (input?: { targetKind?: string; targetId?: string }) =>
    apiRequest<import("@/lib/capabilities/types").CapabilityUpdatesSnapshot>(
      "/api/capabilities/updates/check",
      {
        method: "POST",
        body: input ?? {},
        timeoutMs: 45_000,
      },
    ),

  applyCapabilityUpdate: (input: { targetKind: string; targetId: string }) =>
    apiRequest<{
      ok: boolean;
      installedAsQioqioCopy: boolean;
      path?: string;
      pluginOutcome?: import("./schema").PluginUpdateOutcome;
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
      error?: string;
    }>("/api/capabilities/updates/apply", {
      method: "POST",
      body: input,
      timeoutMs: 45_000,
    }),

  applyAllCapabilityUpdates: () =>
    apiRequest<{
      ok: boolean;
      updatedCount: number;
      failedCount: number;
      results: import("@/lib/capabilities/types").CapabilityUpdateApplyResult[];
      snapshot: import("@/lib/capabilities/types").CapabilitySnapshot;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
    }>("/api/capabilities/updates/apply-all", {
      method: "POST",
      body: {},
      timeoutMs: 90_000,
    }),

  putCapabilityUpdateConfig: (
    config: import("@/lib/capabilities/types").CapabilityUpdateConfig,
  ) =>
    apiRequest<{
      config: import("@/lib/capabilities/types").CapabilityUpdateConfig;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
    }>("/api/capabilities/updates/config", {
      method: "PUT",
      body: config,
    }),

  upsertCapabilityUpstreamSource: (
    source: import("@/lib/capabilities/types").UpstreamSourceSpec,
  ) =>
    apiRequest<{
      source: import("@/lib/capabilities/types").UpstreamSourceSpec;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
    }>("/api/capabilities/updates/sources", {
      method: "POST",
      body: source,
    }),

  deleteCapabilityUpstreamSource: (id: string) =>
    apiRequest<{
      ok: true;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
    }>(`/api/capabilities/updates/sources/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  bindSkillUpstream: (input: {
    skillId?: string;
    slug?: string;
    repo?: string;
    skillPath?: string;
    branch?: string;
    rawUrl?: string;
    sourceId?: string;
  }) =>
    apiRequest<{
      ok: true;
      updates: import("@/lib/capabilities/types").CapabilityUpdatesSnapshot;
    }>("/api/capabilities/updates/bind", {
      method: "POST",
      body: input,
    }),

  /* 浏览器扩展 qioqio:// 一键登录配对 */

  listExtensionPairPending: () =>
    apiRequest<{
      sessions: {
        pairId: string;
        extensionId: string;
        extensionOrigin: string;
        extensionName?: string;
        browserHint?: string;
        status: string;
        createdAt: number;
        expiresAt: number;
      }[];
    }>("/api/extension/pair/pending"),

  approveExtensionPair: (pairId: string) =>
    apiRequest<{
      ok: true;
      session: {
        pairId: string;
        extensionId: string;
        extensionOrigin: string;
        status: string;
      };
    }>("/api/extension/pair/approve", {
      method: "POST",
      body: { pairId },
    }),

  rejectExtensionPair: (pairId: string) =>
    apiRequest<{
      ok: true;
      session: {
        pairId: string;
        extensionId: string;
        extensionOrigin: string;
        status: string;
      };
    }>("/api/extension/pair/reject", {
      method: "POST",
      body: { pairId },
    }),
};
