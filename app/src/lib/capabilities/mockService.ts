import type { ExternalMcpServerConfig, PluginRecord } from "@/lib/api/schema";
import { defaultGovernanceState } from "./selectors";
import type {
  CapabilityGovernanceState,
  CapabilitySnapshot,
  DiscoveredMcpRecord,
} from "./types";

const MOCK_GOV_KEY = "qioqio-mock-capabilities-gov-v1";

function loadMockGovernance(): CapabilityGovernanceState {
  try {
    const raw = localStorage.getItem(MOCK_GOV_KEY);
    if (raw) {
      return JSON.parse(raw) as CapabilityGovernanceState;
    }
  } catch {
    /* ignore */
  }
  const base = defaultGovernanceState();
  base.activity = [
    {
      id: "mock-act-1",
      at: Date.now() - 120_000,
      kind: "discovery",
      title: "[Mock] 初始化演示能力快照",
      detail: "当前仅作为未接通后端扫描端点时的 Mock 边界回退展示",
      source: "mock",
      level: "info",
    },
  ];
  return base;
}

function saveMockGovernance(gov: CapabilityGovernanceState): void {
  try {
    localStorage.setItem(MOCK_GOV_KEY, JSON.stringify(gov));
  } catch {
    /* ignore */
  }
}

export function buildMockCapabilitySnapshot(
  plugins: PluginRecord[],
  ownMcp: ExternalMcpServerConfig[],
): CapabilitySnapshot {
  const now = Date.now();
  const governance = loadMockGovernance();
  const qioSkills = plugins
    .filter((p) => p.manifest.capabilities.includes("skill_pack"))
    .map((p) => ({
      id: `skill-qioqio-${p.manifest.pluginId}`,
      name: p.manifest.name,
      normalizedName: p.manifest.name.toLowerCase().replace(/[^a-z0-9]+/g, "-"),
      description: p.manifest.description,
      source: "qioqio",
      sourceLabel: "QioQio",
      readOnly: false,
      version: p.manifest.version,
      contentHash: "mock-qioqio-hash",
      filePath: `plugin://${p.manifest.pluginId}`,
      canonicalPath: `plugin://${p.manifest.pluginId}`,
      content: `# ${p.manifest.name}\n\n${p.manifest.description}`,
      truncated: false,
      updatedAt: now,
      tags: ["plugin-skill-pack"],
    }));

  const mcpServers: DiscoveredMcpRecord[] = [
    ...ownMcp.map((m) => ({
      id: m.id,
      name: m.name,
      source: "qioqio",
      sourceLabel: "QioQio",
      readOnly: false,
      scope: "qioqio",
      configPath: "<home>/config/external-mcp.json",
      transport: m.transport,
      commandOrUrl: m.commandOrUrl,
      args: m.args,
      envKeys: m.envKeys,
      connectionStatus: "config_only",
      configEnabled: m.enabled,
      declaredTools: [],
      declaredResources: [],
      declaredPrompts: [],
    })),
    {
      id: "mcp-mock-claude-context7",
      name: "context7 (Mock)",
      source: "claude-code",
      sourceLabel: "Claude Code",
      readOnly: true,
      scope: "global",
      configPath: "~/.claude.json (Mock)",
      transport: "streamable_http",
      commandOrUrl: "https://mcp.context7.com/mcp",
      args: [],
      envKeys: [],
      connectionStatus: "external_readonly",
      configEnabled: true,
      declaredTools: [
        {
          name: "resolve-library-id",
          description: "Mock tool schema metadata for library lookup",
          inputSchema: {
            type: "object",
            properties: { libraryName: { type: "string" } },
            required: ["libraryName"],
          },
        },
      ],
      declaredResources: [],
      declaredPrompts: [],
    },
  ];

  const claudeCodeReview = {
    id: "skill-mock-claude-code-review",
    name: "code-review",
    normalizedName: "code-review",
    description: "Structured code review workflow (Mock fallback)",
    source: "claude-code",
    sourceLabel: "Claude Code",
    readOnly: true,
    version: "1.0.0",
    contentHash: "hash-review-v1",
    filePath: "~/.claude/skills/code-review/SKILL.md",
    canonicalPath: "~/.agents/skills/code-review/SKILL.md",
    content: "---\nname: code-review\nversion: 1.0.0\n---\nReview PR changes carefully.",
    truncated: false,
    updatedAt: now - 3600_000,
    tags: ["mock"],
  };

  const piCodeReview = {
    ...claudeCodeReview,
    id: "skill-mock-pi-code-review",
    source: "pi",
    sourceLabel: "Pi",
    filePath: "~/.agents/skills/code-review/SKILL.md",
  };

  const claudeDeploy = {
    id: "skill-mock-claude-deploy",
    name: "deploy-helper",
    normalizedName: "deploy-helper",
    description: "Release checklist v1 (Mock)",
    source: "claude-code",
    sourceLabel: "Claude Code",
    readOnly: true,
    version: "1.0.0",
    contentHash: "hash-deploy-1",
    filePath: "~/.claude/skills/deploy-helper/SKILL.md",
    canonicalPath: "~/.claude/skills/deploy-helper/SKILL.md",
    content: "---\nname: deploy-helper\nversion: 1.0.0\n---\nRun tests\nTag release\n",
    truncated: false,
    updatedAt: now - 7200_000,
    tags: ["mock"],
  };

  const codexDeploy = {
    id: "skill-mock-codex-deploy",
    name: "deploy-helper",
    normalizedName: "deploy-helper",
    description: "Release checklist v2 (Mock)",
    source: "codex",
    sourceLabel: "Codex",
    readOnly: true,
    version: "2.0.0",
    contentHash: "hash-deploy-2",
    filePath: "~/.codex/skills/deploy-helper/SKILL.md",
    canonicalPath: "~/.codex/skills/deploy-helper/SKILL.md",
    content: "---\nname: deploy-helper\nversion: 2.0.0\n---\nRun tests\nRun clippy\nTag release\n",
    truncated: false,
    updatedAt: now - 1800_000,
    tags: ["mock"],
  };

  return {
    lastScannedAt: now,
    sources: [
      {
        id: "qioqio",
        label: "QioQio",
        detected: true,
        readOnly: false,
        skillScanStatus: qioSkills.length > 0 ? "ok" : "empty",
        mcpScanStatus: ownMcp.length > 0 ? "ok" : "empty",
        skillCount: qioSkills.length,
        mcpCount: ownMcp.length,
        pluginCount: plugins.length,
        lastScannedAt: now,
      },
      {
        id: "claude-code",
        label: "Claude Code",
        detected: true,
        readOnly: true,
        binaryPath: "/opt/homebrew/bin/claude (Mock)",
        configDir: "~/.claude",
        skillScanStatus: "ok",
        mcpScanStatus: "ok",
        skillCount: 2,
        mcpCount: 1,
        pluginCount: 0,
        lastScannedAt: now,
        notes: "Mock fallback entry (backend /api/capabilities/snapshot unavailable)",
      },
      {
        id: "pi",
        label: "Pi",
        detected: true,
        readOnly: true,
        binaryPath: "~/.bun/bin/pi (Mock)",
        configDir: "~/.pi",
        skillScanStatus: "ok",
        mcpScanStatus: "empty",
        skillCount: 1,
        mcpCount: 0,
        pluginCount: 0,
        lastScannedAt: now,
        notes: "Mock fallback entry (backend /api/capabilities/snapshot unavailable)",
      },
      {
        id: "codex",
        label: "Codex",
        detected: true,
        readOnly: true,
        binaryPath: "/opt/homebrew/bin/codex (Mock)",
        configDir: "~/.codex",
        skillScanStatus: "ok",
        mcpScanStatus: "empty",
        skillCount: 1,
        mcpCount: 0,
        pluginCount: 0,
        lastScannedAt: now,
        notes: "Mock fallback entry",
      },
    ],
    skills: [...qioSkills, claudeCodeReview, piCodeReview, claudeDeploy, codexDeploy],
    mcpServers,
    tools: [
      {
        id: "tool-native-policy-dry-run",
        name: "policy.dry_run",
        description: "QioQio 内置路由策略模拟工具",
        origin: "native",
        source: "qioqio",
        sourceLabel: "QioQio Native",
        executionSource: "qioqio-daemon::PolicyEvaluator",
        runtimeStatus: "gateway_builtin",
        readOnly: false,
        schema: { type: "object", properties: { host: { type: "string" } } },
      },
      {
        id: "tool-mcp-context7-resolve",
        name: "resolve-library-id",
        description: "Mock MCP Tool Metadata",
        origin: "external",
        source: "claude-code",
        sourceLabel: "Claude Code · context7 (Mock)",
        executionSource: "mcp::context7",
        runtimeStatus: "metadata_only",
        parentMcpId: "mcp-mock-claude-context7",
        readOnly: true,
        schema: {
          type: "object",
          properties: { libraryName: { type: "string" } },
          required: ["libraryName"],
        },
      },
    ],
    exactDuplicates: [
      {
        normalizedName: "code-review",
        contentHash: "hash-review-v1",
        canonicalSkillId: claudeCodeReview.id,
        skillIds: [claudeCodeReview.id, piCodeReview.id],
        sources: ["claude-code", "pi"],
        filePaths: [claudeCodeReview.filePath, piCodeReview.filePath],
      },
    ],
    conflicts: [
      {
        conflictKey: "deploy-helper",
        name: "deploy-helper",
        variants: [
          {
            skillId: claudeDeploy.id,
            source: claudeDeploy.source,
            sourceLabel: claudeDeploy.sourceLabel,
            version: claudeDeploy.version,
            contentHash: claudeDeploy.contentHash,
            filePath: claudeDeploy.filePath,
            content: claudeDeploy.content,
            readOnly: true,
          },
          {
            skillId: codexDeploy.id,
            source: codexDeploy.source,
            sourceLabel: codexDeploy.sourceLabel,
            version: codexDeploy.version,
            contentHash: codexDeploy.contentHash,
            filePath: codexDeploy.filePath,
            content: codexDeploy.content,
            readOnly: true,
          },
        ],
      },
    ],
    similarCandidates: [],
    governance,
  };
}

export function updateMockGovernance(
  next: CapabilityGovernanceState,
  event?: CapabilityGovernanceState["activity"][number],
): CapabilityGovernanceState {
  const updated: CapabilityGovernanceState = {
    ...next,
    activity: event ? [event, ...next.activity].slice(0, 200) : next.activity,
  };
  saveMockGovernance(updated);
  return updated;
}
