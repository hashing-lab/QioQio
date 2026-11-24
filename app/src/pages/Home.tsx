import * as React from "react";
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Blocks,
  Bot,
  Pause,
  Play,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
} from "lucide-react";
import type { RequestLog } from "@/data/types";
import type { UsageReport } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { formatCostHonest } from "@/core/requestMonitor";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { useQio } from "@/store/useQio";
import {
  gatewayStatus,
  networkStatus,
  proxyStatus,
  trafficOf,
} from "@/store/selectors";
import { refreshAll, refreshDiscovery, refreshLaunch } from "@/store/serverSync";
import { strategyTag } from "@/components/agents/strategyTag";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "@/components/requests/cells";
import { Drawer } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { EmptyState, SearchInput, SectionCard, StatPill } from "@/components/ui/Primitives";
import { StatusIndicator, healthStateMeta } from "@/components/ui/StatusIndicator";
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";

export function Home() {
  const s = useQio();
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const rt = s.runtime;

  const [query, setQuery] = React.useState("");
  const [statusFilter, setStatusFilter] = React.useState<"all" | RequestLog["status"]>("all");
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
      .catch(() => {
        /* fallback to live request slice */
      });
    return () => ac.abort();
  }, [s.connection, s.requestsVersion, startOfDay]);

  const todayRequests = React.useMemo(
    () => s.requests.filter((r) => r.ts >= startOfDay && r.status !== "tunnel"),
    [s.requests, startOfDay],
  );
  const completedToday = React.useMemo(
    () => todayRequests.filter((r) => r.status === "ok" || r.status === "error"),
    [todayRequests],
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
  const avgLatency =
    completedToday.length > 0
      ? ms(Math.round(completedToday.reduce((acc, r) => acc + r.latency, 0) / completedToday.length))
      : "—";
  const activeAgents = s.agents.filter((a) => a.running).length;
  const streamingCount = s.requests.filter((r) => r.status === "streaming").length;
  const failingProviders = s.providers.filter((x) => x.health === "down");
  const recentErrors = React.useMemo(
    () => s.requests.filter((r) => r.status === "error").slice(0, 6),
    [s.requests],
  );
  const recentIncidents = React.useMemo(
    () => s.events.filter((e) => e.kind === "incident").slice(0, 4),
    [s.events],
  );

  const recentFiltered = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return s.requests
      .filter((r) => {
        if (statusFilter !== "all" && r.status !== statusFilter) return false;
        if (!q) return true;
        return (
          r.app.toLowerCase().includes(q) ||
          r.endpoint.toLowerCase().includes(q) ||
          r.path.toLowerCase().includes(q) ||
          (r.originalModel ?? "").toLowerCase().includes(q) ||
          (r.actualModel ?? "").toLowerCase().includes(q) ||
          r.provider.toLowerCase().includes(q)
        );
      })
      .slice(0, 12);
  }, [s.requests, query, statusFilter]);

  const featuredAgents = React.useMemo(() => {
    return [...s.agents]
      .filter((a) => !a.hiddenFromDock)
      .sort((a, b) => Number(b.running) - Number(a.running) || (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0))
      .slice(0, 6);
  }, [s.agents]);

  const offline = s.connection !== "open";
  const capSummary = React.useMemo(
    () => summarizeCapabilities(s.capabilities, s.plugins),
    [s.capabilities, s.plugins],
  );
  const externalSources = React.useMemo(
    () => s.capabilities.sources.filter((src) => src.id !== "qioqio"),
    [s.capabilities.sources],
  );

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1360px] flex-col gap-5">
        {/* 状态条：真实接管状态 + 上游链路 + 快捷操作 */}
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-line bg-raised px-4 py-3">
          <div className="flex flex-wrap items-center gap-4">
            <StatusIndicator
              tone={g.tone === "ok" ? "emerald" : g.tone === "err" ? "red" : g.tone === "info" ? "blue" : "zinc"}
              label={`Gateway ${g.label}`}
            />
            <span className="h-3.5 w-px bg-line" />
            <StatusIndicator
              tone={p.tone === "ok" ? "emerald" : p.tone === "warn" ? "amber" : "zinc"}
              label={`系统代理: ${p.label}`}
            />
            <span className="h-3.5 w-px bg-line" />
            <StatusIndicator
              tone={n.tone === "ok" ? "emerald" : n.tone === "warn" ? "amber" : n.tone === "err" ? "red" : "zinc"}
              label={
                rt?.upstream.state === "disabled"
                  ? "上游: 直连（未启用上游代理）"
                  : `上游: ${rt?.upstream.url ?? (s.settings.ports.upstream || "auto")}`
              }
            />
          </div>
          <div className="flex flex-wrap items-center gap-2">
            {offline ? (
              <Button size="sm" onClick={() => void refreshAll()}>
                <RefreshCw className="size-3" /> 重新连接
              </Button>
            ) : (
              <>
                {(s.proxy.status === "active" || s.proxy.status === "conflict") && (
                  <Button size="sm" onClick={() => s.restoreProxy()}>
                    <RotateCcw className="size-3" /> 恢复原始代理
                  </Button>
                )}
                <Button size="sm" onClick={() => s.setPage("diagnostics")}>
                  <ShieldCheck className="size-3" /> 网络与接入
                </Button>
              </>
            )}
          </div>
        </div>

        {/* 今日真实摘要（严禁使用硬编码基线伪造数值） */}
        <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
          <StatPill
            label="活跃 Agent"
            value={s.agents.length > 0 ? `${activeAgents} / ${s.agents.length}` : "0"}
            hint={
              s.apiCapabilities.discovery === "not_implemented"
                ? "Agent 发现接口尚未接线 (501)"
                : `${s.unknown.filter((u) => !u.ignored).length} 个待确认未知应用`
            }
            tone={activeAgents > 0 ? "ok" : "neutral"}
          />
          <StatPill
            label="今日模型请求"
            value={String(serverTodayReqs)}
            hint={
              streamingCount > 0
                ? `${streamingCount} 条流式进行中`
                : `${serverTodayErrs} 条失败 · 仅统计可观测请求`
            }
            tone={serverTodayErrs > 0 ? "warn" : "neutral"}
          />
          <StatPill
            label="成功率 / 平均延迟"
            value={`${successRate} · ${avgLatency}`}
            hint={serverTodayReqs > 0 ? `基于今日 ${serverTodayReqs} 条请求聚合` : "今日暂无已完成请求"}
            tone={serverTodayErrs > 0 ? "warn" : "neutral"}
          />
          <StatPill
            label="今日 Token / 费用"
            value={`${serverTodayTokens > 0 ? tokens(serverTodayTokens) : "0"} · ${serverHasCost ? formatCostHonest(serverCostSum) : "Unknown"}`}
            hint={
              todayUsage?.coverage
                ? `实测 ${todayUsage.coverage.observedUsageRequests} 条 · 缺单价 Unknown ${todayUsage.coverage.unpricedRequests} 条`
                : "费用估算：Unknown（未配置模型价格表）"
            }
          />
        </div>

        {failingProviders.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warn/30 bg-warn-soft px-4 py-3 text-[12.5px]">
            <div className="flex items-start gap-2.5">
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warn" />
              <div>
                <div className="font-medium text-fg">
                  {failingProviders.length} 个 Provider 健康异常
                </div>
                <div className="mt-0.5 text-[11.5px] text-fg-2">
                  {failingProviders.map((x) => x.name).join("、")} 当前处于不可达状态，请求可能超时或触发自动故障转移。
                </div>
              </div>
            </div>
            <Button
              size="sm"
              onClick={() => {
                s.setFocusProvider(failingProviders[0]?.id ?? null);
                s.setProvidersTab("providers");
                s.setPage("providers");
              }}
            >
              测试连接与排查 <ArrowRight className="size-3" />
            </Button>
          </div>
        )}

        {/* 能力中心联动摘要：实时共享 CapabilityStore 与本机 Agent 来源状态 */}
        <SectionCard
          title="能力中心与本机发现"
          subtitle={
            s.capabilitiesSource === "daemon"
              ? `来自 Daemon 实时扫描 · 仅只读读取外部 Agent 配置`
              : s.capabilitiesSource === "demo"
                ? "当前处于 Demo 演示模式"
                : "连接 Daemon 后自动扫描 Claude Code / Pi / Codex 等本机能力"
          }
          action={
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="xs"
                disabled={offline || s.capabilitiesScanning}
                onClick={() => void s.scanCapabilities()}
              >
                <RefreshCw className={cn("size-3", s.capabilitiesScanning && "animate-spin")} />{" "}
                重新扫描
              </Button>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  s.setCapabilitiesTab("overview");
                  s.setPage("capabilities");
                }}
              >
                打开能力中心 <ArrowRight className="size-3" />
              </Button>
            </div>
          }
        >
          <div className="flex flex-wrap items-center justify-between gap-4 px-4 py-3 text-[12px]">
            <div className="flex flex-wrap items-center gap-2">
              <Blocks className="size-4 text-fg-3" />
              <span className="text-fg-2">外部来源：</span>
              {externalSources.length === 0 ? (
                <span className="text-fg-3">等待扫描…</span>
              ) : (
                externalSources.map((src) => (
                  <button
                    key={src.id}
                    type="button"
                    onClick={() => {
                      s.setFocusCapabilityAgent(src.id);
                      s.setCapabilitiesTab("sources");
                      s.setPage("capabilities");
                    }}
                    className="rounded-md transition-opacity hover:opacity-80"
                  >
                    <Chip tone={src.detected ? "ok" : "neutral"}>
                      {src.label}
                      {src.detected ? ` · ${src.skillCount}S/${src.mcpCount}M` : " · 未检测到"}
                    </Chip>
                  </button>
                ))
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2 tabular">
              <button
                type="button"
                onClick={() => {
                  s.setCapabilitiesTab("skills");
                  s.setPage("capabilities");
                }}
                className="rounded-md px-1.5 py-0.5 text-fg-2 hover:bg-hover hover:text-fg"
              >
                Skills <b>{capSummary.enabledSkills}</b>/{capSummary.totalSkills}
              </button>
              <span className="text-fg-3">·</span>
              <button
                type="button"
                onClick={() => {
                  s.setCapabilitiesTab("tools");
                  s.setPage("capabilities");
                }}
                className="rounded-md px-1.5 py-0.5 text-fg-2 hover:bg-hover hover:text-fg"
              >
                Tools <b>{capSummary.enabledTools}</b>/{capSummary.totalTools}
              </button>
              <span className="text-fg-3">·</span>
              <button
                type="button"
                onClick={() => {
                  s.setCapabilitiesTab("mcp");
                  s.setPage("capabilities");
                }}
                className="rounded-md px-1.5 py-0.5 text-fg-2 hover:bg-hover hover:text-fg"
              >
                MCP <b>{capSummary.enabledMcpServers}</b>/{capSummary.totalMcpServers}
              </button>
              <span className="text-fg-3">·</span>
              <button
                type="button"
                onClick={() => {
                  s.setCapabilitiesTab("plugins");
                  s.setPage("capabilities");
                }}
                className="rounded-md px-1.5 py-0.5 text-fg-2 hover:bg-hover hover:text-fg"
              >
                插件 <b>{capSummary.enabledPlugins}</b>/{capSummary.totalPlugins}
              </button>
              {capSummary.unresolvedConflictsCount > 0 && (
                <button
                  type="button"
                  onClick={() => {
                    s.setCapabilitiesTab("conflicts");
                    s.setPage("capabilities");
                  }}
                >
                  <Chip tone="warn">{capSummary.unresolvedConflictsCount} 个未处理冲突 →</Chip>
                </button>
              )}
            </div>
          </div>
        </SectionCard>

        {/* 中部双栏：活跃 Agent 与 系统网络/Provider 健康 */}
        <div className="grid gap-4 lg:grid-cols-2">
          <SectionCard
            title="活跃 Agent"
            subtitle="按运行状态与最近使用排序"
            action={
              <div className="flex items-center gap-1.5">
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={offline}
                  onClick={() => void Promise.all([refreshDiscovery(), refreshLaunch()])}
                >
                  <RefreshCw className="size-3" /> 刷新
                </Button>
                <Button size="xs" variant="ghost" onClick={() => s.setPage("agents")}>
                  全部 Agents <ArrowRight className="size-3" />
                </Button>
              </div>
            }
          >
            {featuredAgents.length === 0 ? (
              <div className="p-4">
                <EmptyState
                  icon={<Bot className="size-5" />}
                  title={
                    offline
                      ? "后台服务未连接"
                      : s.apiCapabilities.discovery === "not_implemented"
                        ? "Agent 自动发现接口暂不可用 (501)"
                        : "暂无已注册 Agent"
                  }
                  description={
                    offline
                      ? "连接 qioqio-daemon 后将显示本机已识别与运行中的 Agent。"
                      : "可通过命令行 wrapper 或系统代理发起 AI 请求以自动发现。"
                  }
                  action={
                    <Button size="sm" onClick={() => s.setPage("agents")}>
                      前往 Agents 页面
                    </Button>
                  }
                />
              </div>
            ) : (
              <div className="divide-y divide-line">
                {featuredAgents.map((a) => {
                  const tag = strategyTag(a, s.rules, s.models, s.settings);
                  const stat = trafficOf(a.id, s.requests, s.now);
                  return (
                    <button
                      key={a.id}
                      type="button"
                      onClick={() => s.selectAgent(a.id, true)}
                      className="flex w-full items-center gap-3 px-4 py-2.5 text-left transition-colors hover:bg-hover"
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
                        <div className="truncate font-mono text-[11px] text-fg-3">
                          {stat.lastHour > 0 ? `1h 内 ${stat.lastHour} 次请求` : a.path}
                        </div>
                      </div>
                      <Chip tone={tag.tone === "plain" ? "neutral" : tag.tone}>{tag.text}</Chip>
                    </button>
                  );
                })}
              </div>
            )}
          </SectionCard>

          <SectionCard
            title="网络组件与 Provider 健康"
            subtitle="实时映射 RuntimeStatus 与已配置 Provider"
            action={
              <Button size="xs" variant="ghost" onClick={() => s.setPage("diagnostics")}>
                网络诊断 <ArrowRight className="size-3" />
              </Button>
            }
          >
            <div className="divide-y divide-line">
              {[
                {
                  name: "Gateway & MITM",
                  addr: `127.0.0.1:${s.settings.ports.gateway} / :${s.settings.ports.mitm}`,
                  meta: healthStateMeta(rt?.gateway.state),
                },
                {
                  name: "HTTP Proxy Frontend",
                  addr: `127.0.0.1:${rt?.frontend.port ?? s.settings.ports.frontend}`,
                  meta: healthStateMeta(rt?.frontend.state),
                },
                {
                  name: "System Proxy 接管",
                  addr: rt?.systemProxy.services.join(" · ") || "未接管系统网络服务",
                  meta: healthStateMeta(rt?.systemProxy.state),
                },
                {
                  name: "上游链路 & Internet",
                  addr: rt?.upstream.url ? `${rt.upstream.url}` : "直连 / auto",
                  meta: healthStateMeta(rt?.internet.state ?? rt?.upstream.state),
                },
              ].map((item) => (
                <div key={item.name} className="flex items-center justify-between gap-3 px-4 py-2.5">
                  <div className="min-w-0">
                    <div className="text-[12.5px] font-medium text-fg">{item.name}</div>
                    <div className="truncate font-mono text-[11px] text-fg-3">{item.addr}</div>
                  </div>
                  <StatusIndicator tone={item.meta.tone} label={item.meta.label} compact />
                </div>
              ))}
              <div className="flex flex-col gap-1.5 px-4 py-2.5">
                <div className="flex items-center justify-between gap-3">
                  <div className="text-[12.5px] font-medium text-fg">
                    Provider 健康状态（{s.providers.length}）
                  </div>
                  <Button size="xs" variant="ghost" onClick={() => s.setPage("providers")}>
                    管理 <ArrowRight className="size-3" />
                  </Button>
                </div>
                {s.providers.length === 0 ? (
                  <div className="text-[11px] text-fg-3">暂无 Provider</div>
                ) : (
                  <div className="flex flex-wrap gap-1.5">
                    {s.providers.slice(0, 8).map((prov) => (
                      <button
                        key={prov.id}
                        type="button"
                        onClick={() => {
                          s.setFocusProvider(prov.id);
                          s.setProvidersTab("providers");
                          s.setPage("providers");
                        }}
                        className="rounded-md transition-opacity hover:opacity-80"
                      >
                        <Chip
                          tone={
                            prov.health === "down"
                              ? "err"
                              : prov.health === "degraded"
                                ? "warn"
                                : prov.health === "ok"
                                  ? "ok"
                                  : "neutral"
                          }
                        >
                          {prov.name}
                        </Chip>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </div>
          </SectionCard>
        </div>

        {/* 最近错误（可点击直达详情 Drawer；无错误保持单行简洁） */}
        <SectionCard
          title="最近错误与告警"
          subtitle="汇总最近失败请求与网络/Agent 异常事件（仅展示真实失败，无装饰性图表）"
          action={
            recentErrors.length > 0 ? (
              <Button
                size="xs"
                variant="ghost"
                onClick={() => useQio.setState({ page: "traffic", trafficTab: "requests" })}
              >
                查看全部 <ArrowRight className="size-3" />
              </Button>
            ) : undefined
          }
        >
          {recentErrors.length === 0 && recentIncidents.length === 0 ? (
            <div className="px-4 py-3 text-[12px] text-fg-3">
              近期无失败请求或系统异常告警。
            </div>
          ) : (
            <div className="divide-y divide-line text-[12px]">
              {recentErrors.map((errReq) => (
                <button
                  key={errReq.id}
                  type="button"
                  onClick={() => s.openRequest(errReq.id)}
                  className="flex w-full items-center gap-3 px-4 py-2 text-left hover:bg-hover"
                >
                  <AlertTriangle className="size-3.5 shrink-0 text-err" />
                  <span className="w-[62px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                    {clock(errReq.ts)}
                  </span>
                  <span className="min-w-0 flex-1 truncate font-mono text-[11.5px]">
                    {errReq.provider} · {errReq.actualModel ?? errReq.originalModel ?? errReq.endpoint}
                  </span>
                  {errReq.errorCategory && <Chip tone="err">{errReq.errorCategory}</Chip>}
                  <span className="max-w-[35%] truncate text-[11.5px] text-fg-2">
                    {errReq.error ?? `HTTP ${errReq.code ?? "error"}`}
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
                  className="flex w-full items-center gap-3 px-4 py-2 text-left text-[11.5px] hover:bg-hover"
                >
                  <AlertTriangle className="size-3.5 shrink-0 text-warn" />
                  <span className="w-[62px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                    {clock(inc.at)}
                  </span>
                  <span className="font-medium text-fg">{inc.title}</span>
                  {inc.detail && <span className="truncate text-fg-3">{inc.detail}</span>}
                </button>
              ))}
            </div>
          )}
        </SectionCard>

        {/* 最近请求 */}
        <SectionCard
          title="最近请求"
          subtitle="仅展示摘要元数据；点击任意行打开 7-Tab Inspector 查看完整详情"
          action={
            <div className="flex flex-wrap items-center gap-2">
              <SearchInput
                value={query}
                onChange={setQuery}
                placeholder="筛选应用 / 模型 / Host"
                className="w-[180px]"
              />
              <Select
                ariaLabel="请求状态筛选"
                value={statusFilter}
                onChange={(v) => setStatusFilter(v as typeof statusFilter)}
                options={[
                  { value: "all", label: "全部状态" },
                  { value: "ok", label: "成功" },
                  { value: "error", label: "错误" },
                  { value: "streaming", label: "流式中" },
                  { value: "tunnel", label: "透传" },
                ]}
                className="w-[100px]"
              />
              <Button size="xs" onClick={() => s.setPaused(!s.pausedAt)}>
                {s.pausedAt ? <Play className="size-3" /> : <Pause className="size-3" />}
                {s.pausedAt ? "继续" : "暂停"}
              </Button>
              <Button size="xs" variant="ghost" onClick={() => s.setPage("traffic")}>
                全部记录 <ArrowRight className="size-3" />
              </Button>
            </div>
          }
        >
          {recentFiltered.length === 0 ? (
            <div className="p-4">
              <EmptyState
                icon={<Activity className="size-5" />}
                title="暂无匹配的请求记录"
                description={
                  offline
                    ? "后台服务未连接。连接 daemon 后将实时显示经过 Gateway 的真实请求。"
                    : "当支持代理或 CLI wrapper 的应用向 LLM 发送请求时，记录会自动出现在这里。"
                }
              />
            </div>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full min-w-[780px] table-fixed border-collapse text-[12px]">
                <thead>
                  <tr className="h-7.5 border-b border-line text-left text-[11px] text-fg-3">
                    <th className="w-[74px] px-3 font-medium">时间</th>
                    <th className="w-[140px] px-3 font-medium">来源</th>
                    <th className="w-[170px] px-3 font-medium">Endpoint</th>
                    <th className="w-[210px] px-3 font-medium">模型</th>
                    <th className="w-[100px] px-3 font-medium">Provider</th>
                    <th className="w-[72px] px-3 font-medium">状态</th>
                    <th className="w-[70px] px-3 text-right font-medium">延迟</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-line">
                  {recentFiltered.map((r) => (
                    <tr
                      key={r.id}
                      onClick={() => s.openRequest(r.id)}
                      className={cn(
                        "h-8.5 cursor-default hover:bg-hover",
                        s.drawerReqId === r.id && "bg-accent-soft",
                      )}
                    >
                      <td className="px-3 font-mono text-[11px] text-fg-2 tabular">{clock(r.ts)}</td>
                      <td className="overflow-hidden px-3 whitespace-nowrap">
                        <AppCell r={r} />
                      </td>
                      <td className="truncate px-3 font-mono text-[11px] text-fg-2">{r.endpoint}</td>
                      <td className="overflow-hidden px-3 whitespace-nowrap">
                        <ModelFlow r={r} />
                      </td>
                      <td className="overflow-hidden px-3 whitespace-nowrap">
                        <ProviderCell r={r} />
                      </td>
                      <td className="px-3 whitespace-nowrap">
                        <StatusCell r={r} />
                      </td>
                      <td className="px-3 text-right font-mono text-[11px] text-fg-2 tabular">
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
        label="Agent 策略"
        width={380}
        modal={false}
      >
        <AgentInspector onClose={() => s.setInspectorOpen(false)} />
      </Drawer>
    </div>
  );
}
