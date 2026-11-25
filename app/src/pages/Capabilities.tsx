import * as React from "react";
import { ArrowLeft, MoreHorizontal, RefreshCw } from "lucide-react";
import type { CapabilityTab } from "@/core/hashRouting";
import { useQio } from "@/store/useQio";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { SegmentedControl } from "@/components/ui/Primitives";
import { SkillsView } from "@/components/capabilities/SkillsView";
import { ToolsView } from "@/components/capabilities/ToolsView";
import { McpServersView } from "@/components/capabilities/McpServersView";
import { AgentSourcesView } from "@/components/capabilities/AgentSourcesView";
import { ConflictsView } from "@/components/capabilities/ConflictsView";
import { PoliciesView } from "@/components/capabilities/PoliciesView";
import { PluginsExtensionsView } from "@/components/capabilities/PluginsExtensionsView";
import { ActivityView } from "@/components/capabilities/ActivityView";

const SECONDARY_TITLES: Partial<Record<CapabilityTab, string>> = {
  sources: "来源管理",
  conflicts: "去重与冲突",
  policies: "使用策略",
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
  const pendingCount = s.capabilityApprovals.pending.length;
  const isSecondary = tab === "sources" || tab === "conflicts" || tab === "policies";

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1280px] flex-col gap-4 pb-8">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <SegmentedControl<CapabilityTab>
              ariaLabel="能力中心视图"
              value={isSecondary ? "skills" : tab}
              onChange={setTab}
              options={[
                { value: "skills", label: "Skills" },
                { value: "tools", label: "Tools" },
                { value: "mcp", label: "MCP" },
                { value: "plugins", label: "插件" },
                {
                  value: "activity",
                  label: "活动",
                  ...(pendingCount > 0 ? { count: pendingCount } : {}),
                },
              ]}
            />
            {isSecondary && (
              <div className="flex items-center gap-1.5 pl-1 text-[12.5px]">
                <Button size="xs" variant="ghost" onClick={() => setTab("skills")}>
                  <ArrowLeft className="size-3" /> 返回
                </Button>
                <span className="font-semibold text-fg">{SECONDARY_TITLES[tab]}</span>
              </div>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {summary.unresolvedConflictsCount > 0 && (
              <Button
                size="sm"
                variant={tab === "conflicts" ? "primary" : "default"}
                onClick={() => setTab("conflicts")}
              >
                <Chip tone="warn">{summary.unresolvedConflictsCount}</Chip>
                <span>冲突处理</span>
              </Button>
            )}
            <Button
              size="sm"
              variant={tab === "sources" ? "tinted" : "default"}
              onClick={() => setTab("sources")}
            >
              来源
            </Button>
            <Button
              size="sm"
              variant={tab === "policies" ? "tinted" : "default"}
              onClick={() => setTab("policies")}
            >
              使用策略
            </Button>
            <DropdownMenu
              align="end"
              entries={[
                {
                  type: "item",
                  label: "去重与冲突",
                  onSelect: () => setTab("conflicts"),
                },
                {
                  type: "item",
                  label: "来源管理",
                  onSelect: () => setTab("sources"),
                },
                {
                  type: "item",
                  label: "使用策略",
                  onSelect: () => setTab("policies"),
                },
              ]}
              trigger={
                <Button size="sm" icon aria-label="更多能力管理入口">
                  <MoreHorizontal className="size-3.5" />
                </Button>
              }
            />
            <Button
              size="sm"
              variant="primary"
              disabled={s.capabilitiesScanning}
              onClick={() => void s.scanCapabilities()}
            >
              <RefreshCw className={cn("size-3", s.capabilitiesScanning && "animate-spin")} />{" "}
              {s.capabilitiesScanning ? "扫描中…" : "重新扫描"}
            </Button>
          </div>
        </div>

        {pendingCount > 0 && tab !== "activity" && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-warn/35 bg-warn-soft/75 px-4 py-2 text-[12.5px]">
            <span className="font-medium text-fg">
              有 {pendingCount} 项能力调用等待审批
            </span>
            <Button size="xs" variant="tinted" onClick={() => setTab("activity")}>
              前往审批
            </Button>
          </div>
        )}

        <div key={tab} className="qio-anim-view">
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
