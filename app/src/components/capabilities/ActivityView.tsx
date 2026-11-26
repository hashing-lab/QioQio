import * as React from "react";
import { Activity, ChevronDown, ChevronRight, RefreshCw, Square, Trash2, Wrench } from "lucide-react";
import { useQio } from "@/store/useQio";
import { clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

type UnifiedActivityItem = {
  id: string;
  at: number;
  category: "approval" | "tool_call" | "discovery" | "conflict" | "policy" | "mcp_status" | "toggle" | "error";
  object: string;
  event: string;
  statusLabel: string;
  statusTone: "emerald" | "amber" | "red" | "blue" | "zinc";
  detail?: string;
  techMeta?: string;
};

function approvalStatusLabel(st: string): { label: string; tone: UnifiedActivityItem["statusTone"] } {
  switch (st) {
    case "approved_once":
      return { label: "已允许一次", tone: "emerald" };
    case "approved_session":
      return { label: "已在本对话内允许", tone: "emerald" };
    case "approved_persist":
    case "approved_persisted":
      return { label: "已设为始终允许", tone: "emerald" };
    case "denied_once":
      return { label: "已拒绝", tone: "red" };
    case "denied_persist":
    case "denied_persisted":
      return { label: "已设为始终拒绝", tone: "red" };
    case "timed_out":
      return { label: "已超时", tone: "amber" };
    case "invalidated":
      return { label: "已失效", tone: "amber" };
    case "cancelled":
      return { label: "已取消", tone: "zinc" };
    default:
      return { label: st, tone: "zinc" };
  }
}

export function ActivityView() {
  const s = useQio();
  const events = s.capabilities.governance.activity;
  const activeExecs = s.toolExecutions.active;
  const recentExecs = s.toolExecutions.recent;
  const deltas = s.capabilities.deltas ?? [];
  const pendingApprovals = s.capabilityApprovals.pending;
  const recentApprovals = s.capabilityApprovals.recent;

  const [kindFilter, setKindFilter] = React.useState("all");
  const [query, setQuery] = React.useState("");
  const [expandedId, setExpandedId] = React.useState<string | null>(null);
  const [deltasOpen, setDeltasOpen] = React.useState(false);
  const [nowMs, setNowMs] = React.useState(() => Date.now());

  React.useEffect(() => {
    void s.refreshToolExecutions();
    void s.refreshCapabilityApprovals();
  }, []);

  React.useEffect(() => {
    if (pendingApprovals.length === 0) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [pendingApprovals.length]);

  const unified = React.useMemo(() => {
    const items: UnifiedActivityItem[] = [];

    for (const ap of recentApprovals) {
      const meta = approvalStatusLabel(ap.status);
      items.push({
        id: `ap-${ap.approvalId}`,
        at: ap.decidedAt ?? ap.createdAt,
        category: "approval",
        object: ap.capabilityName,
        event: "权限审批",
        statusLabel: meta.label,
        statusTone: meta.tone,
        detail: [ap.agentId, ap.siteDomain, ap.decisionReason].filter(Boolean).join(" · ") || undefined,
        techMeta: `Approval ID: ${ap.approvalId} · Revision: v${ap.revisionAtRequest}`,
      });
    }

    for (const rec of recentExecs) {
      const statusLabel =
        rec.status === "completed"
          ? "成功"
          : rec.status === "blocked"
            ? "被阻止"
            : rec.status === "remote_outcome_unknown"
              ? "结果未知"
              : rec.status === "cancelled_confirmed" || rec.cancelled
                ? "已取消"
                : rec.status === "timed_out" || rec.timedOut
                  ? "超时"
                  : rec.ok
                    ? "成功"
                    : "失败";
      const statusTone: UnifiedActivityItem["statusTone"] = rec.ok
        ? "emerald"
        : rec.status === "blocked" ||
            rec.status === "remote_outcome_unknown" ||
            rec.cancelled ||
            rec.timedOut
          ? "amber"
          : "red";
      items.push({
        id: `exec-${rec.executionId}`,
        at: rec.startedAt,
        category: "tool_call",
        object: rec.toolName,
        event: `Tool 执行 (${rec.durationMs} ms)`,
        statusLabel,
        statusTone,
        detail: rec.error || [rec.agentId, rec.siteDomain].filter(Boolean).join(" · ") || undefined,
        techMeta: `Execution ID: ${rec.executionId}${rec.truncated ? " · 输出已截断" : ""}`,
      });
    }

    for (const ev of events) {
      const category: UnifiedActivityItem["category"] =
        ev.kind === "discovery" || ev.kind === "update" || ev.kind === "dedup"
          ? "discovery"
          : ev.kind === "conflict"
            ? "conflict"
            : ev.kind === "policy"
              ? "policy"
              : ev.kind === "mcp" || ev.kind === "mcp_status"
                ? "mcp_status"
                : ev.kind === "toggle"
                  ? "toggle"
                  : ev.kind === "tool_call"
                    ? "tool_call"
                    : "error";
      const statusTone: UnifiedActivityItem["statusTone"] =
        ev.level === "ok"
          ? "emerald"
          : ev.level === "warn"
            ? "amber"
            : ev.level === "error"
              ? "red"
              : "zinc";
      const statusLabel =
        ev.level === "ok"
          ? "完成"
          : ev.level === "warn"
            ? "注意"
            : ev.level === "error"
              ? "异常"
              : "记录";
      items.push({
        id: `ev-${ev.id}`,
        at: ev.at,
        category,
        object: ev.source || "能力中心",
        event: ev.title,
        statusLabel,
        statusTone,
        detail: ev.detail,
        techMeta: `事件类型：${ev.kind}`,
      });
    }

    const q = query.trim().toLowerCase();
    return items
      .sort((a, b) => b.at - a.at)
      .filter((item) => {
        if (kindFilter !== "all" && item.category !== kindFilter) return false;
        if (!q) return true;
        return `${item.object} ${item.event} ${item.detail ?? ""} ${item.statusLabel}`
          .toLowerCase()
          .includes(q);
      });
  }, [recentApprovals, recentExecs, events, kindFilter, query]);

  return (
    <div className="flex flex-col gap-3">
      {pendingApprovals.length > 0 && (
        <SectionCard title={`待审批（${pendingApprovals.length}）`}>
          <div className="divide-y divide-line">
            {pendingApprovals.map((ap) => {
              const isWorkspaceGrant = ap.capabilityKind === "workspace_root";
              const remainingSec = ap.expiresAt
                ? Math.max(0, Math.ceil((ap.expiresAt - nowMs) / 1000))
                : null;
              return (
                <div
                  key={ap.approvalId}
                  className="flex flex-col gap-2 bg-warn-soft/50 px-4 py-3 text-[12px]"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <StatusIndicator
                        tone="amber"
                        label={isWorkspaceGrant ? "目录授权" : "待审批"}
                        compact
                      />
                      <span className="font-mono font-semibold text-fg">{ap.capabilityName}</span>
                      <span className="text-[11.5px] text-fg-3">
                        {ap.source}
                        {ap.agentId ? ` · ${ap.agentId}` : ""}
                        {ap.siteDomain ? ` · ${ap.siteDomain}` : ""}
                      </span>
                    </div>
                    {remainingSec !== null && (
                      <span className="font-mono text-[11px] text-fg-3 tabular">
                        剩余 {remainingSec}s
                      </span>
                    )}
                  </div>
                  {ap.sideEffectsHint && (
                    <div className="text-[11.5px] text-fg-2">{ap.sideEffectsHint}</div>
                  )}
                  {ap.argumentsSummary && (
                    <pre className="thin-scroll max-h-48 overflow-auto whitespace-pre-wrap rounded border border-line bg-raised px-2.5 py-1.5 font-mono text-[11px] text-fg">
                      {ap.argumentsSummary}
                    </pre>
                  )}
                  <div className="flex flex-wrap items-center gap-2">
                    {isWorkspaceGrant ? (
                      <>
                        <Button
                          size="xs"
                          variant="primary"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_persist")}
                        >
                          允许并加入白名单
                        </Button>
                        <Button
                          size="xs"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_session")}
                        >
                          本对话允许
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_once")}
                        >
                          仅本次允许
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          className="text-err"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "deny_once")}
                        >
                          拒绝
                        </Button>
                      </>
                    ) : (
                      <>
                        <Button
                          size="xs"
                          variant="primary"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_once")}
                        >
                          允许本次
                        </Button>
                        <Button
                          size="xs"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_session")}
                        >
                          本对话允许
                        </Button>
                        <Button
                          size="xs"
                          onClick={() => void s.decideCapabilityApproval(ap.approvalId, "allow_persist")}
                        >
                          始终允许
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
                          始终拒绝
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => void s.cancelCapabilityApproval(ap.approvalId)}
                        >
                          取消
                        </Button>
                      </>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </SectionCard>
      )}

      {activeExecs.length > 0 && (
        <SectionCard title={`正在执行（${activeExecs.length}）`}>
          <div className="divide-y divide-line">
            {activeExecs.map((act) => (
              <div
                key={act.executionId}
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-[12px]"
              >
                <div className="flex items-center gap-2">
                  <StatusIndicator tone="blue" label="运行中" compact />
                  <Wrench className="size-3.5 text-accent" />
                  <span className="font-mono font-medium text-fg">{act.toolName}</span>
                  {act.parentMcpId && (
                    <span className="text-[11px] text-fg-3">{act.parentMcpId}</span>
                  )}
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
          </div>
        </SectionCard>
      )}

      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索活动记录"
          className="w-[220px]"
        />
        <Select
          ariaLabel="按类别筛选活动"
          value={kindFilter}
          onChange={setKindFilter}
          options={[
            { value: "all", label: "全部活动" },
            { value: "approval", label: "权限审批" },
            { value: "tool_call", label: "Tool 执行" },
            { value: "discovery", label: "扫描与同步" },
            { value: "mcp_status", label: "MCP 连接" },
            { value: "conflict", label: "冲突处理" },
            { value: "policy", label: "策略变更" },
            { value: "toggle", label: "启停变更" },
            { value: "error", label: "异常" },
          ]}
          className="w-[130px]"
        />
        <div className="ml-auto flex items-center gap-1.5">
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              void s.refreshToolExecutions();
              void s.refreshCapabilityApprovals();
            }}
          >
            <RefreshCw className="size-3" /> 刷新
          </Button>
          {events.length > 0 && (
            <Button
              size="sm"
              variant="ghost"
              className="text-err"
              onClick={() => {
                if (window.confirm("确认清空活动记录？")) {
                  void s.clearCapabilityActivity();
                }
              }}
            >
              <Trash2 className="size-3" /> 清空
            </Button>
          )}
        </div>
      </div>

      <SectionCard>
        {unified.length === 0 ? (
          <div className="p-4">
            <EmptyState
              compact
              icon={<Activity className="size-4" />}
              title="暂无活动记录"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {unified.map((item) => {
              const isOpen = expandedId === item.id;
              return (
                <div key={item.id} className="px-4 py-2.5 text-[12px]">
                  <button
                    type="button"
                    onClick={() => setExpandedId(isOpen ? null : item.id)}
                    className="flex w-full items-center gap-3 text-left"
                  >
                    <span className="w-[62px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                      {clock(item.at)}
                    </span>
                    <span className="w-[140px] shrink-0 truncate font-medium text-fg">
                      {item.object}
                    </span>
                    <span className="min-w-0 flex-1 truncate text-fg-2">{item.event}</span>
                    <StatusIndicator tone={item.statusTone} label={item.statusLabel} compact />
                    {(item.detail || item.techMeta) && (
                      isOpen ? (
                        <ChevronDown className="size-3.5 shrink-0 text-fg-3" />
                      ) : (
                        <ChevronRight className="size-3.5 shrink-0 text-fg-3" />
                      )
                    )}
                  </button>
                  {isOpen && (item.detail || item.techMeta) && (
                    <div className="mt-1.5 space-y-1 pl-[74px] text-[11.5px] text-fg-3">
                      {item.detail && <div className="text-fg-2">{item.detail}</div>}
                      {item.techMeta && <div className="font-mono text-[10.5px]">{item.techMeta}</div>}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      {deltas.length > 0 && (
        <DisclosureSection
          title="目录变更记录"
          badge={<Chip>{deltas.length}</Chip>}
          open={deltasOpen}
          onToggle={() => setDeltasOpen((v) => !v)}
        >
          <div className="divide-y divide-line">
            {deltas.slice(-15).reverse().map((d) => (
              <div
                key={`${d.revision}-${d.capabilityId}-${d.kind}`}
                className="flex flex-wrap items-center justify-between gap-2 py-2 text-[11.5px]"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-mono text-fg-3">v{d.revision}</span>
                  <span className="font-medium text-fg">{d.name}</span>
                  <span className="text-fg-3">
                    {d.capabilityType} · {d.kind}
                  </span>
                  {d.detail && <span className="text-fg-3">{d.detail}</span>}
                </div>
                <span className="font-mono text-[10.5px] text-fg-3 tabular">{clock(d.at)}</span>
              </div>
            ))}
          </div>
        </DisclosureSection>
      )}
    </div>
  );
}
