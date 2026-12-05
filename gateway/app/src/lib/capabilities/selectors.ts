import type { PluginRecord } from "@/lib/api/schema";
import type {
  CapabilityGovernanceState,
  CapabilitySnapshot,
  CapabilityStage,
  ConflictGroup,
  ConflictResolutionRecord,
  DiscoveredMcpRecord,
  DiscoveredSkillRecord,
  DiscoveredToolRecord,
  DuplicateGroup,
  PolicyDecisionMode,
} from "./types";

const BUILTIN_DISCOVERY_TOOL_NAMES = new Set([
  "qioqio.capabilities.list",
  "qioqio.skills.search",
  "qioqio.skills.describe",
  "qioqio.skills.load",
  "qioqio.tools.search",
  "qioqio.tools.schema",
]);

function normalizePolicyMode(raw?: string): PolicyDecisionMode {
  const clean = (raw ?? "").trim().toLowerCase();
  if (clean === "always_allow" || clean === "always-allow" || clean === "alwaysallow") {
    return "always_allow";
  }
  if (clean === "allow") return "allow";
  if (clean === "auto") return "auto";
  if (clean === "deny") return "deny";
  return "ask";
}

export function policyModeLabel(mode?: string): string {
  switch (normalizePolicyMode(mode)) {
    case "always_allow":
      return "始终允许";
    case "allow":
      return "允许";
    case "auto":
      return "自动";
    case "ask":
      return "询问";
    case "deny":
      return "拒绝";
  }
}

export function isAutoAllowedTool(tool: Pick<DiscoveredToolRecord, "name" | "readOnly">): boolean {
  return tool.readOnly !== false && tool.name !== "qioqio.clipboard.read";
}

export function stageLabel(stage?: CapabilityStage | string): string {
  switch (stage) {
    case "callable":
      return "可执行";
    case "allowed":
      return "已授权";
    case "registered":
      return "已注册执行器";
    case "parsed":
      return "已解析";
    case "discovered":
      return "仅发现";
    default:
      return "未知阶段";
  }
}

export function stageTone(
  stage?: CapabilityStage | string,
): "ok" | "info" | "warn" | "neutral" {
  switch (stage) {
    case "callable":
      return "ok";
    case "allowed":
    case "registered":
      return "info";
    case "parsed":
      return "warn";
    default:
      return "neutral";
  }
}

export function defaultGovernanceState(): CapabilityGovernanceState {
  return {
    version: 1,
    revision: 0,
    skillEnabled: {},
    toolEnabled: {},
    skillPolicies: {},
    toolPolicies: {},
    mcpServerEnabled: {},
    mcpToolEnabled: {},
    mcpAuthorized: {},
    policies: {
      global: {
        skillsEnabled: true,
        toolsEnabled: true,
        mcpEnabled: true,
        externalDiscoveryEnabled: true,
        defaultSkillPolicy: "allow",
        defaultToolPolicy: "ask",
        defaultMcpPolicy: "allow",
        workspaceRoots: [],
      },
      websites: [],
      agentClients: [],
      mcpServers: [],
      mcpTools: [],
    },
    resolutions: [],
    dismissedSimilarIds: [],
    dismissedConflictKeys: [],
    activity: [],
  };
}

export function emptyCapabilitySnapshot(): CapabilitySnapshot {
  return {
    lastScannedAt: 0,
    capabilityRevision: 0,
    effectiveCatalogHash: "",
    sources: [],
    skills: [],
    mcpServers: [],
    tools: [],
    exactDuplicates: [],
    conflicts: [],
    similarCandidates: [],
    mcpConflicts: [],
    toolConflicts: [],
    deltas: [],
    governance: defaultGovernanceState(),
  };
}

export function effectiveMcpState(
  server: DiscoveredMcpRecord,
  governance: CapabilityGovernanceState,
): {
  enabled: boolean;
  policyMode: PolicyDecisionMode;
  requiresApproval: boolean;
  reason?: string;
} {
  if (!governance.policies.global.mcpEnabled) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "全局 MCP 策略已禁用",
    };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && server.source !== "qioqio") {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "已关闭外部 Agent MCP 复用",
    };
  }
  const serverPolicy = governance.policies.mcpServers.find((p) => p.serverId === server.id);
  if (serverPolicy?.mode === "deny") {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "MCP Server 策略设为 Deny",
    };
  }
  const explicit = governance.mcpServerEnabled[server.id];
  if (explicit === false) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "Server 级开关已禁用",
    };
  }
  if (governance.policies.global.defaultMcpPolicy === "deny" && !serverPolicy?.mode && explicit !== true) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "全局默认 MCP 策略为 Deny",
    };
  }
  if (explicit === undefined && !server.configEnabled) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      reason: "原始配置已禁用",
    };
  }
  const policyMode: PolicyDecisionMode = serverPolicy?.mode
    ? normalizePolicyMode(serverPolicy.mode)
    : explicit === true
      ? "allow"
      : normalizePolicyMode(governance.policies.global.defaultMcpPolicy);
  return {
    enabled: true,
    policyMode,
    requiresApproval: policyMode === "ask",
    ...(policyMode === "ask" ? { reason: "需审批确认 (Ask)" } : {}),
  };
}

export function effectiveToolState(
  tool: DiscoveredToolRecord,
  mcpServers: DiscoveredMcpRecord[],
  plugins: PluginRecord[],
  governance: CapabilityGovernanceState,
): {
  enabled: boolean;
  policyMode: PolicyDecisionMode;
  requiresApproval: boolean;
  unconditionallyEnabled: boolean;
  reason?: string;
} {
  if (!governance.policies.global.toolsEnabled) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      unconditionallyEnabled: false,
      reason: "全局 Tools 策略已禁用",
    };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && tool.source !== "qioqio") {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      unconditionallyEnabled: false,
      reason: "已关闭外部 Agent 能力复用",
    };
  }
  if (tool.parentPluginId) {
    const plugin = plugins.find((p) => p.manifest.pluginId === tool.parentPluginId);
    if (plugin && plugin.state !== "enabled") {
      return {
        enabled: false,
        policyMode: "deny",
        requiresApproval: false,
        unconditionallyEnabled: false,
        reason: `所属插件「${plugin.manifest.name}」未启用`,
      };
    }
  }
  let explicitMcpToolMode: PolicyDecisionMode | undefined;
  let mcpServerRequiresApproval = false;
  if (tool.parentMcpId) {
    const server = mcpServers.find((s) => s.id === tool.parentMcpId);
    if (server) {
      const srvState = effectiveMcpState(server, governance);
      if (!srvState.enabled) {
        return {
          enabled: false,
          policyMode: "deny",
          requiresApproval: false,
          unconditionallyEnabled: false,
          reason: `${server.name}: ${srvState.reason}`,
        };
      }
      if (srvState.requiresApproval) {
        mcpServerRequiresApproval = true;
      }
    }
    const mcpToolPol = governance.policies.mcpTools.find((p) => p.toolId === tool.id);
    if (mcpToolPol) explicitMcpToolMode = normalizePolicyMode(mcpToolPol.mode);
    if (explicitMcpToolMode === "deny") {
      return {
        enabled: false,
        policyMode: "deny",
        requiresApproval: false,
        unconditionallyEnabled: false,
        reason: "单个 MCP Tool 策略设为 Deny",
      };
    }
    if (governance.mcpToolEnabled[tool.id] === false) {
      return {
        enabled: false,
        policyMode: "deny",
        requiresApproval: false,
        unconditionallyEnabled: false,
        reason: "MCP Tool 级开关已禁用",
      };
    }
  }
  if (governance.toolEnabled[tool.id] === false) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      unconditionallyEnabled: false,
      reason: "工具已手动禁用",
    };
  }
  const rawItemMode = governance.toolPolicies?.[tool.id];
  const itemMode = rawItemMode ? normalizePolicyMode(rawItemMode) : explicitMcpToolMode;
  if (itemMode === "deny") {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      unconditionallyEnabled: false,
      reason: "工具策略设为拒绝",
    };
  }
  const explicitAllow =
    governance.toolEnabled[tool.id] === true ||
    governance.mcpToolEnabled[tool.id] === true ||
    itemMode === "always_allow" ||
    itemMode === "allow";
  const globalMode = normalizePolicyMode(governance.policies.global.defaultToolPolicy);
  if (globalMode === "deny" && !explicitAllow) {
    return {
      enabled: false,
      policyMode: "deny",
      requiresApproval: false,
      unconditionallyEnabled: false,
      reason: "全局默认 Tool 策略为拒绝",
    };
  }
  let policyMode: PolicyDecisionMode;
  if (itemMode === "always_allow") {
    policyMode = "always_allow";
  } else if (itemMode === "ask") {
    policyMode = "ask";
  } else if (itemMode === "auto") {
    policyMode = "auto";
  } else if (mcpServerRequiresApproval && !explicitAllow) {
    policyMode = "ask";
  } else if (explicitAllow) {
    policyMode = itemMode === "allow" ? "allow" : "allow";
  } else if (BUILTIN_DISCOVERY_TOOL_NAMES.has(tool.name)) {
    policyMode = "allow";
  } else if (globalMode === "auto" || globalMode === "always_allow" || globalMode === "allow" || globalMode === "ask") {
    policyMode = globalMode;
  } else if (tool.effectivePolicy) {
    policyMode = normalizePolicyMode(tool.effectivePolicy);
  } else {
    policyMode = globalMode;
  }
  const requiresApproval =
    policyMode === "ask" || (policyMode === "auto" && !isAutoAllowedTool(tool));
  return {
    enabled: true,
    policyMode,
    requiresApproval,
    unconditionallyEnabled: !requiresApproval,
    ...(requiresApproval ? { reason: policyMode === "auto" ? "自动模式下需审批确认" : "执行前需用户审批确认" } : {}),
  };
}

export function isResolutionValid(
  res: ConflictResolutionRecord | undefined,
  conflict: ConflictGroup,
): boolean {
  if (!res || res.stale) return false;
  if (res.strategy === "dismissed" || res.strategy === "ignored") {
    return true;
  }
  if (
    res.strategy === "canonical" &&
    (!res.canonicalSkillId || !conflict.variants.some((v) => v.skillId === res.canonicalSkillId))
  ) {
    return false;
  }
  const hashes = res.resolvedVariantHashes;
  if (hashes && Object.keys(hashes).length > 0) {
    if (Object.keys(hashes).length !== conflict.variants.length) {
      return false;
    }
    for (const v of conflict.variants) {
      if (hashes[v.skillId] !== v.contentHash) {
        return false;
      }
    }
  }
  return true;
}

export function resolutionForConflict(
  conflictKey: string,
  resolutions: ConflictResolutionRecord[],
): ConflictResolutionRecord | undefined {
  return resolutions.find((r) => r.conflictKey === conflictKey);
}

export function effectiveSkillState(
  skill: DiscoveredSkillRecord,
  exactDuplicates: DuplicateGroup[],
  conflicts: ConflictGroup[],
  governance: CapabilityGovernanceState,
): {
  enabled: boolean;
  canonicalStatus:
    | "active"
    | "canonical"
    | "duplicate_suppressed"
    | "conflict_suppressed"
    | "conflict_unresolved"
    | "disabled";
  policyMode: PolicyDecisionMode;
  requiresApproval: boolean;
  reason?: string;
} {
  if (!governance.policies.global.skillsEnabled) {
    return {
      enabled: false,
      canonicalStatus: "disabled",
      policyMode: "deny",
      requiresApproval: false,
      reason: "全局 Skills 策略已禁用",
    };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && skill.source !== "qioqio") {
    return {
      enabled: false,
      canonicalStatus: "disabled",
      policyMode: "deny",
      requiresApproval: false,
      reason: "已关闭外部 Agent 能力复用",
    };
  }
  if (governance.policies.global.defaultSkillPolicy === "deny" && governance.skillEnabled[skill.id] !== true) {
    return {
      enabled: false,
      canonicalStatus: "disabled",
      policyMode: "deny",
      requiresApproval: false,
      reason: "全局默认 Skill 策略为拒绝",
    };
  }
  if (governance.skillEnabled[skill.id] === false || governance.skillPolicies?.[skill.id] === "deny") {
    return {
      enabled: false,
      canonicalStatus: "disabled",
      policyMode: "deny",
      requiresApproval: false,
      reason: "已在 QioQio 使用开关中禁用",
    };
  }

  const rawItemSkill = governance.skillPolicies?.[skill.id];
  const policyMode: PolicyDecisionMode = rawItemSkill
    ? normalizePolicyMode(rawItemSkill)
    : governance.skillEnabled[skill.id] === true
      ? "allow"
      : skill.effectivePolicy
        ? normalizePolicyMode(skill.effectivePolicy)
        : normalizePolicyMode(governance.policies.global.defaultSkillPolicy);
  const requiresApproval = policyMode === "ask";

  const conflict = conflicts.find((c) => c.conflictKey === skill.normalizedName);
  if (conflict) {
    const res = resolutionForConflict(conflict.conflictKey, governance.resolutions);
    if (!res || !isResolutionValid(res, conflict)) {
      return {
        enabled: true,
        canonicalStatus: "conflict_unresolved",
        policyMode,
        requiresApproval,
        reason: res?.stale ? res.staleReason || "原裁决已失效，来源内容已变更" : "存在同名内容冲突",
      };
    }
    if (res.strategy === "canonical") {
      if (res.canonicalSkillId === skill.id) {
        return {
          enabled: true,
          canonicalStatus: "canonical",
          policyMode,
          requiresApproval,
          reason: "已选定使用",
        };
      }
      return {
        enabled: false,
        canonicalStatus: "conflict_suppressed",
        policyMode: "deny",
        requiresApproval: false,
        reason: "已被选定版本替代",
      };
    }
  }

  const dup = exactDuplicates.find((d) => d.skillIds.includes(skill.id));
  if (dup && dup.canonicalSkillId !== skill.id) {
    return {
      enabled: false,
      canonicalStatus: "duplicate_suppressed",
      policyMode: "deny",
      requiresApproval: false,
      reason: "内容完全一致，已自动归并到主条目",
    };
  }

  return {
    enabled: true,
    canonicalStatus: "active",
    policyMode,
    requiresApproval,
    ...(requiresApproval ? { reason: "加载前需用户审批 (Ask)" } : {}),
  };
}

export function isNamedConflictDismissed(
  governance: CapabilityGovernanceState,
  key: string,
): boolean {
  return (governance.dismissedConflictKeys ?? []).includes(key);
}

export function unresolvedConflicts(snapshot: CapabilitySnapshot): ConflictGroup[] {
  return snapshot.conflicts.filter((c) => {
    const res = resolutionForConflict(c.conflictKey, snapshot.governance.resolutions);
    return !isResolutionValid(res, c);
  });
}

export function unresolvedNamedConflictsCount(snapshot: CapabilitySnapshot): number {
  const mcpCount = (snapshot.mcpConflicts ?? []).filter(
    (mc) => !isNamedConflictDismissed(snapshot.governance, `mcp:${mc.conflictKey}`),
  ).length;
  const toolCount = (snapshot.toolConflicts ?? []).filter(
    (tc) => !isNamedConflictDismissed(snapshot.governance, `tool:${tc.toolName}`),
  ).length;
  return mcpCount + toolCount;
}

export function summarizeCapabilities(snapshot: CapabilitySnapshot, plugins: PluginRecord[]) {
  const unresolved = unresolvedConflicts(snapshot);
  const enabledSkills = snapshot.skills.filter(
    (sk) =>
      effectiveSkillState(sk, snapshot.exactDuplicates, snapshot.conflicts, snapshot.governance)
        .enabled,
  ).length;
  const callableSkills = snapshot.skills.filter((sk) =>
    sk.callable !== undefined
      ? sk.callable
      : effectiveSkillState(sk, snapshot.exactDuplicates, snapshot.conflicts, snapshot.governance)
          .enabled,
  ).length;
  const toolStates = snapshot.tools.map((t) => ({
    tool: t,
    eff: effectiveToolState(t, snapshot.mcpServers, plugins, snapshot.governance),
  }));
  const enabledTools = toolStates.filter(({ eff }) => eff.enabled).length;
  const allowTools = toolStates.filter(
    ({ tool, eff }) => Boolean(tool.hasHandler) && eff.unconditionallyEnabled,
  ).length;
  const askTools = toolStates.filter(
    ({ tool, eff }) => Boolean(tool.hasHandler) && eff.enabled && eff.requiresApproval,
  ).length;
  const callableTools = snapshot.tools.filter((t) =>
    t.callable !== undefined
      ? t.callable
      : Boolean(t.hasHandler) &&
        effectiveToolState(t, snapshot.mcpServers, plugins, snapshot.governance).enabled,
  ).length;
  const enabledMcpServers = snapshot.mcpServers.filter(
    (srv) => effectiveMcpState(srv, snapshot.governance).enabled,
  ).length;
  const connectedMcpServers = snapshot.mcpServers.filter(
    (srv) => srv.connectionStatus === "connected",
  ).length;
  const detectedExternalSources = snapshot.sources.filter(
    (s) => s.id !== "qioqio" && s.detected,
  ).length;
  const enabledPlugins = plugins.filter((p) => p.state === "enabled").length;

  return {
    totalSkills: snapshot.skills.length,
    enabledSkills,
    callableSkills,
    externalSkills: snapshot.skills.filter((s) => s.source !== "qioqio").length,
    totalTools: snapshot.tools.length,
    enabledTools,
    allowTools,
    askTools,
    callableTools,
    totalMcpServers: snapshot.mcpServers.length,
    enabledMcpServers,
    connectedMcpServers,
    capabilityRevision: snapshot.capabilityRevision ?? snapshot.governance.revision ?? 0,
    detectedExternalSources,
    exactDuplicatesCount: snapshot.exactDuplicates.length,
    totalConflictsCount: snapshot.conflicts.length,
    unresolvedConflictsCount: unresolved.length,
    similarCandidatesCount: snapshot.similarCandidates.filter(
      (c) => !snapshot.governance.dismissedSimilarIds.includes(c.id),
    ).length,
    enabledPlugins,
    totalPlugins: plugins.length,
  };
}

export type DiffLine = {
  kind: "same" | "add" | "remove";
  line: string;
};

export function computeLineDiff(leftText: string, rightText: string): DiffLine[] {
  const a = leftText.split(/\r?\n/);
  const b = rightText.split(/\r?\n/);
  // Guard very large inputs cleanly
  if (a.length * b.length > 90_000) {
    return [
      ...a.slice(0, 120).map((line) => ({ kind: "remove" as const, line })),
      ...b.slice(0, 120).map((line) => ({ kind: "add" as const, line })),
    ];
  }
  const m = a.length;
  const n = b.length;
  const dp: Uint16Array[] = Array.from({ length: m + 1 }, () => new Uint16Array(n + 1));
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      dp[i]![j] =
        a[i] === b[j]
          ? (dp[i + 1]![j + 1] ?? 0) + 1
          : Math.max(dp[i + 1]![j] ?? 0, dp[i]![j + 1] ?? 0);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      out.push({ kind: "same", line: a[i]! });
      i++;
      j++;
    } else if ((dp[i + 1]![j] ?? 0) >= (dp[i]![j + 1] ?? 0)) {
      out.push({ kind: "remove", line: a[i]! });
      i++;
    } else {
      out.push({ kind: "add", line: b[j]! });
      j++;
    }
  }
  while (i < m) out.push({ kind: "remove", line: a[i++]! });
  while (j < n) out.push({ kind: "add", line: b[j++]! });
  return out;
}
