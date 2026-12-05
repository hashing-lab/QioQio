/**
 * QioQio canonical API schema — UI 侧唯一来源（docs/implementation/00-api-contract.md §0）。
 *
 * 本文件逐字段对齐 00-api-contract.md §1 的 12 个 canonical 类型与 §3 的端点请求/响应形状，
 * daemon 侧对应 `crates/qioqio-core/src/api.rs`（serde 同名结构），由阶段 7 契约测试逐字段对拍。
 * UI 展示用的 view-model 类型在 `@/data/types.ts`，二者之间经 `@/lib/api/adapters.ts` 映射。
 *
 * ⚠ 不要在本文件加入纯 UI 字段（weight/discovery/attributionMethod 等原型遗留字段只存在于
 * data/types.ts 的 view-model）；也不要在这里引入第二个默认端口来源——端口默认值唯一来源是
 * docs/implementation/00-port-map.md §1/§3，本文件 DEFAULT_PORTS 只是它的镜像。
 */

/** 契约版本（00-api-contract.md §0）。 */
export const CONTRACT_VERSION = 1;

/* ------------------------------------------------------------------ */
/* 1.1 RuntimeStatus                                                   */
/* ------------------------------------------------------------------ */

export type HealthState = "ok" | "degraded" | "down" | "disabled";

export type ComponentHealth = { state: HealthState; port: number; pid?: number };

export type RuntimePhase =
  | "stopped"
  | "services_only"
  | "applied"
  | "active"
  | "stopping"
  | "restored"
  | "failed"
  | "external_change";

export type DaemonBuildInfo = {
  version: string;
  gitSha: string;
  buildId: string;
  buildProfile: string;
  buildTimestamp: number;
  apiRevision: number;
  startedAt?: number;
  binaryPath?: string;
  homeDir?: string;
  controlAddr?: string;
};

export type RuntimeStatus = {
  contractVersion: typeof CONTRACT_VERSION;
  gateway: ComponentHealth;
  /** HTTP Proxy Frontend（默认 18080）。 */
  frontend: ComponentHealth;
  /** SOCKS5 Frontend（默认 18083；未实现前恒 disabled）。 */
  socks: ComponentHealth;
  /** 内部 MITM（默认 18081；仅 Frontend 携带私有 token 访问，UI 只读展示）。 */
  mitm: ComponentHealth;
  systemProxy: { state: HealthState; services: string[]; externalChange?: boolean };
  /** Clash/直连上游（7890 属于用户自己的服务，仅出现在这里）。 */
  upstream: { state: HealthState; url?: string };
  internet: { state: HealthState };
  watchdog: { state: HealthState; pid?: number };
  phase: RuntimePhase;
  daemon?: DaemonBuildInfo;
};

/* ------------------------------------------------------------------ */
/* 1.2 IngressMode — 接入方式可并存（非单选）                          */
/* ------------------------------------------------------------------ */

export type IngressMode = "system_proxy" | "cli_wrapper" | "console_launch" | "network_extension";

export type IngressState = {
  mode: IngressMode;
  /** 用户意图。 */
  enabled: boolean;
  /** 运行时实际生效。 */
  active: boolean;
  detail?: string;
};

export const INGRESS_MODES: IngressMode[] = [
  "system_proxy",
  "cli_wrapper",
  "console_launch",
  "network_extension",
];

export const INGRESS_MODE_LABEL: Record<IngressMode, string> = {
  system_proxy: "macOS 系统代理",
  cli_wrapper: "CLI Shell 集成",
  console_launch: "控制台启动",
  network_extension: "Network Extension",
};

/* ------------------------------------------------------------------ */
/* 1.3 Agent / 1.4 LaunchSession                                       */
/* ------------------------------------------------------------------ */

export type AttributionConfidence = "authoritative" | "best_effort" | "unknown";

/** 与后端 KNOWN_SOURCES 逐一对齐（router/discovery.py:46-53）。 */
export type AgentAttributionSource =
  | "console_launch"
  | "cli_wrapper"
  | "network_extension"
  | "socket_attribution"
  | "site_adapter"
  | "manual"
  | "unknown";

export type WebProtocolCapability =
  | "registration_only"
  | "observed_traffic_only"
  | "site_adapter_read_only"
  | "site_adapter_enhanced";

export type AgentTemplateRecord = {
  id: string;
  name: string;
  kind: "app" | "cli" | "web" | "custom" | "unknown";
  description: string;
  defaultPath?: string;
  bundleId?: string;
  siteUrl?: string;
  siteDomains?: string[];
  faviconUrl?: string;
  siteAdapterId?: string;
  protocolCapability?: WebProtocolCapability;
  alreadyRegistered: boolean;
  existingAgentId?: string;
};

export type ObservedSiteCandidate = {
  host: string;
  canonicalHost: string;
  name: string;
  siteUrl: string;
  siteDomains?: string[];
  faviconUrl?: string;
  siteAdapterId?: string;
  protocolCapability: WebProtocolCapability;
  requests: number;
  lastSeenAt: number;
  browsers?: string[];
  alreadyRegistered: boolean;
  existingAgentId?: string;
  ignored?: boolean;
};

export type PathInspectResult = {
  valid: boolean;
  exists: boolean;
  kind: "app" | "cli" | "web" | "custom" | "unknown";
  name: string;
  normalizedPath: string;
  bundleId?: string;
  adapterId?: string;
  alreadyRegistered: boolean;
  existingAgentId?: string;
  error?: string;
};

export type AgentInstance = {
  pid: number;
  processStartTime?: number;
  parentPid?: number;
  executable: string;
  ingress: IngressMode;
  launchSessionId?: string;
  alive: boolean;
  lastSeenAt: number;
  evidence: string[];
};

export type ObservedEndpoint = {
  host: string;
  endpointId?: string;
  requests: number;
  lastSeenAt: number;
};

export type AgentProfile = {
  id: string;
  name: string;
  agentId?: string;
  strategy: Strategy;
  description?: string;
  createdAt: number;
  updatedAt: number;
};

export type CanonicalAgent = {
  /** applicationId："app-" + sha1(stableKey)[:16]。 */
  id: string;
  /** launch:|web:|signing:|bundle:|exec:|pid: 前缀。 */
  stableKey: string;
  name: string;
  kind: "app" | "cli" | "web" | "custom" | "unknown";
  path: string;
  bundleId?: string;
  signingIdentifier?: string;
  running: boolean;
  pids: number[];
  /** 该 Agent 实际经过的入口（可多个）——取代原型 access 二值。 */
  ingressSources: IngressMode[];
  attribution: { source: AgentAttributionSource; confidence: AttributionConfidence };
  pinned: boolean;
  hiddenFromDock: boolean;
  lastSeenAt?: number;
  lastUsedAt?: number;
  strategyOverride: StrategyKind | "inherit";
  /** 观测信息，只读。 */
  endpoint?: string;
  apiPath?: string;
  nativeModels?: string[];
  currentModel?: string;
  currentModelSource?: string;
  activeProfileId?: string;
  configSource?: string;
  configHealth?: string;
  executableExists?: boolean;
  installState?: "installed" | "config_only" | "missing" | "manual" | string;
  accessNote?: string;
  instances?: AgentInstance[];
  observedEndpoints?: ObservedEndpoint[];
  siteUrl?: string;
  siteDomains?: string[];
  faviconUrl?: string;
  siteAdapterId?: string;
  protocolCapability?: WebProtocolCapability;
  mitmAuthorized?: boolean;
  capabilityPolicy?: string;
};

export type LaunchSessionStatus = "running" | "exited" | "stopped";

/** 端口来源："pool"=受控池；"ephemeral"=池满回退的临时端口（如实展示）。 */
export type LaunchPortSource = "pool" | "ephemeral";

export type LaunchSession = {
  id: string;
  rootPid: number;
  processStartTime?: number;
  executable: string;
  name: string;
  cwd?: string;
  /** 已脱敏参数（SENSITIVE_ARG_NAMES）。 */
  args?: string[];
  /** 动态池分配的 loopback 端口（默认池 [18100,18199]）。 */
  proxyPort: number;
  /** 池满回退临时端口时为 "ephemeral"（launch.py allocate_launch_port）。 */
  portSource?: LaunchPortSource;
  status: LaunchSessionStatus;
  descendants: number[];
  source: "console_launch" | "cli_wrapper";
  confidence: AttributionConfidence;
  startedAt: string;
  stoppedAt?: string;
};

/* ------------------------------------------------------------------ */
/* 1.5 Strategy — 五策略（ARCH §5 语义）                               */
/* ------------------------------------------------------------------ */

export type StrategyKind = "inherit" | "route" | "keep" | "passthrough" | "bypass";

export type Strategy =
  | { kind: "inherit" }
  | { kind: "route"; model: string; provider: string; fallbackProvider?: string }
  | { kind: "keep" }
  | { kind: "passthrough" }
  | { kind: "bypass" };

/** 具体规则动作；`inherit` 只存在于 UI（= 删除 Agent 专属规则）。 */
export type RuleAction = Exclude<Strategy, { kind: "inherit" }>;

/* ------------------------------------------------------------------ */
/* 1.6 Rule — 有序规则                                                 */
/* ------------------------------------------------------------------ */

export type RuleMatch = { app?: string; endpoint?: string; model?: string; process?: string };

export type Rule = {
  id: string;
  name: string;
  enabled: boolean;
  origin: "agent" | "custom" | "default";
  /** 显式顺序；default 规则固定最后。 */
  order: number;
  match: RuleMatch;
  action: RuleAction;
  hits24h: number;
  lastHitAt?: number;
  updatedAt?: number;
};

/* ------------------------------------------------------------------ */
/* 1.7 Endpoint / 1.8 BypassRule                                       */
/* ------------------------------------------------------------------ */

export type EndpointRoute = { path: string; methods: string[]; protocols: string[] };

export type Endpoint = {
  id: string;
  provider?: string;
  hosts: string[];
  ports: number[];
  protocols: ("https" | "websocket")[];
  /** openai_responses | openai_chat | anthropic | custom_web | … */
  adapter: string;
  routes: EndpointRoute[];
  enabled: boolean;
  /** custom=false 为内置（endpoints.json 5 内置）。 */
  custom: boolean;
};

export type CustomOperationKind =
  | "chat_send"
  | "chat_edit"
  | "chat_regenerate"
  | "chat_stop"
  | "file_upload"
  | "file_download"
  | "session_manage"
  | "model_list"
  | "feedback"
  | "auth_challenge";

export type CustomStreamingMode = "sse" | "ndjson" | "json" | "binary" | "websocket" | "none";

export type CustomPreambleMode =
  | "prepend_prompt"
  | "prepend_system_message"
  | "append_system_message"
  | "none";

export type CustomUsageMapping = {
  inputTokensPointer?: string;
  outputTokensPointer?: string;
  totalTokensPointer?: string;
};

export type CustomRequestMapping = {
  promptPath?: string;
  messagesPath?: string;
  modelPath?: string;
  sessionIdPath?: string;
  parentMessageIdPath?: string;
  attachmentsPath?: string;
  preambleMode?: CustomPreambleMode;
};

export type CustomResponseMapping = {
  sseEventField?: string;
  contentPointers?: string[];
  thinkingPointers?: string[];
  messageIdPointers?: string[];
  doneMarkers?: string[];
  doneEvents?: string[];
  jsonTextPointers?: string[];
  usage?: CustomUsageMapping;
};

export type CustomFilePolicy = {
  passthroughStream: boolean;
  maxSizeMb?: number;
  fileIdResponsePointer?: string;
  redactFilename: boolean;
  auditOnly: boolean;
};

export type CustomSafetyPolicy = {
  passthroughChallengeHeaders: string[];
  passthroughChallengeStatuses: number[];
  redactHeaders: string[];
  preserveUnknownFields: boolean;
};

export type CustomProtocolOperation = {
  id: string;
  kind: CustomOperationKind;
  label?: string;
  methods: string[];
  path: string;
  protocols: string[];
  streaming: CustomStreamingMode;
  contentType?: string;
  requestMapping?: CustomRequestMapping;
  responseMapping?: CustomResponseMapping;
  filePolicy?: CustomFilePolicy;
  capabilityEnhance: boolean;
  enabled: boolean;
};

export type CustomProtocolSpec = {
  $schema?: string;
  id: string;
  name: string;
  description?: string;
  version: number;
  enabled: boolean;
  hosts: string[];
  ports: number[];
  protocols: string[];
  provider: string;
  operations: CustomProtocolOperation[];
  safety?: CustomSafetyPolicy;
  notes?: string[];
};

export type CustomProtocolsResponse = {
  version: number;
  schema: string;
  protocols: CustomProtocolSpec[];
  template?: CustomProtocolSpec;
};

export type BypassScope = "global" | "app" | "endpoint";

export type BypassRule = {
  id: string;
  scope: BypassScope;
  /** global/endpoint：fnmatch 通配。 */
  host?: string;
  /** endpoint 可选；TLS 终止后才能匹配（ARCH §2.4）。 */
  paths?: string[];
  /** scope=app。 */
  appStableKey?: string;
  /** scope=app 时可用策略。 */
  policy: "bypass" | "keep" | "route";
  enabled: boolean;
  reason?: string;
};

export type BypassSnapshot = {
  /** global bypass host 列表。 */
  global: string[];
  endpoints: BypassRule[];
  apps: BypassRule[];
};

/* ------------------------------------------------------------------ */
/* 1.9 Provider / Model                                                */
/* ------------------------------------------------------------------ */

export type ProviderProtocol =
  | "anthropic"
  | "openai-chat"
  | "openai-responses"
  | "gemini"
  | "openai-compat";

export type ProviderHealth = "ok" | "degraded" | "down" | "unknown";

export type Provider = {
  id: string;
  name: string;
  baseUrl: string;
  protocol: ProviderProtocol;
  hosts: string[];
  /** 只报布尔，永不回显 Key（ARCH §10）。 */
  keyStored: boolean;
  keyUpdatedAt?: number;
  local?: boolean;
  enabled: boolean;
  health: ProviderHealth;
  p50?: number;
  errRate?: number;
  lastCheckAt?: number;
  /** $ per 1M tokens (in/out)。 */
  price?: [number, number];
  authType?: string;
  configSource?: string;
  lastError?: string;
  discoveredModels?: string[];
  createdAt?: number;
  updatedAt?: number;
};

export type ModelCapabilities = {
  streaming?: boolean;
  toolCalling?: boolean;
  vision?: boolean;
  reasoning?: boolean;
  /** 仅真实探测或人工确认时为 true；未验证不得标记已支持。 */
  verified?: boolean;
  source?: string;
  updatedAt?: number;
};

export type ProviderModelEntry = {
  providerId: string;
  providerModelId: string;
  apiFamily?: string;
  contextWindow?: number;
  priceInPer1m?: number;
  priceOutPer1m?: number;
  priceCacheReadPer1m?: number;
  priceSource?: string;
  priceUpdatedAt?: number;
  priceVerified?: boolean;
  capabilities?: ModelCapabilities;
  defaultRoute?: boolean;
  enabled: boolean;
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
  providerEntries?: ProviderModelEntry[];
};

export type SubscriptionAuthMethod = "oauth_pkce" | "device_auth";

export type SubscriptionAuthStatus =
  | "pending"
  | "active"
  | "expiring"
  | "expired"
  | "reauth_required"
  | "revoked"
  | "disabled"
  | "error";

export type SubscriptionQuotaWindow = {
  name: string;
  usedPercent?: number;
  remaining?: number;
  used?: number;
  limit?: number;
  unit: string;
  period?: string;
  resetAt?: number;
  unlimited: boolean;
  stale: boolean;
  known: boolean;
};

export type SubscriptionQuota = {
  remaining?: number;
  used?: number;
  limit?: number;
  unit?: string;
  period?: string;
  resetAt?: number;
  planType?: string;
  source: string;
  updatedAt?: number;
  stale: boolean;
  lastError?: string;
  windows: SubscriptionQuotaWindow[];
  known: boolean;
};

export type SubscriptionModelRecord = {
  id: string;
  displayName?: string;
  source: "provider_discovered" | "local_alias" | "inferred" | string;
  contextWindow?: number;
  supportsVision?: boolean;
  supportsTools?: boolean;
  supportedApis: string[];
  available: boolean;
  aliases: string[];
};

export type SubscriptionAdapterFieldSchema = {
  key: string;
  label: string;
  fieldType: string;
  required: boolean;
  defaultValue?: string;
  placeholder?: string;
  description?: string;
};

export type SubscriptionAdapterDescriptor = {
  adapterId: string;
  providerId: string;
  displayName: string;
  authMethods: SubscriptionAuthMethod[];
  supportsModelDiscovery: boolean;
  supportsQuotaQuery: boolean;
  supportsTokenRefresh: boolean;
  configSchema: SubscriptionAdapterFieldSchema[];
  notes?: string;
};

export type SubscriptionAccount = {
  id: string;
  providerId: string;
  adapterId: string;
  label: string;
  enabled: boolean;
  availability: string;
  accountIdentity?: string;
  planType?: string;
  authMethod: SubscriptionAuthMethod;
  authStatus: SubscriptionAuthStatus;
  expiresAt?: number;
  availableModels: string[];
  discoveredModels?: SubscriptionModelRecord[];
  health: ProviderHealth;
  quota?: SubscriptionQuota;
  tokenStored: boolean;
  lastError?: string;
  lastRefreshAt?: number;
  lastModelDiscoveryAt?: number;
  adapterConfig?: Record<string, string>;
  oauthAuthorizeUrl?: string;
  oauthTokenUrl?: string;
  deviceAuthUrl?: string;
  clientId?: string;
  scopes?: string[];
  createdAt: number;
  updatedAt: number;
};

export type DeviceAuthStartResponse = {
  accountId: string;
  authMethod: SubscriptionAuthMethod;
  verificationUri?: string;
  userCode?: string;
  authorizeUrl?: string;
  state: string;
  expiresInSecs: number;
  pollIntervalSecs?: number;
};

/* ------------------------------------------------------------------ */
/* 1.10 RequestLog                                                     */
/* ------------------------------------------------------------------ */

export type ReqStatus = "streaming" | "ok" | "error" | "tunnel";

export type TraceStep = { ruleId: string; name: string; matched: boolean; note: string };

export type UsageQuality = "upstream" | "estimated";

export type Usage = {
  tokensIn: number;
  tokensOut: number;
  cached: number;
  quality: UsageQuality;
  method?: string;
};

export type RequestStrategy = Exclude<StrategyKind, "inherit">;

export type RequestTimelineEvent = {
  offsetMs: number;
  kind: string;
  detail: string;
};

export type RequestLog = {
  id: string;
  ts: number;
  endAt?: number;
  agentId?: string;
  /** 来源展示名（稳定身份 + 展示名）。 */
  agentLabel: string;
  launchSessionId?: string;
  endpointId?: string;
  host: string;
  path: string;
  method?: string;
  originalModel: string | null;
  actualModel: string | null;
  provider: string;
  strategy: RequestStrategy;
  ruleId?: string;
  ruleName?: string;
  /** 唯一 PolicyEvaluator 输出。 */
  trace: TraceStep[];
  status: ReqStatus;
  code?: number;
  latency?: number;
  ttft?: number;
  usage?: Usage;
  bytes?: number;
  error?: string;
  fallback?: { from: string; to: string; reason: string };
  requestModified: boolean;
  /** 正文（settings storeBodies / devMode）。只在单条详情
   *  `GET /api/requests/{id}` 携带，列表 `GET /api/requests` 不带。 */
  requestBody?: string;
  responseBody?: string;
  /** 开发模式附加字段（settings devMode；默认模式缺席）。 */
  dev?: RequestLogDev;
  requestBodyMeta?: BodyStorageMeta;
  responseBodyMeta?: BodyStorageMeta;
  mediaRefs?: MediaRef[];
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
  routingExplanation?: RoutingExplanation;
  events?: RequestTimelineEvent[];
};

export type IngressTlsInfo = {
  transport?: string;
  tlsVersion?: string;
  alpn?: string;
  sniPresent?: boolean;
  ja3?: string;
  ja3Raw?: string;
  ja4?: string;
  captureStatus: string;
  capturePoint: string;
  observedAt?: number;
  parserVersion?: string;
};

export type EgressTlsExecutionInfo = {
  profile: string;
  targetKind?: string;
  targetValue?: string;
  fallbackMode?: string;
  fallbackUsed?: boolean;
  status: string;
  reason?: string;
};

export type EgressTlsFallbackMode = "strict" | "compatibility";

export type EgressTlsProfileBinding = {
  enabled: boolean;
  profile: string;
  fallbackMode: EgressTlsFallbackMode;
};

export type EgressTlsConfigSnapshot = {
  profiles: Record<string, EgressTlsProfileBinding>;
  availablePresets: string[];
};

export type EgressTlsConfigPatch = {
  target?: string;
  binding?: EgressTlsProfileBinding;
  removeTarget?: string;
  profiles?: Record<string, EgressTlsProfileBinding>;
};

export type AttributionFusionSource =
  | "authoritative"
  | "manual_binding"
  | "unique_fingerprint"
  | "shared_fingerprint"
  | "unknown";

export type AttributionTier = "verified" | "inferred" | "unknown";

export type AttributionEvidenceItem = {
  kind: string;
  tier: AttributionTier;
  value: string;
};

export type ApplicationAttribution = {
  appName: string;
  appId?: string;
  attributionSource: AttributionFusionSource;
  confidence: AttributionConfidence;
  ja4?: string;
  ambiguous: boolean;
  conflict: boolean;
  candidateApps?: string[];
  explanation?: string;
  tier?: AttributionTier;
  evidence?: AttributionEvidenceItem[];
};

export type FingerprintProfileRecord = {
  ja4: string;
  ja3Samples?: string[];
  observedApps: string[];
  totalObservations: number;
  lastSeenAt: number;
  ambiguous: boolean;
  suggestedApp?: string;
};

export type ManualFingerprintBinding = {
  ja4: string;
  appName: string;
  note?: string;
  updatedAt: number;
};

export type ManualBindingUpsert = {
  ja4: string;
  appName: string;
  note?: string;
};

export type QuicCaptureCapability = {
  status: string;
  parserReady: boolean;
  liveCaptureActive: boolean;
  reason: string;
  fingerprintStatus?: string;
  mitmStatus?: string;
  listenAddr?: string;
};

export type FingerprintProfilesSnapshot = {
  profiles: FingerprintProfileRecord[];
  manualBindings: ManualFingerprintBinding[];
  quicCapability: QuicCaptureCapability;
};

export type BabelTeleMode = "off" | "observe" | "direct" | "decoder";

export type BabelTeleCompressionBackend = "deterministic" | "llm";

export type BabelTeleOptions = {
  compressionBackend: BabelTeleCompressionBackend;
  llmMinSegmentTokens: number;
  compressorModel?: string;
  decoderModel?: string;
};

export type BabelTeleMetrics = {
  mode: BabelTeleMode;
  compressionBackend?: BabelTeleCompressionBackend;
  effectiveMode: string;
  compressed: boolean;
  compressedSegments: number;
  skippedSegments: number;
  skipReasons?: string[];
  originalEstimatedTokens: number;
  compressedEstimatedTokens: number;
  protocolNoteEstimatedTokens?: number;
  netEstimatedSavedTokens?: number;
  savedRatio: number;
  compileDurationMs: number;
  cacheHits: number;
  cacheMisses: number;
  anchorsTotal: number;
  anchorsPreserved: number;
  anchorFallbackCount: number;
  compressorExecuted?: boolean;
  compressorCalls?: number;
  compressorStatus?: string;
  compressorReasoningStatus?: string;
  compressorTokensIn?: number;
  compressorTokensOut?: number;
  compressorUsageQuality?: UsageQuality;
  compressorDurationMs?: number;
  compressorCostEstimate?: number;
  decoderExecuted: boolean;
  decoderStatus: string;
  decoderReason?: string;
  decoderReasoningStatus?: string;
  decoderTokensIn?: number;
  decoderTokensOut?: number;
  decoderUsageQuality?: UsageQuality;
  decoderDurationMs?: number;
  decoderCostEstimate?: number;
};

export type BabelTeleCacheStats = {
  entries: number;
  capacity: number;
  hits: number;
  misses: number;
  evictions: number;
};

export type BabelTeleConfigSnapshot = {
  agents: Record<string, BabelTeleMode>;
  options?: BabelTeleOptions;
  cache: BabelTeleCacheStats;
};

export type BabelTeleConfigPatch = {
  agent?: string;
  mode?: BabelTeleMode;
  agents?: Record<string, BabelTeleMode>;
  options?: Partial<BabelTeleOptions>;
};

export type MediaRef = {
  sha256: string;
  side: "request" | "response" | string;
  mime: string;
  rawBytes: number;
  storedBytes: number;
  evicted?: boolean;
};

export type BodyStorageMeta = {
  rawBytes: number;
  storedBytes: number;
  contentType?: string;
  truncated?: boolean;
  evicted?: boolean;
  binaryOmitted?: boolean;
};

export type StorageStats = {
  limitBytes: number;
  totalBytes: number;
  metaBytes: number;
  textBodiesBytes: number;
  mediaBytes: number;
  eventsBytes: number;
  requestCount: number;
  textBodyCount: number;
  mediaCount: number;
  evictedBodyCount: number;
  evictedMediaCount: number;
};

export type StorageClearResult = {
  freedBytes: number;
  clearedItems: number;
  stats: StorageStats;
};

/** 头部键值对（保序、保留重复头）。 */
export type HeaderPair = { name: string; value: string };

/** 开发模式（settings devMode）下网关采集的完整请求/响应字段。凭据值按
 *  settings redact 掩码（`Bearer sk-a…7890`）。 */
export type RequestLogDev = {
  /** 决策原因（PolicyEvaluator reason）。 */
  reason: string;
  /** 网关内部说明 / 错误形状。 */
  detail: string;
  modelSource: string;
  adapter: string;
  connectionId: string;
  /** `frontend` | `mitm`。 */
  listener: string;
  streaming: boolean;
  /** SSE 首个完整事件时延（ms）。 */
  firstEventMs?: number;
  bytesToUpstream: number;
  bytesToClient: number;
  /** 请求行 query（不含 `?`；无 query = 缺席）。 */
  query?: string;
  /** 实际发往上游的 URL（route 后指向 provider）。 */
  upstreamUrl: string;
  /** 客户端 → 网关的请求头（原始）。 */
  requestHeaders: HeaderPair[];
  /** 网关 → 上游的请求头（route 改写 / 凭据注入 / 清洗之后）。 */
  upstreamRequestHeaders: HeaderPair[];
  /** 上游 → 网关的响应头（hop-by-hop 清洗后的端到端头）。 */
  responseHeaders: HeaderPair[];
};

export type RequestsQuery = {
  limit?: number;
  sinceId?: string;
  agentId?: string;
  endpointId?: string;
  status?: ReqStatus;
  modifiedOnly?: boolean;
  modelOnly?: boolean;
  excludePassthrough?: boolean;
  q?: string;
  from?: number;
  to?: number;
  provider?: string;
  model?: string;
  protocol?: string;
  sort?: "ts_desc" | "ts_asc" | "latency_desc" | "tokens_desc";
};

export type RequestsPage = {
  requests: RequestLog[];
  nextSinceId?: string;
  totalMatched?: number;
};

export type UsageGroupBy = "agent" | "endpoint" | "provider" | "model" | "time";

export type UsageBucket = {
  key: string;
  tokensIn: number;
  tokensOut: number;
  cached: number;
  requests: number;
  errors: number;
  costEstimate?: number;
  pricedRequests?: number;
  unpricedRequests?: number;
  missingUsageRequests?: number;
};

export type UsageQuery = { from?: number; to?: number; groupBy?: UsageGroupBy };

export type UsageCoverageSummary = {
  totalRequests: number;
  observedUsageRequests: number;
  missingUsageRequests: number;
  unparsedOrPassthroughRequests: number;
  pricedRequests: number;
  unpricedRequests: number;
  note: string;
};

export type UsageReport = {
  buckets: UsageBucket[];
  coverage?: UsageCoverageSummary;
};

export type SessionSummary = {
  sessionId: string;
  sessionSource: string;
  sessionSourceNote?: string;
  agentId?: string;
  agentLabel: string;
  providers: string[];
  models: string[];
  requestCount: number;
  errorCount: number;
  tokensIn: number;
  tokensOut: number;
  cached: number;
  costEstimate?: number;
  unpricedRequests: number;
  startedAt: number;
  lastActivityAt: number;
};

export type SessionsPage = {
  sessions: SessionSummary[];
  total: number;
};

export type SessionDetail = {
  session: SessionSummary;
  requests: RequestLog[];
};

/* ------------------------------------------------------------------ */
/* 1.11 DiagnosticEvent / RecoveryEvent                                */
/* ------------------------------------------------------------------ */

export type DiagnosticComponent =
  | "gateway"
  | "frontend"
  | "socks"
  | "systemProxy"
  | "upstream"
  | "internet"
  | "watchdog";

export type DiagnosticEvent = {
  id: string;
  at: number;
  level: "info" | "warn" | "error" | "ok";
  kind: "incident" | "repair";
  title: string;
  detail?: string;
  component?: DiagnosticComponent;
};

export type RecoveryPhase =
  | "prepared"
  | "applied"
  | "active"
  | "stopping"
  | "restored"
  | "failed"
  | "external_change";

export type RecoveryEvent = {
  id: string;
  at: number;
  phase: RecoveryPhase;
  journalPath: string;
  detail?: string;
};

export type RecoverySnapshot = {
  /** Recovery Journal 当前内容（phase/expectedPort/listenHost/mitmPort/gatewayPort/controlPort 等同形字段）。 */
  journal: Record<string, unknown>;
  events: RecoveryEvent[];
};

/* ------------------------------------------------------------------ */
/* 1.12 RuntimeEvent — 事件流（SSE envelope，ARCH §12）                */
/* ------------------------------------------------------------------ */

export type RuntimeEventSource = "frontend" | "gateway" | "mitm" | "watchdog" | "control" | "launch";

export type RuntimeEventScope = "connection" | "request" | "session" | "system";

export type RuntimeEvent = {
  id: string;
  at: number;
  /** "request.started" | "request.completed" | "agent.seen" | "launch.updated"
   *  | "proxy.changed" | "proxy.external_change" | "health.changed" | "recovery.phase" | … */
  type: string;
  source: RuntimeEventSource;
  launchSessionId?: string;
  requestId?: string;
  agentId?: string;
  /** 证据引用（日志行/flow id），不嵌正文。 */
  evidence?: { kind: string; ref: string }[];
  observation: "observed" | "inferred";
  confidence?: AttributionConfidence;
  scope: RuntimeEventScope;
  /** 元数据；禁止 prompt/密钥/响应正文。 */
  payload?: Record<string, unknown>;
};

/* ------------------------------------------------------------------ */
/* PolicyEvaluator 输出（dry-run 与 RequestLog.trace 同一来源）         */
/* ------------------------------------------------------------------ */

export type PolicyPhase = "pre_tls" | "request";

export type RoutingStrategy =
  | "fixed"
  | "in_order"
  | "round_robin"
  | "weighted"
  | "least_used"
  | "speed_first"
  | "cheapest_first"
  | "small_context_first"
  | "quota_first"
  | "use_before_expiry"
  | "free_first"
  | "drain";

export type RoutingCandidate = {
  id: string;
  providerId?: string;
  modelId?: string;
  subscriptionAccountId?: string;
  nestedGroupId?: string;
  weight: number;
  priority: number;
  enabled: boolean;
  isFree: boolean;
};

export type AffinityMode = "auto" | "session" | "turn" | "off" | "strict";

export type SessionKeySource =
  | "explicit_header"
  | "explicit_body"
  | "launch_session"
  | "local_derived"
  | "none";

export type FailureKind =
  | "connect_failed"
  | "tls_handshake_failed"
  | "tls_verify_failed"
  | "upstream_timeout"
  | "response_aborted"
  | "partial_stream_delivered"
  | "http_auth_error"
  | "http_rate_limited"
  | "http_server_error"
  | "http_client_error"
  | "protocol_incompatible"
  | "client_cancelled";

export type CircuitState = "closed" | "open" | "half_open";

export type FailoverPolicy = {
  maxAttempts: number;
  retryOnConnectError: boolean;
  retryOnRateLimit: boolean;
  retryOnServerError: boolean;
  retryOnTimeout: boolean;
  allowNonIdempotentRetry: boolean;
  cooldownSecs: number;
  halfOpenProbeLimit: number;
};

export type AttemptRecord = {
  attempt: number;
  candidateId: string;
  providerId: string;
  modelId?: string;
  accountId?: string;
  failureKind?: FailureKind;
  httpStatus?: number;
  latencyMs: number;
  outcome: string;
  reason?: string;
};

export type ProviderCircuitSnapshot = {
  providerId: string;
  state: CircuitState;
  failureCount: number;
  lastFailureKind?: FailureKind;
  cooldownUntil?: number;
  probesInFlight: number;
  recoveryRampPct: number;
};

export type RequestAffinityInfo = {
  mode: AffinityMode;
  hit: boolean;
  sessionKeySource: SessionKeySource;
  sessionKeyLimitation?: string;
  pinnedCandidateId?: string;
  switched: boolean;
  switchReason?: string;
};

export type RoutingHealthResponse = {
  circuits: ProviderCircuitSnapshot[];
  activeSessions: number;
  nowSecs: number;
};

export type MiddlewareKind =
  | "param_transform"
  | "model_alias"
  | "header_normalize"
  | "system_prompt_inject"
  | "history_trim"
  | "sensitive_redact"
  | "response_header_fix";

export type MiddlewarePhase = "request" | "response_headers";

export type MiddlewareErrorPolicy = "fail_open" | "fail_closed";

export type MiddlewareStatus =
  | "applied"
  | "skipped"
  | "timed_out"
  | "error_fail_open"
  | "error_fail_closed"
  | "blocked_security";

export type MiddlewareSpec = {
  id: string;
  name: string;
  kind: MiddlewareKind;
  phase: MiddlewarePhase;
  enabled: boolean;
  order: number;
  timeoutMs: number;
  errorPolicy: MiddlewareErrorPolicy;
  sideEffects: string[];
  ioSpec: string;
  config: Record<string, unknown>;
  updatedAt?: number;
};

export type MiddlewareTraceEntry = {
  id: string;
  kind: MiddlewareKind;
  phase: MiddlewarePhase;
  order: number;
  durationUs: number;
  status: MiddlewareStatus;
  modified: boolean;
  promptMutated: boolean;
  note?: string;
};

export type MiddlewarePreviewResult = {
  allowed: boolean;
  error?: string;
  modified: boolean;
  headers: Record<string, string>;
  body: Record<string, unknown>;
  trace: MiddlewareTraceEntry[];
};

export type GatewayHookEvent =
  | "request_received"
  | "request_normalized"
  | "request_before_route"
  | "request_after_route"
  | "upstream_before_send"
  | "upstream_headers"
  | "upstream_chunk"
  | "response_completed"
  | "request_failed"
  | "request_cancelled";

export type HookMode = "async" | "sync";

export type HookKind = "runtime_event_bridge" | "metrics_counter" | "audit_log" | "local_webhook";

export type GatewayHookSpec = {
  id: string;
  name: string;
  kind: HookKind;
  enabled: boolean;
  events: GatewayHookEvent[];
  mode: HookMode;
  timeoutMs: number;
  targetUrl?: string;
  updatedAt?: number;
};

export type HookDeliveryRecord = {
  hookId: string;
  event: GatewayHookEvent;
  connectionId: string;
  tsMs: number;
  durationUs: number;
  status: string;
  note?: string;
};

export type HookStats = {
  delivered: number;
  failed: number;
  timedOut: number;
};

export type PluginLifecycleState =
  | "discovered"
  | "installed"
  | "enabled"
  | "disabled"
  | "failed"
  | "updating"
  | "rolled_back";

export type PluginOrigin = "builtin_official" | "local_declarative";

export type PluginTrustBoundary =
  | "in_process_builtin"
  | "declarative_config_only"
  | "external_process_rpc_reserved";

export type PluginUiSlot =
  | "home_summary"
  | "traffic_analytics"
  | "routing_extension"
  | "settings_section";

export type PluginIntegrityMetadata = {
  sha256?: string;
  signed: boolean;
  signer?: string;
};

export type PluginManifest = {
  pluginId: string;
  name: string;
  version: string;
  description: string;
  publisher: string;
  pluginApiVersion: number;
  supportedQioqioVersions: string;
  capabilities: string[];
  requestedPermissions: string[];
  entrypoint: string;
  adapterType: string;
  configSchema: Record<string, unknown>;
  integrity?: PluginIntegrityMetadata;
  uiSlot?: PluginUiSlot;
  updateUrl?: string;
  homepage?: string;
};

export type PluginVersionRecord = {
  version: string;
  manifest: PluginManifest;
  config: Record<string, unknown>;
  installedAt: number;
  status: string;
};

export type PluginLifecycleEvent = {
  action: string;
  fromVersion?: string;
  toVersion?: string;
  ok: boolean;
  detail?: string;
  ts: number;
};

export type PluginRecord = {
  manifest: PluginManifest;
  origin: PluginOrigin;
  trustBoundary: PluginTrustBoundary;
  state: PluginLifecycleState;
  grantedPermissions: string[];
  config: Record<string, unknown>;
  previousVersion?: PluginVersionRecord;
  history: PluginLifecycleEvent[];
  lastError?: string;
  registeredResources: string[];
  updatedAt: number;
};

export type PluginValidationResult = {
  valid: boolean;
  errors: string[];
  grantedPermissions: string[];
};

export type PluginUpdateOutcome = {
  updated: boolean;
  rolledBack: boolean;
  error?: string;
  plugin: PluginRecord;
};

export type ExternalMcpServerConfig = {
  id: string;
  name: string;
  transport: "stdio" | "sse" | "streamable_http";
  commandOrUrl: string;
  args: string[];
  envKeys: string[];
  targetAgents: string[];
  enabled: boolean;
  note?: string;
  updatedAt?: number;
};

export type RoutingGroup = {
  id: string;
  name: string;
  description?: string;
  enabled: boolean;
  strategy: RoutingStrategy;
  defaultModel?: string;
  candidates: RoutingCandidate[];
  fallbackGroupId?: string;
  affinityMode?: AffinityMode;
  failoverPolicy?: FailoverPolicy;
  updatedAt?: number;
};

export type IntentMatchConditions = {
  agent?: string;
  endpoint?: string;
  model?: string;
  minContextTokens?: number;
  maxContextTokens?: number;
  reasoningEffort?: string;
  keywords: string[];
};

export type IntentCategory = {
  id: string;
  name: string;
  description: string;
  targetGroupId: string;
  priority: number;
  enabled: boolean;
  matchConditions: IntentMatchConditions;
};

export type IntentRouterConfig = {
  enabled: boolean;
  classifierProviderId?: string;
  classifierModelId?: string;
  timeoutMs: number;
  defaultGroupId?: string;
  sessionIntentPersistence: boolean;
  minimizeInput: boolean;
  categories: IntentCategory[];
};

export type ExcludedCandidate = {
  candidateId: string;
  providerId?: string;
  modelId?: string;
  accountId?: string;
  reason: string;
};

export type RankedCandidate = {
  rank: number;
  candidateId: string;
  providerId?: string;
  modelId?: string;
  accountId?: string;
  scoreSummary: string;
};

export type IntentDecisionTrace = {
  enabled: boolean;
  classifier?: string;
  matchedIntentId?: string;
  rawConfidence?: number;
  confidenceNote?: string;
  latencyMs?: number;
  matchedRule?: string;
  fallbackReason?: string;
  inheritedFromSession: boolean;
};

export type RoutingExplanation = {
  configVersion: number;
  groupId?: string;
  strategy?: RoutingStrategy;
  matchedRuleId?: string;
  intent?: IntentDecisionTrace;
  excludedCandidates: ExcludedCandidate[];
  rankedCandidates: RankedCandidate[];
  affinityApplied: boolean;
  affinityMode?: AffinityMode;
  affinityNote?: string;
  sessionKeySource?: SessionKeySource;
  sessionKeyLimitation?: string;
  strictError?: string;
  failoverUsed: boolean;
  failoverReason?: string;
  selectedProvider?: string;
  selectedModel?: string;
  selectedAccountId?: string;
  fallbackReason?: string;
  attempts?: AttemptRecord[];
};

export type PolicyDecision = {
  decision: string;
  strategy: Strategy;
  reason: string;
  phase: PolicyPhase;
  endpointId?: string;
  trace: TraceStep[];
  routingExplanation?: RoutingExplanation;
};

export type DryRunInput = {
  appStableKey?: string;
  host: string;
  port: number;
  path?: string;
  method?: string;
  ingressMode: IngressMode;
};

/* ------------------------------------------------------------------ */
/* 端口与配置（00-port-map.md §3；默认值唯一来源为该文档）              */
/* ------------------------------------------------------------------ */

export type PortsConfig = {
  /** 默认 18080。 */
  frontend: number;
  /** 默认 18081（只读，UI 不提供修改入口）。 */
  mitm: number;
  /** 默认 8787。 */
  gateway: number;
  /** 默认 18082（UI 不直连，经 UDS/token 桥）。 */
  control: number;
  /** 默认 18083；socksEnabled=false 时不监听。 */
  socks: number;
  /** 默认 [18100, 18199]。 */
  launchPool: [number, number];
  /** 默认 "auto"；显式形如 http://127.0.0.1:7890；"none"=直连。 */
  upstream: string;
};

/**
 * 端口默认值镜像自 docs/implementation/00-port-map.md §1/§3（唯一来源）。
 * 仅作为「后端不可达时的展示兜底」；运行时真实端口一律以 GET /api/config 为准，
 * UI 永不本地持久化端口。
 */
export const DEFAULT_PORTS: PortsConfig = {
  frontend: 18080,
  mitm: 18081,
  gateway: 8787,
  control: 18082,
  socks: 18083,
  launchPool: [18100, 18199],
  upstream: "auto",
};

/* ------------------------------------------------------------------ */
/* §3.1/§3.11 系统 / 设置                                              */
/* ------------------------------------------------------------------ */

export type LegacyHealth = {
  status: "ok" | "degraded";
  service: string;
  pid: number;
  /** legacy 端点（control.py）报 unix 秒浮点数；新端点一律 unix ms。 */
  checked_at: number;
  summary: unknown;
  contractVersion?: number;
  daemon?: DaemonBuildInfo;
};

export type GlobalTrafficMode = "normal_routing" | "llm_passthrough" | "full_bypass";

export type AppSettings = {
  launchAtLogin: boolean;
  closeBehavior: "hide" | "quit";
  appearance: "system" | "light" | "dark" | "cream";
  menubarIcon: boolean;
  ingress: IngressState[];
  ports: PortsConfig;
  storeBodies: boolean;
  logRetention: number;
  logStorageLimitMb?: number;
  redact: boolean;
  /** 开发模式：记录保留所有字段（正文不截断、头部/query 入记录）。旧版
   *  daemon 不回显该字段 → 缺席视为关闭。重启 daemon 生效。 */
  devMode?: boolean;
  timeout: number;
  retries: number;
  concurrency: number;
  telemetry: boolean;
  httpsInspection: boolean;
  trafficMode?: GlobalTrafficMode;
  babelTeleAgents?: Record<string, BabelTeleMode>;
  babelTeleOptions?: BabelTeleOptions;
  egressTlsProfiles?: Record<string, EgressTlsProfileBinding>;
};

export type AppConfig = {
  ports: PortsConfig;
  upstream: { url: string };
  ingress: IngressState[];
  launchAtLogin: boolean;
};

/* ------------------------------------------------------------------ */
/* §3.3 未知来源                                                       */
/* ------------------------------------------------------------------ */

export type UnknownProcess = {
  id: string;
  process: string;
  pid: number;
  path: string;
  requests: number;
  hosts: string[];
  lastSeenAt: number;
  ignored?: boolean;
  verificationLevel?: AttributionConfidence;
  attributionSource?: AgentAttributionSource;
  processStartTime?: number;
  parentPid?: number;
  stableKey?: string;
  evidence?: string[];
};

/* ------------------------------------------------------------------ */
/* §3.2 系统代理快照（system_proxy.py Snapshot.to_dict 同形）           */
/* ------------------------------------------------------------------ */

export type ProxyServiceConfig = Record<string, unknown>;

export type ProxyServiceSnapshot = {
  name: string;
  serviceId: string;
  device: string;
  enabled: boolean;
  protocolEnabled: boolean;
  config: ProxyServiceConfig;
};

/** GET /api/proxy/current|backup 的快照形状。 */
export type ProxySnapshot = {
  capturedAt: string;
  active: Record<string, unknown>;
  services: ProxyServiceSnapshot[];
};

/* ------------------------------------------------------------------ */
/* §3.8 / §3.10 / §3.13 操作响应                                       */
/* ------------------------------------------------------------------ */

export type ProviderTestResult = {
  ok: boolean;
  latencyMs?: number;
  error?: string;
  checkedAt: string;
  discoveredModels?: string[];
};

export type DiagnosticsCheckResult = {
  id: string;
  ok: boolean;
  level: "info" | "warn" | "error" | "ok";
  title: string;
  detail?: string;
};

/** 后端实际回包（control.py /api/takeover）：dry-run 带 conflicts/preview，
 *  正式接管回 {systemProxy, phase}（没有 dryRun:false 字段）。 */
export type TakeoverResult =
  | { dryRun: true; conflicts: { port: number; holder?: string }[]; preview: Record<string, unknown> }
  | { systemProxy: RuntimeStatus["systemProxy"]; phase?: RuntimePhase };

export type ProxyRestoreResult = { restored: boolean; network: string[] };

export type ConflictAction = "keep_user" | "retake" | "restore_backup";

export type EnvCheckResult = {
  macOS: string;
  networksetupAvailable: boolean;
  existingProxy: Record<string, unknown>;
  conflictPorts: { port: number; holder?: string }[];
};

export type OnboardingBackupResult = { snapshotPath: string };

export type GatewayTestRequestResult = { ok: boolean; ttftMs: number; marker: string; detail?: string };

/** 统一错误体（00-api-contract.md §0；409 专用于端口冲突/外部变更）。error 为机器码。 */
export type ApiErrorBody = { error?: string; detail?: string; contractVersion?: number };

/* ------------------------------------------------------------------ */
/* §3.14 Stage 08 Network Compatibility, QUIC, Watchdog & Coexistence */
/* ------------------------------------------------------------------ */

export type QuicObservationRecord = {
  id: string;
  observedAt: number;
  peerAddr: string;
  upstreamAddr?: string;
  quicVersion?: string;
  fingerprintStatus: string;
  mitmStatus: string;
  ja4?: string;
  ja3?: string;
  alpn?: string;
  sniPresent?: boolean;
  detail?: string;
};

export type QuicRuntimeSnapshot = {
  capability: QuicCaptureCapability;
  packetsForwarded: number;
  packetsCaptured: number;
  parseFailures: number;
  unsupportedVersions: number;
  insufficientKeyMaterial: number;
  recentObservations: QuicObservationRecord[];
};

export type QuicInspectResponse = {
  fingerprintStatus: string;
  mitmStatus: string;
  quicVersion?: string;
  quicVersionRaw?: number;
  ingressTls: IngressTlsInfo;
  detail?: string;
};

export type TlsPinningHostEvent = {
  host: string;
  port: number;
  app?: string;
  classification: string;
  detail: string;
  action: string;
  observedAt: number;
};

export type TlsCompatibilitySnapshot = {
  pinningPolicy: string;
  availableEgressPresets: string[];
  egressImpersonationModes: string[];
  handshakeFailures: TlsPinningHostEvent[];
};

export type UpstreamProbeDiagnostic = {
  target: string;
  ok: boolean;
  failureKind?: string;
  detail: string;
  latencyMs?: number;
  checkedAt: number;
};

export type UpstreamCoexistenceStatus = {
  configuredUpstream: string;
  resolvedUpstream: string;
  currentEpoch: number;
  establishedConnectionMigration: string;
  loopGuardPorts: number[];
  lastProbe?: UpstreamProbeDiagnostic;
};

export type WatchdogStatusSnapshot = {
  state: HealthState;
  failureThreshold: number;
  consecutiveHealthFailures: number;
  transientRpcErrors: number;
  minActionIntervalSecs: number;
  externalConflictDetected: boolean;
  lastDecision: string;
  lastActionReason?: string;
  lastActionAt?: number;
};

export type PlatformNetworkCapability = {
  platform: string;
  takeoverMechanism: string;
  processAttribution: string;
  quicCaptureSupport: string;
  caTrustPolicy: string;
  testCoverage: string;
  notes: string;
};

export type LocalProviderSourceCategory = "local_service" | "cc-switch" | "agent" | "magpie";

export type LocalProviderCandidate = {
  id: string;
  source: LocalProviderSourceCategory;
  sourceLabel: string;
  configPath: string;
  name: string;
  baseUrl: string;
  protocol: "openai-compat" | "openai-chat" | "openai-responses" | "anthropic" | "gemini";
  local: boolean;
  hasKey: boolean;
  apiKeyMasked: string;
  models: string[];
  alreadyConfigured: boolean;
  matchedProviderId?: string;
};

export type LocalProviderScanResult = {
  scanId: string;
  scannedAt: string;
  items: LocalProviderCandidate[];
};

export type LocalProviderImportResult = {
  imported: number;
  updated: number;
  skipped: number;
  failed: number;
  providerIds: string[];
  errors: string[];
};

export type NetworkCompatibilitySnapshot = {
  contractVersion: number;
  watchdog: WatchdogStatusSnapshot;
  quic: QuicRuntimeSnapshot;
  tls: TlsCompatibilitySnapshot;
  upstream: UpstreamCoexistenceStatus;
  platformMatrix: PlatformNetworkCapability[];
};
