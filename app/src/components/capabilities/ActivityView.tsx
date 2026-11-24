import * as React from "react";
import { Activity, Trash2 } from "lucide-react";
import { useQio } from "@/store/useQio";
import { clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function ActivityView() {
  const s = useQio();
  const events = s.capabilities.governance.activity;
  const [kindFilter, setKindFilter] = React.useState("all");
  const [query, setQuery] = React.useState("");

  const filtered = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return events.filter((ev) => {
      if (kindFilter !== "all" && ev.kind !== kindFilter) return false;
      if (!q) return true;
      return `${ev.title} ${ev.detail ?? ""} ${ev.source ?? ""} ${ev.kind}`
        .toLowerCase()
        .includes(q);
    });
  }, [events, kindFilter, query]);

  const toneFor = (lvl: string) =>
    lvl === "ok" ? "emerald" : lvl === "warn" ? "amber" : lvl === "error" ? "red" : "zinc";

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索活动标题、来源或详情…"
          className="w-[240px]"
        />
        <Select
          ariaLabel="按事件类型筛选"
          value={kindFilter}
          onChange={setKindFilter}
          options={[
            { value: "all", label: `全部类型 · ${events.length}` },
            { value: "discovery", label: "能力发现 (discovery)" },
            { value: "toggle", label: "启停切换 (toggle)" },
            { value: "mcp_status", label: "MCP 状态 (mcp_status)" },
            { value: "dedup", label: "去重归并 (dedup)" },
            { value: "conflict", label: "冲突处理 (conflict)" },
            { value: "policy", label: "策略变更 (policy)" },
            { value: "update", label: "更新 (update)" },
            { value: "tool_call", label: "工具记录 (tool_call)" },
            { value: "error", label: "错误 (error)" },
          ]}
          className="w-[185px]"
        />
        <Button
          size="sm"
          variant="ghost"
          className="ml-auto text-err"
          disabled={events.length === 0}
          onClick={() => {
            if (window.confirm("确认清空 Capability 活动历史记录？")) {
              void s.clearCapabilityActivity();
            }
          }}
        >
          <Trash2 className="size-3" /> 清空活动记录
        </Button>
      </div>

      <SectionCard
        title="能力治理活动流水"
        subtitle="持久化记录扫描、去重、冲突裁决、MCP 开关及策略修改事件（最多保留 200 条）"
      >
        {filtered.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Activity className="size-5" />}
              title="暂无活动记录"
              description="执行扫描、切换开关、解决冲突或修改策略后，事件会实时记录在这里。"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {filtered.map((ev) => (
              <div
                key={ev.id}
                className="flex flex-wrap items-start justify-between gap-2 px-4 py-2.5 text-[12px]"
              >
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <StatusIndicator tone={toneFor(ev.level)} label={ev.level} compact />
                    <span className="font-medium text-fg">{ev.title}</span>
                    <Chip>{ev.kind}</Chip>
                    {ev.source && <Chip>{ev.source}</Chip>}
                  </div>
                  {ev.detail && <div className="mt-1 text-[11.5px] text-fg-3">{ev.detail}</div>}
                </div>
                <span className="shrink-0 font-mono text-[11px] text-fg-3 tabular">
                  {clock(ev.at)}
                </span>
              </div>
            ))}
          </div>
        )}
      </SectionCard>
    </div>
  );
}
