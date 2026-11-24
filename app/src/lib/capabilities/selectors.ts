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
} from "./types";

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
      },
      websites: [],
      agentClients: [],
      mcpServers: [],
      mcpTools: [],
    },
    resolutions: [],
    dismissedSimilarIds: [],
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
): { enabled: boolean; reason?: string } {
  if (!governance.policies.global.mcpEnabled) {
    return { enabled: false, reason: "全局 MCP 策略已禁用" };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && server.source !== "qioqio") {
    return { enabled: false, reason: "已关闭外部 Agent MCP 复用" };
  }
  const serverPolicy = governance.policies.mcpServers.find((p) => p.serverId === server.id);
  if (serverPolicy?.mode === "deny") {
    return { enabled: false, reason: "MCP Server 策略设为 Deny" };
  }
  const explicit = governance.mcpServerEnabled[server.id];
  if (explicit === false) {
    return { enabled: false, reason: "Server 级开关已禁用" };
  }
  if (governance.policies.global.defaultMcpPolicy === "deny" && !serverPolicy?.mode && explicit !== true) {
    return { enabled: false, reason: "全局默认 MCP 策略为 Deny" };
  }
  if (explicit === undefined && !server.configEnabled) {
    return { enabled: false, reason: "原始配置已禁用" };
  }
  return { enabled: true };
}

export function effectiveToolState(
  tool: DiscoveredToolRecord,
  mcpServers: DiscoveredMcpRecord[],
  plugins: PluginRecord[],
  governance: CapabilityGovernanceState,
): { enabled: boolean; reason?: string } {
  if (!governance.policies.global.toolsEnabled) {
    return { enabled: false, reason: "全局 Tools 策略已禁用" };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && tool.source !== "qioqio") {
    return { enabled: false, reason: "已关闭外部 Agent 能力复用" };
  }
  if (tool.parentPluginId) {
    const plugin = plugins.find((p) => p.manifest.pluginId === tool.parentPluginId);
    if (plugin && plugin.state !== "enabled") {
      return { enabled: false, reason: `所属插件「${plugin.manifest.name}」未启用` };
    }
  }
  let hasExplicitMcpToolPol = false;
  if (tool.parentMcpId) {
    const server = mcpServers.find((s) => s.id === tool.parentMcpId);
    if (server) {
      const srvState = effectiveMcpState(server, governance);
      if (!srvState.enabled) {
        return { enabled: false, reason: `${server.name}: ${srvState.reason}` };
      }
    }
    const mcpToolPol = governance.policies.mcpTools.find((p) => p.toolId === tool.id);
    if (mcpToolPol) hasExplicitMcpToolPol = true;
    if (mcpToolPol?.mode === "deny") {
      return { enabled: false, reason: "单个 MCP Tool 策略设为 Deny" };
    }
    if (governance.mcpToolEnabled[tool.id] === false) {
      return { enabled: false, reason: "MCP Tool 级开关已禁用" };
    }
  }
  if (governance.toolEnabled[tool.id] === false) {
    return { enabled: false, reason: "工具已手动禁用" };
  }
  if (
    governance.policies.global.defaultToolPolicy === "deny" &&
    !hasExplicitMcpToolPol &&
    governance.toolEnabled[tool.id] !== true &&
    governance.mcpToolEnabled[tool.id] !== true
  ) {
    return { enabled: false, reason: "全局默认 Tool 策略为 Deny" };
  }
  return { enabled: true };
}

export function isResolutionValid(
  res: ConflictResolutionRecord | undefined,
  conflict: ConflictGroup,
): boolean {
  if (!res || res.stale) return false;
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
  reason?: string;
} {
  if (!governance.policies.global.skillsEnabled) {
    return { enabled: false, canonicalStatus: "disabled", reason: "全局 Skills 策略已禁用" };
  }
  if (!governance.policies.global.externalDiscoveryEnabled && skill.source !== "qioqio") {
    return { enabled: false, canonicalStatus: "disabled", reason: "已关闭外部 Agent 能力复用" };
  }
  if (governance.policies.global.defaultSkillPolicy === "deny" && governance.skillEnabled[skill.id] !== true) {
    return { enabled: false, canonicalStatus: "disabled", reason: "全局默认 Skill 策略为 Deny" };
  }
  if (governance.skillEnabled[skill.id] === false) {
    return { enabled: false, canonicalStatus: "disabled", reason: "已在 QioQio 使用开关中禁用" };
  }

  const conflict = conflicts.find((c) => c.conflictKey === skill.normalizedName);
  if (conflict) {
    const res = resolutionForConflict(conflict.conflictKey, governance.resolutions);
    if (!res || !isResolutionValid(res, conflict)) {
      return {
        enabled: true,
        canonicalStatus: "conflict_unresolved",
        reason: res?.stale ? res.staleReason || "原裁决已失效，来源内容已变更" : "存在同名内容冲突",
      };
    }
    if (res.strategy === "canonical") {
      if (res.canonicalSkillId === skill.id) {
        return { enabled: true, canonicalStatus: "canonical", reason: "已选定为规范版本" };
      }
      return {
        enabled: false,
        canonicalStatus: "conflict_suppressed",
        reason: "已在冲突处理中由规范版本替代",
      };
    }
  }

  const dup = exactDuplicates.find((d) => d.skillIds.includes(skill.id));
  if (dup && dup.canonicalSkillId !== skill.id) {
    return {
      enabled: false,
      canonicalStatus: "duplicate_suppressed",
      reason: "内容完全一致，已自动归并到主条目",
    };
  }

  return { enabled: true, canonicalStatus: "active" };
}

export function unresolvedConflicts(snapshot: CapabilitySnapshot): ConflictGroup[] {
  return snapshot.conflicts.filter((c) => {
    const res = resolutionForConflict(c.conflictKey, snapshot.governance.resolutions);
    return !isResolutionValid(res, c);
  });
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
  const enabledTools = snapshot.tools.filter(
    (t) => effectiveToolState(t, snapshot.mcpServers, plugins, snapshot.governance).enabled,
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
