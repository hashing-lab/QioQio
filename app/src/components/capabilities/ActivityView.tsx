import * as React from "react";
import { Activity, RefreshCw, Square, Trash2, Wrench } from "lucide-react";
import { useQio } from "@/store/useQio";
import { clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function ActivityView() {
  const s = useQio();
  const events = s.capabilities.governance.activity;
  const activeExecs = s.toolExecutions.active;
  const recentExecs = s.toolExecutions.recent;
  const deltas = s.capabilities.deltas ?? [];
  const [kindFilter, setKindFilter] = React.useState("all");
  const [query, setQuery] = React.useState("");

  React.useEffect(() => {
    void s.refreshToolExecutions();
    void s.refreshCapabilityApprovals();
  }, []);

  const pendingApprovals = s.capabilityApprovals.pending;
  const recentApprovals = s.capabilityApprovals.recent;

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
        title={`Ask 待授权审批队列（待裁决 ${pendingApprovals.length} · 历史 ${recentApprovals.length}）`}
        subtitle="Ask 策略工具或 Skill 加载必须在此或悬浮通知确认后方可执行；未批准、超时、离线或禁用即安全拒绝"
        action={
          <Button size="xs" variant="ghost" onClick={() => void s.refreshCapabilityApprovals()}>
            <RefreshCw className="size-3" /> 刷新审批
          </Button>
        }
      >
        {pendingApprovals.length === 0 && recentApprovals.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">
            当前没有待确认或最近记录的 Ask 授权请求。
          </div>
        ) : (
          <div className="divide-y divide-line">
            {pendingApprovals.map((ap) => (
              <div
                key={ap.approvalId}
                className="flex flex-col gap-2 bg-warn/[0.06] px-4 py-3 text-[12px]"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <StatusIndicator tone="amber" label="等待授权" compact />
                    <Chip>{ap.capabilityKind}</Chip>
                    <span className="font-mono font-semibold text-fg">{ap.capabilityName}</span>
                    <Chip tone="info">{ap.source}</Chip>
                    {ap.agentId && <Chip>agent:{ap.agentId}</Chip>}
                    {ap.siteDomain && <Chip>site:{ap.siteDomain}</Chip>}
                  </div>
                  <span className="font-mono text-[10.5px] text-fg-3 tabular">
                    {ap.approvalId} · rev v{ap.revisionAtRequest}
                  </span>
                </div>
                <div className="text-[11.5px] text-fg-2">{ap.sideEffectsHint}</div>
                <pre className="thin-scroll max-h-24 overflow-auto rounded border border-line bg-black/[0.03] px-2.5 py-1.5 font-mono text-[10.5px] text-fg dark:bg-white/[0.03]">
                  {ap.argumentsSummary}
                </pre>
                <div className="flex flex-wrap items-center gap-2">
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
                    设为永久允许 (Allow)
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() => void s.decideCapabilityApproval(ap.approvalId, "deny_once")}
                  >
                    拒绝本次
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() => void s.decideCapabilityApproval(ap.approvalId, "deny_persist")}
                  >
                    设为永久拒绝 (Deny)
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => void s.cancelCapabilityApproval(ap.approvalId)}
                  >
                    取消请求
                  </Button>
                </div>
              </div>
            ))}
            {recentApprovals.slice(0, 10).map((ap) => (
              <div
                key={ap.approvalId}
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 text-[11.5px]"
              >
                <div className="flex flex-wrap items-center gap-1.5">
                  <StatusIndicator
                    tone={
                      ap.status.startsWith("approved")
                        ? "emerald"
                        : ap.status === "timed_out" || ap.status === "invalidated"
                          ? "amber"
                          : "red"
                    }
                    label={ap.status}
                    compact
                  />
                  <span className="font-mono font-medium text-fg">{ap.capabilityName}</span>
                  {ap.agentId && <Chip>agent:{ap.agentId}</Chip>}
                  {ap.siteDomain && <Chip>site:{ap.siteDomain}</Chip>}
                  {ap.decisionReason && <span className="text-fg-3">{ap.decisionReason}</span>}
                </div>
                <span className="font-mono text-[10.5px] text-fg-3 tabular">
                  {clock(ap.decidedAt ?? ap.createdAt)}
                </span>
              </div>
            ))}
          </div>
        )}
      </SectionCard>

      <SectionCard
        title={`实时 Tool 执行流水（进行中 ${activeExecs.length} · 最近 ${recentExecs.length}）`}
        subtitle="每次执行由 ToolRuntime 实际运行并实时校验权限，支持对运行中的调用发起取消"
        action={
          <Button size="xs" variant="ghost" onClick={() => void s.refreshToolExecutions()}>
            <RefreshCw className="size-3" /> 刷新
          </Button>
        }
      >
        {activeExecs.length === 0 && recentExecs.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">
            暂无实时 Tool 执行记录，可在「Tools」标签页或通过 Gateway / MCP 调用触发执行。
          </div>
        ) : (
          <div className="divide-y divide-line">
            {activeExecs.map((act) => (
              <div
                key={act.executionId}
                className="flex flex-wrap items-center justify-between gap-2 bg-accent/5 px-4 py-2.5 text-[12px]"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <StatusIndicator tone="blue" label="运行中" compact />
                  <Wrench className="size-3.5 text-accent" />
                  <span className="font-mono font-medium text-fg">{act.toolName}</span>
                  <Chip mono>{act.executionId}</Chip>
                  {act.parentMcpId && <Chip>{act.parentMcpId}</Chip>}
                </div>
                <Button
                  size="xs"
                  variant="ghost"
                  className="text-err"
                  onClick={() => void s.cancelToolExecution(act.executionId)}
                >
                  <Square className="size-3" /> 取消执行
                </Button>
              </div>
            ))}
            {recentExecs.slice(0, 20).map((rec) => {
              const stLabel = (() => {
                switch (rec.status) {
                  case "completed":
                    return "成功";
                  case "blocked":
                    return "权限阻断";
                  case "remote_outcome_unknown":
                    return "远端结果未知";
                  case "cancelled_confirmed":
                    return "已确认取消";
                  case "timed_out":
                    return "超时";
                  default:
                    return rec.ok ? "成功" : rec.cancelled ? "已取消" : rec.timedOut ? "超时" : "失败";
                }
              })();
              const stTone = rec.ok
                ? "emerald"
                : rec.status === "blocked" ||
                    rec.status === "remote_outcome_unknown" ||
                    rec.cancelled ||
                    rec.timedOut
                  ? "amber"
                  : "red";
              return (
                <div
                  key={rec.executionId}
                  className="flex flex-wrap items-start justify-between gap-2 px-4 py-2.5 text-[12px]"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <StatusIndicator tone={stTone} label={stLabel} compact />
                      <span className="font-mono font-medium text-fg">{rec.toolName}</span>
                      <Chip mono>{rec.durationMs} ms</Chip>
                      {rec.truncated && <Chip tone="warn">64KiB 截断</Chip>}
                      {rec.agentId && <Chip>agent:{rec.agentId}</Chip>}
                      {rec.siteDomain && <Chip>site:{rec.siteDomain}</Chip>}
                    </div>
                    {rec.error && <div className="mt-1 text-[11px] text-err">{rec.error}</div>}
                  </div>
                  <span className="shrink-0 font-mono text-[11px] text-fg-3 tabular">
                    {clock(rec.startedAt)}
                  </span>
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      {deltas.length > 0 && (
        <SectionCard
          title={`目录 Revision 增量日志（${deltas.length} · rev v${s.capabilities.capabilityRevision ?? 0}）`}
          subtitle="仅记录导致目录变化、授权变更或执行器状态变更的 Revision Delta"
        >
          <div className="divide-y divide-line">
            {deltas.slice(-15).reverse().map((d) => (
              <div
                key={`${d.revision}-${d.capabilityId}-${d.kind}`}
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 text-[11.5px]"
              >
                <div className="flex flex-wrap items-center gap-1.5">
                  <Chip mono>v{d.revision}</Chip>
                  <Chip tone="info">{d.kind}</Chip>
                  <Chip>{d.capabilityType}</Chip>
                  <span className="font-medium text-fg">{d.name}</span>
                  {d.detail && <span className="text-fg-3">{d.detail}</span>}
                </div>
                <span className="shrink-0 font-mono text-[10.5px] text-fg-3 tabular">
                  {clock(d.at)}
                </span>
              </div>
            ))}
          </div>
        </SectionCard>
      )}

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
