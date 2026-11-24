import * as React from "react";
import { Code2, Lock, Wrench, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { effectiveToolState } from "@/lib/capabilities/selectors";
import type { DiscoveredToolRecord } from "@/lib/capabilities/types";
import { Button } from "@/components/ui/button";
import { Chip, Select, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function ToolsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [originFilter, setOriginFilter] = React.useState<
    "all" | "native" | "plugin" | "mcp" | "external"
  >("all");
  const [statusFilter, setStatusFilter] = React.useState<"all" | "enabled" | "disabled">("all");
  const [inspectTool, setInspectTool] = React.useState<DiscoveredToolRecord | null>(null);

  const enriched = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return snap.tools
      .map((tool) => ({
        tool,
        eff: effectiveToolState(tool, snap.mcpServers, s.plugins, snap.governance),
      }))
      .filter(({ tool, eff }) => {
        if (originFilter !== "all" && tool.origin !== originFilter) return false;
        if (statusFilter === "enabled" && !eff.enabled) return false;
        if (statusFilter === "disabled" && eff.enabled) return false;
        if (!q) return true;
        return `${tool.name} ${tool.description} ${tool.executionSource} ${tool.sourceLabel}`
          .toLowerCase()
          .includes(q);
      });
  }, [snap, s.plugins, query, originFilter, statusFilter]);

  const runtimeLabel = (st: string) => {
    switch (st) {
      case "gateway_builtin":
        return "Gateway 内置";
      case "declarative_plugin":
        return "声明式插件";
      default:
        return "仅元数据声明";
    }
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索工具名称、执行来源或描述…"
          className="w-[240px]"
        />
        <Select
          ariaLabel="按工具来源类型筛选"
          value={originFilter}
          onChange={(v) => setOriginFilter(v as typeof originFilter)}
          options={[
            { value: "all", label: `全部类型 · ${snap.tools.length}` },
            { value: "native", label: "Native 工具" },
            { value: "plugin", label: "Plugin 工具" },
            { value: "mcp", label: "自有 MCP Tools" },
            { value: "external", label: "外部发现 Tools" },
          ]}
          className="w-[165px]"
        />
        <Select
          ariaLabel="按启用状态筛选"
          value={statusFilter}
          onChange={(v) => setStatusFilter(v as typeof statusFilter)}
          options={[
            { value: "all", label: "全部状态" },
            { value: "enabled", label: "生效中" },
            { value: "disabled", label: "已禁用 / 受上级禁用" },
          ]}
          className="w-[165px]"
        />
        <span className="ml-auto text-[11.5px] text-fg-3 tabular">
          默认 Tool 策略：{snap.governance.policies.global.defaultToolPolicy}
        </span>
      </div>

      <SectionCard
        title="Tools 治理清单与 Schema 检查"
        subtitle="包含 Native、Plugin、MCP 与外部发现的工具元数据；禁用所属 MCP Server / Plugin / 全局策略将级联同步禁用工具"
      >
        {enriched.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Wrench className="size-5" />}
              title="没有符合条件的 Tool"
              description="当 MCP Server 配置声明了 Tools 或插件贡献了扩展能力时，会在此集中列出。"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {enriched.map(({ tool, eff }) => (
              <div
                key={tool.id}
                className="flex flex-wrap items-start justify-between gap-3 px-4 py-3 text-[12px]"
              >
                <div className="min-w-[260px] flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="font-mono text-[13px] font-semibold text-fg">{tool.name}</span>
                    <Chip>{tool.origin}</Chip>
                    <Chip tone="info">{tool.sourceLabel}</Chip>
                    <Chip>{runtimeLabel(tool.runtimeStatus)}</Chip>
                    {tool.readOnly && (
                      <Chip>
                        <Lock className="mr-1 inline size-2.5" /> 外部只读
                      </Chip>
                    )}
                  </div>
                  <p className="mt-1 text-[11.5px] text-fg-2">
                    {tool.description || "未声明描述"}
                  </p>
                  <div className="mt-1 flex flex-wrap items-center gap-2 font-mono text-[10.5px] text-fg-3">
                    <span>执行来源：{tool.executionSource}</span>
                    {eff.reason && (
                      <span className="font-sans text-warn">· 原因：{eff.reason}</span>
                    )}
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-2.5">
                  <StatusIndicator
                    tone={eff.enabled ? "emerald" : "zinc"}
                    label={eff.enabled ? "已启用" : "已禁用"}
                    compact
                  />
                  <Button size="xs" onClick={() => setInspectTool(tool)}>
                    <Code2 className="size-3" /> 参数 Schema
                  </Button>
                  <Switch
                    size="sm"
                    checked={eff.enabled}
                    onChange={(v) => {
                      if (tool.parentMcpId) {
                        void s.toggleMcpToolEnabled(tool.id, v);
                      } else {
                        void s.toggleToolEnabled(tool.id, v);
                      }
                    }}
                    label={`启用工具 ${tool.name}`}
                  />
                </div>
              </div>
            ))}
          </div>
        )}
      </SectionCard>

      <Drawer
        open={Boolean(inspectTool)}
        onOpenChange={(v) => !v && setInspectTool(null)}
        label="Tool Schema 详情"
        width={520}
      >
        {inspectTool && (
          <div className="flex h-full flex-col">
            <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
              <div className="min-w-0 flex-1">
                <DialogTitle className="truncate font-mono text-[15px] font-semibold">
                  {inspectTool.name}
                </DialogTitle>
                <div className="mt-0.5 text-[11px] text-fg-3">
                  {inspectTool.sourceLabel} · {inspectTool.executionSource}
                </div>
              </div>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12px]">
              <p className="mb-3 text-fg-2">{inspectTool.description || "无描述"}</p>
              <div className="mb-1.5 text-[11px] font-semibold text-fg-3">参数 JSON Schema</div>
              <pre className="thin-scroll overflow-x-auto rounded-lg border border-line bg-black/[0.025] p-3 font-mono text-[11.5px] leading-relaxed text-fg dark:bg-white/[0.03]">
                {JSON.stringify(inspectTool.schema ?? {}, null, 2)}
              </pre>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  );
}
