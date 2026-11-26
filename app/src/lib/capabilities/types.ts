export type CapabilitySourceId = "qioqio" | "claude-code" | "pi" | "codex";

export type PolicyDecisionMode = "always_allow" | "allow" | "auto" | "ask" | "deny";

export type CapabilityStage = "discovered" | "parsed" | "registered" | "allowed" | "callable";

export type CapabilityDelta = {
  revision: number;
  at: number;
  kind: string;
  capabilityType: string;
  capabilityId: string;
  name: string;
  detail?: string;
};

export type McpConflictGroup = {
  conflictKey: string;
  name: string;
  serverIds: string[];
  sources: string[];
  sameTarget: boolean;
};

export type ExecutionOutcomeStatus =
  | "completed"
  | "failed"
  | "blocked"
  | "timed_out"
  | "cancel_requested"
  | "cancelled_confirmed"
  | "remote_outcome_unknown";

export type ApprovalDecisionKind =
  | "allow_once"
  | "allow_session"
  | "allow_persist"
  | "deny_once"
  | "deny_persist";

export type ApprovalStatus =
  | "pending"
  | "approved_once"
  | "approved_session"
  | "approved_persist"
  | "denied_once"
  | "denied_persist"
  | "timed_out"
  | "cancelled"
  | "invalidated";

export type PendingApprovalRecord = {
  approvalId: string;
  capabilityKind: "tool" | "skill" | string;
  capabilityId: string;
  capabilityName: string;
  source: string;
  parentMcpId?: string;
  capabilityVersion: string;
  revisionAtRequest: number;
  agentId?: string;
  siteDomain?: string;
  sessionId?: string;
  argumentsSummary: string;
  sideEffectsHint: string;
  status: ApprovalStatus | string;
  createdAt: number;
  expiresAt: number;
  decidedAt?: number;
  decisionReason?: string;
};

export type ApprovalsSnapshot = {
  pending: PendingApprovalRecord[];
  recent: PendingApprovalRecord[];
};

export type ToolConflictGroup = {
  toolName: string;
  toolIds: string[];
  sources: string[];
  schemaIdentical?: boolean;
};

export type ToolExecutionResult = {
  executionId: string;
  toolId: string;
  toolName: string;
  ok: boolean;
  status?: ExecutionOutcomeStatus | string;
  approvalId?: string;
  output: unknown;
  error?: string;
  truncated: boolean;
  cancelled: boolean;
  timedOut: boolean;
  durationMs: number;
};

export type ToolExecutionRecord = {
  executionId: string;
  toolId: string;
  toolName: string;
  parentMcpId?: string;
  sessionId?: string;
  agentId?: string;
  siteDomain?: string;
  ok: boolean;
  status?: ExecutionOutcomeStatus | string;
  approvalId?: string;
  error?: string;
  truncated: boolean;
  cancelled: boolean;
  timedOut: boolean;
  startedAt: number;
  durationMs: number;
};

export type ActiveToolSummary = {
  executionId: string;
  toolId: string;
  toolName: string;
  parentMcpId?: string;
  sessionId?: string;
  startedAt: number;
};

export type SkillDescription = {
  id: string;
  name: string;
  description: string;
  source: string;
  sourceLabel: string;
  readOnly: boolean;
  version: string;
  stage: CapabilityStage | string;
  callable: boolean;
  blockedReason?: string;
  packageHash: string;
  contentHash: string;
  references: string[];
  resources: string[];
  scripts: string[];
  hasScripts: boolean;
  scriptsExecutable: boolean;
  tags: string[];
};

export type LoadedSkillResult = {
  skillId: string;
  name: string;
  source: string;
  version: string;
  packageHash: string;
  content: string;
  referencePath?: string;
  referenceContent?: string;
  truncated: boolean;
  scripts: string[];
  scriptsExecutable: boolean;
  fromCache: boolean;
  historicalContextNotice: string;
};

export type QioqioSkillWriteInput = {
  slug: string;
  name: string;
  description?: string;
  version?: string;
  body: string;
  references?: Record<string, string>;
};

export type McpSecretsSummary = {
  serverId: string;
  envKeys: string[];
  headerKeys: string[];
  hasUrlOverride: boolean;
  hasArgsOverride: boolean;
};

export type McpClientSnippets = {
  mcpEndpoint: string;
  controlPort: number;
  readOnlyExternalConfigs: boolean;
  note: string;
  snippets: {
    claudeCode?: { targetFile: string; transport: string; config: unknown };
    codex?: { targetFile: string; transport: string; toml: string };
    pi?: { targetFile: string; transport: string; config: unknown };
    cursor?: { targetFile: string; transport: string; config: unknown };
    streamableHttp?: { url: string; headers: Record<string, string> };
  };
};

export type AgentSourceRecord = {
  id: CapabilitySourceId | string;
  label: string;
  detected: boolean;
  readOnly: boolean;
  binaryPath?: string;
  configDir?: string;
  skillScanStatus: "ok" | "not_found" | "empty" | "error" | string;
  mcpScanStatus: "ok" | "not_found" | "empty" | "error" | string;
  skillCount: number;
  mcpCount: number;
  pluginCount: number;
  lastScannedAt: number;
  notes?: string;
};

export type DiscoveredSkillRecord = {
  id: string;
  name: string;
  normalizedName: string;
  description: string;
  source: CapabilitySourceId | string;
  sourceLabel: string;
  readOnly: boolean;
  version: string;
  contentHash: string;
  filePath: string;
  canonicalPath: string;
  content: string;
  truncated: boolean;
  updatedAt: number;
  tags: string[];
  stage?: CapabilityStage;
  callable?: boolean;
  effectivePolicy?: PolicyDecisionMode | string;
  requiresApproval?: boolean;
  blockedReason?: string;
  packageHash?: string;
  packageRoot?: string;
  references?: string[];
  resources?: string[];
  scripts?: string[];
  hasScripts?: boolean;
};

export type McpDeclaredItem = {
  name: string;
  description: string;
  uri?: string;
  inputSchema?: Record<string, unknown>;
};

export type DiscoveredMcpRecord = {
  id: string;
  name: string;
  source: CapabilitySourceId | string;
  sourceLabel: string;
  readOnly: boolean;
  scope: "qioqio" | "global" | "project" | string;
  projectPath?: string;
  configPath: string;
  transport: "stdio" | "sse" | "streamable_http" | string;
  commandOrUrl: string;
  args: string[];
  envKeys: string[];
  connectionStatus:
    | "connected"
    | "connecting"
    | "disconnected"
    | "error"
    | "config_only"
    | "external_readonly"
    | string;
  configEnabled: boolean;
  declaredTools: McpDeclaredItem[];
  declaredResources: McpDeclaredItem[];
  declaredPrompts: McpDeclaredItem[];
  stage?: CapabilityStage;
  authorized?: boolean;
  effectivePolicy?: PolicyDecisionMode | string;
  requiresApproval?: boolean;
  lastError?: string;
};

export type DiscoveredToolRecord = {
  id: string;
  name: string;
  description: string;
  origin: "native" | "plugin" | "mcp" | "external" | string;
  source: string;
  sourceLabel: string;
  executionSource: string;
  runtimeStatus:
    | "native_runtime"
    | "plugin_executable"
    | "mcp_connected"
    | "gateway_builtin"
    | "declarative_plugin"
    | "metadata_only"
    | string;
  parentMcpId?: string;
  parentPluginId?: string;
  readOnly: boolean;
  schema: Record<string, unknown>;
  stage?: CapabilityStage;
  callable?: boolean;
  hasHandler?: boolean;
  effectivePolicy?: PolicyDecisionMode | string;
  requiresApproval?: boolean;
  version?: string;
  blockedReason?: string;
};

export type DuplicateGroup = {
  normalizedName: string;
  contentHash: string;
  canonicalSkillId: string;
  skillIds: string[];
  sources: string[];
  filePaths: string[];
};

export type ConflictVariant = {
  skillId: string;
  source: string;
  sourceLabel: string;
  version: string;
  contentHash: string;
  packageHash?: string;
  filePath: string;
  content: string;
  readOnly: boolean;
};

export type ConflictGroup = {
  conflictKey: string;
  name: string;
  variants: ConflictVariant[];
};

export type SimilarCandidate = {
  id: string;
  skillAId: string;
  skillAName: string;
  skillASource: string;
  skillBId: string;
  skillBName: string;
  skillBSource: string;
  similarity: number;
};

export type GlobalCapabilityPolicy = {
  skillsEnabled: boolean;
  toolsEnabled: boolean;
  mcpEnabled: boolean;
  externalDiscoveryEnabled: boolean;
  defaultSkillPolicy: PolicyDecisionMode | string;
  defaultToolPolicy: PolicyDecisionMode | string;
  defaultMcpPolicy: PolicyDecisionMode | string;
  workspaceRoots?: string[];
};

export type WebsiteCapabilityPolicy = {
  id: string;
  domain: string;
  skillPolicy: PolicyDecisionMode | string;
  toolPolicy: PolicyDecisionMode | string;
  mcpPolicy: PolicyDecisionMode | string;
  enabled: boolean;
  note?: string;
};

export type AgentClientCapabilityPolicy = {
  agentId: string;
  agentName: string;
  skillPolicy: PolicyDecisionMode | string;
  toolPolicy: PolicyDecisionMode | string;
  mcpPolicy: PolicyDecisionMode | string;
  allowedSources: string[];
  enabled: boolean;
};

export type McpServerCapabilityPolicy = {
  serverId: string;
  serverName: string;
  mode: PolicyDecisionMode | string;
  readOnlyConfig: boolean;
};

export type McpToolCapabilityPolicy = {
  toolId: string;
  serverId: string;
  toolName: string;
  mode: PolicyDecisionMode | string;
};

export type CapabilityPolicies = {
  global: GlobalCapabilityPolicy;
  websites: WebsiteCapabilityPolicy[];
  agentClients: AgentClientCapabilityPolicy[];
  mcpServers: McpServerCapabilityPolicy[];
  mcpTools: McpToolCapabilityPolicy[];
};

export type ConflictResolutionStrategy = "canonical" | "keep_multiple" | "dismissed";

export type ConflictResolutionRecord = {
  conflictKey: string;
  strategy: ConflictResolutionStrategy | string;
  canonicalSkillId?: string;
  note?: string;
  resolvedAt: number;
  resolvedVariantHashes?: Record<string, string>;
  resolvedVariantPackageHashes?: Record<string, string>;
  stale?: boolean;
  staleReason?: string;
};

export type CapabilityActivityKind =
  | "discovery"
  | "update"
  | "toggle"
  | "mcp"
  | "mcp_status"
  | "dedup"
  | "conflict"
  | "tool_call"
  | "policy"
  | "error";

export type CapabilityActivityEvent = {
  id: string;
  at: number;
  kind: CapabilityActivityKind | string;
  title: string;
  detail?: string;
  source?: string;
  level: "info" | "ok" | "warn" | "error" | string;
};

export type CapabilityGovernanceState = {
  version: number;
  revision?: number;
  skillEnabled: Record<string, boolean>;
  toolEnabled: Record<string, boolean>;
  skillPolicies?: Record<string, PolicyDecisionMode | string>;
  toolPolicies?: Record<string, PolicyDecisionMode | string>;
  mcpServerEnabled: Record<string, boolean>;
  mcpToolEnabled: Record<string, boolean>;
  mcpAuthorized?: Record<string, boolean>;
  policies: CapabilityPolicies;
  resolutions: ConflictResolutionRecord[];
  dismissedSimilarIds: string[];
  dismissedConflictKeys?: string[];
  activity: CapabilityActivityEvent[];
};

export type CapabilitySnapshot = {
  lastScannedAt: number;
  capabilityRevision?: number;
  oldestRetainedRevision?: number;
  effectiveCatalogHash?: string;
  sources: AgentSourceRecord[];
  skills: DiscoveredSkillRecord[];
  mcpServers: DiscoveredMcpRecord[];
  tools: DiscoveredToolRecord[];
  exactDuplicates: DuplicateGroup[];
  conflicts: ConflictGroup[];
  similarCandidates: SimilarCandidate[];
  mcpConflicts?: McpConflictGroup[];
  toolConflicts?: ToolConflictGroup[];
  deltas?: CapabilityDelta[];
  governance: CapabilityGovernanceState;
};

export type CapabilityDataSource = "none" | "daemon" | "mock_fallback" | "demo";

export type KnownSkillMapping = {
  slug: string;
  skillPath: string;
  description?: string;
};

export type UpstreamSourceSpec = {
  id: string;
  name: string;
  kind: "github_repo" | "https_registry" | "plugin_registry" | string;
  url: string;
  repo?: string;
  branch: string;
  skillsPrefix?: string;
  knownSkills: KnownSkillMapping[];
  builtin: boolean;
  trusted: boolean;
  enabled: boolean;
  description: string;
};

export type CapabilityUpdateConfig = {
  autoCheckEnabled: boolean;
  autoUpdateManagedSkills: boolean;
  autoUpdatePlugins: boolean;
  checkIntervalHours: number;
  disabledBuiltinSourceIds: string[];
  customSources: UpstreamSourceSpec[];
};

export type CapabilityUpdateStatus =
  | "up_to_date"
  | "update_available"
  | "untracked"
  | "builtin_managed"
  | "error"
  | "unchecked"
  | string;

export type CapabilityUpdateItem = {
  targetKind: "skill" | "plugin" | string;
  targetId: string;
  name: string;
  readOnly: boolean;
  managedByQioqio: boolean;
  provenance: string;
  sourceId?: string;
  sourceLabel?: string;
  upstreamRepo?: string;
  upstreamPath?: string;
  upstreamUrl?: string;
  rawUrl?: string;
  branch?: string;
  localVersion: string;
  localHash: string;
  remoteVersion?: string;
  remoteHash?: string;
  status: CapabilityUpdateStatus;
  checkedAt: number;
  error?: string;
};

export type CapabilityUpdatesSnapshot = {
  config: CapabilityUpdateConfig;
  sources: UpstreamSourceSpec[];
  items: CapabilityUpdateItem[];
  lastCheckedAt: number;
  checking: boolean;
};

export type CapabilityUpdateApplyResult = {
  ok: boolean;
  targetKind: string;
  targetId: string;
  installedAsQioqioCopy: boolean;
  path?: string;
  pluginOutcome?: import("@/lib/api/schema").PluginUpdateOutcome;
  error?: string;
};
