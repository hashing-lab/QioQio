import * as React from "react";
import { Activity, AlertTriangle, ArrowRight, Bot, ShieldAlert } from "lucide-react";
import type { UsageReport } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { useQio } from "@/store/useQio";
import { strategyTag } from "@/components/agents/strategyTag";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { AppCell, ModelFlow, StatusCell } from "@/components/requests/cells";
import { Drawer } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { EmptyState, SectionCard, StatPill } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";

export function Home() {
  const s = useQio();
  const [todayUsage, setTodayUsage] = React.useState<UsageReport | null>(null);

  const startOfDay = React.useMemo(() => {
    const d = new Date(s.now);
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  }, [s.now]);

  React.useEffect(() => {
    if (s.connection !== "open") return;
    const ac = new AbortController();
    api
      .usage({ from: startOfDay, to: Date.now(), groupBy: "provider" }, ac.signal)
      .then((res) => setTodayUsage(res))
      .catch(() => undefined);
    return () => ac.abort();
  }, [s.connection, s.requestsVersion, startOfDay]);

  const todayRequests = React.useMemo(
    () => s.requests.filter((r) => r.ts >= startOfDay && r.status !== "tunnel"),
    [s.requests, startOfDay],
  );
  const serverTodayReqs = todayUsage
    ? todayUsage.buckets.reduce((acc, b) => acc + b.requests, 0)
    : todayRequests.length;
  const serverTodayErrs = todayUsage
    ? todayUsage.buckets.reduce((acc, b) => acc + b.errors, 0)
    : todayRequests.filter((r) => r.status === "error").length;
  const serverTodayTokens = todayUsage
    ? todayUsage.buckets.reduce((acc, b) => acc + b.tokensIn + b.tokensOut, 0)
    : todayRequests.reduce((acc, r) => acc + r.tokensIn + r.tokensOut, 0);
  const serverHasCost = todayUsage?.buckets.some((b) => b.costEstimate != null) ?? false;
  const serverCostSum =
    todayUsage?.buckets.reduce((acc, b) => acc + (b.costEstimate ?? 0), 0) ?? 0;

  const successRate =
    serverTodayReqs > 0
      ? `${Math.round(((serverTodayReqs - serverTodayErrs) / serverTodayReqs) * 100)}%`
      : "—";

  const failingProviders = s.providers.filter((x) => x.health === "down");
  const pendingApprovals = s.capabilityApprovals.pending.length;
  const capSummary = React.useMemo(
    () => summarizeCapabilities(s.capabilities, s.plugins),
    [s.capabilities, s.plugins],
  );
  const recentErrors = React.useMemo(
    () => s.requests.filter((r) => r.status === "error").slice(0, 3),
    [s.requests],
  );
  const recentIncidents = React.useMemo(
    () => s.events.filter((e) => e.level === "error").slice(0, 2),
    [s.events],
  );
  const hasActionItems =
    failingProviders.length > 0 ||
    pendingApprovals > 0 ||
    capSummary.unresolvedConflictsCount > 0 ||
    recentErrors.length > 0 ||
    recentIncidents.length > 0;

  const featuredAgents = React.useMemo(
    () =>
      [...s.agents]
        .filter((a) => !a.hiddenFromDock)
        .sort((a, b) => Number(b.running) - Number(a.running) || (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0))
        .slice(0, 6),
    [s.agents],
  );

  const recentRequests = React.useMemo(() => s.requests.slice(0, 8), [s.requests]);
  const offline = s.connection !== "open";

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1280px] flex-col gap-5">
        {hasActionItems && (
          <div className="divide-y divide-line overflow-hidden rounded-xl border border-warn/30 bg-warn-soft/70 text-[12.5px]">
            {pendingApprovals > 0 && (
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5">
                <div className="flex items-center gap-2 font-medium text-fg">
                  <ShieldAlert className="size-4 shrink-0 text-warn" />
                  <span>有 {pendingApprovals} 项能力调用等待审批</span>
                </div>
                <Button
                  size="xs"
                  variant="tinted"
                  onClick={() => {
                    s.setCapabilitiesTab("activity");
                    s.setPage("capabilities");
                  }}
                >
                  前往审批 <ArrowRight className="size-3" />
                </Button>
              </div>
            )}
            {failingProviders.length > 0 && (
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5">
                <div className="flex items-center gap-2 text-fg">
                  <AlertTriangle className="size-4 shrink-0 text-err" />
                  <span>
                    <b>{failingProviders.map((x) => x.name).join("、")}</b> 连接异常
                  </span>
                </div>
                <Button
                  size="xs"
                  onClick={() => {
                    s.setFocusProvider(failingProviders[0]?.id ?? null);
                    s.setProvidersTab("providers");
                    s.setPage("providers");
                  }}
                >
                  排查供应商 <ArrowRight className="size-3" />
                </Button>
              </div>
            )}
            {capSummary.unresolvedConflictsCount > 0 && (
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5">
                <div className="flex items-center gap-2 text-fg">
                  <AlertTriangle className="size-4 shrink-0 text-warn" />
                  <span>有 {capSummary.unresolvedConflictsCount} 个能力版本冲突待处理</span>
                </div>
                <Button
                  size="xs"
                  onClick={() => {
                    s.setCapabilitiesTab("conflicts");
                    s.setPage("capabilities");
                  }}
                >
                  处理冲突 <ArrowRight className="size-3" />
                </Button>
              </div>
            )}
            {recentErrors.map((errReq) => (
              <button
                key={errReq.id}
                type="button"
                onClick={() => s.openRequest(errReq.id)}
                className="flex w-full items-center gap-3 px-4 py-2 text-left text-[12px] hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
              >
                <AlertTriangle className="size-3.5 shrink-0 text-err" />
                <span className="w-[58px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                  {clock(errReq.ts)}
                </span>
                <span className="min-w-0 flex-1 truncate text-fg">
                  {errReq.provider} · {errReq.actualModel ?? errReq.originalModel ?? errReq.endpoint}
                </span>
                <span className="max-w-[40%] truncate text-[11.5px] text-fg-2">
                  {errReq.error ?? `HTTP ${errReq.code ?? "错误"}`}
                </span>
              </button>
            ))}
            {recentIncidents.map((inc) => (
              <button
                key={inc.id}
                type="button"
                onClick={() => {
                  s.setNetworkTab("diagnostics");
                  s.setPage("diagnostics");
                }}
                className="flex w-full items-center gap-3 px-4 py-2 text-left text-[12px] hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
              >
                <AlertTriangle className="size-3.5 shrink-0 text-warn" />
                <span className="w-[58px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                  {clock(inc.at)}
                </span>
                <span className="font-medium text-fg">{inc.title}</span>
                {inc.detail && <span className="truncate text-fg-2">{inc.detail}</span>}
              </button>
            ))}
          </div>
        )}

        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
          <StatPill
            label="今日请求"
            value={String(serverTodayReqs)}
            tone={serverTodayErrs > 0 ? "warn" : "neutral"}
          />
          <StatPill
            label="今日 Token"
            value={serverTodayTokens > 0 ? tokens(serverTodayTokens) : "0"}
          />
          <StatPill
            label="今日费用"
            value={serverHasCost ? `$${serverCostSum.toFixed(4).replace(/\.?0+$/, "")}` : "未知"}
          />
          <StatPill
            label="成功率"
            value={successRate}
            tone={serverTodayErrs > 0 ? "warn" : "neutral"}
          />
        </div>

        <SectionCard
          title="活跃 Agent"
          action={
            <Button size="xs" variant="ghost" onClick={() => s.setPage("agents")}>
              全部 Agents <ArrowRight className="size-3" />
            </Button>
          }
        >
          {featuredAgents.length === 0 ? (
            <div className="p-4">
              <EmptyState
                compact
                icon={<Bot className="size-4" />}
                title={offline ? "后台服务未连接" : "暂无 Agent"}
                action={
                  <Button size="sm" onClick={() => s.setPage("agents")}>
                    前往 Agents
                  </Button>
                }
              />
            </div>
          ) : (
            <div className="grid divide-y divide-line sm:grid-cols-2 sm:divide-y-0 lg:grid-cols-3">
              {featuredAgents.map((a) => {
                const tag = strategyTag(a, s.rules, s.models, s.settings);
                return (
                  <button
                    key={a.id}
                    type="button"
                    onClick={() => s.selectAgent(a.id, true)}
                    className="flex items-center gap-3 border-b border-line px-4 py-2.5 text-left transition-colors last:border-b-0 hover:bg-hover sm:border-r sm:nth-[3n]:border-r-0"
                  >
                    <AgentIcon agent={a} size={24} />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="truncate text-[13px] font-medium text-fg">{a.name}</span>
                        <StatusIndicator
                          tone={a.running ? "emerald" : "zinc"}
                          label={a.running ? "运行中" : "空闲"}
                          compact
                        />
                      </div>
                      <div className="truncate text-[11.5px] text-fg-3">{tag.text}</div>
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </SectionCard>

        <SectionCard
          title="最近请求"
          action={
            <Button size="xs" variant="ghost" onClick={() => s.setPage("traffic")}>
              查看全部 <ArrowRight className="size-3" />
            </Button>
          }
        >
          {recentRequests.length === 0 ? (
            <div className="p-4">
              <EmptyState
                compact
                icon={<Activity className="size-4" />}
                title={offline ? "后台服务未连接" : "暂无请求"}
              />
            </div>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full min-w-[640px] table-fixed border-collapse text-[12px]">
                <thead>
                  <tr className="h-7.5 border-b border-line text-left text-[11px] text-fg-3">
                    <th className="w-[74px] px-4 font-medium">时间</th>
                    <th className="w-[150px] px-3 font-medium">Agent</th>
                    <th className="px-3 font-medium">模型</th>
                    <th className="w-[84px] px-3 font-medium">状态</th>
                    <th className="w-[92px] px-4 text-right font-medium">耗时</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-line">
                  {recentRequests.map((r) => (
                    <tr
                      key={r.id}
                      onClick={() => s.openRequest(r.id)}
                      className={cn(
                        "h-9 cursor-default hover:bg-hover",
                        s.drawerReqId === r.id && "bg-accent-soft",
                      )}
                    >
                      <td className="px-4 font-mono text-[11px] text-fg-2 whitespace-nowrap tabular">{clock(r.ts)}</td>
                      <td className="overflow-hidden px-3 whitespace-nowrap">
                        <AppCell r={r} />
                      </td>
                      <td className="overflow-hidden px-3 whitespace-nowrap">
                        <ModelFlow r={r} />
                      </td>
                      <td className="px-3 whitespace-nowrap">
                        <StatusCell r={r} />
                      </td>
                      <td className="px-4 text-right font-mono text-[11px] text-fg-2 whitespace-nowrap tabular">
                        {r.status === "streaming" ? "…" : ms(r.latency)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </SectionCard>
      </div>

      <Drawer
        open={s.inspectorOpen}
        onOpenChange={s.setInspectorOpen}
        label="Agent 详情"
        width={380}
        modal={false}
      >
        <AgentInspector onClose={() => s.setInspectorOpen(false)} />
      </Drawer>
    </div>
  );
}
