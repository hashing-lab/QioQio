/**
 * UI view-model 类型（原型兼容层）。
 *
 * 权威契约类型唯一来源是 `@/lib/api/schema.ts`（00-api-contract.md §0）；本文件只保留
 * 页面渲染所需的 view-model 形状。标 ⚠deprecated 的字段是原型遗留，经
 * `@/lib/api/adapters.ts` 从 canonical 字段派生，仅保证本阶段页面可编译；页面接入步
 * （阶段 7 下一步）将删除它们：
 * - `Agent.access` → `Agent.ingressSources: IngressMode[]`（可并存，非二值单选）
 * - `Agent.weight` → 仅 Demo 模拟器使用，真实 Agent 恒 0
 * - `Settings.accessMode` → `Settings.ingress: IngressState[]`
 * - `Settings.port` → `Settings.ports: PortsConfig`（7890 模糊端口语义已删除）
 */
import type { IngressMode, IngressState, PortsConfig } from "@/lib/api/schema";

export type { IngressMode, IngressState, PortsConfig } from "@/lib/api/schema";
export type {
  AgentInstance,
  AgentProfile,
  ObservedEndpoint,
  StrategyKind,
  Strategy,
  RuleAction,
  RuleMatch,
  TraceStep,
  ReqStatus,
  UsageQuality,
  BabelTeleCompressionBackend,
  BabelTeleOptions,
  BabelTeleMode,
  BabelTeleMetrics,
  IngressTlsInfo,
  EgressTlsExecutionInfo,
  EgressTlsFallbackMode,
  EgressTlsProfileBinding,
  EgressTlsConfigSnapshot,
  EgressTlsConfigPatch,
  AttributionTier,
  AttributionEvidenceItem,
  AttributionFusionSource,
  ApplicationAttribution,
  FingerprintProfileRecord,
  ManualFingerprintBinding,
  ManualBindingUpsert,
  QuicCaptureCapability,
  QuicObservationRecord,
  QuicRuntimeSnapshot,
  QuicInspectResponse,
  TlsPinningHostEvent,
  TlsCompatibilitySnapshot,
  UpstreamProbeDiagnostic,
  UpstreamCoexistenceStatus,
  WatchdogStatusSnapshot,
  PlatformNetworkCapability,
  NetworkCompatibilitySnapshot,
  RequestTimelineEvent,
  UsageCoverageSummary,
  UsageGroupBy,
  UsageBucket,
  UsageReport,
  SessionSummary,
  SessionsPage,
  SessionDetail,
  FingerprintProfilesSnapshot,
  ModelCapabilities,
  ProviderModelEntry,
  SubscriptionAuthMethod,
  SubscriptionAuthStatus,
  SubscriptionQuotaWindow,
  SubscriptionQuota,
  SubscriptionModelRecord,
  SubscriptionAdapterFieldSchema,
  SubscriptionAdapterDescriptor,
  SubscriptionAccount,
  DeviceAuthStartResponse,
  RoutingStrategy,
  RoutingCandidate,
  RoutingGroup,
  AffinityMode,
  SessionKeySource,
  FailureKind,
  CircuitState,
  FailoverPolicy,
  AttemptRecord,
  ProviderCircuitSnapshot,
  RequestAffinityInfo,
  IntentMatchConditions,
  IntentCategory,
  IntentRouterConfig,
  ExcludedCandidate,
  RankedCandidate,
  IntentDecisionTrace,
  RoutingExplanation,
  MiddlewareKind,
  MiddlewarePhase,
  MiddlewareErrorPolicy,
  MiddlewareStatus,
  MiddlewareSpec,
  MiddlewareTraceEntry,
  MiddlewarePreviewResult,
  GatewayHookEvent,
  HookMode,
  HookKind,
  GatewayHookSpec,
  HookDeliveryRecord,
  HookStats,
  PluginLifecycleState,
  PluginOrigin,
  PluginTrustBoundary,
  PluginUiSlot,
  PluginIntegrityMetadata,
  PluginManifest,
  PluginVersionRecord,
  PluginLifecycleEvent,
  PluginRecord,
  PluginValidationResult,
  ExternalMcpServerConfig,
} from "@/lib/api/schema";

import type {
  ApplicationAttribution,
  AttemptRecord,
  BabelTeleMetrics,
  BabelTeleMode,
  BabelTeleOptions,
  EgressTlsExecutionInfo,
  IngressTlsInfo,
  MiddlewareTraceEntry,
  RequestAffinityInfo,
  RequestStrategy,
  ReqStatus,
  RuleAction,
  RuleMatch,
  StrategyKind,
  TraceStep,
  Usage,
  UsageQuality,
} from "@/lib/api/schema";

export type AgentKind = "app" | "cli" | "web" | "custom" | "unknown";
export type Discovery = "installed-app" | "cli-found" | "web-site" | "manual" | "unattributed";
export type Attribution = "high" | "medium" | "unknown";

export type Agent = {
  id: string;
  name: string;
  kind: AgentKind;
  discovery: Discovery;
  path: string;
  bundleId?: string;
  /** ⚠deprecated 原型二值接入；由 ingressSources 派生（adapters.ts）。 */
  access: "system-proxy" | "env-proxy";
  running: boolean;
  pids: number[];
  lastUsedAt?: number;
  attribution: Attribution;
  attributionMethod: string;
  pinned: boolean;
  hiddenFromDock: boolean;
  /** Endpoints & models this agent typically calls. */
  endpoint: string;
  apiPath: string;
  nativeModels: string[];
  currentModel?: string;
  currentModelSource?: string;
  /** ⚠deprecated 仅 Demo 模拟器使用；真实 Agent 恒 0。 */
  weight: number;
  isNew?: boolean;

  /* ---- canonical 透传（00-api-contract.md §1.3），页面接入步直接消费 ---- */
  /** launch:|signing:|bundle:|exec:|pid: 前缀的稳定身份。 */
  stableKey?: string;
  /** 实际经过的入口（可多个）；取代 access 二值。 */
  ingressSources?: IngressMode[];
  strategyOverride?: StrategyKind | "inherit";
  lastSeenAt?: number;
  activeProfileId?: string;
  configSource?: string;
  configHealth?: string;
  executableExists?: boolean;
  installState?: "installed" | "config_only" | "missing" | "manual" | string;
  accessNote?: string;
  instances?: import("@/lib/api/schema").AgentInstance[];
  observedEndpoints?: import("@/lib/api/schema").ObservedEndpoint[];
  siteUrl?: string;
  siteDomains?: string[];
  faviconUrl?: string;
  siteAdapterId?: string;
  protocolCapability?: import("@/lib/api/schema").WebProtocolCapability;
  mitmAuthorized?: boolean;
  capabilityPolicy?: string;
};

export type Rule = {
  id: string;
  name: string;
  enabled: boolean;
  origin: "agent" | "custom" | "default";
  match: RuleMatch;
  action: RuleAction;
  hits24h: number;
  lastHitAt?: number;
  updatedAt?: number;
};

export type Protocol =
  | "anthropic"
  | "openai-chat"
  | "openai-responses"
  | "gemini"
  | "openai-compat"
  | "custom-web";

export type Provider = {
  id: string;
  name: string;
  baseUrl: string;
  protocol: Exclude<Protocol, "custom-web">;
  hosts: string[];
  /** 只报布尔，永不回显 Key（ARCH §10）。 */
  keyStored: boolean;
  keyUpdatedAt?: number;
  local?: boolean;
  enabled: boolean;
  health: "ok" | "degraded" | "down" | "unknown";
  p50: number;
  errRate: number;
  /** 延迟历史序列；后端暂不提供序列，生产数据为空数组（不编造样本）。 */
  latency: number[];
  lastCheckAt: number;
  /** $ per 1M tokens (in/out), for usage estimates */
  price: [number, number];
  authType?: string;
  configSource?: string;
  lastError?: string;
  discoveredModels?: string[];
  createdAt?: number;
  updatedAt?: number;
};

export type Model = {
  id: string;
  label: string;
  alias?: string;
  context: string;
  providers: string[];
  enabled: boolean;
  apiFamily?: string;
  defaultRoute?: boolean;
  providerEntries?: import("@/lib/api/schema").ProviderModelEntry[];
};

export type RequestLog = {
  id: string;
  ts: number;
  endAt: number;
  app: string;
  processLabel: string;
  endpoint: string;
  path: string;
  originalModel: string | null;
  actualModel: string | null;
  provider: string;
  ruleId: string;
  ruleName: string;
  action: RequestStrategy;
  status: ReqStatus;
  code?: number;
  latency: number;
  ttft: number;
  tokensIn: number;
  tokensOut: number;
  cached: number;
  bytes: number;
  error?: string;
  fallback?: { from: string; to: string; reason: string };
  trace: TraceStep[];
  /** Final status once the stream completes. */
  final: { status: ReqStatus; code?: number; error?: string };

  /* ---- canonical 透传（00-api-contract.md §1.10）---- */
  /** usage.quality 标记估算（ARCH §10）。 */
  usage?: Usage;
  usageQuality?: UsageQuality;
  requestModified?: boolean;
  launchSessionId?: string;
  method?: string;
  endpointId?: string;
  babelTele?: BabelTeleMetrics;
  ingressTls?: IngressTlsInfo;
  egressTlsProfile?: EgressTlsExecutionInfo;
  applicationAttribution?: ApplicationAttribution;
  affinityInfo?: RequestAffinityInfo;
  retryAttempts?: AttemptRecord[];
  middlewareTrace?: MiddlewareTraceEntry[];
  upstreamPath?: string;
  upstreamEpoch?: number;
  protocol?: string;
  streaming?: boolean;
  errorCategory?: string;
  costEstimate?: number;
  sessionId?: string;
  sessionSource?: string;
  routingExplanation?: import("@/lib/api/schema").RoutingExplanation;
  events?: import("@/lib/api/schema").RequestTimelineEvent[];
  hasUsage?: boolean;
  latencyMeasured?: boolean;
  ttftMeasured?: boolean;
};

/**
 * 抽屉当前请求的单条详情重载荷（正文 + 开发模式字段）。列表
 * `GET /api/requests` 不带这些字段且会整体刷新，所以单独存放。
 */
export type RequestDetail = {
  id: string;
  state: "loading" | "loaded" | "failed";
  log?: RequestLog;
  requestBody?: string;
  responseBody?: string;
  dev?: import("@/lib/api/schema").RequestLogDev;
  requestBodyMeta?: import("@/lib/api/schema").BodyStorageMeta;
  responseBodyMeta?: import("@/lib/api/schema").BodyStorageMeta;
  mediaRefs?: import("@/lib/api/schema").MediaRef[];
  ingressTls?: IngressTlsInfo;
  egressTlsProfile?: EgressTlsExecutionInfo;
  applicationAttribution?: ApplicationAttribution;
};

export type UnknownProcess = {
  id: string;
  process: string;
  pid: number;
  path: string;
  requests: number;
  hosts: string[];
  lastSeenAt: number;
  ignored?: boolean;
  verificationLevel?: import("@/lib/api/schema").AttributionConfidence;
  attributionSource?: import("@/lib/api/schema").AgentAttributionSource;
  processStartTime?: number;
  parentPid?: number;
  stableKey?: string;
  evidence?: string[];
};

export type ProxyService = {
  name: string;
  http: string;
  https: string;
  socks: string;
  pac: string;
  bypass: string;
};

export type DiagEvent = {
  id: string;
  at: number;
  level: "info" | "warn" | "error" | "ok";
  title: string;
  detail?: string;
  kind: "incident" | "repair";
};

export type Scenario = "normal" | "provider-outage" | "proxy-conflict" | "gateway-hang" | "stopped";

export type Page =
  | "home"
  | "agents"
  | "capabilities"
  | "traffic"
  | "routing"
  | "providers"
  | "diagnostics"
  | "settings"
  | "notes";

export type Settings = {
  launchAtLogin: boolean;
  closeBehavior: "hide" | "quit";
  appearance: "system" | "light" | "dark" | "cream";
  menubarIcon: boolean;
  /** ⚠deprecated 单选接入方式；由 ingress 派生。真实状态见 `ingress`（可并存）。 */
  accessMode: "system" | "cli";
  /** ⚠deprecated 单一模糊端口；由 ports.frontend 派生。真实分项见 `ports`。 */
  port: number;
  storeBodies: boolean;
  logRetention: number;
  logStorageLimitMb: number;
  redact: boolean;
  /** 开发模式（记录保留所有字段；重启 daemon 生效）。 */
  devMode: boolean;
  timeout: number;
  retries: number;
  concurrency: number;
  telemetry: boolean;
  httpsInspection: boolean;
  trafficMode: import("@/lib/api/schema").GlobalTrafficMode;
  /** 服务端口分项（00-port-map.md §3）：frontend/mitm(只读)/gateway/control(只读)/socks/launchPool/upstream。 */
  ports: PortsConfig;
  /** 多接入开关状态（可并存；network_extension 本轮只读展示）。 */
  ingress: IngressState[];
  /** 实验性 BabelTele 按 Agent 模式映射（默认空 = 全部关闭）。 */
  babelTeleAgents?: Record<string, BabelTeleMode>;
  /** 实验性 BabelTele 全局压缩引擎与阈值选项。 */
  babelTeleOptions?: BabelTeleOptions;
};

export type HostEntry = {
  id: string;
  host: string;
  protocol?: Protocol;
  enabled: boolean;
  note?: string;
  builtin?: boolean;
};
