import * as React from "react";
import { RefreshCw } from "lucide-react";
import type { CapabilityTab } from "@/core/hashRouting";
import { useQio } from "@/store/useQio";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/controls";
import { SegmentedControl } from "@/components/ui/Primitives";
import { OverviewView } from "@/components/capabilities/OverviewView";
import { SkillsView } from "@/components/capabilities/SkillsView";
import { ToolsView } from "@/components/capabilities/ToolsView";
import { McpServersView } from "@/components/capabilities/McpServersView";
import { AgentSourcesView } from "@/components/capabilities/AgentSourcesView";
import { ConflictsView } from "@/components/capabilities/ConflictsView";
import { PoliciesView } from "@/components/capabilities/PoliciesView";
import { PluginsExtensionsView } from "@/components/capabilities/PluginsExtensionsView";
import { ActivityView } from "@/components/capabilities/ActivityView";

const TAB_HINT: Record<CapabilityTab, string> = {
  overview: "Capability Center 全景概览：跨 Agent 能力统计、来源状态与治理守则",
  skills: "统一查看 QioQio / Claude Code / Pi / Codex Skills（外部目录严格只读）",
  tools: "Native / Plugin / MCP / 外部工具清单、参数 JSON Schema 与级联禁用状态",
  mcp: "QioQio 自有 MCP 配置 CRUD + 外部 Agent MCP 只读发现与 Tool 级控制",
  sources: "Claude Code / Pi / Codex / QioQio 扫描健康状态与一键重新扫描",
  conflicts: "SHA-256 完全重复归并、同名变体 Diff 对比与规范版本裁决历史",
  policies: "全局 / 网站 / Agent Client / MCP Server / MCP Tool 五层使用策略（无 Session 人工干预）",
  plugins: "Deny-by-Default 声明式插件宿主、配置编辑、回滚与网关扩展总览",
  activity: "能力发现、去重、冲突处理、策略与状态变更审计流水",
};

export function Capabilities() {
  const s = useQio();
  const tab = s.capabilitiesTab;
  const setTab = s.setCapabilitiesTab;
  const snap = s.capabilities;

  const summary = React.useMemo(
    () => summarizeCapabilities(snap, s.plugins),
    [snap, s.plugins],
  );

  const sourceChip = (() => {
    switch (s.capabilitiesSource) {
      case "daemon":
        return (
          <Chip tone="ok">
            Daemon 实时扫描
            {snap.lastScannedAt ? ` · ${clock(snap.lastScannedAt)}` : ""}
          </Chip>
        );
      case "mock_fallback":
        return (
          <Chip tone="warn">
            Mock 回退模式（Daemon 未开放 /api/capabilities）— 仅前端隔离预览
          </Chip>
        );
      case "demo":
        return <Chip tone="info">Demo 模式</Chip>;
      default:
        return <Chip tone="neutral">未连接 Daemon</Chip>;
    }
  })();

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1320px] flex-col gap-4 pb-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-2">
            {sourceChip}
            <Chip mono>rev v{summary.capabilityRevision}</Chip>
            <span className="hidden text-[11.5px] text-fg-3 lg:inline">{TAB_HINT[tab]}</span>
          </div>
          <Button
            size="sm"
            variant="primary"
            disabled={s.capabilitiesScanning}
            onClick={() => void s.scanCapabilities()}
          >
            <RefreshCw className={cn("size-3", s.capabilitiesScanning && "animate-spin")} />{" "}
            {s.capabilitiesScanning ? "扫描中…" : "重新扫描本机能力"}
          </Button>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2">
          <SegmentedControl<CapabilityTab>
            ariaLabel="能力中心视图"
            value={tab}
            onChange={setTab}
            options={[
              { value: "overview", label: "概览" },
              { value: "skills", label: "Skills", count: summary.totalSkills },
              { value: "tools", label: "Tools", count: summary.totalTools },
              { value: "mcp", label: "MCP Servers", count: summary.totalMcpServers },
              { value: "sources", label: "Agent 来源", count: summary.detectedExternalSources },
              {
                value: "conflicts",
                label: "去重与冲突",
                count: summary.unresolvedConflictsCount || summary.totalConflictsCount,
              },
              { value: "policies", label: "使用策略" },
              { value: "plugins", label: "插件与扩展", count: summary.totalPlugins },
              {
                value: "activity",
                label: "活动与审批",
                count:
                  s.capabilityApprovals.pending.length > 0
                    ? s.capabilityApprovals.pending.length
                    : snap.governance.activity.length,
              },
            ]}
          />
          {summary.unresolvedConflictsCount > 0 && tab !== "conflicts" && (
            <button type="button" onClick={() => setTab("conflicts")}>
              <Chip tone="warn">{summary.unresolvedConflictsCount} 冲突待处理 →</Chip>
            </button>
          )}
        </div>

        {s.capabilityApprovals.pending.length > 0 && (
          <div className="space-y-2 rounded-xl border border-warn/40 bg-warn/[0.08] p-3.5 text-[12px]">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="font-semibold text-fg">
                待用户确认的 Ask 能力调用（{s.capabilityApprovals.pending.length}）
              </div>
              {tab !== "activity" && (
                <button
                  type="button"
                  onClick={() => setTab("activity")}
                  className="text-[11px] text-accent hover:underline"
                >
                  查看完整审批与执行队列 →
                </button>
              )}
            </div>
            <div className="space-y-2">
              {s.capabilityApprovals.pending.slice(0, 3).map((ap) => (
                <div
                  key={ap.approvalId}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line bg-surface px-3 py-2"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Chip tone="warn">{ap.capabilityKind}</Chip>
                      <span className="font-mono font-semibold text-fg">{ap.capabilityName}</span>
                      <Chip>{ap.source}</Chip>
                      {ap.agentId && <Chip>agent:{ap.agentId}</Chip>}
                      {ap.siteDomain && <Chip>site:{ap.siteDomain}</Chip>}
                    </div>
                    <div className="mt-1 truncate text-[11px] text-fg-2">
                      {ap.sideEffectsHint} · 参数：{ap.argumentsSummary}
                    </div>
                  </div>
                  <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                    <Button
                      size="xs"
                      variant="primary"
                      onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_once")}
                    >
                      允许本次
                    </Button>
                    <Button
                      size="xs"
                      onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_persist")}
                    >
                      总是允许
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() => void s.decideCapabilityApproval(ap.approvalId, "deny_once")}
                    >
                      拒绝
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() => void s.decideCapabilityApproval(ap.approvalId, "deny_persist")}
                    >
                      永久拒绝
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => void s.cancelCapabilityApproval(ap.approvalId)}
                    >
                      取消
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        <div key={tab} className="qio-anim-view">
          {tab === "overview" && <OverviewView />}
          {tab === "skills" && <SkillsView />}
          {tab === "tools" && <ToolsView />}
          {tab === "mcp" && <McpServersView />}
          {tab === "sources" && <AgentSourcesView />}
          {tab === "conflicts" && <ConflictsView />}
          {tab === "policies" && <PoliciesView />}
          {tab === "plugins" && <PluginsExtensionsView />}
          {tab === "activity" && <ActivityView />}
        </div>
      </div>
    </div>
  );
}
