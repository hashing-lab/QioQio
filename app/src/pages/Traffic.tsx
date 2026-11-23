import * as React from "react";
import {
  createColumnHelper,
  flexRender,
  getCoreRowModel,
  getSortedRowModel,
  useReactTable,
  type SortingState,
} from "@tanstack/react-table";
import { ArrowDown, ArrowUp, Lock, Pause, Play, RefreshCw, Search } from "lucide-react";
import type { RequestLog } from "@/data/types";
import { useQio } from "@/store/useQio";
import { UNKNOWN_AGENT } from "@/store/selectors";
import { ApiError, api } from "@/lib/api/client";
import { requestFromCanonical } from "@/lib/api/adapters";
import type { UsageBucket } from "@/lib/api/schema";
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "@/components/requests/cells";
import { AgentIcon } from "@/components/agents/AgentIcon";

const PAGE_LIMIT = 200;

export function Traffic() {
  const tab = useQio((s) => s.trafficTab);
  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 px-5 pt-4 pb-3">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => useQio.setState({ trafficTab: v })}
          options={[
            { value: "requests", label: "请求监控" },
            { value: "usage", label: "用量分析" },
          ]}
        />
        <span className="ml-auto flex items-center gap-1.5 text-[11.5px] text-fg-3">
          <Lock className="size-3" />
          列表仅显示元数据 · 正文在详情「请求 / 响应」中按需查看
        </span>
      </div>
      {tab === "requests" ? <RequestsTab /> : <UsageTab />}
    </div>
  );
}

const col = createColumnHelper<RequestLog>();

/** 判断是否属于模型调用请求（与服务端 RequestLog::is_model_invocation 保持一致）。 */
function isModelInvocationRequest(r: RequestLog): boolean {
  if (r.status === "tunnel") return false;
  if (r.method?.trim().toUpperCase() === "CONNECT") return false;
  return Boolean(
    r.endpointId?.trim() || r.originalModel?.trim() || r.actualModel?.trim() || r.usage,
  );
}

function RequestsTab() {
  const pausedAt = useQio((s) => s.pausedAt);
  const setPaused = useQio((s) => s.setPaused);
  const openRequest = useQio((s) => s.openRequest);
  const drawerReqId = useQio((s) => s.drawerReqId);
  const now = useQio((s) => s.now);
  const trafficApp = useQio((s) => s.trafficApp);
  const agents = useQio((s) => s.agents);
  const providers = useQio((s) => s.providers);
  const version = useQio((s) => s.requestsVersion);

  const [q, setQ] = React.useState("");
  const [queryQ, setQueryQ] = React.useState("");
  const [timeRange, setTimeRange] = React.useState<"all" | "15m" | "1h" | "24h">("all");
  const [app, setApp] = React.useState(trafficApp ?? "all");
  const [model, setModel] = React.useState("all");
  const [provider, setProvider] = React.useState("all");
  const [protocolFilter, setProtocolFilter] = React.useState<"all" | "http" | "ws" | "tunnel">("all");
  const [status, setStatus] = React.useState("all");
  const [rewrittenOnly, setRewrittenOnly] = React.useState(false);
  const [showNonModel, setShowNonModel] = React.useState(false);
  const [sorting, setSorting] = React.useState<SortingState>([]);
  const [rows, setRows] = React.useState<RequestLog[]>([]);
  const [nextSinceId, setNextSinceId] = React.useState<string | undefined>();
  const [loading, setLoading] = React.useState(true);
  const [appending, setAppending] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  React.useEffect(() => setApp(trafficApp ?? "all"), [trafficApp]);

  React.useEffect(() => {
    const t = window.setTimeout(() => setQueryQ(q.trim()), 300);
    return () => window.clearTimeout(t);
  }, [q]);

  const agentName = (id: string) =>
    id === "unknown" ? "未知来源" : (agents.find((a) => a.id === id)?.name ?? id);
  const providerName = (id: string) => providers.find((p) => p.id === id)?.name ?? id;

  const abortRef = React.useRef<AbortController | null>(null);
  const load = React.useCallback(
    async (mode: "reset" | "more") => {
      abortRef.current?.abort();
      const ac = new AbortController();
      abortRef.current = ac;
      if (mode === "reset") setLoading(true);
      else setAppending(true);
      setError(null);
      try {
        const sinceId = mode === "more" ? nextSinceId : undefined;
        const page = await api.requests(
          {
            limit: PAGE_LIMIT,
            sinceId,
            agentId: app === "all" ? undefined : app,
            status: status === "all" ? undefined : (status as RequestLog["status"]),
            modifiedOnly: rewrittenOnly || undefined,
            modelOnly: showNonModel ? undefined : true,
            q: queryQ || undefined,
          },
          ac.signal,
        );
        const mapped = page.requests.map(requestFromCanonical);
        setRows((prev) => (mode === "more" ? [...prev, ...mapped] : mapped));
        setNextSinceId(page.nextSinceId);
      } catch (e) {
        if (e instanceof ApiError && e.kind === "aborted") return;
        setError(e instanceof ApiError ? e.userMessage : String(e));
      } finally {
        setLoading(false);
        setAppending(false);
      }
    },
    [app, status, rewrittenOnly, showNonModel, queryQ, nextSinceId],
  );

  React.useEffect(() => {
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [app, status, rewrittenOnly, showNonModel, queryQ]);
  React.useEffect(() => {
    if (pausedAt) return;
    if (!version) return;
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version]);

  const baseRows = React.useMemo(
    () => (showNonModel ? rows : rows.filter(isModelInvocationRequest)),
    [rows, showNonModel],
  );

  const rangeMs =
    timeRange === "15m"
      ? 15 * 60_000
      : timeRange === "1h"
        ? 3_600_000
        : timeRange === "24h"
          ? 86_400_000
          : null;

  const data = React.useMemo(
    () =>
      baseRows.filter((r) => {
        if (rangeMs !== null && now - r.ts > rangeMs) return false;
        if (model !== "all" && r.originalModel !== model && r.actualModel !== model) return false;
        if (provider !== "all" && r.provider !== provider) return false;
        if (protocolFilter === "tunnel" && r.status !== "tunnel" && r.action !== "passthrough") {
          return false;
        }
        if (protocolFilter === "ws" && r.method?.toUpperCase() !== "GET" && !r.path.includes("realtime")) {
          return false;
        }
        if (protocolFilter === "http" && r.status === "tunnel") return false;
        return true;
      }),
    [baseRows, rangeMs, now, model, provider, protocolFilter],
  );

  // Proxyman 风格键盘上下切换请求详情
  React.useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      if (useQio.getState().paletteOpen || data.length === 0) return;
      if (e.key === "Escape" && drawerReqId) {
        openRequest(null);
        return;
      }
      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        const idx = data.findIndex((r) => r.id === drawerReqId);
        const next = idx < 0 ? data[0] : data[Math.min(data.length - 1, idx + 1)];
        if (next) openRequest(next.id);
      } else if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        const idx = data.findIndex((r) => r.id === drawerReqId);
        const prev = idx < 0 ? data[0] : data[Math.max(0, idx - 1)];
        if (prev) openRequest(prev.id);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [data, drawerReqId, openRequest]);

  const seenModels = Array.from(
    new Set(baseRows.flatMap((r) => [r.originalModel, r.actualModel]).filter(Boolean) as string[]),
  ).sort();
  const seenProviders = Array.from(new Set(baseRows.map((r) => r.provider).filter(Boolean)));
  const fusedApps = baseRows
    .map((r) => r.applicationAttribution?.appName ?? r.processLabel)
    .filter((name) => Boolean(name && name !== "unknown"));
  const appIds = Array.from(new Set([...agents.map((a) => a.id), ...fusedApps, "unknown"]));

  const columns = React.useMemo(
    () => [
      col.accessor("ts", {
        header: "时间",
        cell: (c) => (
          <span className="font-mono text-[11px] text-fg-2 tabular">{clock(c.getValue())}</span>
        ),
        size: 72,
      }),
      col.accessor("app", {
        header: "应用",
        cell: (c) => <AppCell r={c.row.original} />,
        size: 135,
      }),
      col.accessor("endpoint", {
        header: "Endpoint",
        cell: (c) => (
          <span className="truncate font-mono text-[11px] text-fg-2">{c.getValue()}</span>
        ),
        size: 165,
      }),
      col.accessor((r) => r.originalModel ?? "", {
        id: "model",
        header: "原始 → 实际模型",
        cell: (c) => <ModelFlow r={c.row.original} />,
        size: 240,
      }),
      col.accessor("provider", {
        header: "Provider",
        cell: (c) => <ProviderCell r={c.row.original} />,
        size: 105,
      }),
      col.accessor("ruleName", {
        header: "命中规则",
        cell: (c) => <span className="truncate text-fg-2">{c.getValue()}</span>,
        size: 145,
      }),
      col.accessor("status", {
        header: "状态",
        cell: (c) => <StatusCell r={c.row.original} />,
        size: 74,
      }),
      col.accessor("latency", {
        header: "延迟",
        cell: (c) => (
          <span className="font-mono text-[11px] tabular">
            {c.row.original.status === "streaming" ? "…" : ms(c.getValue())}
          </span>
        ),
        size: 68,
      }),
      col.accessor("ttft", {
        header: "TTFT",
        cell: (c) => (
          <span className="font-mono text-[11px] text-fg-2 tabular">{ms(c.getValue())}</span>
        ),
        size: 68,
      }),
      col.accessor((r) => r.tokensIn + r.tokensOut, {
        id: "tokens",
        header: "Token 入/出",
        cell: (c) =>
          c.row.original.action === "passthrough" ? (
            <span className="text-fg-3">—</span>
          ) : (
            <span className="font-mono text-[11px] tabular">
              {tokens(c.row.original.tokensIn)} / {tokens(c.row.original.tokensOut)}
            </span>
          ),
        size: 100,
      }),
    ],
    [],
  );
  const table = useReactTable({
    data,
    columns,
    state: { sorting },
    onSortingChange: setSorting,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
  });

  return (
    <div className="flex min-h-0 flex-1 flex-col px-5 pb-4">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <div className="relative">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-3" />
          <Input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="搜索应用、模型、主机、规则"
            className="w-[210px] pl-8"
            aria-label="搜索请求"
          />
        </div>
        <Select
          ariaLabel="时间范围"
          value={timeRange}
          onChange={(v) => setTimeRange(v as typeof timeRange)}
          options={[
            { value: "all", label: "全部时间" },
            { value: "15m", label: "近 15 分钟" },
            { value: "1h", label: "近 1 小时" },
            { value: "24h", label: "近 24 小时" },
          ]}
          className="w-[110px]"
        />
        <Select
          ariaLabel="应用"
          value={app}
          onChange={setApp}
          options={[
            { value: "all", label: "全部应用" },
            ...appIds.map((id) => ({ value: id, label: agentName(id) })),
          ]}
          className="w-[125px]"
        />
        <Select
          ariaLabel="模型"
          value={model}
          onChange={setModel}
          options={[
            { value: "all", label: "全部模型" },
            ...seenModels.map((m) => ({ value: m, label: m })),
          ]}
          className="w-[140px]"
        />
        <Select
          ariaLabel="Provider"
          value={provider}
          onChange={setProvider}
          options={[
            { value: "all", label: "全部 Provider" },
            ...seenProviders.map((p) => ({ value: p, label: providerName(p) })),
          ]}
          className="w-[130px]"
        />
        <Select
          ariaLabel="协议"
          value={protocolFilter}
          onChange={(v) => setProtocolFilter(v as typeof protocolFilter)}
          options={[
            { value: "all", label: "全部协议" },
            { value: "http", label: "HTTP/SSE" },
            { value: "ws", label: "WebSocket" },
            { value: "tunnel", label: "透传隧道" },
          ]}
          className="w-[105px]"
        />
        <Select
          ariaLabel="状态"
          value={status}
          onChange={setStatus}
          options={[
            { value: "all", label: "全部状态" },
            { value: "ok", label: "成功" },
            { value: "error", label: "错误" },
            { value: "streaming", label: "流式中" },
            { value: "tunnel", label: "透传" },
          ]}
          className="w-[100px]"
        />
        <label className="flex items-center gap-1.5 text-[12px] text-fg-2">
          <Switch
            size="sm"
            checked={rewrittenOnly}
            onChange={setRewrittenOnly}
            label="仅改写过的请求"
          />
          仅改写
        </label>
        <label className="flex items-center gap-1.5 text-[12px] text-fg-2">
          <Switch
            size="sm"
            checked={showNonModel}
            onChange={setShowNonModel}
            label="显示非模型调用请求"
          />
          显示非模型调用请求
        </label>
        <div className="ml-auto flex items-center gap-2">
          <span className="text-[11.5px] text-fg-3 tabular">
            {data.length} 条{nextSinceId ? "+" : ""}
          </span>
          <Button size="sm" onClick={() => void load("reset")} aria-label="刷新列表">
            <RefreshCw className="size-3" />
          </Button>
          <Button size="sm" onClick={() => setPaused(!pausedAt)}>
            {pausedAt ? <Play className="size-3" /> : <Pause className="size-3" />}
            {pausedAt ? "继续实时" : "暂停实时"}
          </Button>
        </div>
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-auto rounded-xl border border-line bg-raised">
        <table className="w-full min-w-[1080px] table-fixed border-collapse text-[12px]">
          <thead className="sticky top-0 z-10 bg-raised/95 backdrop-blur">
            {table.getHeaderGroups().map((hg) => (
              <tr key={hg.id} className="h-8 border-b border-line text-left text-[11px] text-fg-3">
                {hg.headers.map((h) => (
                  <th key={h.id} style={{ width: h.getSize() }} className="px-3 font-medium">
                    <button
                      className="flex items-center gap-1 hover:text-fg"
                      onClick={h.column.getToggleSortingHandler()}
                    >
                      {flexRender(h.column.columnDef.header, h.getContext())}
                      {h.column.getIsSorted() === "asc" ? (
                        <ArrowUp className="size-3" />
                      ) : h.column.getIsSorted() === "desc" ? (
                        <ArrowDown className="size-3" />
                      ) : null}
                    </button>
                  </th>
                ))}
              </tr>
            ))}
          </thead>
          <tbody>
            {table.getRowModel().rows.map((row, i) => (
              <tr
                key={row.id}
                onClick={() => openRequest(row.original.id)}
                className={cn(
                  "h-8.5 cursor-default border-b border-line/60 hover:bg-hover",
                  i % 2 === 1 && "bg-black/[0.014] dark:bg-white/[0.012]",
                  drawerReqId === row.original.id && "bg-accent-soft!",
                  now - row.original.ts < 1600 && "qq-row-in",
                )}
              >
                {row.getVisibleCells().map((c) => (
                  <td key={c.id} className="overflow-hidden px-3 whitespace-nowrap">
                    {flexRender(c.column.columnDef.cell, c.getContext())}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
        {loading && rows.length === 0 && (
          <div className="flex items-center justify-center gap-2 py-12 text-[12px] text-fg-3">
            <Spinner className="size-3.5" /> 正在从后台加载请求…
          </div>
        )}
        {!loading && error && rows.length === 0 && (
          <div className="flex flex-col items-center gap-2 py-12 text-[12px] text-fg-2">
            <span>加载请求失败：{error}</span>
            <Button size="sm" onClick={() => void load("reset")}>
              重试
            </Button>
          </div>
        )}
        {!loading && !error && data.length === 0 && (
          <div className="py-12 text-center text-[12px] text-fg-3">
            {showNonModel
              ? "没有符合筛选条件的请求"
              : "没有符合筛选条件的模型调用请求（开启「显示非模型调用请求」可查看其余流量）"}
          </div>
        )}
        {nextSinceId && data.length > 0 && (
          <div className="flex items-center justify-center gap-2 border-t border-line py-2">
            <Button size="sm" disabled={appending} onClick={() => void load("more")}>
              {appending ? <Spinner className="size-3" /> : null} 加载更多（游标分页）
            </Button>
          </div>
        )}
      </div>
      <p className="mt-1.5 text-[11px] text-fg-3">
        支持 ↑ / ↓ / j / k 键盘切换选中记录；费用缺失价格表时统一展示 Unknown。
      </p>
    </div>
  );
}

const PALETTE = ["#d97757", "#2f6df0", "#8b6cf0", "#22a855", "#e0a63f", "#5bb8d4", "#b0b0b8", "#6b6b73"];

function UsageTab() {
  const s = useQio();
  const [range, setRange] = React.useState<"today" | "7d" | "30d">("7d");
  const [totals, setTotals] = React.useState<UsageBucket[] | null>(null);
  const [usageErr, setUsageErr] = React.useState<string | null>(null);
  const [loadingUsage, setLoadingUsage] = React.useState(true);

  const n = range === "today" ? 12 : range === "7d" ? 7 : 30;
  const spanMs = range === "today" ? 2 * 3_600_000 : 86_400_000;
  const from = Date.now() - n * spanMs;

  React.useEffect(() => {
    const ac = new AbortController();
    setLoadingUsage(true);
    setUsageErr(null);
    api
      .usage({ from, to: Date.now(), groupBy: "agent" }, ac.signal)
      .then((r) => setTotals(r.buckets))
      .catch((e) => {
        if (e instanceof ApiError && e.kind === "aborted") return;
        setUsageErr(e instanceof ApiError ? e.userMessage : String(e));
        setTotals(null);
      })
      .finally(() => setLoadingUsage(false));
    return () => ac.abort();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [range]);

  const inRange = s.requests.filter((r) => r.ts >= from && r.action !== "passthrough");
  const perAgent = new Map<string, number>();
  for (const r of inRange) {
    perAgent.set(r.app, (perAgent.get(r.app) ?? 0) + r.tokensIn + r.tokensOut);
  }
  const topIds = [...perAgent.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 7)
    .map(([id]) => id);
  const ids = [...topIds, "__rest__"];
  const colorOf = (id: string) => PALETTE[Math.max(0, ids.indexOf(id)) % PALETTE.length];
  const agentLabel = (id: string) =>
    id === "__rest__"
      ? "其他"
      : id === "unknown"
        ? "未知来源"
        : (s.agents.find((a) => a.id === id)?.name ?? id);

  const buckets = Array.from({ length: n }, (_, b) => {
    const lo = from + b * spanMs;
    const hi = lo + spanMs;
    const vals = ids.map((id) => {
      let v = 0;
      for (const r of inRange) {
        if (r.ts < lo || r.ts >= hi) continue;
        const hit = topIds.includes(r.app) ? r.app : "__rest__";
        if (hit === id) v += r.tokensIn + r.tokensOut;
      }
      return v;
    });
    return { b, vals, total: vals.reduce((a, v) => a + v, 0) };
  });
  const max = Math.max(...buckets.map((x) => x.total), 1);
  const label = (b: number) => {
    if (range === "today") return `${String(b * 2).padStart(2, "0")}时`;
    const d = new Date(from + (b + 1) * spanMs - 1);
    return `${d.getMonth() + 1}/${d.getDate()}`;
  };
  const fallbackTotals = ids.map((id) => ({
    id,
    total:
      ids.indexOf(id) === ids.length - 1 && id === "__rest__"
        ? inRange
            .filter((r) => !topIds.includes(r.app))
            .reduce((a, r) => a + r.tokensIn + r.tokensOut, 0)
        : (perAgent.get(id) ?? 0),
  }));
  const serverSum = (totals ?? []).reduce((a, t) => a + t.tokensIn + t.tokensOut, 0);
  const localSum = buckets.reduce((a, x) => a + x.total, 0);
  const totalsRows: { id: string; total: number }[] = totals
    ? [...totals]
        .sort((a, b) => b.tokensIn + b.tokensOut - (a.tokensIn + a.tokensOut))
        .map((t) => ({ id: t.key, total: t.tokensIn + t.tokensOut }))
    : fallbackTotals.filter((t) => t.total > 0);
  const sum = totals ? serverSum : localSum;

  const byModel = new Map<
    string,
    { app: string; model: string; reqs: number; tin: number; tout: number }
  >();
  for (const r of inRange) {
    if (!r.actualModel) continue;
    const k = `${r.app}::${r.actualModel}`;
    const cur = byModel.get(k) ?? { app: r.app, model: r.actualModel, reqs: 0, tin: 0, tout: 0 };
    cur.reqs += 1;
    cur.tin += r.tokensIn;
    cur.tout += r.tokensOut;
    byModel.set(k, cur);
  }
  const rows = [...byModel.values()].sort((a, b) => b.tin + b.tout - (a.tin + a.tout));
  const analyticsPlugin = s.plugins.find(
    (p) =>
      p.manifest.pluginId === "qioqio.builtin.analytics-slot" && p.state === "enabled",
  );
  const mwHitCount = inRange.filter((r) => (r.middlewareTrace?.length ?? 0) > 0).length;

  return (
    <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 pb-6">
      <div className="mb-4 flex items-center gap-3">
        <Segmented
          value={range}
          onChange={setRange}
          options={[
            { value: "today", label: "今天" },
            { value: "7d", label: "7 天" },
            { value: "30d", label: "30 天" },
          ]}
        />
        <span className="ml-auto text-[12px] text-fg-2 tabular">
          {loadingUsage ? "正在拉取后端用量…" : `共 ${tokens(sum)} tokens`}
          {usageErr && <span className="ml-2 text-warn">（后端聚合不可用，以下为已加载请求汇总）</span>}
        </span>
      </div>
      <div className="rounded-xl border border-line bg-raised p-4">
        <div className="mb-3 flex flex-wrap gap-3 text-[11.5px]">
          {totalsRows.map((x) => (
            <span key={x.id} className="flex items-center gap-1.5">
              <span className="size-2 rounded-[2px]" style={{ background: colorOf(x.id) }} />
              {agentLabel(x.id)}
              <span className="text-fg-3 tabular">{tokens(x.total)}</span>
            </span>
          ))}
        </div>
        <div className="flex h-[180px] items-end gap-1.5">
          {buckets.map((x) => (
            <div key={x.b} className="flex h-full flex-1 flex-col items-center gap-1">
              <div className="flex w-full flex-1 flex-col justify-end overflow-hidden rounded-t-[4px]">
                {x.vals.map((v, i) => (
                  <div
                    key={ids[i]}
                    style={{
                      height: `${(v / max) * 100}%`,
                      background: colorOf(ids[i]),
                    }}
                  />
                ))}
              </div>
              {(range !== "30d" || x.b % 5 === 0) && (
                <span className="text-[10px] text-fg-3 tabular">{label(x.b)}</span>
              )}
            </div>
          ))}
        </div>
      </div>

      <h3 className="mt-5 mb-2 text-[13px] font-semibold">各 Agent 与模型用量</h3>
      <div className="overflow-hidden rounded-xl border border-line bg-raised">
        <table className="w-full text-[12px]">
          <thead>
            <tr className="h-7.5 border-b border-line text-left text-[11px] text-fg-3">
              <th className="px-3 font-medium">Agent</th>
              <th className="px-3 font-medium">模型</th>
              <th className="px-3 text-right font-medium">请求</th>
              <th className="px-3 text-right font-medium">输入</th>
              <th className="px-3 text-right font-medium">输出</th>
              <th className="px-3 text-right font-medium">费用</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => {
              const a = r.app === "unknown" ? UNKNOWN_AGENT : s.agents.find((x) => x.id === r.app);
              return (
                <tr key={r.app + r.model} className="h-8.5 border-b border-line last:border-0">
                  <td className="flex h-8.5 items-center gap-2 px-3">
                    {a && <AgentIcon agent={a} size={16} />}
                    <span>{a?.name ?? r.app}</span>
                  </td>
                  <td className="px-3 font-mono text-[11.5px]">{r.model}</td>
                  <td className="px-3 text-right tabular">{r.reqs}</td>
                  <td className="px-3 text-right tabular">{tokens(r.tin)}</td>
                  <td className="px-3 text-right tabular">{tokens(r.tout)}</td>
                  <td className="px-3 text-right text-fg-3">Unknown</td>
                </tr>
              );
            })}
            {rows.length === 0 && (
              <tr>
                <td colSpan={6} className="px-3 py-8 text-center text-[12px] text-fg-3">
                  所选时间范围内无模型用量记录
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>

      {analyticsPlugin && (
        <div className="mt-4 rounded-xl border border-line bg-raised p-4 text-[12px]">
          <div className="mb-1.5 flex items-center gap-2 font-medium text-fg">
            <Chip>Plugin Slot: traffic_analytics</Chip>
            <span>{analyticsPlugin.manifest.name} (v{analyticsPlugin.manifest.version})</span>
          </div>
          <div className="text-fg-2">
            时间范围请求数 {inRange.length} 条 · Token 合计 {tokens(sum)} · Middleware 命中请求{" "}
            {mwHitCount} 条 · 该扩展仅读取聚合摘要，不访问密钥或核心代理控制。
          </div>
        </div>
      )}
    </div>
  );
}
