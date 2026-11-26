import { create } from "zustand";
import { persist, createJSONStorage, type StateStorage } from "zustand/middleware";
import type {
  Agent,
  AgentProfile,
  DiagEvent,
  ExternalMcpServerConfig,
  FailureKind,
  GatewayHookEvent,
  GatewayHookSpec,
  HookDeliveryRecord,
  HookStats,
  HostEntry,
  IntentRouterConfig,
  MiddlewarePreviewResult,
  MiddlewareSpec,
  Model,
  Page,
  PluginManifest,
  PluginRecord,
  PluginValidationResult,
  Provider,
  ProviderCircuitSnapshot,
  ProxyService,
  RequestDetail,
  RequestLog,
  RoutingExplanation,
  RoutingGroup,
  Rule,
  RuleAction,
  Scenario,
  Settings,
  Strategy,
  SubscriptionAccount,
  SubscriptionAdapterDescriptor,
  SubscriptionAuthMethod,
  UnknownProcess,
} from "@/data/types";
import {
  agentStrategy,
  actionLabel,
  defaultRule,
  STRATEGY_META,
  UNKNOWN_ID,
} from "@/lib/routing";
import { followGlobalLabel } from "@/components/agents/strategyTag";
import { ApiError, api } from "@/lib/api/client";
import {
  hostEntriesToBypass,
  hostEntriesToEndpoints,
  requestFromCanonical,
  settingsFromCanonical,
} from "@/lib/api/adapters";
import { demoImpl } from "@/lib/demo/demoMode";
import type {
  AppSettings,
  BabelTeleMode,
  BabelTeleOptions,
  BypassSnapshot,
  ConflictAction,
  CustomProtocolSpec,
  Endpoint,
  GlobalTrafficMode,
  IngressMode,
  IngressState,
  LaunchSession,
  LegacyHealth,
  LocalProviderImportResult,
  LocalProviderScanResult,
  PortsConfig,
  ProxySnapshot,
  RuntimeStatus,
  DeviceAuthStartResponse,
} from "@/lib/api/schema";
import {
  evaluateDaemonCompatibility,
  getStaticAppBuildInfo,
  type AppBuildInfo,
  type DaemonCompatibilityReport,
} from "@/core/versionCompat";
import { controlOrigin, isMenubarWindow } from "@/lib/api/bridge";
import { createWindowScopedStorage } from "@/core/windowStorage";
import {
  refreshIngress,
  refreshRequests,
  refreshRules,
  refreshEndpoints,
  refreshCustomProtocols,
  refreshBypass,
  refreshProviders,
  refreshDiscovery,
  refreshAgentProfiles,
  refreshEvents,
  refreshLaunch,
  refreshModels,
  refreshRouting,
  refreshExtensions,
  refreshPlugins,
  refreshCapabilities,
  refreshCapabilityUpdates,
  refreshToolExecutions,
  refreshCapabilityApprovals,
  refreshSubscriptions,
  refreshSettings,
  refreshStatus,
  refreshUnknown,
  refreshAll,
  reconnectRuntime,
} from "./serverSync";
import type {
  AgentsTab,
  CapabilityTab,
  NetworkTab,
  ProvidersTab,
  RoutingAdvancedTab,
  RoutingTab,
  TrafficTab,
} from "@/core/hashRouting";
import type {
  ActiveToolSummary,
  ApprovalDecisionKind,
  ApprovalsSnapshot,
  CapabilityActivityEvent,
  CapabilityDataSource,
  CapabilityGovernanceState,
  CapabilityPolicies,
  CapabilitySnapshot,
  CapabilityUpdateConfig,
  CapabilityUpdateItem,
  CapabilityUpdatesSnapshot,
  ConflictResolutionStrategy,
  LoadedSkillResult,
  McpClientSnippets,
  QioqioSkillWriteInput,
  ToolExecutionRecord,
  ToolExecutionResult,
  UpstreamSourceSpec,
} from "@/lib/capabilities/types";
import {
  dismissIdsInState,
  dismissProvidersInState,
  dismissUpdatesInState,
  isCapabilityUpdateDismissed,
  loadDismissedNotices,
  restoreIdsInState,
  restoreProvidersInState,
  restoreUpdatesInState,
  saveDismissedNotices,
  type DismissedNoticesState,
} from "@/core/dismissedNotices";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { emptyCapabilitySnapshot } from "@/lib/capabilities/selectors";
import {
  persistCapabilityGovernance,
  triggerCapabilityScan,
} from "@/lib/capabilities/service";

export type Toast = {
  id: number;
  title: string;
  detail?: string;
  tone?: "ok" | "warn" | "err" | "info";
  action?: { label: string; run: () => void };
};

export type Commit = {
  at: number;
  inFlight: number;
  verifiedReqId?: string;
  verifiedAt?: number;
  verifiedRule?: string;
  expected: boolean;
};

export type CheckItem = {
  id: string;
  label: string;
  state: "pending" | "running" | "ok" | "warn" | "err";
  detail?: string;
};

type GatewayState = {
  status: "running" | "starting" | "unresponsive" | "stopped";
  startedAt: number;
  step?: string;
};
type ProxyState = {
  status: "active" | "inactive" | "conflict" | "temp-restored";
  current: ProxyService[];
  backup: ProxyService[];
  backupAt: number;
  changedAt?: number;
};

export type ConnectionState = "connecting" | "open" | "reconnecting" | "offline";

/**
 * 单一 Zustand store，按 00-ui-migration-map.md §3 分为两层：
 * - serverState（agents/rules/requests/settings/runtime/…）：daemon 是唯一事实来源，
 *   仅由 serverSync（REST 拉取 + SSE 失效重取）和 API 动作回包写入，绝不入 localStorage；
 * - uiState（page/selection/inspector/filters/paused/toasts/…）：纯 UI 暂态，允许持久化。
 *
 * 原型时代的模拟业务行为（tick/随机请求/假 takeover/假检查）已隔离到
 * `@/lib/demo/demoRuntime.ts`（仅 VITE_DEMO_MODE=1 动态加载）；生产分支全部走
 * `@/lib/api/client.ts` 的 typed API。
 */
export type Data = {
  /* ---- UI 暂态 ---- */
  now: number;
  page: Page;
  selectedAgentId: string;
  inspectorOpen: boolean;
  pausedAt: number | null;
  toasts: Toast[];
  drawerReqId: string | null;
  onboarded: boolean;
  onboardingOpen: boolean;
  windowState: "open" | "closed" | "quit";
  maximized: boolean;
  paletteOpen: boolean;
  commits: Record<string, Commit>;
  recentModels: string[];
  focusRuleId: string | null;
  focusProviderId: string | null;
  focusCapabilityAgent: string | null;
  trafficApp: string | null;
  menubarOpen: boolean;
  addAgentOpen: boolean;
  editAgentId: string | null;
  agentsTab: AgentsTab;
  capabilitiesTab: CapabilityTab;
  trafficTab: TrafficTab;
  routingTab: RoutingTab;
  routingAdvancedTab: RoutingAdvancedTab;
  sidebarCollapsed: boolean;
  providersTab: ProvidersTab;
  networkTab: NetworkTab;
  apiCapabilities: Record<string, "ok" | "not_implemented" | "error">;

  /* ---- serverState 缓存（daemon 权威） ---- */
  connection: ConnectionState;
  lastSyncAt?: number;
  agents: Agent[];
  unknown: UnknownProcess[];
  agentProfiles: AgentProfile[];
  rules: Rule[];
  providers: Provider[];
  models: Model[];
  subscriptions: SubscriptionAccount[];
  subscriptionAdapters: SubscriptionAdapterDescriptor[];
  routingGroups: RoutingGroup[];
  routingVersion: number;
  intentConfig: IntentRouterConfig;
  routingCircuits: ProviderCircuitSnapshot[];
  activeAffinitySessions: number;
  middlewares: MiddlewareSpec[];
  middlewareVersion: number;
  hooks: GatewayHookSpec[];
  hookDeliveries: HookDeliveryRecord[];
  hookStats: Record<string, HookStats>;
  plugins: PluginRecord[];
  pluginApiVersion: number;
  externalMcpServers: ExternalMcpServerConfig[];
  capabilities: CapabilitySnapshot;
  capabilitiesSource: CapabilityDataSource;
  capabilitiesScanning: boolean;
  capabilityUpdates: CapabilityUpdatesSnapshot | null;
  capabilityUpdatesChecking: boolean;
  capabilityUpdatingIds: Record<string, boolean>;
  dismissedNotices: DismissedNoticesState;
  toolExecutions: { active: ActiveToolSummary[]; recent: ToolExecutionRecord[] };
  capabilityApprovals: ApprovalsSnapshot;
  mcpClientSnippets: McpClientSnippets | null;
  endpoints: HostEntry[];
  bypass: HostEntry[];
  requests: RequestLog[];
  /** 每次成功拉取 /api/requests 自增；供页面（请求记录）感知后台更新并重查。 */
  requestsVersion: number;
  /** 抽屉当前请求的单条详情重载荷（正文 + 开发模式字段）。列表不带这些
   *  字段且会整体刷新，所以单独存放；只保留当前打开的一条（正文可达数 MB）。 */
  requestDetail: RequestDetail | null;
  events: DiagEvent[];
  settings: Settings;
  /** RuntimeStatus（00-api-contract.md §1.1）：分项健康，三胶囊/诊断页数据源。 */
  runtime: RuntimeStatus | null;
  /** Daemon 匿名健康与构建元数据（用于判断旧版 Daemon / 401 鉴权失败）。 */
  daemonHealth: LegacyHealth | null;
  /** 当前 App 构建元数据（Vite define + Tauri app_info）。 */
  appBuildInfo: AppBuildInfo;
  /** App ↔ Daemon 兼容性诊断。 */
  daemonCompatibility: DaemonCompatibilityReport;
  launchSessions: LaunchSession[];
  ingress: IngressState[];
  checks: { running: boolean; at?: number; items: CheckItem[] };
  /** 派生视图（RuntimeStatus → 原型 gateway/proxy 形状，页面接入步移除）。 */
  gateway: GatewayState;
  proxy: ProxyState;
  /** 正在执行系统代理接管或恢复（防止前端双触发/重复点击并发调用 daemon）。 */
  takeoverPending: boolean;
  /** 原型场景开关：生产恒 "normal"，仅 Demo 模式可变。 */
  scenario: Scenario;

  /* ---- server 原始快照（PUT 无损重建用，非权威展示数据） ---- */
  endpointsCanonical: Endpoint[];
  customProtocols: CustomProtocolSpec[];
  customProtocolTemplate: CustomProtocolSpec | null;
  bypassSnapshot: BypassSnapshot | null;
  proxyCurrentSnapshot: ProxySnapshot | null;
  proxyBackupSnapshot: ProxySnapshot | null;
  proxyBackupAt: number;
  gatewayRunningAt: number;
  settingsApi: AppSettings | null;
};

type Actions = {
  setNow: () => void;
  setPage: (p: Page) => void;
  selectAgent: (id: string, open?: boolean) => void;
  setInspectorOpen: (v: boolean) => void;
  setAgentStrategy: (id: string, s: Strategy, opts?: { silent?: boolean }) => void;
  togglePin: (id: string) => void;
  setHidden: (id: string, hidden: boolean) => void;
  addAgent: (
    a: Pick<Agent, "name" | "kind" | "path"> & {
      match?: string;
      bundleId?: string;
      endpoint?: string;
      siteUrl?: string;
      siteDomains?: string[];
      faviconUrl?: string;
      siteAdapterId?: string;
      protocolCapability?: import("@/lib/api/schema").WebProtocolCapability;
      mitmAuthorized?: boolean;
      capabilityPolicy?: string;
      templateId?: string;
    },
  ) => void;
  updateAgent: (id: string, patch: Partial<Agent>) => void;
  removeAgent: (id: string) => void;
  refreshAgentDiscovery: () => Promise<boolean>;
  createAgentFromUnknown: (uid: string) => void;
  bypassUnknown: (uid: string) => void;
  ignoreUnknown: (
    uid: string,
    ignored?: boolean,
    opts?: { silent?: boolean },
  ) => Promise<void> | void;
  saveAgentProfile: (body: { name: string; agentId?: string; strategy: Strategy; description?: string }) => void;
  deleteAgentProfile: (id: string) => void;
  applyAgentProfile: (agentId: string, profileId: string | null) => void;
  setTakeover: (on: boolean) => void;
  setScenario: (s: Scenario) => void;
  openRequest: (id: string | null) => void;
  toast: (t: Omit<Toast, "id">) => void;
  dismissToast: (id: number) => void;
  updateRule: (id: string, patch: Partial<Rule>) => void;
  moveRule: (id: string, dir: -1 | 1) => void;
  reorderRule: (id: string, toIndex: number) => void;
  saveRule: (r: Rule) => void;
  deleteRule: (id: string) => void;
  setDefaultAction: (a: RuleAction) => void;
  setGlobalTrafficMode: (mode: GlobalTrafficMode) => Promise<void>;
  updateSettings: (p: Partial<Settings>) => void;
  /** 多接入开关（可并存）：PATCH /api/ingress/{mode}。 */
  setIngressMode: (mode: IngressMode, enabled: boolean) => void;
  /** 服务端口分项编辑（00-port-map.md §6；mitm/control 只读由 UI 不暴露保证）。 */
  setPorts: (p: Partial<Pick<PortsConfig, "frontend" | "gateway" | "socks" | "launchPool" | "upstream">>) => void;
  updateProvider: (id: string, p: Partial<Provider>) => void;
  /** 创建 Provider；resolve(true)=已创建（随后才可保存 Key，避免并发 404）。 */
  addProvider: (p: Provider) => Promise<boolean>;
  removeProvider: (id: string, force?: boolean) => void;
  /** Key 写入 macOS Keychain（PUT /api/providers/{id}/key）；输入后立即提交，UI 不留存。 */
  setProviderKey: (id: string, key: string) => Promise<boolean>;
  removeProviderKey: (id: string) => void;
  testProvider: (id: string) => Promise<{ ok: boolean; latency: number; detail: string; discoveredModels?: string[] }>;
  discoverProviderModels: (id: string) => Promise<void>;
  scanLocalProviders: () => Promise<LocalProviderScanResult | null>;
  importLocalProviders: (scanId: string, itemIds: string[]) => Promise<LocalProviderImportResult | null>;
  updateModel: (id: string, p: Partial<Model>) => void;
  upsertModel: (model: Model) => Promise<boolean>;
  removeModel: (id: string) => void;
  addSubscription: (body: {
    providerId?: string;
    adapterId?: string;
    label: string;
    enabled?: boolean;
    authMethod: SubscriptionAuthMethod;
    adapterConfig?: Record<string, string>;
    oauthAuthorizeUrl?: string;
    oauthTokenUrl?: string;
    deviceAuthUrl?: string;
    clientId?: string;
    scopes?: string[];
    availableModels?: string[];
  }) => Promise<SubscriptionAccount | null>;
  toggleSubscriptionEnabled: (id: string, enabled: boolean) => Promise<void>;
  patchSubscription: (
    id: string,
    patch: {
      label?: string;
      enabled?: boolean;
      availableModels?: string[];
      planType?: string;
      accountIdentity?: string;
    },
  ) => Promise<boolean>;
  removeSubscription: (id: string) => void;
  startSubscriptionAuth: (id: string) => Promise<DeviceAuthStartResponse | null>;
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
  ) => Promise<boolean>;
  refreshSubscription: (id: string) => Promise<void>;
  discoverSubscriptionModels: (id: string) => Promise<void>;
  refreshSubscriptionQuota: (id: string) => Promise<void>;
  createRoutingGroup: (g: RoutingGroup) => Promise<boolean>;
  patchRoutingGroup: (id: string, patch: Partial<RoutingGroup>) => Promise<boolean>;
  deleteRoutingGroup: (id: string, force?: boolean) => void;
  saveIntentConfig: (cfg: IntentRouterConfig) => Promise<boolean>;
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
  }) => Promise<RoutingExplanation | null>;
  clearRoutingSessions: (sessionId?: string) => Promise<void>;
  simulateFailover: (input: {
    groupId: string;
    sessionId?: string;
    sourceAdapter?: string;
    hasToolCalls?: boolean;
    isIdempotent?: boolean;
    bytesDelivered?: number;
    simulatedFailures?: FailureKind[];
  }) => Promise<RoutingExplanation | null>;
  upsertMiddleware: (spec: MiddlewareSpec) => Promise<boolean>;
  patchMiddleware: (id: string, patch: Partial<MiddlewareSpec>) => Promise<boolean>;
  deleteMiddleware: (id: string) => void;
  reorderMiddleware: (ids: string[]) => Promise<void>;
  previewMiddleware: (input: {
    adapter?: string;
    headers?: Record<string, string>;
    body?: Record<string, unknown>;
  }) => Promise<MiddlewarePreviewResult | null>;
  upsertHook: (spec: GatewayHookSpec) => Promise<boolean>;
  patchHook: (id: string, patch: Partial<GatewayHookSpec>) => Promise<boolean>;
  deleteHook: (id: string) => void;
  testHook: (input?: {
    event?: GatewayHookEvent;
    connectionId?: string;
    metadata?: Record<string, unknown>;
  }) => Promise<HookDeliveryRecord[]>;
  validatePlugin: (manifest: PluginManifest) => Promise<PluginValidationResult | null>;
  installPlugin: (manifest: PluginManifest, config?: Record<string, unknown>) => Promise<boolean>;
  enablePlugin: (id: string) => Promise<void>;
  disablePlugin: (id: string) => Promise<void>;
  configurePlugin: (id: string, config: Record<string, unknown>) => Promise<boolean>;
  rollbackPlugin: (id: string) => Promise<void>;
  uninstallPlugin: (id: string) => void;
  upsertExternalMcp: (server: ExternalMcpServerConfig) => Promise<boolean>;
  deleteExternalMcp: (id: string) => void;
  setHosts: (list: "endpoints" | "bypass", hosts: HostEntry[]) => void;
  quickRegisterEndpoint: (endpoint: Endpoint) => Promise<boolean>;
  saveCustomProtocol: (protocol: CustomProtocolSpec, syncEndpoint?: boolean) => Promise<boolean>;
  importCustomProtocolsJson: (
    payload: string | Record<string, unknown> | unknown[],
    syncEndpoints?: boolean,
  ) => Promise<number | null>;
  deleteCustomProtocol: (id: string, removeEndpoint?: boolean) => Promise<boolean>;
  /** Console Launch：启动会话（POST /api/launch）与停止（POST /api/launch/{id}/stop）。 */
  launchStart: (body: { executable: string; name?: string }) => void;
  launchStop: (id: string) => void;
  runChecks: () => void;
  restoreProxy: () => void;
  retakeProxy: () => void;
  resolveConflict: (c: ConflictAction) => void;
  setWindow: (w: Data["windowState"]) => void;
  setMaximized: (v: boolean) => void;
  setPalette: (v: boolean) => void;
  setOnboarding: (v: boolean) => void;
  finishOnboarding: () => void;
  setPaused: (v: boolean) => void;
  discoverNewAgent: () => void;
  resetDemo: () => void;
  showRule: (id: string) => void;
  showTraffic: (app: string | null) => void;
  setMenubar: (v: boolean) => void;
  setAddAgent: (v: boolean) => void;
  setEditAgent: (id: string | null) => void;
  toggleSidebar: () => void;
  setAgentsTab: (t: AgentsTab) => void;
  setCapabilitiesTab: (t: CapabilityTab) => void;
  setTrafficTab: (t: TrafficTab) => void;
  setRoutingTab: (t: RoutingTab) => void;
  setRoutingAdvancedTab: (t: RoutingAdvancedTab) => void;
  setProvidersTab: (t: ProvidersTab) => void;
  setNetworkTab: (t: NetworkTab) => void;
  setFocusProvider: (id: string | null) => void;
  setFocusCapabilityAgent: (sourceId: string | null) => void;
  scanCapabilities: (opts?: { silent?: boolean }) => Promise<void>;
  toggleSkillEnabled: (skillId: string, enabled: boolean) => Promise<void>;
  toggleToolEnabled: (toolId: string, enabled: boolean) => Promise<void>;
  toggleMcpServerEnabled: (serverId: string, enabled: boolean) => Promise<void>;
  toggleMcpToolEnabled: (toolId: string, enabled: boolean) => Promise<void>;
  toggleCapabilityItem: (kind: string, id: string, enabled: boolean, toastTitle?: string) => Promise<void>;
  saveQioqioSkill: (input: QioqioSkillWriteInput) => Promise<boolean>;
  deleteQioqioSkill: (slug: string) => Promise<boolean>;
  loadSkillLive: (input: {
    skillId: string;
    referencePath?: string;
    agentId?: string;
    siteDomain?: string;
    sessionId?: string;
    waitForApproval?: boolean;
  }) => Promise<LoadedSkillResult | null>;
  executeToolLive: (input: {
    toolId: string;
    args?: unknown;
    sessionId?: string;
    agentId?: string;
    siteDomain?: string;
    timeoutMs?: number;
    waitForApproval?: boolean;
  }) => Promise<ToolExecutionResult | null>;
  cancelToolExecution: (executionId: string) => Promise<boolean>;
  refreshToolExecutions: () => Promise<void>;
  refreshCapabilityApprovals: () => Promise<void>;
  decideCapabilityApproval: (
    approvalId: string,
    decision: ApprovalDecisionKind,
    reason?: string,
  ) => Promise<void>;
  cancelCapabilityApproval: (approvalId: string, reason?: string) => Promise<void>;
  authorizeMcpServer: (serverId: string, authorized: boolean) => Promise<void>;
  connectMcpServer: (serverId: string) => Promise<void>;
  disconnectMcpServer: (serverId: string) => Promise<void>;
  refreshMcpServer: (serverId: string) => Promise<void>;
  fetchMcpClientSnippets: () => Promise<McpClientSnippets | null>;
  resolveCapabilityConflict: (
    conflictKey: string,
    strategy: ConflictResolutionStrategy,
    canonicalSkillId?: string,
    note?: string,
  ) => Promise<void>;
  dismissAllCapabilityConflicts: (conflictKeys: string[]) => Promise<void>;
  restoreCapabilityConflict: (conflictKey: string) => Promise<void>;
  dismissNamedConflict: (key: string, dismissed?: boolean) => Promise<void>;
  dismissSimilarCandidate: (candidateId: string, dismissed?: boolean) => Promise<void>;
  dismissCapabilityUpdates: (
    items: CapabilityUpdateItem[],
    opts?: { silent?: boolean },
  ) => void;
  restoreCapabilityUpdates: (
    items: CapabilityUpdateItem[],
    opts?: { silent?: boolean },
  ) => void;
  dismissErrorRequests: (reqIds: string[], opts?: { silent?: boolean }) => void;
  restoreErrorRequests: (reqIds: string[]) => void;
  dismissIncidents: (eventIds: string[], opts?: { silent?: boolean }) => void;
  restoreIncidents: (eventIds: string[]) => void;
  dismissProviderAlerts: (
    providers: Pick<Provider, "id" | "lastCheckAt" | "lastError">[],
    opts?: { silent?: boolean },
  ) => void;
  restoreProviderAlerts: (providerIds: string[]) => void;
  updateCapabilityPolicies: (policies: CapabilityPolicies, note?: string) => Promise<void>;
  setToolPolicyMode: (
    toolId: string,
    mode: "inherit" | "always_allow" | "allow" | "auto" | "ask" | "deny",
  ) => Promise<void>;
  clearCapabilityActivity: () => Promise<void>;
  refreshCapabilityUpdates: () => Promise<void>;
  checkCapabilityUpdates: (target?: { targetKind: string; targetId: string }) => Promise<void>;
  applyCapabilityUpdate: (targetKind: string, targetId: string) => Promise<boolean>;
  applyAllCapabilityUpdates: () => Promise<void>;
  saveCapabilityUpdateConfig: (config: CapabilityUpdateConfig) => Promise<boolean>;
  saveCapabilityUpstreamSource: (source: UpstreamSourceSpec) => Promise<boolean>;
  deleteCapabilityUpstreamSource: (id: string) => Promise<boolean>;
  bindSkillUpstream: (input: {
    skillId?: string;
    slug?: string;
    repo?: string;
    skillPath?: string;
    branch?: string;
    rawUrl?: string;
    sourceId?: string;
  }) => Promise<boolean>;
  setAgentBabelTele: (agentKey: string, mode: BabelTeleMode) => void;
  setBabelTeleOptions: (opts: Partial<BabelTeleOptions>) => void;
  clearBabelTele: () => void;
  /** 手动重连（连接状态条按钮）。 */
  retryConnection: () => void;
};

export type Store = Data & Actions;

let toastSeq = 1;

function initialData(): Data {
  const now = Date.now();
  return {
    /* UI 暂态 */
    now,
    page: "home",
    selectedAgentId: "",
    inspectorOpen: false,
    pausedAt: null,
    toasts: [],
    drawerReqId: null,
    onboarded: false,
    onboardingOpen: false,
    windowState: "open",
    maximized: true,
    paletteOpen: false,
    commits: {},
    recentModels: [],
    focusRuleId: null,
    focusProviderId: null,
    focusCapabilityAgent: null,
    trafficApp: null,
    menubarOpen: false,
    addAgentOpen: false,
    editAgentId: null,
    agentsTab: "agents",
    capabilitiesTab: "skills",
    trafficTab: "requests",
    routingTab: "rules",
    routingAdvancedTab: "test",
    sidebarCollapsed: false,
    providersTab: "providers",
    networkTab: "access",
    apiCapabilities: {},

    /* serverState：空缓存 + connecting；未连接时页面显示空态，不显示假数据 */
    connection: "connecting",
    agents: [],
    unknown: [],
    agentProfiles: [],
    rules: [],
    providers: [],
    models: [],
    subscriptions: [],
    subscriptionAdapters: [],
    routingGroups: [],
    routingVersion: 1,
    intentConfig: {
      enabled: false,
      timeoutMs: 2000,
      sessionIntentPersistence: false,
      minimizeInput: true,
      categories: [],
    },
    routingCircuits: [],
    activeAffinitySessions: 0,
    middlewares: [],
    middlewareVersion: 1,
    hooks: [],
    hookDeliveries: [],
    hookStats: {},
    plugins: [],
    pluginApiVersion: 1,
    externalMcpServers: [],
    capabilities: emptyCapabilitySnapshot(),
    capabilitiesSource: "none",
    capabilitiesScanning: false,
    capabilityUpdates: null,
    capabilityUpdatesChecking: false,
    capabilityUpdatingIds: {},
    dismissedNotices: loadDismissedNotices(),
    toolExecutions: { active: [], recent: [] },
    capabilityApprovals: { pending: [], recent: [] },
    mcpClientSnippets: null,
    endpoints: [],
    bypass: [],
    requests: [],
    requestsVersion: 0,
    requestDetail: null,
    events: [],
    settings: settingsFromCanonical(null),
    runtime: null,
    daemonHealth: null,
    appBuildInfo: getStaticAppBuildInfo(),
    daemonCompatibility: evaluateDaemonCompatibility({
      app: getStaticAppBuildInfo(),
      health: null,
      runtime: null,
      controlOrigin: controlOrigin(),
    }),
    launchSessions: [],
    ingress: [],
    checks: { running: false, items: [] },
    gateway: { status: "stopped", startedAt: 0 },
    proxy: { status: "inactive", current: [], backup: [], backupAt: 0 },
    takeoverPending: false,
    scenario: "normal",

    endpointsCanonical: [],
    customProtocols: [],
    customProtocolTemplate: null,
    bypassSnapshot: null,
    proxyCurrentSnapshot: null,
    proxyBackupSnapshot: null,
    proxyBackupAt: 0,
    gatewayRunningAt: 0,
    settingsApi: null,
  };
}

const safeStorage: StateStorage = createWindowScopedStorage(isMenubarWindow);

/**
 * 原型权威持久化 key（rules/settings/models/endpoints/bypass/agentPrefs）已废弃：
 * 这些数据现在只属于 daemon（GET 拉取 + SSE 更新）。调用本函数清除历史残留，
 * 防止旧原型状态回流（localStorage 从此只允许 UI 暂态，见 persist.partialize）。
 */
export function cleanupLegacyPersist(): void {
  try {
    localStorage.removeItem("qioqio-prototype-v1");
  } catch {
    /* ignore */
  }
}

export const useQio = create<Store>()(
  persist(
    (set, get) => ({
      ...initialData(),

      /* ---------------- UI 暂态 ---------------- */

      setNow: () => set({ now: Date.now() }),
      setPage: (page) => set({ page, menubarOpen: false }),
      selectAgent: (id, open = true) =>
        set({
          selectedAgentId: id,
          inspectorOpen: open,
          agents: get().agents.map((a) => (a.id === id && a.isNew ? { ...a, isNew: false } : a)),
        }),
      setInspectorOpen: (v) => set({ inspectorOpen: v }),
      setPaused: (v) => {
        set({ pausedAt: v ? Date.now() : null });
        if (!v) void refreshRequests();
      },
      openRequest: (id) => {
        set({ drawerReqId: id, requestDetail: id ? { id, state: "loading" } : null });
        if (id) {
          // 抽屉打开时拉取完整详情（trace/usage），404 等失败保留列表缓存。
          void api
            .request(id)
            .then((r) => {
              const detail = requestFromCanonical(r);
              set((s) => ({
                // canonical → view-model 后再合并，避免原始形状覆盖 view-model 字段。
                requests: s.requests.map((x) => (x.id === id ? { ...x, ...detail } : x)),
                // 正文/开发模式字段只进 requestDetail（合并进行里会被下一次
                // 列表刷新冲掉）；用户已切到别的请求时不覆盖。
                requestDetail:
                  s.requestDetail?.id === id
                    ? {
                        id,
                        state: "loaded",
                        log: detail,
                        requestBody: r.requestBody,
                        responseBody: r.responseBody,
                        dev: r.dev,
                        requestBodyMeta: r.requestBodyMeta,
                        responseBodyMeta: r.responseBodyMeta,
                        mediaRefs: r.mediaRefs,
                        ingressTls: r.ingressTls,
                        egressTlsProfile: r.egressTlsProfile,
                        applicationAttribution: r.applicationAttribution,
                      }
                    : s.requestDetail,
              }));
            })
            .catch(() =>
              set((s) => ({
                requestDetail:
                  s.requestDetail?.id === id ? { id, state: "failed" } : s.requestDetail,
              })),
            );
        }
      },
      toast: (t) => {
        const id = toastSeq++;
        set({ toasts: [...get().toasts.slice(-2), { ...t, id }] });
        window.setTimeout(() => get().dismissToast(id), t.action ? 6500 : 4200);
      },
      dismissToast: (id) => set({ toasts: get().toasts.filter((t) => t.id !== id) }),
      showRule: (id) => set({ page: "routing", focusRuleId: id, inspectorOpen: false }),
      showTraffic: (app) =>
        set({
          page: "traffic",
          trafficTab: "requests",
          trafficApp: app,
          inspectorOpen: false,
          drawerReqId: null,
        }),
      setMenubar: (v) => set({ menubarOpen: v }),
      setAddAgent: (v) => set({ addAgentOpen: v }),
      setEditAgent: (id) => set({ editAgentId: id }),
      toggleSidebar: () => set((s) => ({ sidebarCollapsed: !s.sidebarCollapsed })),
      setAgentsTab: (agentsTab) => set({ agentsTab }),
      setCapabilitiesTab: (capabilitiesTab) => set({ capabilitiesTab }),
      setTrafficTab: (trafficTab) => set({ trafficTab }),
      setRoutingTab: (routingTab) => set({ routingTab }),
      setRoutingAdvancedTab: (routingAdvancedTab) => set({ routingAdvancedTab }),
      setProvidersTab: (providersTab) => set({ providersTab }),
      setNetworkTab: (networkTab) => set({ networkTab }),
      setFocusProvider: (focusProviderId) => set({ focusProviderId }),
      setFocusCapabilityAgent: (focusCapabilityAgent) => set({ focusCapabilityAgent }),
      setMaximized: (v) => set({ maximized: v }),
      setPalette: (v) => set({ paletteOpen: v }),
      setOnboarding: (v) => set({ onboardingOpen: v }),
      setWindow: (w) => {
        set({ windowState: w, menubarOpen: false });
        if (w === "quit") {
          // 退出语义由 daemon 执行（恢复代理后关停）；UI 只如实发起。
          void api.shutdown().catch(() => undefined);
        }
      },

      /* ---------------- 策略 / Agent（API-backed） ---------------- */

      setAgentStrategy: (id, strategy, opts) => {
        const demo = demoImpl();
        if (demo) return demo.setAgentStrategy(id, strategy, opts);
        const s = get();
        const agentObj = s.agents.find((a) => a.id === id);
        if (agentObj?.kind === "web" && strategy.kind === "route") {
          get().toast({ tone: "warn", title: "网页版站点不支持切换模型" });
          return;
        }
        const prev = agentStrategy(agentObj ?? id, s.rules);
        const name = id === UNKNOWN_ID ? "未知来源" : (agentObj?.name ?? id);
        const inFlight = s.requests.filter((r) => r.app === id && r.status === "streaming").length;
        const recentModels =
          strategy.kind === "route"
            ? [strategy.model, ...s.recentModels.filter((m) => m !== strategy.model)].slice(0, 4)
            : s.recentModels;
        set({
          commits: { ...s.commits, [id]: { at: Date.now(), inFlight, expected: true } },
          recentModels,
        });
        api
          .patchApplication(id, { strategy })
          .then(async () => {
            await refreshRules();
            await refreshDiscovery();
            if (!opts?.silent) {
              const latest = get();
              const label =
                strategy.kind === "inherit"
                  ? followGlobalLabel(
                      defaultRule(latest.rules).action,
                      latest.agents.find((a) => a.id === id),
                      latest.models,
                      latest.providers,
                      latest.requests,
                    ).label
                  : actionLabel(strategy, latest.models, latest.providers);
              get().toast({
                tone: "ok",
                title: `已保存 · ${name} → ${label}`,
                detail: inFlight
                  ? `对新请求生效，${inFlight} 个进行中的请求按原策略完成`
                  : "对新请求生效",
                action: {
                  label: "撤销",
                  run: () => get().setAgentStrategy(id, prev, { silent: true }),
                },
              });
            }
          })
          .catch((e: unknown) => {
            toastApiError(get, e);
          });
      },

      togglePin: (id) => {
        const demo = demoImpl();
        if (demo) return demo.togglePin(id);
        const a = get().agents.find((x) => x.id === id);
        if (!a) return;
        api
          .patchApplication(id, { pinned: !a.pinned })
          .then(() => refreshDiscovery())
          .catch((e: unknown) => toastApiError(get, e));
      },
      setHidden: (id, hidden) => {
        const demo = demoImpl();
        if (demo) return demo.setHidden(id, hidden);
        const a = get().agents.find((x) => x.id === id);
        if (!a) return;
        api
          .patchApplication(id, { hiddenFromDock: hidden })
          .then(() => refreshDiscovery())
          .catch((e: unknown) => toastApiError(get, e));
      },

      addAgent: (a) => {
        const demo = demoImpl();
        if (demo) return demo.addAgent({ ...a, match: a.match ?? "" });
        api
          .createApplication({
            name: a.name,
            kind: a.kind === "unknown" ? "custom" : a.kind,
            path: a.path,
            ...(a.bundleId ? { bundleId: a.bundleId } : {}),
            ...(a.endpoint ? { endpoint: a.endpoint } : {}),
            ...(a.siteUrl ? { siteUrl: a.siteUrl } : {}),
            ...(a.siteDomains?.length ? { siteDomains: a.siteDomains } : {}),
            ...(a.faviconUrl ? { faviconUrl: a.faviconUrl } : {}),
            ...(a.siteAdapterId ? { siteAdapterId: a.siteAdapterId } : {}),
            ...(a.protocolCapability ? { protocolCapability: a.protocolCapability } : {}),
            ...(a.mitmAuthorized !== undefined ? { mitmAuthorized: a.mitmAuthorized } : {}),
            ...(a.capabilityPolicy ? { capabilityPolicy: a.capabilityPolicy } : {}),
            ...(a.templateId ? { templateId: a.templateId } : {}),
          })
          .then(async ({ application }) => {
            await refreshDiscovery();
            set({ addAgentOpen: false, selectedAgentId: application.id, inspectorOpen: true });
            get().toast({ tone: "ok", title: `已添加 Agent · ${application.name}` });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      updateAgent: (id, patch) => {
        const demo = demoImpl();
        if (demo) return demo.updateAgent(id, patch);
        const apiPatch: Parameters<typeof api.patchApplication>[1] = {};
        if (patch.name !== undefined) apiPatch.name = patch.name;
        if (patch.capabilityPolicy !== undefined) apiPatch.capabilityPolicy = patch.capabilityPolicy;
        if (patch.mitmAuthorized !== undefined) apiPatch.mitmAuthorized = patch.mitmAuthorized;
        if (patch.siteUrl !== undefined) apiPatch.siteUrl = patch.siteUrl;
        if (patch.siteDomains !== undefined) apiPatch.siteDomains = patch.siteDomains;
        if (Object.keys(apiPatch).length === 0) return;
        api
          .patchApplication(id, apiPatch)
          .then(async () => {
            await refreshDiscovery();
            get().toast({ tone: "ok", title: "已保存 Agent" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      removeAgent: (id) => {
        const demo = demoImpl();
        if (demo) return demo.removeAgent(id);
        api
          .deleteApplication(id)
          .then(async () => {
            await refreshDiscovery();
            if (get().selectedAgentId === id) {
              set({ selectedAgentId: "", inspectorOpen: false });
            }
            get().toast({ tone: "ok", title: "已移除 Agent" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      createAgentFromUnknown: (uid) => {
        const demo = demoImpl();
        if (demo) return demo.createAgentFromUnknown(uid);
        const u = get().unknown.find((x) => x.id === uid);
        api
          .convertUnknown(uid, { name: u ? u.process : undefined })
          .then(async () => {
            await refreshDiscovery();
            await refreshUnknown();
            get().toast({ tone: "ok", title: "已创建 Agent" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      bypassUnknown: (uid) => {
        const demo = demoImpl();
        if (demo) return demo.createAgentFromUnknown(uid);
        const u = get().unknown.find((x) => x.id === uid);
        api
          .convertUnknown(uid, { name: u ? u.process : undefined, bypass: true })
          .then(async () => {
            await Promise.all([refreshDiscovery(), refreshUnknown(), refreshRules()]);
            get().toast({ tone: "ok", title: "已设为 Bypass" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      ignoreUnknown: async (uid, ignored, opts) => {
        const demo = demoImpl();
        if (demo) return demo.ignoreUnknown(uid, ignored, opts);
        const current = get().unknown.find((x) => x.id === uid);
        const nextIgnored = ignored ?? !(current?.ignored ?? false);
        try {
          await api.ignoreUnknown(uid, nextIgnored);
          await refreshUnknown();
          if (!opts?.silent) {
            get().toast({
              tone: "ok",
              title: nextIgnored ? "已忽略" : "已恢复关注",
              action: nextIgnored
                ? {
                    label: "撤销",
                    run: () => void get().ignoreUnknown(uid, false, { silent: true }),
                  }
                : undefined,
            });
          }
        } catch (e: unknown) {
          toastApiError(get, e);
          throw e;
        }
      },
      saveAgentProfile: (body) => {
        if (demoImpl()) return;
        api
          .saveAgentProfile(body)
          .then(async ({ profile }) => {
            await refreshAgentProfiles();
            get().toast({
              tone: "ok",
              title: `已保存配置「${profile.name}」`,
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      deleteAgentProfile: (id) => {
        if (demoImpl()) return;
        api
          .deleteAgentProfile(id)
          .then(async () => {
            await Promise.all([refreshAgentProfiles(), refreshDiscovery()]);
            get().toast({ tone: "ok", title: "已删除配置" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      applyAgentProfile: (agentId, profileId) => {
        if (demoImpl()) return;
        api
          .applyAgentProfile(agentId, profileId)
          .then(async () => {
            await Promise.all([refreshDiscovery(), refreshRules()]);
            get().toast({
              tone: "ok",
              title: profileId ? "已切换配置" : "已解除配置绑定",
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },

      refreshAgentDiscovery: async () => {
        if (demoImpl()) return true;
        const [discOk, unknownOk] = await Promise.all([
          refreshDiscovery(),
          refreshUnknown(),
          get().scanCapabilities({ silent: true }),
        ]);
        const st = get();
        if (!discOk) {
          const cap = st.apiCapabilities["discovery"];
          st.toast({
            tone: "err",
            title: "刷新 Agent 列表失败",
            detail:
              cap === "not_implemented"
                ? "后台服务版本不支持，请检查版本更新"
                : "请确认后台服务正在运行",
          });
          return false;
        }
        st.toast({
          tone: unknownOk ? "ok" : "warn",
          title: "已刷新发现结果",
          detail: `${st.agents.length} 个 Agent${st.unknown.filter((u) => !u.ignored).length > 0 ? ` · ${st.unknown.filter((u) => !u.ignored).length} 个未注册进程` : ""}`,
        });
        return true;
      },

      setTakeover: (on) => {
        const demo = demoImpl();
        if (demo) return demo.setTakeover(on);
        if (get().takeoverPending) return;
        set({ takeoverPending: true });
        if (on) {
          api
            .takeover(false)
            .then(async () => {
              await api.patchIngress("system_proxy", true).catch(() => undefined);
              await Promise.all([refreshStatus(), refreshIngress(), refreshEvents()]);
              get().toast({
                tone: "ok",
                title: "已接管系统代理",
              });
            })
            .catch((e: unknown) => {
              void refreshStatus();
              toastApiError(get, e);
            })
            .finally(() => {
              set({ takeoverPending: false });
            });
        } else {
          api
            .proxyRestore()
            .then(async (r) => {
              if (r.restored) {
                await api.patchIngress("system_proxy", false).catch(() => undefined);
              }
              await Promise.all([refreshStatus(), refreshIngress(), refreshEvents()]);
              get().toast({
                tone: r.restored ? "ok" : "warn",
                title: r.restored ? "已停止接管" : "停止接管未完全恢复代理",
                detail: r.restored ? undefined : "请在网络诊断查看恢复状态",
              });
            })
            .catch((e: unknown) => {
              void refreshStatus();
              toastApiError(get, e);
            })
            .finally(() => {
              set({ takeoverPending: false });
            });
        }
      },

      restoreProxy: () => {
        const demo = demoImpl();
        if (demo) return demo.restoreProxy();
        if (get().takeoverPending) return;
        set({ takeoverPending: true });
        api
          .proxyRestore()
          .then(async () => {
            await refreshStatus();
            await refreshEvents();
            get().toast({ tone: "ok", title: "已恢复代理" });
          })
          .catch((e: unknown) => toastApiError(get, e))
          .finally(() => {
            set({ takeoverPending: false });
          });
      },
      retakeProxy: () => {
        const demo = demoImpl();
        if (demo) return demo.retakeProxy();
        if (get().takeoverPending) return;
        set({ takeoverPending: true });
        api
          .proxyRetake()
          .then(async () => {
            await refreshStatus();
            get().toast({ tone: "ok", title: "已重新接管系统代理" });
          })
          .catch((e: unknown) => toastApiError(get, e))
          .finally(() => {
            set({ takeoverPending: false });
          });
      },
      resolveConflict: (c) => {
        const demo = demoImpl();
        if (demo) return demo.resolveConflict(c);
        api
          .resolveConflict(c, c === "restore_backup" ? true : undefined)
          .then(async () => {
            await Promise.all([refreshStatus(), refreshIngress(), refreshEvents()]);
            const title =
              c === "keep_user"
                ? "已保留你的新代理设置"
                : c === "retake"
                  ? "已基于新设置重新接管"
                  : "已恢复到旧备份";
            get().toast({ tone: "ok", title });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },

      /* ---------------- Demo 专用动作 ---------------- */

      setScenario: (sc) => {
        const demo = demoImpl();
        if (demo) return demo.setScenario(sc);
        get().toast({ tone: "info", title: "场景切换仅在演示模式可用" });
      },
      discoverNewAgent: () => {
        const demo = demoImpl();
        if (demo) return demo.discoverNewAgent();
        get().toast({ tone: "info", title: "仅在演示模式可用" });
      },
      resetDemo: () => {
        const demo = demoImpl();
        if (demo) return demo.resetDemo();
        get().toast({ tone: "info", title: "演示数据重置仅在演示模式可用" });
      },

      /* ---------------- 规则（API-backed；inherit = 删除 agent 规则） ---------------- */

      updateRule: (id, patch) => {
        const demo = demoImpl();
        if (demo) return demo.updateRule(id, patch);
        api
          .patchRule(id, patch)
          .then(() => refreshRules())
          .catch((e: unknown) => toastApiError(get, e));
      },
      moveRule: (id, dir) => {
        const demo = demoImpl();
        if (demo) return demo.moveRule(id, dir);
        const rules = [...get().rules];
        const i = rules.findIndex((r) => r.id === id);
        const j = i + dir;
        if (i < 0 || j < 0 || !rules[j]) return;
        if (rules[j]?.origin === "default" || rules[i].origin === "default") return;
        [rules[i], rules[j]] = [rules[j], rules[i]];
        api
          .reorderRules(rules.map((r) => r.id))
          .then(() => refreshRules())
          .catch((e: unknown) => toastApiError(get, e));
      },
      reorderRule: (id, toIndex) => {
        const demo = demoImpl();
        if (demo) return demo.reorderRule(id, toIndex);
        const rules = [...get().rules];
        const i = rules.findIndex((r) => r.id === id);
        const max = rules.findIndex((r) => r.origin === "default");
        if (i < 0 || rules[i].origin === "default") return;
        const [r] = rules.splice(i, 1);
        rules.splice(Math.min(toIndex, max - 1 + (i < max ? 0 : 1)), 0, r);
        api
          .reorderRules(rules.map((x) => x.id))
          .then(() => refreshRules())
          .catch((e: unknown) => toastApiError(get, e));
      },
      saveRule: (rule) => {
        const demo = demoImpl();
        if (demo) return demo.saveRule(rule);
        const s = get();
        const exists = s.rules.some((r) => r.id === rule.id);
        const call = exists
          ? api.patchRule(rule.id, { name: rule.name, enabled: rule.enabled, match: rule.match, action: rule.action })
          : api.createRule({
              id: rule.id,
              name: rule.name,
              enabled: rule.enabled,
              origin: rule.origin,
              match: rule.match,
              action: rule.action,
            });
        call
          .then(async () => {
            await refreshRules();
            if (rule.origin === "agent" && rule.match.app) {
              const app = rule.match.app;
              set({
                commits: {
                  ...get().commits,
                  [app]: { at: Date.now(), inFlight: 0, expected: true },
                },
              });
            }
            get().toast({
              tone: "ok",
              title: exists ? `已保存规则「${rule.name}」` : `已新建规则「${rule.name}」`,
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      deleteRule: (id) => {
        const demo = demoImpl();
        if (demo) return demo.deleteRule(id);
        const rule = get().rules.find((r) => r.id === id);
        if (!rule || rule.origin === "default") return;
        api
          .deleteRule(id)
          .then(async () => {
            await refreshRules();
            get().toast({
              tone: "info",
              title: `已删除规则「${rule.name}」`,
              action: {
                label: "撤销",
                run: () => get().saveRule(rule),
              },
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      setDefaultAction: (a) => {
        const demo = demoImpl();
        if (demo) return demo.setDefaultAction(a);
        const def = get().rules.find((r) => r.origin === "default");
        if (!def) return;
        api
          .patchRule(def.id, { action: a })
          .then(async () => {
            await refreshRules();
            get().toast({
              tone: "ok",
              title: `默认路由已更新：${actionLabel(a, get().models, get().providers)}`,
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },

      setGlobalTrafficMode: async (mode) => {
        const demo = demoImpl();
        if (demo) {
          demo.updateSettings({ trafficMode: mode });
          return;
        }
        try {
          const next = await api.patchSettings({ trafficMode: mode });
          set({ settingsApi: next, settings: settingsFromCanonical(next) });
          const label =
            mode === "normal_routing"
              ? "正常路由"
              : mode === "llm_passthrough"
                ? "LLM 流量直通"
                : "完全绕过";
          get().toast({ tone: "ok", title: `已切换为${label}` });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },

      /* ---------------- 设置 / 端口 / 接入（API-backed） ---------------- */

      updateSettings: (p) => {
        const demo = demoImpl();
        if (demo) return demo.updateSettings(p);
        const s = get();
        const { port, accessMode, ...rest } = p as Partial<Settings> & { port?: number; accessMode?: "system" | "cli" };
        if (Object.keys(rest).length) {
          api
            .patchSettings(rest)
            .then(async (next) => {
              set({ settingsApi: next, settings: settingsFromCanonical(next) });
            })
            .catch((e: unknown) => toastApiError(get, e));
        }
        // deprecated 单端口写入 → 服务端口分项（PATCH /api/config；后端校验冲突，409 restart_required 时配置已落盘）。
        if (port !== undefined && port !== s.settings.port) {
          const cur = s.settings.ports;
          api
            .patchPorts({
              frontend: port,
              gateway: cur.gateway,
              socks: cur.socks,
              launchPool: cur.launchPool,
              upstream: cur.upstream,
            })
            .then(async () => {
              await Promise.all([refreshSettings(), refreshStatus()]);
              get().toast({
                tone: "ok",
                title: `Frontend 端口已改为 ${port}`,
                detail: "由服务端口配置管理；系统代理需重新接管后生效",
              });
            })
            .catch(async (e: unknown) => {
              if (e instanceof ApiError && (e.status === 409 || e.code === "restart_required")) {
                await Promise.all([refreshSettings(), refreshStatus()]);
                get().toast({
                  tone: "warn",
                  title: "Frontend 端口配置已保存，需重启 Daemon 生效",
                  detail: e.userMessage,
                });
                return;
              }
              const msg = e instanceof ApiError ? e.userMessage : String(e);
              get().toast({
                tone: "err",
                title: "端口修改被拒绝",
                detail: `${msg}（注意：7890 通常是 Clash 上游端口，不是 QioQio 端口）`,
              });
            });
        }
        // 系统代理切换不得通过 updateSettings 隐式写 ingress（避免未接管触发 409）。
        if (accessMode !== undefined && accessMode !== s.settings.accessMode) {
          get().setTakeover(accessMode === "system");
        }
      },
      setIngressMode: (mode, enabled) => {
        // network_extension 仅只读展示。
        if (mode === "network_extension") {
          get().toast({ tone: "info", title: "Network Extension 暂不支持切换" });
          return;
        }
        if (mode === "system_proxy") {
          get().setTakeover(enabled);
          return;
        }
        api
          .patchIngress(mode, enabled)
          .then(async () => {
            await refreshIngress();
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      setPorts: (p) => {
        const cur = get().settings.ports;
        api
          .patchPorts({
            frontend: cur.frontend,
            gateway: cur.gateway,
            socks: cur.socks,
            launchPool: cur.launchPool,
            upstream: cur.upstream,
            ...p,
          })
          .then(async () => {
            await Promise.all([refreshSettings(), refreshStatus()]);
            get().toast({ tone: "ok", title: "服务端口配置已更新" });
          })
          .catch(async (e: unknown) => {
            if (e instanceof ApiError && (e.status === 409 || e.code === "restart_required")) {
              await Promise.all([refreshSettings(), refreshStatus()]);
              get().toast({
                tone: "warn",
                title: "服务端口配置已保存，需重启 Daemon 生效",
                detail: e.userMessage,
              });
              return;
            }
            toastApiError(get, e);
          });
      },
      setAgentBabelTele: (agentKey, mode) => {
        const demo = demoImpl();
        set((st) => {
          const next = { ...(st.settings.babelTeleAgents ?? {}) };
          if (mode === "off") {
            delete next[agentKey];
          } else {
            next[agentKey] = mode;
          }
          return { settings: { ...st.settings, babelTeleAgents: next } };
        });
        if (demo) return;
        api
          .patchBabelTele({ agent: agentKey, mode })
          .then(async (snap) => {
            set((st) => ({
              settings: { ...st.settings, babelTeleAgents: snap.agents },
            }));
            await refreshSettings();
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      setBabelTeleOptions: (opts) => {
        const demo = demoImpl();
        let nextOpts: BabelTeleOptions = {
          compressionBackend: "deterministic",
          llmMinSegmentTokens: 2000,
        };
        set((st) => {
          nextOpts = {
            ...(st.settings.babelTeleOptions ?? nextOpts),
            ...opts,
          };
          return { settings: { ...st.settings, babelTeleOptions: nextOpts } };
        });
        if (demo) return;
        api
          .patchBabelTele({ options: nextOpts })
          .then(async (snap) => {
            if (snap.options) {
              set((st) => ({
                settings: { ...st.settings, babelTeleOptions: snap.options },
              }));
            }
            await refreshSettings();
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      clearBabelTele: () => {
        const demo = demoImpl();
        set((st) => ({ settings: { ...st.settings, babelTeleAgents: {} } }));
        if (demo) return;
        api
          .patchBabelTele({ agents: {} })
          .then(async (snap) => {
            set((st) => ({
              settings: { ...st.settings, babelTeleAgents: snap.agents },
            }));
            await refreshSettings();
          })
          .catch((e: unknown) => toastApiError(get, e));
      },

      /* ---------------- Provider / 模型（API-backed） ---------------- */

      updateProvider: (id, p) => {
        const demo = demoImpl();
        if (demo) return demo.updateProvider(id, p);
        api
          .patchProvider(id, p)
          .then(() =>
            Promise.all([
              refreshProviders(),
              refreshModels(),
              refreshRouting(),
              refreshRules(),
            ]),
          )
          .catch((e: unknown) => toastApiError(get, e));
      },
      addProvider: (p) => {
        const demo = demoImpl();
        if (demo) {
          demo.addProvider(p);
          return Promise.resolve(true);
        }
        return api
          .createProvider(p)
          .then(async () => {
            await Promise.all([
              refreshProviders(),
              refreshModels(),
              refreshRouting(),
              refreshRules(),
            ]);
            return true;
          })
          .catch((e: unknown) => {
            toastApiError(get, e);
            return false;
          });
      },
      removeProvider: (id, force) => {
        const demo = demoImpl();
        if (demo) return;
        const name = get().providers.find((p) => p.id === id)?.name ?? id;
        api
          .deleteProvider(id, force)
          .then(async () => {
            await Promise.all([
              refreshProviders(),
              refreshModels(),
              refreshRouting(),
              refreshRules(),
            ]);
            get().toast({
              tone: "ok",
              title: `已删除 Provider「${name}」`,
              detail: force ? "已同步迁移或降级原引用该 Provider 的规则" : undefined,
            });
          })
          .catch((e: unknown) => {
            if (!force && e instanceof ApiError && e.code === "provider_in_use") {
              get().toast({
                tone: "warn",
                title: `「${name}」仍被路由规则引用`,
                detail: e.userMessage,
                action: {
                  label: "强制删除并迁移规则",
                  run: () => get().removeProvider(id, true),
                },
              });
              return;
            }
            toastApiError(get, e);
          });
      },
      setProviderKey: (id, key) => {
        const demo = demoImpl();
        if (demo) return Promise.resolve(true);
        const name = get().providers.find((p) => p.id === id)?.name ?? id;
        return api
          .putProviderKey(id, key)
          .then(async () => {
            await refreshProviders();
            get().toast({
              tone: "ok",
              title: `已保存 ${name} 的 API Key`,
            });
            return true;
          })
          .catch((e: unknown) => {
            toastApiError(get, e);
            return false;
          });
      },
      removeProviderKey: (id) => {
        const demo = demoImpl();
        if (demo) return;
        const name = get().providers.find((p) => p.id === id)?.name ?? id;
        api
          .deleteProviderKey(id)
          .then(async () => {
            await refreshProviders();
            get().toast({ tone: "ok", title: `已移除 ${name} 的 API Key` });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      testProvider: (id) => {
        const demo = demoImpl();
        if (demo) return demo.testProvider(id);
        return api
          .testProvider(id)
          .then(async (r) => {
            await Promise.all([
              refreshProviders(),
              refreshModels(),
              refreshRouting(),
              refreshRules(),
            ]);
            return {
              ok: r.ok,
              latency: r.latencyMs ?? 0,
              detail: r.ok
                ? r.discoveredModels?.length
                  ? `连通性测试通过 · 发现 ${r.discoveredModels.length} 个模型`
                  : "连通性测试通过"
                : (r.error ?? "测试失败"),
              discoveredModels: r.discoveredModels,
            };
          })
          .catch((e: unknown) => ({
            ok: false,
            latency: 0,
            detail: e instanceof ApiError ? e.userMessage : String(e),
          }));
      },
      discoverProviderModels: async (id) => {
        if (demoImpl()) return;
        try {
          const r = await api.discoverProviderModels(id);
          await Promise.all([refreshProviders(), refreshModels()]);
          get().toast({
            tone: r.ok ? "ok" : "warn",
            title: r.ok
              ? `已同步 ${r.discoveredModels?.length ?? 0} 个模型`
              : "模型发现失败",
            detail: r.ok ? undefined : r.error,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      scanLocalProviders: async () => {
        if (demoImpl()) return null;
        try {
          return await api.scanLocalProviders();
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      importLocalProviders: async (scanId, itemIds) => {
        if (demoImpl()) return null;
        try {
          const r = await api.importLocalProviders({ scanId, itemIds });
          await Promise.all([
            refreshProviders(),
            refreshModels(),
            refreshRouting(),
            refreshRules(),
          ]);
          const parts: string[] = [];
          if (r.imported > 0) parts.push(`新增 ${r.imported} 个`);
          if (r.updated > 0) parts.push(`更新 ${r.updated} 个`);
          const title = parts.length > 0 ? `已导入供应商（${parts.join("，")}）` : "未变更供应商";
          get().toast({
            tone: r.failed > 0 ? "warn" : "ok",
            title,
            detail: r.errors[0],
          });
          return r;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      updateModel: (id, p) => {
        const demo = demoImpl();
        if (demo) return demo.updateModel(id, p);
        const m = get().models.find((x) => x.id === id);
        if (!m) return;
        api
          .upsertModelCatalog({ ...m, ...p })
          .then(() => Promise.all([refreshModels(), refreshRouting()]))
          .catch((e: unknown) => toastApiError(get, e));
      },
      upsertModel: async (model) => {
        if (demoImpl()) return false;
        try {
          await api.upsertModelCatalog(model);
          await Promise.all([refreshModels(), refreshRouting()]);
          get().toast({ tone: "ok", title: `已保存模型「${model.id}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      removeModel: (id) => {
        if (demoImpl()) return;
        api
          .deleteModelCatalog(id)
          .then(async () => {
            await Promise.all([refreshModels(), refreshRouting()]);
            get().toast({ tone: "ok", title: `已删除模型「${id}」` });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      addSubscription: async (body) => {
        if (demoImpl()) return null;
        try {
          const { subscription } = await api.createSubscription(body);
          await refreshSubscriptions();
          get().toast({ tone: "ok", title: `已创建订阅账号「${subscription.label}」` });
          return subscription;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      removeSubscription: (id) => {
        if (demoImpl()) return;
        api
          .deleteSubscription(id)
          .then(async () => {
            await Promise.all([refreshSubscriptions(), refreshModels(), refreshRouting()]);
            get().toast({ tone: "ok", title: "已移除订阅账号" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      startSubscriptionAuth: async (id) => {
        if (demoImpl()) return null;
        try {
          return await api.startSubscriptionAuth(id);
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      completeSubscriptionAuth: async (id, body) => {
        if (demoImpl()) return false;
        try {
          await api.completeSubscriptionAuth(id, body);
          await refreshSubscriptions();
          get().toast({ tone: "ok", title: "订阅授权成功" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      refreshSubscription: async (id) => {
        if (demoImpl()) return;
        try {
          const { subscription } = await api.refreshSubscription(id);
          await refreshSubscriptions();
          get().toast({
            tone: subscription.authStatus === "active" ? "ok" : "warn",
            title:
              subscription.authStatus === "reauth_required"
                ? "Refresh Token 已失效，需重新授权"
                : subscription.authStatus === "revoked"
                  ? "账号授权已被吊销"
                  : "订阅令牌刷新完成",
            detail: subscription.lastError,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      toggleSubscriptionEnabled: async (id, enabled) => {
        if (demoImpl()) return;
        try {
          await api.patchSubscription(id, { enabled });
          await Promise.all([refreshSubscriptions(), refreshModels(), refreshRouting()]);
          get().toast({ tone: "ok", title: enabled ? "已启用订阅账号" : "已禁用订阅账号" });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      patchSubscription: async (id, patch) => {
        if (demoImpl()) return false;
        try {
          await api.patchSubscription(id, patch);
          await Promise.all([refreshSubscriptions(), refreshModels(), refreshRouting()]);
          get().toast({ tone: "ok", title: "订阅账号配置已更新" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      discoverSubscriptionModels: async (id) => {
        if (demoImpl()) return;
        try {
          const { subscription } = await api.discoverSubscriptionModels(id);
          await Promise.all([refreshSubscriptions(), refreshModels(), refreshRouting()]);
          get().toast({
            tone: "ok",
            title: `已同步 ${subscription.discoveredModels?.length ?? subscription.availableModels.length} 个官方模型`,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      refreshSubscriptionQuota: async (id) => {
        if (demoImpl()) return;
        try {
          const { subscription } = await api.refreshSubscriptionQuota(id);
          await refreshSubscriptions();
          get().toast({
            tone: subscription.quota?.known ? "ok" : "warn",
            title: subscription.quota?.known ? "额度快照已更新" : "官方接口未提供额度 (Unknown)",
            detail: subscription.quota?.lastError,
          });
        } catch (e: unknown) {
          await refreshSubscriptions();
          toastApiError(get, e);
        }
      },
      createRoutingGroup: async (g) => {
        if (demoImpl()) return false;
        try {
          const { group } = await api.createRoutingGroup(g);
          await refreshRouting();
          get().toast({
            tone: "ok",
            title: `已创建路由组「${group.name}」`,
          });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      patchRoutingGroup: async (id, patch) => {
        if (demoImpl()) return false;
        try {
          await api.patchRoutingGroup(id, patch);
          await refreshRouting();
          get().toast({ tone: "ok", title: "路由组已更新" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteRoutingGroup: (id, force) => {
        if (demoImpl()) return;
        api
          .deleteRoutingGroup(id, force)
          .then(async () => {
            await Promise.all([refreshRouting(), refreshRules()]);
            get().toast({
              tone: "ok",
              title: "已删除路由组",
              detail: force ? "已同步迁移/清理原引用规则" : undefined,
            });
          })
          .catch((e: unknown) => {
            if (!force && e instanceof ApiError && e.code === "group_in_use") {
              get().toast({
                tone: "warn",
                title: `路由组「${id}」仍被引用`,
                detail: e.userMessage,
                action: {
                  label: "强制删除并清理引用",
                  run: () => get().deleteRoutingGroup(id, true),
                },
              });
              return;
            }
            toastApiError(get, e);
          });
      },
      saveIntentConfig: async (cfg) => {
        if (demoImpl()) return false;
        try {
          await api.putIntentConfig(cfg);
          await refreshRouting();
          get().toast({ tone: "ok", title: "已保存意图路由配置" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      explainRouting: async (input) => {
        if (demoImpl()) return null;
        try {
          return await api.explainRouting(input);
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      clearRoutingSessions: async (sessionId) => {
        if (demoImpl()) return;
        try {
          const { cleared } = await api.clearRoutingSessions(sessionId);
          await refreshRouting();
          get().toast({
            tone: "ok",
            title: `已清理 ${cleared} 条会话粘性记录`,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      simulateFailover: async (input) => {
        if (demoImpl()) return null;
        try {
          const res = await api.simulateFailover(input);
          await refreshRouting();
          return res;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      upsertMiddleware: async (spec) => {
        if (demoImpl()) return false;
        try {
          const { middleware } = await api.upsertMiddleware(spec);
          await refreshExtensions();
          get().toast({
            tone: "ok",
            title: `已保存中间件「${middleware.name}」`,
          });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      patchMiddleware: async (id, patch) => {
        if (demoImpl()) return false;
        try {
          await api.patchMiddleware(id, patch);
          await refreshExtensions();
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteMiddleware: (id) => {
        if (demoImpl()) return;
        api
          .deleteMiddleware(id)
          .then(async () => {
            await refreshExtensions();
            get().toast({ tone: "ok", title: "已删除中间件" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      reorderMiddleware: async (ids) => {
        if (demoImpl()) return;
        try {
          await api.reorderMiddleware(ids);
          await refreshExtensions();
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      previewMiddleware: async (input) => {
        if (demoImpl()) return null;
        try {
          return await api.previewMiddleware(input);
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      upsertHook: async (spec) => {
        if (demoImpl()) return false;
        try {
          const { hook } = await api.upsertHook(spec);
          await refreshExtensions();
          get().toast({ tone: "ok", title: `已保存 Hook「${hook.name}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      patchHook: async (id, patch) => {
        if (demoImpl()) return false;
        try {
          await api.patchHook(id, patch);
          await refreshExtensions();
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteHook: (id) => {
        if (demoImpl()) return;
        api
          .deleteHook(id)
          .then(async () => {
            await refreshExtensions();
            get().toast({ tone: "ok", title: "已删除 Hook" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      testHook: async (input) => {
        if (demoImpl()) return [];
        try {
          const { deliveries } = await api.testHook(input);
          await refreshExtensions();
          get().toast({
            tone: "ok",
            title: `已触发测试 Hook (${deliveries.length} 条同步回执)`,
          });
          return deliveries;
        } catch (e: unknown) {
          toastApiError(get, e);
          return [];
        }
      },
      validatePlugin: async (manifest) => {
        if (demoImpl()) return null;
        try {
          return await api.validatePlugin(manifest);
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      installPlugin: async (manifest, config) => {
        if (demoImpl()) return false;
        try {
          const { plugin } = await api.installPlugin(manifest, config);
          await Promise.all([refreshPlugins(), refreshExtensions()]).then(() => refreshCapabilities());
          get().toast({ tone: "ok", title: `已安装插件「${plugin.manifest.name}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      enablePlugin: async (id) => {
        if (demoImpl()) return;
        try {
          await api.enablePlugin(id);
          await Promise.all([refreshPlugins(), refreshExtensions()]).then(() => refreshCapabilities());
          get().toast({ tone: "ok", title: `已启用插件 ${id}` });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      disablePlugin: async (id) => {
        if (demoImpl()) return;
        try {
          await api.disablePlugin(id);
          await Promise.all([refreshPlugins(), refreshExtensions()]).then(() => refreshCapabilities());
          get().toast({ tone: "ok", title: `已禁用插件 ${id}` });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      configurePlugin: async (id, config) => {
        if (demoImpl()) return false;
        try {
          await api.configurePlugin(id, config);
          await Promise.all([refreshPlugins(), refreshExtensions()]).then(() => refreshCapabilities());
          get().toast({ tone: "ok", title: `已保存插件配置` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      rollbackPlugin: async (id) => {
        if (demoImpl()) return;
        try {
          const { plugin } = await api.rollbackPlugin(id);
          await Promise.all([refreshPlugins(), refreshExtensions()]).then(() => refreshCapabilities());
          get().toast({
            tone: "ok",
            title: `已回滚插件到 v${plugin.manifest.version}`,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      uninstallPlugin: (id) => {
        if (demoImpl()) return;
        api
          .uninstallPlugin(id)
          .then(async () => {
            await Promise.all([refreshPlugins(), refreshExtensions()]).then(() =>
              refreshCapabilities(),
            );
            get().toast({ tone: "ok", title: "已卸载插件" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      upsertExternalMcp: async (server) => {
        if (demoImpl()) return false;
        try {
          await api.upsertExternalMcp(server);
          await refreshPlugins().then(() => refreshCapabilities());
          get().toast({ tone: "ok", title: `已保存外部 MCP 配置「${server.name}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteExternalMcp: (id) => {
        if (demoImpl()) return;
        api
          .deleteExternalMcp(id)
          .then(async () => {
            await refreshPlugins().then(() => refreshCapabilities());
            get().toast({ tone: "ok", title: "已移除外部 MCP 配置" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      scanCapabilities: async (opts) => {
        set({ capabilitiesScanning: true });
        try {
          await Promise.allSettled([refreshDiscovery(), refreshPlugins()]);
          const { plugins, externalMcpServers } = get();
          const res = await triggerCapabilityScan(plugins, externalMcpServers);
          set({
            capabilities: res.snapshot,
            capabilitiesSource: res.dataSource,
          });
          if (!opts?.silent) {
            const detected = res.snapshot.sources.filter((src) => src.id !== "qioqio" && src.detected);
            get().toast({
              tone: "ok",
              title:
                res.dataSource === "demo"
                  ? `能力扫描完成（演示模式）：${detected.length} 个外部 Agent`
                  : `能力扫描完成：发现 ${detected.length} 个外部 Agent`,
              detail: `${res.snapshot.skills.length} Skills · ${res.snapshot.mcpServers.length} MCP · ${res.snapshot.conflicts.length} 冲突`,
            });
          }
        } catch (e: unknown) {
          if (!opts?.silent) toastApiError(get, e);
        } finally {
          set({ capabilitiesScanning: false });
        }
      },
      toggleSkillEnabled: async (skillId, enabled) => {
        if (!DEMO_MODE) {
          const skill = get().capabilities.skills.find((x) => x.id === skillId);
          await get().toggleCapabilityItem(
            "skill",
            skillId,
            enabled,
            `${enabled ? "启用" : "禁用"} Skill「${skill?.name ?? skillId}」`,
          );
          return;
        }
        const skill = get().capabilities.skills.find((x) => x.id === skillId);
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            skillEnabled: { ...cur.governance.skillEnabled, [skillId]: enabled },
          }),
          {
            id: `act-skill-${Date.now()}`,
            at: Date.now(),
            kind: "toggle",
            title: `${enabled ? "启用" : "禁用"} Skill「${skill?.name ?? skillId}」`,
            detail: skill?.readOnly ? "仅更新 QioQio 治理开关，未修改外部源文件" : undefined,
            source: skill?.source ?? "qioqio",
            level: "info",
          },
        );
      },
      toggleToolEnabled: async (toolId, enabled) => {
        if (!DEMO_MODE) {
          const tool = get().capabilities.tools.find((x) => x.id === toolId);
          await get().toggleCapabilityItem(
            "tool",
            toolId,
            enabled,
            `${enabled ? "启用" : "禁用"} Tool「${tool?.name ?? toolId}」`,
          );
          return;
        }
        const tool = get().capabilities.tools.find((x) => x.id === toolId);
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            toolEnabled: { ...cur.governance.toolEnabled, [toolId]: enabled },
          }),
          {
            id: `act-tool-${Date.now()}`,
            at: Date.now(),
            kind: "toggle",
            title: `${enabled ? "启用" : "禁用"} Tool「${tool?.name ?? toolId}」`,
            source: tool?.source ?? "qioqio",
            level: "info",
          },
        );
      },
      toggleMcpServerEnabled: async (serverId, enabled) => {
        if (!DEMO_MODE) {
          const srv = get().capabilities.mcpServers.find((x) => x.id === serverId);
          await get().toggleCapabilityItem(
            "mcp_server",
            serverId,
            enabled,
            `${enabled ? "启用" : "禁用"} MCP Server「${srv?.name ?? serverId}」`,
          );
          return;
        }
        const srv = get().capabilities.mcpServers.find((x) => x.id === serverId);
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            mcpServerEnabled: { ...cur.governance.mcpServerEnabled, [serverId]: enabled },
          }),
          {
            id: `act-mcp-${Date.now()}`,
            at: Date.now(),
            kind: "mcp_status",
            title: `${enabled ? "启用" : "禁用"} MCP Server「${srv?.name ?? serverId}」`,
            detail: srv?.readOnly
              ? "外部只读配置：仅更新 QioQio 策略网关状态"
              : "已同步影响所属 MCP Tool 有效状态",
            source: srv?.source ?? "qioqio",
            level: enabled ? "ok" : "warn",
          },
        );
      },
      toggleMcpToolEnabled: async (toolId, enabled) => {
        if (!DEMO_MODE) {
          const tool = get().capabilities.tools.find((x) => x.id === toolId);
          await get().toggleCapabilityItem(
            "mcp_tool",
            toolId,
            enabled,
            `${enabled ? "启用" : "禁用"} MCP Tool「${tool?.name ?? toolId}」`,
          );
          return;
        }
        const tool = get().capabilities.tools.find((x) => x.id === toolId);
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            mcpToolEnabled: { ...cur.governance.mcpToolEnabled, [toolId]: enabled },
          }),
          {
            id: `act-mcptool-${Date.now()}`,
            at: Date.now(),
            kind: "toggle",
            title: `${enabled ? "启用" : "禁用"} MCP Tool「${tool?.name ?? toolId}」`,
            source: tool?.source ?? "qioqio",
            level: "info",
          },
        );
      },
      toggleCapabilityItem: async (kind, id, enabled, toastTitle) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.toggleCapabilityItem(kind, id, enabled);
          set({
            capabilities: res.snapshot,
            capabilitiesSource: "daemon",
          });
          if (toastTitle) {
            get().toast({ tone: enabled ? "ok" : "warn", title: toastTitle });
          }
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      saveQioqioSkill: async (input) => {
        if (DEMO_MODE) {
          get().toast({ tone: "warn", title: "Demo 模式不支持写入 QioQio Skill 文件" });
          return false;
        }
        try {
          const res = await api.upsertQioqioSkill(input);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({ tone: "ok", title: `已保存 Skill「${input.name}」`, detail: res.path });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteQioqioSkill: async (slug) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.deleteQioqioSkill(slug);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({ tone: "ok", title: `已删除 QioQio Skill「${slug}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      loadSkillLive: async (input) => {
        if (DEMO_MODE) {
          get().toast({ tone: "warn", title: "演示模式不支持在线加载 Skill" });
          return null;
        }
        try {
          const res = await api.loadSkill(input);
          return res.loaded;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      executeToolLive: async (input) => {
        if (DEMO_MODE) {
          get().toast({ tone: "warn", title: "Demo 模式不支持实时工具执行" });
          return null;
        }
        try {
          const res = await api.executeTool(input);
          await Promise.all([refreshToolExecutions(), refreshCapabilityApprovals()]);
          return res.result;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      cancelToolExecution: async (executionId) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.cancelToolExecution(executionId);
          await refreshToolExecutions();
          get().toast({
            tone: res.cancelled ? "ok" : "info",
            title: res.cancelled ? `已取消执行 ${executionId}` : `执行 ${executionId} 已结束`,
          });
          return res.cancelled;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      refreshToolExecutions: async () => {
        await refreshToolExecutions();
      },
      refreshCapabilityApprovals: async () => {
        await refreshCapabilityApprovals();
      },
      decideCapabilityApproval: async (approvalId, decision, reason) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.decideCapabilityApproval(approvalId, decision, reason);
          set({ capabilityApprovals: res.snapshot });
          await Promise.all([
            refreshCapabilities(),
            refreshToolExecutions(),
            refreshCapabilityApprovals(),
          ]);
          const label =
            decision === "allow_once"
              ? "已允许本次执行"
              : decision === "allow_session"
                ? "已在本对话内允许"
                : decision === "allow_persist"
                  ? "已设为永久允许 (Allow)"
                  : decision === "deny_once"
                    ? "已拒绝本次执行"
                    : "已设为永久拒绝 (Deny)";
          get().toast({
            tone: decision.startsWith("allow") ? "ok" : "warn",
            title: label,
            detail: res.approval.capabilityName,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
          await refreshCapabilityApprovals();
        }
      },
      cancelCapabilityApproval: async (approvalId, reason) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.cancelCapabilityApproval(approvalId, reason);
          set({ capabilityApprovals: res.snapshot });
          get().toast({
            tone: "info",
            title: "已取消授权请求",
            detail: res.approval.capabilityName,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
          await refreshCapabilityApprovals();
        }
      },
      authorizeMcpServer: async (serverId, authorized) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.authorizeMcpServer(serverId, authorized);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({
            tone: authorized ? "ok" : "warn",
            title: authorized ? "已授权连接 MCP Server" : "已撤销 MCP Server 连接授权并断开",
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      connectMcpServer: async (serverId) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.connectMcpServer(serverId);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({
            tone: "ok",
            title: `MCP「${res.server.name}」已连接`,
            detail: `${res.server.declaredTools.length} 个可执行 Tool 已同步`,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
          await refreshCapabilities();
        }
      },
      disconnectMcpServer: async (serverId) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.disconnectMcpServer(serverId);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({ tone: "info", title: "已断开 MCP Server 连接" });
        } catch (e: unknown) {
          toastApiError(get, e);
        }
      },
      refreshMcpServer: async (serverId) => {
        if (DEMO_MODE) return;
        try {
          const res = await api.refreshMcpServer(serverId);
          set({ capabilities: res.snapshot, capabilitiesSource: "daemon" });
          get().toast({
            tone: "ok",
            title: `已刷新「${res.server.name}」能力列表`,
            detail: `${res.server.declaredTools.length} Tools`,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
          await refreshCapabilities();
        }
      },
      fetchMcpClientSnippets: async () => {
        if (DEMO_MODE) return null;
        try {
          const res = await api.mcpClientSnippets();
          set({ mcpClientSnippets: res });
          return res;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      resolveCapabilityConflict: async (conflictKey, strategy, canonicalSkillId, note) => {
        const curSnap = get().capabilities;
        const curGroup = curSnap.conflicts.find((c) => c.conflictKey === conflictKey);
        const chosenVar =
          strategy === "canonical" && canonicalSkillId
            ? curGroup?.variants.find((v) => v.skillId === canonicalSkillId)
            : undefined;
        const strategyLabel =
          strategy === "canonical"
            ? "已选定版本"
            : strategy === "dismissed"
              ? "已忽略冲突"
              : "已保留多版本";
        const toastTitle =
          strategy === "dismissed"
            ? `已忽略「${curGroup?.name ?? conflictKey}」冲突`
            : strategy === "canonical" && chosenVar
              ? `已选定「${curGroup?.name ?? conflictKey}」使用 ${chosenVar.sourceLabel}`
              : `已保存「${curGroup?.name ?? conflictKey}」设置`;
        const toastDetail =
          strategy === "canonical"
            ? "QioQio 将统一使用该版本，其他版本仅停用，不改动原文件"
            : undefined;
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => {
            const group = cur.conflicts.find((c) => c.conflictKey === conflictKey);
            const resolvedVariantHashes = group
              ? Object.fromEntries(group.variants.map((v) => [v.skillId, v.contentHash]))
              : undefined;
            const nextRes = [
              ...cur.governance.resolutions.filter((r) => r.conflictKey !== conflictKey),
              {
                conflictKey,
                strategy,
                canonicalSkillId,
                note,
                resolvedAt: Date.now(),
                resolvedVariantHashes,
                stale: false,
              },
            ];
            return {
              ...cur.governance,
              resolutions: nextRes,
            };
          },
          {
            id: `act-conflict-${Date.now()}`,
            at: Date.now(),
            kind: "conflict",
            title: `处理冲突「${conflictKey}」→ ${strategyLabel}`,
            detail: canonicalSkillId ? `已选用：${canonicalSkillId}` : note,
            source: "qioqio",
            level: "ok",
          },
          toastTitle,
          toastDetail,
        );
      },
      dismissAllCapabilityConflicts: async (conflictKeys) => {
        const uniqueKeys = Array.from(new Set(conflictKeys.filter(Boolean)));
        if (uniqueKeys.length === 0) return;
        const keySet = new Set(uniqueKeys);
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => {
            const now = Date.now();
            const existing = cur.governance.resolutions.filter((r) => !keySet.has(r.conflictKey));
            const appended = uniqueKeys.map((conflictKey) => {
              const group = cur.conflicts.find((c) => c.conflictKey === conflictKey);
              const resolvedVariantHashes = group
                ? Object.fromEntries(group.variants.map((v) => [v.skillId, v.contentHash]))
                : undefined;
              return {
                conflictKey,
                strategy: "dismissed" as const,
                resolvedAt: now,
                resolvedVariantHashes,
                stale: false,
              };
            });
            return {
              ...cur.governance,
              resolutions: [...existing, ...appended],
            };
          },
          {
            id: `act-conflict-dismiss-all-${Date.now()}`,
            at: Date.now(),
            kind: "conflict",
            title: `批量忽略 ${uniqueKeys.length} 项版本冲突`,
            source: "qioqio",
            level: "info",
          },
          `已忽略 ${uniqueKeys.length} 项冲突`,
        );
      },
      restoreCapabilityConflict: async (conflictKey) => {
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            resolutions: cur.governance.resolutions.filter((r) => r.conflictKey !== conflictKey),
          }),
          {
            id: `act-conflict-restore-${Date.now()}`,
            at: Date.now(),
            kind: "conflict",
            title: `已恢复冲突「${conflictKey}」`,
            source: "qioqio",
            level: "info",
          },
          `已恢复「${conflictKey}」冲突提醒`,
        );
      },
      dismissNamedConflict: async (key, dismissed = true) => {
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => {
            const prev = cur.governance.dismissedConflictKeys ?? [];
            const nextKeys = dismissed
              ? Array.from(new Set([...prev, key]))
              : prev.filter((k) => k !== key);
            return {
              ...cur.governance,
              dismissedConflictKeys: nextKeys,
            };
          },
          {
            id: `act-named-conflict-${Date.now()}`,
            at: Date.now(),
            kind: "conflict",
            title: dismissed ? `已忽略重名提醒 ${key}` : `已恢复重名提醒 ${key}`,
            source: "qioqio",
            level: "info",
          },
          dismissed ? "已忽略该冲突" : "已恢复显示",
        );
      },
      dismissSimilarCandidate: async (candidateId, dismissed = true) => {
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => {
            const nextDismissed = dismissed
              ? Array.from(new Set([...cur.governance.dismissedSimilarIds, candidateId]))
              : cur.governance.dismissedSimilarIds.filter((x) => x !== candidateId);
            return {
              ...cur.governance,
              dismissedSimilarIds: nextDismissed,
            };
          },
          {
            id: `act-dedup-${Date.now()}`,
            at: Date.now(),
            kind: "dedup",
            title: dismissed ? `已忽略相似项 ${candidateId}` : `已恢复相似项 ${candidateId}`,
            source: "qioqio",
            level: "info",
          },
        );
      },
      updateCapabilityPolicies: async (policies, note) => {
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            policies,
          }),
          {
            id: `act-policy-${Date.now()}`,
            at: Date.now(),
            kind: "policy",
            title: "已更新能力使用策略",
            detail:
              note ??
              `网站 ${policies.websites.length} · Agent ${policies.agentClients.length} · MCP ${policies.mcpServers.length}`,
            source: "qioqio",
            level: "ok",
          },
          "已保存",
        );
      },
      setToolPolicyMode: async (toolId, mode) => {
        const snap = get().capabilities;
        const tool = snap.tools.find((t) => t.id === toolId);
        const toolName = tool?.name ?? toolId;
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => {
            const nextToolPolicies = { ...(cur.governance.toolPolicies ?? {}) };
            const nextToolEnabled = { ...cur.governance.toolEnabled };
            const nextMcpToolEnabled = { ...cur.governance.mcpToolEnabled };
            let nextMcpTools = cur.governance.policies.mcpTools;

            if (mode === "inherit") {
              delete nextToolPolicies[toolId];
              delete nextToolEnabled[toolId];
              delete nextMcpToolEnabled[toolId];
              if (tool?.parentMcpId) {
                nextMcpTools = nextMcpTools.filter((p) => p.toolId !== toolId);
              }
            } else {
              nextToolPolicies[toolId] = mode;
              if (mode === "always_allow" || mode === "allow") {
                nextToolEnabled[toolId] = true;
                if (tool?.parentMcpId) nextMcpToolEnabled[toolId] = true;
              } else if (mode === "deny") {
                nextToolEnabled[toolId] = false;
                if (tool?.parentMcpId) nextMcpToolEnabled[toolId] = false;
              } else {
                delete nextToolEnabled[toolId];
                delete nextMcpToolEnabled[toolId];
              }
              if (tool?.parentMcpId) {
                nextMcpTools = [
                  ...nextMcpTools.filter((p) => p.toolId !== toolId),
                  {
                    toolId,
                    serverId: tool.parentMcpId,
                    toolName: tool.name,
                    mode,
                  },
                ];
              }
            }

            return {
              ...cur.governance,
              toolPolicies: nextToolPolicies,
              toolEnabled: nextToolEnabled,
              mcpToolEnabled: nextMcpToolEnabled,
              policies: {
                ...cur.governance.policies,
                mcpTools: nextMcpTools,
              },
            };
          },
          {
            id: `act-tool-pol-${Date.now()}`,
            at: Date.now(),
            kind: "policy",
            title: `工具权限变更：${toolName}`,
            detail: mode === "inherit" ? "恢复继承默认" : mode,
            source: "qioqio",
            level: "ok",
          },
          "已保存",
        );
      },
      clearCapabilityActivity: async () => {
        await commitCapabilityGovernance(
          set,
          get,
          (cur) => ({
            ...cur.governance,
            activity: [],
          }),
          undefined,
          "已清空活动记录",
        );
      },
      dismissCapabilityUpdates: (items, opts) => {
        if (items.length === 0) return;
        const next = dismissUpdatesInState(get().dismissedNotices, items);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
        if (!opts?.silent) {
          get().toast({
            tone: "ok",
            title: items.length === 1 ? `已忽略 ${items[0].name} 的更新提醒` : `已忽略 ${items.length} 项更新提醒`,
            action: {
              label: "撤销",
              run: () => get().restoreCapabilityUpdates(items, { silent: true }),
            },
          });
        }
      },
      restoreCapabilityUpdates: (items, opts) => {
        if (items.length === 0) return;
        const next = restoreUpdatesInState(get().dismissedNotices, items);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
        if (!opts?.silent) {
          get().toast({ tone: "ok", title: "已恢复更新提醒" });
        }
      },
      dismissErrorRequests: (reqIds, opts) => {
        if (reqIds.length === 0) return;
        const next = dismissIdsInState(get().dismissedNotices, "errors", reqIds);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
        if (!opts?.silent) {
          get().toast({
            tone: "ok",
            title: "已忽略错误提醒",
            action: {
              label: "撤销",
              run: () => get().restoreErrorRequests(reqIds),
            },
          });
        }
      },
      restoreErrorRequests: (reqIds) => {
        if (reqIds.length === 0) return;
        const next = restoreIdsInState(get().dismissedNotices, "errors", reqIds);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
      },
      dismissIncidents: (eventIds, opts) => {
        if (eventIds.length === 0) return;
        const next = dismissIdsInState(get().dismissedNotices, "incidents", eventIds);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
        if (!opts?.silent) {
          get().toast({
            tone: "ok",
            title: "已忽略异常提醒",
            action: {
              label: "撤销",
              run: () => get().restoreIncidents(eventIds),
            },
          });
        }
      },
      restoreIncidents: (eventIds) => {
        if (eventIds.length === 0) return;
        const next = restoreIdsInState(get().dismissedNotices, "incidents", eventIds);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
      },
      dismissProviderAlerts: (providers, opts) => {
        if (providers.length === 0) return;
        const next = dismissProvidersInState(get().dismissedNotices, providers);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
        if (!opts?.silent) {
          const ids = providers.map((p) => p.id);
          get().toast({
            tone: "ok",
            title: "已忽略供应商连接异常提醒",
            action: {
              label: "撤销",
              run: () => get().restoreProviderAlerts(ids),
            },
          });
        }
      },
      restoreProviderAlerts: (providerIds) => {
        if (providerIds.length === 0) return;
        const next = restoreProvidersInState(get().dismissedNotices, providerIds);
        saveDismissedNotices(next);
        set({ dismissedNotices: next });
      },
      refreshCapabilityUpdates: async () => {
        if (DEMO_MODE) return;
        await refreshCapabilityUpdates();
      },
      checkCapabilityUpdates: async (target) => {
        if (DEMO_MODE) return;
        set({ capabilityUpdatesChecking: true });
        try {
          if (target) {
            const restored = restoreUpdatesInState(get().dismissedNotices, [target]);
            if (restored !== get().dismissedNotices) {
              saveDismissedNotices(restored);
              set({ dismissedNotices: restored });
            }
          }
          const upd = await api.checkCapabilityUpdates(target);
          set({ capabilityUpdates: upd });
          const dismissed = get().dismissedNotices;
          const availCount = upd.items.filter(
            (i) => i.status === "update_available" && !isCapabilityUpdateDismissed(dismissed, i),
          ).length;
          get().toast({
            tone: availCount > 0 ? "info" : "ok",
            title: availCount > 0 ? `发现 ${availCount} 项可用更新` : "已是最新版本",
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        } finally {
          set({ capabilityUpdatesChecking: false });
        }
      },
      applyCapabilityUpdate: async (targetKind, targetId) => {
        if (DEMO_MODE) return false;
        const key = `${targetKind}:${targetId}`;
        set((prev) => ({
          capabilityUpdatingIds: { ...prev.capabilityUpdatingIds, [key]: true },
        }));
        try {
          const res = await api.applyCapabilityUpdate({ targetKind, targetId });
          set({
            capabilities: res.snapshot,
            capabilitiesSource: "daemon",
            capabilityUpdates: res.updates,
          });
          if (targetKind === "plugin") {
            await Promise.all([refreshPlugins(), refreshExtensions()]);
          }
          if (res.ok) {
            get().toast({
              tone: "ok",
              title: res.installedAsQioqioCopy ? "已安装最新版本到 QioQio" : "已更新到最新版本",
              detail: res.path,
            });
          } else {
            get().toast({
              tone: "err",
              title: "更新失败",
              detail: res.error,
            });
          }
          return res.ok;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        } finally {
          set((prev) => {
            const next = { ...prev.capabilityUpdatingIds };
            delete next[key];
            return { capabilityUpdatingIds: next };
          });
        }
      },
      applyAllCapabilityUpdates: async () => {
        if (DEMO_MODE) return;
        set({ capabilityUpdatesChecking: true });
        try {
          const res = await api.applyAllCapabilityUpdates();
          set({
            capabilities: res.snapshot,
            capabilitiesSource: "daemon",
            capabilityUpdates: res.updates,
          });
          await Promise.all([refreshPlugins(), refreshExtensions()]);
          get().toast({
            tone: res.failedCount > 0 ? "warn" : "ok",
            title:
              res.updatedCount > 0
                ? `已更新 ${res.updatedCount} 项`
                : "暂无可自动更新的托管条目",
            detail: res.failedCount > 0 ? `${res.failedCount} 项更新失败` : undefined,
          });
        } catch (e: unknown) {
          toastApiError(get, e);
        } finally {
          set({ capabilityUpdatesChecking: false });
        }
      },
      saveCapabilityUpdateConfig: async (config) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.putCapabilityUpdateConfig(config);
          set({ capabilityUpdates: res.updates });
          get().toast({ tone: "ok", title: "已保存更新设置" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      saveCapabilityUpstreamSource: async (source) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.upsertCapabilityUpstreamSource(source);
          set({ capabilityUpdates: res.updates });
          get().toast({ tone: "ok", title: `已保存数据源「${res.source.name}」` });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      deleteCapabilityUpstreamSource: async (id) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.deleteCapabilityUpstreamSource(id);
          set({ capabilityUpdates: res.updates });
          get().toast({ tone: "ok", title: "已删除数据源" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      bindSkillUpstream: async (input) => {
        if (DEMO_MODE) return false;
        try {
          const res = await api.bindSkillUpstream(input);
          set({ capabilityUpdates: res.updates });
          get().toast({ tone: "ok", title: "已关联上游仓库" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      setHosts: (list, hosts) => {
        const demo = demoImpl();
        if (demo) return demo.setHosts(list, hosts);
        // 计算「新加的条目」用于成功提示（对比提交前快照）。
        const before = get()[list];
        const added = hosts.filter((h) => !before.some((b) => b.id === h.id));
        if (list === "endpoints") {
          const snap = get().endpointsCanonical;
          api
            .putEndpoints(hostEntriesToEndpoints(hosts, snap))
            .then(async () => {
              await refreshEndpoints();
              for (const item of added) {
                get().toast({
                  tone: "ok",
                  title: `已添加 Endpoint：${item.host}`,
                });
              }
            })
            .catch((e: unknown) => toastApiError(get, e));
        } else {
          const prev = get().bypassSnapshot ?? { global: [], endpoints: [], apps: [] };
          api
            .putBypass(hostEntriesToBypass(hosts, prev))
            .then(async () => {
              await refreshBypass();
              for (const item of added) {
                get().toast({
                  tone: "ok",
                  title: `已加入绕过列表：${item.host}`,
                });
              }
            })
            .catch((e: unknown) => toastApiError(get, e));
        }
      },
      quickRegisterEndpoint: async (endpoint) => {
        try {
          const saved = await api.createEndpoint(endpoint);
          await refreshEndpoints();
          get().toast({
            tone: "ok",
            title: `已加入 LLM 注册表：${saved.hosts.join(", ") || saved.id}`,
          });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      saveCustomProtocol: async (protocol, syncEndpoint = true) => {
        try {
          const res = await api.upsertCustomProtocol(protocol, syncEndpoint);
          await Promise.all([refreshCustomProtocols(), refreshEndpoints()]);
          get().toast({
            tone: "ok",
            title: `已保存协议：${res.protocol.name}`,
          });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },
      importCustomProtocolsJson: async (payload, syncEndpoints = true) => {
        try {
          const res = await api.importCustomProtocols(payload, syncEndpoints);
          await Promise.all([refreshCustomProtocols(), refreshEndpoints()]);
          get().toast({
            tone: "ok",
            title: `已导入 ${res.imported} 条自定义协议`,
          });
          return res.imported;
        } catch (e: unknown) {
          toastApiError(get, e);
          return null;
        }
      },
      deleteCustomProtocol: async (id, removeEndpoint = true) => {
        try {
          await api.deleteCustomProtocol(id, removeEndpoint);
          await Promise.all([refreshCustomProtocols(), refreshEndpoints()]);
          get().toast({ tone: "ok", title: "已删除自定义协议" });
          return true;
        } catch (e: unknown) {
          toastApiError(get, e);
          return false;
        }
      },

      /* ---------------- Console Launch 会话（API-backed） ---------------- */

      launchStart: (body) => {
        const demo = demoImpl();
        if (demo) return;
        api
          .launch(body)
          .then(async (s) => {
            await refreshLaunch();
            await refreshDiscovery();
            get().toast({
              tone: "ok",
              title: `已启动 ${s.name}`,
              detail: `代理端口 127.0.0.1:${s.proxyPort}`,
            });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },
      launchStop: (id) => {
        const demo = demoImpl();
        if (demo) return;
        api
          .stopLaunch(id)
          .then(async () => {
            await refreshLaunch();
            get().toast({ tone: "ok", title: "已停止 Launch Session" });
          })
          .catch((e: unknown) => toastApiError(get, e));
      },

      /* ---------------- 诊断（API-backed） ---------------- */

      runChecks: () => {
        const demo = demoImpl();
        if (demo) return demo.runChecks();
        set({ checks: { running: true, at: Date.now(), items: [] } });
        api
          .diagnosticsChecks()
          .then(async ({ results }) => {
            const items: CheckItem[] = results.map((r) => ({
              id: r.id,
              label: r.title,
              state: r.level === "ok" ? "ok" : r.level === "warn" ? "warn" : r.ok ? "ok" : "err",
              detail: r.detail,
            }));
            set({ checks: { running: false, at: Date.now(), items } });
            await refreshStatus();
            await refreshEvents();
            const bad = items.filter((x) => x.state !== "ok").length;
            get().toast({
              tone: bad ? "warn" : "ok",
              title: bad ? `网络检查完成：${bad} 项需要注意` : "网络检查完成：全部正常",
            });
          })
          .catch((e: unknown) => {
            set({ checks: { running: false, at: Date.now(), items: [] } });
            toastApiError(get, e);
          });
      },

      /* ---------------- Onboarding / 连接 ---------------- */

      finishOnboarding: () => {
        set({ onboarded: true, onboardingOpen: false });
      },
      retryConnection: () => {
        set({ connection: "connecting" });
        reconnectRuntime();
      },
    }),
    {
      name: "qioqio-ui-v2",
      storage: createJSONStorage(() => safeStorage),
      // localStorage 只允许 UI 暂态（00-ui-migration-map.md §2.4）：
      // 页面选择 / 标签页 / onboarding「已引导」标记。业务实体（rules/settings/models/
      // endpoints/bypass/requests/agents）绝不入浏览器存储。
      partialize: (s) => ({
        page: s.page,
        agentsTab: s.agentsTab,
        capabilitiesTab: s.capabilitiesTab,
        trafficTab: s.trafficTab,
        routingTab: s.routingTab,
        sidebarCollapsed: s.sidebarCollapsed,
        providersTab: s.providersTab,
        networkTab: s.networkTab,
        onboarded: s.onboarded,
      }),
      onRehydrateStorage: () => (state) => {
        if (!state) return;
        const capTab = state.capabilitiesTab as string;
        if (capTab === "overview") state.setCapabilitiesTab("skills");
        else if (capTab === "extensions") state.setCapabilitiesTab("plugins");

        const rtTab = state.routingTab as string;
        if (rtTab === "intent") {
          state.setRoutingTab("advanced");
          state.setRoutingAdvancedTab("intent");
        } else if (rtTab === "explain") {
          state.setRoutingTab("advanced");
          state.setRoutingAdvancedTab("test");
        } else if (rtTab === "extensions") {
          state.setRoutingTab("advanced");
          state.setRoutingAdvancedTab("extensions");
        }

        const netTab = state.networkTab as string;
        if (netTab === "overview" || netTab === "config") {
          state.setNetworkTab("access");
        }
      },
    },
  ),
);

async function commitCapabilityGovernance(
  set: (partial: Partial<Store> | ((s: Store) => Partial<Store>)) => void,
  get: () => Store,
  buildNextGov: (cur: CapabilitySnapshot) => CapabilityGovernanceState,
  event?: CapabilityActivityEvent,
  toastTitle?: string,
  toastDetail?: string,
) {
  const applyOnce = async () => {
    const cur = get().capabilities;
    const nextGov = buildNextGov(cur);
    const res = await persistCapabilityGovernance(
      nextGov,
      event,
      cur.governance.revision,
    );
    set((prev) => ({
      capabilities: res.snapshot
        ? res.snapshot
        : {
            ...prev.capabilities,
            governance: res.governance,
            ...(res.capabilityRevision !== undefined
              ? { capabilityRevision: res.capabilityRevision }
              : {}),
          },
      capabilitiesSource: res.dataSource,
    }));
  };

  try {
    await applyOnce();
    if (toastTitle) {
      get().toast({ tone: "ok", title: toastTitle, ...(toastDetail ? { detail: toastDetail } : {}) });
    }
  } catch (e: unknown) {
    if (e instanceof ApiError && e.status === 409) {
      await refreshCapabilities();
      try {
        await applyOnce();
        if (toastTitle) {
          get().toast({ tone: "ok", title: toastTitle, ...(toastDetail ? { detail: toastDetail } : {}) });
        }
        return;
      } catch (retryErr: unknown) {
        if (retryErr instanceof ApiError && retryErr.status === 409) {
          await refreshCapabilities();
          get().toast({
            tone: "warn",
            title: "配置已更新",
            detail: "请重试",
          });
          return;
        }
        toastApiError(get, retryErr);
        return;
      }
    }
    toastApiError(get, e);
  }
}

function toastApiError(get: () => Store, e: unknown) {
  const msg = e instanceof ApiError ? e.userMessage : String(e);
  const code = e instanceof ApiError && e.code ? `（${e.code}）` : "";
  get().toast({ tone: "err", title: `操作失败${code}`, detail: msg });
}

export { refreshAll };

export function strategyKindLabel(kind: Strategy["kind"]) {
  return STRATEGY_META[kind].label;
}
