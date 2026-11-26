import { describe, expect, test } from "bun:test";
import {
  computeLineDiff,
  defaultGovernanceState,
  effectiveMcpState,
  effectiveSkillState,
  effectiveToolState,
  emptyCapabilitySnapshot,
  isNamedConflictDismissed,
  stageLabel,
  stageTone,
  summarizeCapabilities,
  unresolvedConflicts,
  unresolvedNamedConflictsCount,
} from "../src/lib/capabilities/selectors";
import type { PluginRecord } from "../src/lib/api/schema";
import type { CapabilitySnapshot } from "../src/lib/capabilities/types";

function makePlugin(id: string, state: PluginRecord["state"]): PluginRecord {
  return {
    manifest: {
      pluginId: id,
      name: id,
      version: "1.0.0",
      description: "test",
      publisher: "qioqio",
      pluginApiVersion: 1,
      supportedQioqioVersions: ">=0.1.0",
      capabilities: ["skill_pack"],
      requestedPermissions: [],
      entrypoint: "decl::test",
      adapterType: "builtin",
    },
    origin: "builtin_official",
    trustBoundary: "sandboxed_declarative",
    state,
    grantedPermissions: [],
    config: {},
    history: [],
    registeredResources: [],
    updatedAt: 0,
  };
}

describe("capabilities selectors", () => {
  test("effectiveMcpState enforces global policy, server policy, and switch precedence", () => {
    const srv = {
      id: "mcp-1",
      name: "context7",
      source: "claude-code",
      sourceLabel: "Claude Code",
      readOnly: true,
      scope: "global",
      configPath: "~/.claude.json",
      transport: "streamable_http",
      commandOrUrl: "https://mcp.context7.com/mcp",
      args: [],
      envKeys: [],
      connectionStatus: "external_readonly",
      configEnabled: true,
      declaredTools: [],
      declaredResources: [],
      declaredPrompts: [],
    };
    const gov = defaultGovernanceState();
    expect(effectiveMcpState(srv, gov).enabled).toBe(true);

    gov.mcpServerEnabled["mcp-1"] = false;
    expect(effectiveMcpState(srv, gov).enabled).toBe(false);

    gov.mcpServerEnabled["mcp-1"] = true;
    gov.policies.mcpServers = [
      { serverId: "mcp-1", serverName: "context7", mode: "deny", readOnlyConfig: true },
    ];
    expect(effectiveMcpState(srv, gov).enabled).toBe(false);

    gov.policies.mcpServers = [];
    gov.policies.global.mcpEnabled = false;
    expect(effectiveMcpState(srv, gov).enabled).toBe(false);
  });

  test("effectiveToolState cascades disabled state from plugin, MCP server, and global policy", () => {
    const gov = defaultGovernanceState();
    const mcpServers = [
      {
        id: "mcp-gh",
        name: "github",
        source: "qioqio",
        sourceLabel: "QioQio",
        readOnly: false,
        scope: "qioqio",
        configPath: "config",
        transport: "stdio",
        commandOrUrl: "npx",
        args: [],
        envKeys: [],
        connectionStatus: "config_only",
        configEnabled: true,
        declaredTools: [],
        declaredResources: [],
        declaredPrompts: [],
      },
    ];
    const mcpTool = {
      id: "tool-gh-issue",
      name: "create_issue",
      description: "",
      origin: "mcp",
      source: "qioqio",
      sourceLabel: "QioQio",
      executionSource: "mcp::github",
      runtimeStatus: "metadata_only",
      parentMcpId: "mcp-gh",
      readOnly: false,
      schema: {},
    };
    const pluginTool = {
      ...mcpTool,
      id: "tool-plug",
      origin: "plugin",
      parentMcpId: undefined,
      parentPluginId: "plug.a",
    };

    const disabledPlugin = makePlugin("plug.a", "disabled");
    expect(effectiveToolState(pluginTool, mcpServers, [disabledPlugin], gov).enabled).toBe(false);

    const enabledPlugin = makePlugin("plug.a", "enabled");
    expect(effectiveToolState(pluginTool, mcpServers, [enabledPlugin], gov).enabled).toBe(true);

    gov.mcpServerEnabled["mcp-gh"] = false;
    const cascaded = effectiveToolState(mcpTool, mcpServers, [enabledPlugin], gov);
    expect(cascaded.enabled).toBe(false);
    expect(cascaded.reason).toContain("github");

    gov.mcpServerEnabled["mcp-gh"] = true;
    gov.policies.mcpTools = [
      { toolId: "tool-gh-issue", serverId: "mcp-gh", toolName: "create_issue", mode: "deny" },
    ];
    expect(effectiveToolState(mcpTool, mcpServers, [enabledPlugin], gov).enabled).toBe(false);
  });

  test("effectiveSkillState handles exact duplicates, unresolved conflicts, and canonical resolutions", () => {
    const baseSkill = {
      id: "s1",
      name: "review",
      normalizedName: "review",
      description: "",
      source: "claude-code",
      sourceLabel: "Claude Code",
      readOnly: true,
      version: "1.0.0",
      contentHash: "h1",
      filePath: "~/.claude/skills/review/SKILL.md",
      canonicalPath: "~/.agents/skills/review/SKILL.md",
      content: "hello",
      truncated: false,
      updatedAt: 0,
      tags: [],
    };
    const dupSkill = { ...baseSkill, id: "s2", source: "pi", sourceLabel: "Pi" };
    const conflictSkillA = { ...baseSkill, id: "c1", name: "deploy", normalizedName: "deploy" };
    const conflictSkillB = {
      ...conflictSkillA,
      id: "c2",
      source: "codex",
      contentHash: "h2",
    };

    const dups = [
      {
        normalizedName: "review",
        contentHash: "h1",
        canonicalSkillId: "s1",
        skillIds: ["s1", "s2"],
        sources: ["claude-code", "pi"],
        filePaths: [baseSkill.filePath, dupSkill.filePath],
      },
    ];
    const conflicts = [
      {
        conflictKey: "deploy",
        name: "deploy",
        variants: [
          {
            skillId: "c1",
            source: "claude-code",
            sourceLabel: "Claude Code",
            version: "1.0.0",
            contentHash: "h1",
            filePath: conflictSkillA.filePath,
            content: "v1",
            readOnly: true,
          },
          {
            skillId: "c2",
            source: "codex",
            sourceLabel: "Codex",
            version: "2.0.0",
            contentHash: "h2",
            filePath: conflictSkillB.filePath,
            content: "v2",
            readOnly: true,
          },
        ],
      },
    ];

    const gov = defaultGovernanceState();
    expect(effectiveSkillState(baseSkill, dups, conflicts, gov).canonicalStatus).toBe("active");
    expect(effectiveSkillState(dupSkill, dups, conflicts, gov).canonicalStatus).toBe(
      "duplicate_suppressed",
    );
    expect(effectiveSkillState(conflictSkillA, dups, conflicts, gov).canonicalStatus).toBe(
      "conflict_unresolved",
    );

    gov.resolutions.push({
      conflictKey: "deploy",
      strategy: "canonical",
      canonicalSkillId: "c2",
      resolvedAt: 1,
    });
    expect(effectiveSkillState(conflictSkillB, dups, conflicts, gov)).toEqual({
      enabled: true,
      canonicalStatus: "canonical",
      policyMode: "allow",
      requiresApproval: false,
      reason: "已选定使用",
    });
    expect(effectiveSkillState(conflictSkillA, dups, conflicts, gov)).toEqual({
      enabled: false,
      canonicalStatus: "conflict_suppressed",
      policyMode: "deny",
      requiresApproval: false,
      reason: "已被选定版本替代",
    });

    gov.resolutions = [
      {
        conflictKey: "deploy",
        strategy: "dismissed",
        resolvedAt: 2,
      },
    ];
    expect(effectiveSkillState(conflictSkillA, dups, conflicts, gov).canonicalStatus).toBe(
      "active",
    );
    expect(effectiveSkillState(conflictSkillB, dups, conflicts, gov).canonicalStatus).toBe(
      "active",
    );
    const dismissedSnap = emptyCapabilitySnapshot();
    dismissedSnap.conflicts = conflicts;
    dismissedSnap.governance = gov;
    expect(unresolvedConflicts(dismissedSnap).length).toBe(0);

    dismissedSnap.mcpConflicts = [
      {
        conflictKey: "ctx7",
        name: "context7",
        serverIds: ["m1", "m2"],
        sources: ["Claude Code", "Codex"],
        sameTarget: true,
      },
    ];
    expect(unresolvedNamedConflictsCount(dismissedSnap)).toBe(1);
    dismissedSnap.governance.dismissedConflictKeys = ["mcp:ctx7"];
    expect(isNamedConflictDismissed(dismissedSnap.governance, "mcp:ctx7")).toBe(true);
    expect(unresolvedNamedConflictsCount(dismissedSnap)).toBe(0);
  });

  test("summarizeCapabilities, unresolvedConflicts, and computeLineDiff compute exact outputs", () => {
    const snap: CapabilitySnapshot = emptyCapabilitySnapshot();
    snap.sources = [
      {
        id: "qioqio",
        label: "QioQio",
        detected: true,
        readOnly: false,
        skillScanStatus: "empty",
        mcpScanStatus: "empty",
        skillCount: 0,
        mcpCount: 0,
        pluginCount: 1,
        lastScannedAt: 1,
      },
      {
        id: "pi",
        label: "Pi",
        detected: true,
        readOnly: true,
        skillScanStatus: "ok",
        mcpScanStatus: "empty",
        skillCount: 1,
        mcpCount: 0,
        pluginCount: 0,
        lastScannedAt: 1,
      },
    ];
    snap.conflicts = [
      {
        conflictKey: "alpha",
        name: "alpha",
        variants: [],
      },
    ];
    snap.similarCandidates = [
      {
        id: "sim-1",
        skillAId: "a",
        skillAName: "a",
        skillASource: "pi",
        skillBId: "b",
        skillBName: "b",
        skillBSource: "codex",
        similarity: 0.5,
      },
    ];

    expect(unresolvedConflicts(snap).length).toBe(1);
    const summary = summarizeCapabilities(snap, [makePlugin("p1", "enabled")]);
    expect(summary.detectedExternalSources).toBe(1);
    expect(summary.enabledPlugins).toBe(1);
    expect(summary.unresolvedConflictsCount).toBe(1);
    expect(summary.similarCandidatesCount).toBe(1);

    const diff = computeLineDiff("line1\nold\nline3", "line1\nnew\nline3");
    expect(diff).toEqual([
      { kind: "same", line: "line1" },
      { kind: "remove", line: "old" },
      { kind: "add", line: "new" },
      { kind: "same", line: "line3" },
    ]);
  });

  test("honors externalDiscoveryEnabled, defaultMcpPolicy, defaultToolPolicy, and stale conflict hashes", () => {
    const extSkill = {
      id: "ext-1",
      name: "ext-skill",
      normalizedName: "ext-skill",
      source: "codex" as const,
      sourceLabel: "Codex",
      readOnly: true,
      filePath: "/Users/test/.codex/skills/ext-skill/SKILL.md",
      content: "hello",
      contentHash: "hash-a",
      updatedAt: 1,
    };
    const extMcp = {
      id: "mcp-ext",
      name: "ext-mcp",
      source: "claude-code" as const,
      sourceLabel: "Claude Code",
      readOnly: true,
      transport: "stdio" as const,
      configEnabled: true,
      configPath: "/Users/test/.claude.json",
      toolNames: ["t1"],
    };
    const extTool = {
      id: "mcp-ext:t1",
      name: "t1",
      source: "claude-code" as const,
      sourceLabel: "Claude Code",
      readOnly: true,
      category: "mcp" as const,
      parentMcpId: "mcp-ext",
      status: "ok" as const,
    };

    const gov = defaultGovernanceState();
    gov.policies.global.externalDiscoveryEnabled = false;
    expect(effectiveSkillState(extSkill, [], [], gov).enabled).toBe(false);
    expect(effectiveMcpState(extMcp, gov).enabled).toBe(false);
    expect(effectiveToolState(extTool, [extMcp], [], gov).enabled).toBe(false);

    gov.policies.global.externalDiscoveryEnabled = true;
    gov.policies.global.defaultMcpPolicy = "deny";
    expect(effectiveMcpState(extMcp, gov).enabled).toBe(false);

    gov.policies.global.defaultMcpPolicy = "allow";
    gov.policies.global.defaultToolPolicy = "deny";
    expect(effectiveToolState(extTool, [extMcp], [], gov).enabled).toBe(false);

    const conflictSnap = emptyCapabilitySnapshot();
    conflictSnap.conflicts = [
      {
        conflictKey: "shared",
        name: "shared",
        variants: [
          {
            skillId: "s1",
            source: "claude-code",
            sourceLabel: "Claude Code",
            version: "1.0.0",
            contentHash: "hash-new",
            filePath: "/a/SKILL.md",
            content: "new",
            readOnly: true,
          },
          {
            skillId: "s2",
            source: "codex",
            sourceLabel: "Codex",
            version: "1.0.0",
            contentHash: "hash-2",
            filePath: "/b/SKILL.md",
            content: "b",
            readOnly: true,
          },
        ],
      },
    ];
    conflictSnap.governance.resolutions = [
      {
        conflictKey: "shared",
        strategy: "canonical",
        canonicalSkillId: "s1",
        resolvedAt: 100,
        resolvedVariantHashes: { s1: "hash-old", s2: "hash-2" },
      },
    ];
    expect(unresolvedConflicts(conflictSnap).length).toBe(1);
  });

  test("stageLabel, stageTone, and summarizeCapabilities distinguish runtime stages", () => {
    expect(stageLabel("callable")).toBe("可执行");
    expect(stageLabel("registered")).toBe("已注册执行器");
    expect(stageTone("callable")).toBe("ok");
    expect(stageTone("parsed")).toBe("warn");

    const snap = emptyCapabilitySnapshot();
    snap.capabilityRevision = 7;
    snap.skills = [
      {
        id: "sk-1",
        name: "runbook",
        normalizedName: "runbook",
        description: "ops",
        source: "qioqio",
        sourceLabel: "QioQio",
        readOnly: false,
        version: "1.0.0",
        contentHash: "h1",
        filePath: "/tmp/skills/runbook/SKILL.md",
        canonicalPath: "/tmp/skills/runbook/SKILL.md",
        content: "body",
        truncated: false,
        updatedAt: 1,
        tags: [],
        stage: "callable",
        callable: true,
      },
    ];
    snap.tools = [
      {
        id: "tool-1",
        name: "qioqio.runtime.status",
        description: "status",
        origin: "native",
        source: "qioqio",
        sourceLabel: "QioQio",
        executionSource: "qioqio::ToolRuntime",
        runtimeStatus: "native_runtime",
        readOnly: false,
        schema: {},
        stage: "callable",
        hasHandler: true,
        callable: true,
      },
      {
        id: "tool-2",
        name: "unwired.tool",
        description: "metadata",
        origin: "plugin",
        source: "qioqio",
        sourceLabel: "Plugin",
        executionSource: "plugin",
        runtimeStatus: "declarative_plugin",
        readOnly: false,
        schema: {},
        stage: "parsed",
        hasHandler: false,
        callable: false,
      },
    ];
    snap.mcpServers = [
      {
        id: "mcp-1",
        name: "live-mcp",
        source: "qioqio",
        sourceLabel: "QioQio",
        readOnly: false,
        scope: "qioqio",
        configPath: "config",
        transport: "stdio",
        commandOrUrl: "npx",
        args: [],
        envKeys: [],
        connectionStatus: "connected",
        configEnabled: true,
        declaredTools: [],
        declaredResources: [],
        declaredPrompts: [],
        stage: "callable",
        authorized: true,
      },
    ];

    const summary = summarizeCapabilities(snap, []);
    expect(summary.callableSkills).toBe(1);
    expect(summary.callableTools).toBe(1);
    expect(summary.enabledTools).toBe(2);
    expect(summary.allowTools).toBe(0);
    expect(summary.askTools).toBe(1);
    expect(summary.connectedMcpServers).toBe(1);
    expect(summary.capabilityRevision).toBe(7);

    // Distinct Ask vs Allow semantics: Ask tools are not unconditionally enabled
    const askSnap = emptyCapabilitySnapshot();
    askSnap.governance.policies.global.defaultToolPolicy = "ask";
    askSnap.tools = [
      {
        id: "tool-op-1",
        name: "qioqio.runtime.status",
        description: "op status",
        origin: "native",
        source: "qioqio",
        sourceLabel: "QioQio",
        executionSource: "qioqio::ToolRuntime",
        runtimeStatus: "native_runtime",
        readOnly: false,
        schema: {},
        stage: "allowed",
        hasHandler: true,
        callable: true,
        effectivePolicy: "ask",
        requiresApproval: true,
      },
      {
        id: "tool-disc-1",
        name: "qioqio.skills.search",
        description: "discovery",
        origin: "native",
        source: "qioqio",
        sourceLabel: "QioQio",
        executionSource: "qioqio::ToolRuntime",
        runtimeStatus: "native_runtime",
        readOnly: false,
        schema: {},
        stage: "callable",
        hasHandler: true,
        callable: true,
        effectivePolicy: "allow",
        requiresApproval: false,
      },
    ];
    const askEff = effectiveToolState(askSnap.tools[0]!, [], [], askSnap.governance);
    expect(askEff.enabled).toBe(true);
    expect(askEff.policyMode).toBe("ask");
    expect(askEff.requiresApproval).toBe(true);
    expect(askEff.unconditionallyEnabled).toBe(false);

    const discEff = effectiveToolState(askSnap.tools[1]!, [], [], askSnap.governance);
    expect(discEff.policyMode).toBe("allow");
    expect(discEff.requiresApproval).toBe(false);
    expect(discEff.unconditionallyEnabled).toBe(true);

    const askSummary = summarizeCapabilities(askSnap, []);
    expect(askSummary.allowTools).toBe(1);
    expect(askSummary.askTools).toBe(1);
  });

  test("effectiveToolState supports 5 modes including auto and always_allow", () => {
    const gov = defaultGovernanceState();
    gov.policies.global.defaultToolPolicy = "auto";
    const readTool = {
      id: "tool-native-fs-read-file",
      name: "qioqio.fs.read_file",
      description: "read",
      origin: "native",
      source: "qioqio",
      sourceLabel: "QioQio Native",
      executionSource: "LocalFsTools",
      runtimeStatus: "runtime_builtin",
      readOnly: true,
      schema: {},
      hasHandler: true,
    };
    const shellTool = {
      ...readTool,
      id: "tool-native-shell-exec",
      name: "qioqio.shell.exec",
      readOnly: false,
    };
    const clipboardRead = {
      ...readTool,
      id: "tool-native-clipboard-read",
      name: "qioqio.clipboard.read",
      readOnly: true,
    };

    const effRead = effectiveToolState(readTool, [], [], gov);
    expect(effRead.policyMode).toBe("auto");
    expect(effRead.requiresApproval).toBe(false);

    const effShell = effectiveToolState(shellTool, [], [], gov);
    expect(effShell.policyMode).toBe("auto");
    expect(effShell.requiresApproval).toBe(true);

    const effClip = effectiveToolState(clipboardRead, [], [], gov);
    expect(effClip.policyMode).toBe("auto");
    expect(effClip.requiresApproval).toBe(true);

    gov.toolPolicies = { "tool-native-shell-exec": "always_allow" };
    const effAlways = effectiveToolState(shellTool, [], [], gov);
    expect(effAlways.policyMode).toBe("always_allow");
    expect(effAlways.requiresApproval).toBe(false);
  });
});
