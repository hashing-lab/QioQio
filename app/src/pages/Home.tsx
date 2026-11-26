import * as React from "react";
import { Activity, AlertTriangle, ArrowRight, Bot, ShieldAlert } from "lucide-react";
import type { UsageReport } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { requestFromCanonical } from "@/lib/api/adapters";
import { isPassthroughRequest } from "@/core/requestFilters";
import {
  isErrorRequestDismissed,
  isIncidentDismissed,
  isProviderAlertDismissed,
} from "@/core/dismissedNotices";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { useQio } from "@/store/useQio";
import { strategyTag } from "@/components/agents/strategyTag";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "@/components/requests/cells";
import { Drawer } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { DataTable, type DataTableColumn } from "@/components/ui/DataTable";
import { EmptyState, SectionCard, StatPill } from "@/components/ui/Primitives";
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";
import type { RequestLog } from "@/data/types";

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

  const failingProviders = React.useMemo(
    () =>
      s.providers.filter(
        (x) => x.health === "down" && !isProviderAlertDismissed(s.dismissedNotices, x),
      ),
    [s.providers, s.dismissedNotices],
  );
  const pendingApprovals = s.capabilityApprovals.pending.length;
  const capSummary = React.useMemo(
    () => summarizeCapabilities(s.capabilities, s.plugins),
    [s.capabilities, s.plugins],
  );
  const recentErrors = React.useMemo(
    () =>
      s.requests
        .filter((r) => r.status === "error" && !isErrorRequestDismissed(s.dismissedNotices, r.id))
        .slice(0, 3),
    [s.requests, s.dismissedNotices],
  );
  const recentIncidents = React.useMemo(
    () =>
      s.events
        .filter((e) => e.level === "error" && !isIncidentDismissed(s.dismissedNotices, e.id))
        .slice(0, 2),
    [s.events, s.dismissedNotices],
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

  const [serverRecentRequests, setServerRecentRequests] = React.useState<RequestLog[] | null>(
    null,
  );

  React.useEffect(() => {
    if (s.connection !== "open") {
      setServerRecentRequests(null);
      return;
    }
    const ac = new AbortController();
    api
      .requests({ limit: 8, excludePassthrough: true }, ac.signal)
      .then((res) => setServerRecentRequests(res.requests.map(requestFromCanonical)))
      .catch(() => undefined);
    return () => ac.abort();
  }, [s.connection, s.requestsVersion]);

  const recentRequests = React.useMemo(() => {
    const source = serverRecentRequests ?? s.requests;
    return source.filter((r) => !isPassthroughRequest(r)).slice(0, 8);
  }, [serverRecentRequests, s.requests]);
  const offline = s.connection !== "open";

  const recentColumns = React.useMemo<DataTableColumn<RequestLog>[]>(
    () => [
      {
        id: "ts",
        label: "时间",
        defaultWeight: 14,
        minPx: 58,
        headerClassName: "pl-3.5",
        cellClassName: "pl-3.5 font-mono text-[11px] text-fg-2 tabular",
        renderCell: (r) => clock(r.ts),
      },
      {
        id: "agent",
        label: "Agent",
        defaultWeight: 22,
        minPx: 76,
        renderCell: (r) => <AppCell r={r} />,
      },
      {
        id: "model",
        label: "模型",
        defaultWeight: 38,
        minPx: 110,
        renderCell: (r) => <ModelFlow r={r} />,
      },
      {
        id: "provider",
        label: "Provider",
        defaultVisible: false,
        defaultWeight: 18,
        minPx: 72,
        renderCell: (r) => <ProviderCell r={r} />,
      },
      {
        id: "status",
        label: "状态",
        defaultWeight: 13,
        minPx: 56,
        renderCell: (r) => <StatusCell r={r} />,
      },
      {
        id: "tokens",
        label: "Token",
        defaultVisible: false,
        defaultWeight: 18,
        minPx: 70,
        align: "right",
        cellClassName: "font-mono text-[11px] text-fg-2 tabular",
        renderCell: (r) =>
          r.action === "passthrough" || !r.hasUsage ? (
            <span className="text-fg-3">—</span>
          ) : (
            `${tokens(r.tokensIn)} / ${tokens(r.tokensOut)}`
          ),
      },
      {
        id: "latency",
        label: "耗时",
        defaultWeight: 13,
        minPx: 54,
        align: "right",
        headerClassName: "pr-3.5",
        cellClassName: "pr-3.5 font-mono text-[11px] text-fg-2 tabular",
        renderCell: (r) => (r.status === "streaming" ? "…" : ms(r.latency)),
      },
    ],
    [],
  );

  return (
    <div className="thin-scroll h-full overflow-y-auto px-4 py-3.5">
      <div className="mx-auto flex max-w-[1280px] flex-col gap-3.5">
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
                <div className="flex shrink-0 items-center gap-1.5">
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
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => s.dismissProviderAlerts(failingProviders)}
                  >
                    忽略
                  </Button>
                </div>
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
              <div
                key={errReq.id}
                className="flex items-center gap-2 px-4 py-1.5 text-[12px] hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
              >
                <button
                  type="button"
                  onClick={() => s.openRequest(errReq.id)}
                  className="flex min-w-0 flex-1 items-center gap-3 py-0.5 text-left"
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
                <Button
                  size="xs"
                  variant="ghost"
                  className="shrink-0"
                  onClick={() => s.dismissErrorRequests([errReq.id])}
                >
                  忽略
                </Button>
              </div>
            ))}
            {recentIncidents.map((inc) => (
              <div
                key={inc.id}
                className="flex items-center gap-2 px-4 py-1.5 text-[12px] hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
              >
                <button
                  type="button"
                  onClick={() => {
                    s.setNetworkTab("diagnostics");
                    s.setPage("diagnostics");
                  }}
                  className="flex min-w-0 flex-1 items-center gap-3 py-0.5 text-left"
                >
                  <AlertTriangle className="size-3.5 shrink-0 text-warn" />
                  <span className="w-[58px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                    {clock(inc.at)}
                  </span>
                  <span className="font-medium text-fg">{inc.title}</span>
                  {inc.detail && <span className="truncate text-fg-2">{inc.detail}</span>}
                </button>
                <Button
                  size="xs"
                  variant="ghost"
                  className="shrink-0"
                  onClick={() => s.dismissIncidents([inc.id])}
                >
                  忽略
                </Button>
              </div>
            ))}
          </div>
        )}

        <div className="grid grid-cols-4 gap-2.5">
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
            <div className="grid grid-cols-2 gap-1 p-1.5 lg:grid-cols-3">
              {featuredAgents.map((a) => {
                const tag = strategyTag(a, s.rules, s.models, s.settings, s.requests);
                return (
                  <button
                    key={a.id}
                    type="button"
                    title={tag.title}
                    onClick={() => s.selectAgent(a.id, true)}
                    className="flex items-center gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors hover:bg-hover"
                  >
                    <AgentIcon agent={a} size={22} />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-[12.5px] font-medium text-fg">{a.name}</span>
                        {a.kind !== "web" && a.running && (
                          <span
                            className="size-1.5 shrink-0 rounded-full bg-emerald-500"
                            title="运行中"
                            aria-label="运行中"
                          />
                        )}
                      </div>
                      <div
                        className={cn(
                          "truncate text-[11px] text-fg-3",
                          tag.tone === "info" && "text-accent-fg",
                          tag.tone === "warn" && "text-warn",
                        )}
                      >
                        {tag.text}
                      </div>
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
                title={offline ? "后台服务未连接" : "暂无非透传请求"}
              />
            </div>
          ) : (
            <DataTable
              tableId="home-recent-requests"
              columns={recentColumns}
              rows={recentRequests}
              rowKey={(r) => r.id}
              tableClassName="text-[11.5px]"
              headerRowClassName="h-7"
              onRowClick={(r) => s.openRequest(r.id)}
              rowClassName={(r) => cn("h-8", s.drawerReqId === r.id && "bg-accent-soft")}
            />
          )}
        </SectionCard>
      </div>

      <Drawer
        open={s.inspectorOpen}
        onOpenChange={s.setInspectorOpen}
        label="Agent 详情"
        width={350}
        modal={false}
      >
        <AgentInspector onClose={() => s.setInspectorOpen(false)} />
      </Drawer>
    </div>
  );
}
