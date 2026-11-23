import * as React from "react";
import {
  createColumnHelper,
  flexRender,
  getCoreRowModel,
  getSortedRowModel,
  useReactTable,
  type SortingState,
} from "@tanstack/react-table";
import { ArrowDown, ArrowUp, Lock, Pause, Play, Search } from "lucide-react";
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
      <div className="flex items-center gap-3 px-5 pt-4 pb-3">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => useQio.setState({ trafficTab: v })}
          options={[
            { value: "requests", label: "请求" },
            { value: "usage", label: "用量" },
          ]}
        />
        <span className="ml-auto flex items-center gap-1.5 text-[11.5px] text-fg-3">
          <Lock className="size-3" />
          正文仅保存在本机内存，点开请求在「Exchange」查看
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

/**
 * 请求记录（08_STAGE_7 C）：筛选/搜索/仅改写走服务端查询（GET /api/requests），
 * 分页用 sinceId 游标；模型/Provider 过滤为已加载行上的二级过滤（契约查询参数
 * 不含 model/provider，如实标注作用于当前结果集）。
 */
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
  const [app, setApp] = React.useState(trafficApp ?? "all");
  const [model, setModel] = React.useState("all");
  const [provider, setProvider] = React.useState("all");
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

  // 搜索防抖 300ms 后作为服务端 q 参数下发。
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

  // 筛选变化 → 重查；后台有新请求（requestsVersion）且未暂停 → 自动重查。
  React.useEffect(() => {
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [app, status, rewrittenOnly, showNonModel, queryQ]);
  React.useEffect(() => {
    if (pausedAt) return; // 「暂停实时」：冻结结果集
    if (!version) return; // 挂载时首个 effect 已做初始加载
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version]);

  // 隐藏非模型请求时的前端兜底过滤（兼容未支持 modelOnly 参数的旧版 daemon）。
  const baseRows = React.useMemo(
    () => (showNonModel ? rows : rows.filter(isModelInvocationRequest)),
    [rows, showNonModel],
  );
  // 模型 / Provider 为结果集内二级过滤（服务端查询参数不含这两个维度）。
  const data = React.useMemo(
    () =>
      baseRows.filter(
        (r) =>
          (model === "all" || r.originalModel === model || r.actualModel === model) &&
          (provider === "all" || r.provider === provider),
      ),
    [baseRows, model, provider],
  );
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
        size: 130,
      }),
      col.accessor("endpoint", {
        header: "Endpoint",
        cell: (c) => (
          <span className="truncate font-mono text-[11px] text-fg-2">{c.getValue()}</span>
        ),
        size: 170,
      }),
      col.accessor((r) => r.originalModel ?? "", {
        id: "model",
        header: "原始 → 实际模型",
        cell: (c) => <ModelFlow r={c.row.original} />,
        size: 250,
      }),
      col.accessor("provider", {
        header: "Provider",
        cell: (c) => <ProviderCell r={c.row.original} />,
        size: 100,
      }),
      col.accessor("ruleName", {
        header: "命中规则",
        cell: (c) => <span className="truncate text-fg-2">{c.getValue()}</span>,
        size: 150,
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
        size: 70,
      }),
      col.accessor("ttft", {
        header: "TTFT",
        cell: (c) => (
          <span className="font-mono text-[11px] text-fg-2 tabular">{ms(c.getValue())}</span>
        ),
        size: 70,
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
          <Search className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-fg-3" />
          <Input
            value={q}
            onChange={(e) => setQ(e.target.value)}
            placeholder="搜索应用、模型、主机、规则"
            className="w-[220px] pl-7"
            aria-label="搜索请求"
          />
        </div>
        <Select
          ariaLabel="应用"
          value={app}
          onChange={setApp}
          options={[
            { value: "all", label: "全部应用" },
            ...appIds.map((id) => ({ value: id, label: agentName(id) })),
          ]}
          className="w-[130px]"
        />
        <Select
          ariaLabel="模型"
          value={model}
          onChange={setModel}
          options={[
            { value: "all", label: "全部模型" },
            ...seenModels.map((m) => ({ value: m, label: m })),
          ]}
          className="w-[150px]"
        />
        <Select
          ariaLabel="Provider"
          value={provider}
          onChange={setProvider}
          options={[
            { value: "all", label: "全部 Provider" },
            ...seenProviders.map((p) => ({ value: p, label: providerName(p) })),
          ]}
          className="w-[140px]"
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
          className="w-[110px]"
        />
        <label className="flex items-center gap-1.5 text-[12px] text-fg-2">
          <Switch
            size="sm"
            checked={rewrittenOnly}
            onChange={setRewrittenOnly}
            label="仅改写过的请求"
          />
          仅改写过的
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
            {data.length} 条
            {nextSinceId ? "+（还有更多，可加载）" : ""}
          </span>
          <Button size="sm" onClick={() => setPaused(!pausedAt)}>
            {pausedAt ? <Play className="size-3" /> : <Pause className="size-3" />}
            {pausedAt ? "继续实时" : "暂停实时"}
          </Button>
        </div>
      </div>
      <div className="thin-scroll min-h-0 flex-1 overflow-auto rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <table className="w-full min-w-[1100px] table-fixed border-collapse text-[12px]">
          <thead className="sticky top-0 z-10 bg-surface/95 backdrop-blur">
            {table.getHeaderGroups().map((hg) => (
              <tr key={hg.id} className="h-7 border-b border-line text-left text-[11px] text-fg-3">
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
                  "h-[30px] cursor-default hover:bg-hover",
                  i % 2 && "bg-black/[0.018] dark:bg-white/[0.015]",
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
        查询由后台服务执行（应用 / 状态 / 仅改写 / 非模型请求筛选 / 搜索为服务端过滤）；模型与 Provider
        筛选作用于当前已加载的结果集。
      </p>
    </div>
  );
}

const PALETTE = ["#d97757", "#2f6df0", "#8b6cf0", "#22a855", "#e0a63f", "#5bb8d4", "#b0b0b8", "#6b6b73"];

/**
 * 用量标签：总量走后端聚合（GET /api/usage，契约 §3.9）；
 * 时间直方图与「Agent × 模型」表基于当前已拉取的真实请求日志在本地汇总（如实标注），
 * 不编造任何样本。
 */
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

  // 汇总维度：范围内真实请求里 Token 用量最高的前 7 个 Agent + 「其他」。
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
  // 总量优先用后端聚合；失败时回退为本地已拉取请求汇总（并明确标注）。
  const fallbackTotals = ids.map((id) => ({
    id,
    total: ids.indexOf(id) === ids.length - 1 && id === "__rest__"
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
    const k = r.app + "|" + r.actualModel;
    const e = byModel.get(k) ?? { app: r.app, model: r.actualModel, reqs: 0, tin: 0, tout: 0 };
    e.reqs++;
    e.tin += r.tokensIn;
    e.tout += r.tokensOut;
    byModel.set(k, e);
  }
  const rows = [...byModel.values()].sort((a, b) => b.tin + b.tout - (a.tin + a.tout));

  return (
    <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 pb-6">
      <div className="mb-3 flex items-center gap-3">
        <Segmented
          value={range}
          onChange={setRange}
          options={[
            { value: "today", label: "今天" },
            { value: "7d", label: "7 天" },
            { value: "30d", label: "30 天" },
          ]}
        />
        <span className="text-[12px] text-fg-2">
          共 <b className="text-fg tabular">{tokens(sum)}</b> Token
          {totals ? "（后端 /api/usage 聚合）" : "（当前已拉取的请求汇总）"}
        </span>
        {loadingUsage && <Spinner className="size-3.5 text-fg-3" />}
      </div>
      {usageErr && (
        <div className="mb-3 flex items-center gap-2 rounded-[9px] bg-warn-soft px-3 py-2 text-[12px] text-warn">
          后端用量聚合不可用：{usageErr}。下图改用当前已拉取的请求日志汇总。
        </div>
      )}
      <div className="rounded-[12px] p-4 shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <div className="mb-3 flex flex-wrap gap-x-4 gap-y-1 text-[11.5px]">
          {totalsRows.map((t) => (
            <span key={t.id} className="flex items-center gap-1.5 text-fg-2">
              <span
                className="size-2 rounded-[2px]"
                style={{ background: colorOf(ids.includes(t.id) ? t.id : "__rest__") }}
              />
              {agentLabel(t.id)}
              <span className="text-fg tabular">{tokens(t.total)}</span>
            </span>
          ))}
          {totalsRows.length === 0 && !loadingUsage && (
            <span className="text-fg-3">范围内没有可统计的 Token（透传请求不解密，不计入）</span>
          )}
        </div>
        <div className="flex h-[200px] items-end gap-[3px]">
          {buckets.map((bk) => (
            <div
              key={bk.b}
              className="group flex h-full min-w-0 flex-1 flex-col items-center justify-end gap-1"
              title={`${label(bk.b)} · ${tokens(bk.total)}`}
            >
              <div
                className="flex w-full max-w-[38px] flex-col-reverse overflow-hidden rounded-[4px] group-hover:opacity-80"
                style={{ height: `${(bk.total / max) * 100}%` }}
              >
                {bk.vals.map((v, k) =>
                  v > 0 ? (
                    <div
                      key={k}
                      style={{ height: `${(v / Math.max(bk.total, 1)) * 100}%`, background: colorOf(ids[k]) }}
                    />
                  ) : null,
                )}
              </div>
            </div>
          ))}
        </div>
        <div className="mt-1.5 flex gap-[3px]">
          {buckets.map((bk) => (
            <span key={bk.b} className="min-w-0 flex-1 truncate text-center text-[10px] text-fg-3">
              {n === 30 && bk.b % 5 ? "" : label(bk.b)}
            </span>
          ))}
        </div>
        <p className="mt-2 text-[11px] text-fg-3">
          直方图按当前已拉取的请求日志（后台保留上限内）在本地汇总；Token 总量以后端
          /api/usage 聚合为准。透传请求不解密，不计入 Token。
        </p>
      </div>
      <h3 className="mt-5 mb-2 text-[13px] font-semibold">
        Agent × 模型（当前已拉取的请求）
      </h3>
      <div className="overflow-hidden rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <table className="w-full text-[12px]">
          <thead>
            <tr className="h-7 border-b border-line text-left text-[11px] text-fg-3">
              <th className="px-3 font-medium">应用</th>
              <th className="px-3 font-medium">实际模型</th>
              <th className="px-3 text-right font-medium">请求</th>
              <th className="px-3 text-right font-medium">输入</th>
              <th className="px-3 text-right font-medium">输出</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => {
              const a = r.app === "unknown" ? UNKNOWN_AGENT : s.agents.find((x) => x.id === r.app);
              return (
                <tr key={r.app + r.model} className="h-[30px] border-b border-line last:border-0">
                  <td className="px-3">
                    <span className="flex items-center gap-1.5">
                      {a && <AgentIcon agent={a} size={16} className="text-fg-2" />}
                      {a?.name ?? r.app}
                    </span>
                  </td>
                  <td className="px-3 font-mono text-[11.5px]">{r.model}</td>
                  <td className="px-3 text-right tabular">{r.reqs}</td>
                  <td className="px-3 text-right font-mono text-[11.5px] tabular">
                    {tokens(r.tin)}
                  </td>
                  <td className="px-3 text-right font-mono text-[11.5px] tabular">
                    {tokens(r.tout)}
                  </td>
                </tr>
              );
            })}
            {rows.length === 0 && (
              <tr>
                <td colSpan={5} className="px-3 py-6 text-center text-[12px] text-fg-3">
                  当前已拉取的请求中没有可统计的模型用量
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <div className="mt-3">
        <Chip>透传请求不解密，不计入 Token</Chip>
      </div>
    </div>
  );
}
