export type StrategyKind = "inherit" | "route" | "keep" | "passthrough" | "bypass";

export type Strategy =
  | { kind: "inherit" }
  | { kind: "route"; model: string; provider: string; fallbackProvider?: string }
  | { kind: "keep" }
  | { kind: "passthrough" }
  | { kind: "bypass" };

/** Concrete rule action — `inherit` only exists in the UI and means "no agent rule". */
export type RuleAction = Exclude<Strategy, { kind: "inherit" }>;

export type AgentKind = "app" | "cli" | "custom" | "unknown";
export type Discovery = "installed-app" | "cli-found" | "manual" | "unattributed";
export type Attribution = "high" | "medium" | "unknown";

export type Agent = {
  id: string;
  name: string;
  kind: AgentKind;
  discovery: Discovery;
  path: string;
  bundleId?: string;
  /** Default interface: CLI agents are reached through shell-integrated env proxy, apps through the system proxy. */
  access: "system-proxy" | "env-proxy";
  running: boolean;
  pids: number[];
  lastUsedAt?: number;
  attribution: Attribution;
  attributionMethod: string;
  pinned: boolean;
  hiddenFromDock: boolean;
  /** Endpoints & models this agent typically calls (used by the simulator). */
  endpoint: string;
  apiPath: string;
  nativeModels: string[];
  /** Simulated request weight while running. */
  weight: number;
  isNew?: boolean;
};

export type RuleMatch = { app?: string; endpoint?: string; model?: string; process?: string };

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
  | "openai-compat";

export type Provider = {
  id: string;
  name: string;
  baseUrl: string;
  protocol: Protocol;
  hosts: string[];
  keyStored: boolean;
  keyUpdatedAt?: number;
  local?: boolean;
  enabled: boolean;
  health: "ok" | "degraded" | "down" | "unknown";
  p50: number;
  errRate: number;
  latency: number[];
  lastCheckAt: number;
  /** $ per 1M tokens (in/out), for usage estimates */
  price: [number, number];
};

export type Model = {
  id: string;
  label: string;
  alias?: string;
  context: string;
  providers: string[];
  enabled: boolean;
};

export type ReqStatus = "streaming" | "ok" | "error" | "tunnel";

export type TraceStep = { ruleId: string; name: string; matched: boolean; note: string };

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
  action: RuleAction["kind"];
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
  | "traffic"
  | "routing"
  | "providers"
  | "agents"
  | "diagnostics"
  | "settings"
  | "notes";

export type Settings = {
  launchAtLogin: boolean;
  closeBehavior: "hide" | "quit";
  appearance: "system" | "light" | "dark";
  menubarIcon: boolean;
  accessMode: "system" | "cli";
  port: number;
  storeBodies: boolean;
  logRetention: number;
  redact: boolean;
  timeout: number;
  retries: number;
  concurrency: number;
  telemetry: boolean;
  httpsInspection: boolean;
};

export type HostEntry = {
  id: string;
  host: string;
  protocol?: Protocol;
  enabled: boolean;
  note?: string;
  builtin?: boolean;
};
