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
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "@/components/requests/cells";
import { AgentIcon } from "@/components/agents/AgentIcon";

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
          默认不保存 Prompt 与响应正文
        </span>
      </div>
      {tab === "requests" ? <RequestsTab /> : <UsageTab />}
    </div>
  );
}

const col = createColumnHelper<RequestLog>();

function RequestsTab() {
  const s = useQio();
  const [q, setQ] = React.useState("");
  const [app, setApp] = React.useState(s.trafficApp ?? "all");
  const [model, setModel] = React.useState("all");
  const [provider, setProvider] = React.useState("all");
  const [status, setStatus] = React.useState("all");
  const [rewrittenOnly, setRewrittenOnly] = React.useState(false);
  const [sorting, setSorting] = React.useState<SortingState>([]);
  React.useEffect(() => setApp(s.trafficApp ?? "all"), [s.trafficApp]);

  const agentName = (id: string) =>
    id === "unknown" ? "未知来源" : (s.agents.find((a) => a.id === id)?.name ?? id);
  const providerName = (id: string) => s.providers.find((p) => p.id === id)?.name ?? id;
  const base = s.pausedAt ? s.requests.filter((r) => r.ts <= s.pausedAt!) : s.requests;
  const ql = q.trim().toLowerCase();
  const data = React.useMemo(
    () =>
      base.filter(
        (r) =>
          (app === "all" || r.app === app) &&
          (model === "all" || r.originalModel === model || r.actualModel === model) &&
          (provider === "all" || r.provider === provider) &&
          (status === "all" || r.status === status) &&
          (!rewrittenOnly || (r.action === "route" && r.originalModel !== r.actualModel)) &&
          (!ql ||
            [
              agentName(r.app),
              r.endpoint,
              r.originalModel,
              r.actualModel,
              r.processLabel,
              r.ruleName,
            ].some((x) => x?.toLowerCase().includes(ql))),
      ),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [base, app, model, provider, status, rewrittenOnly, ql],
  );
  const seenModels = Array.from(
    new Set(
      s.requests.flatMap((r) => [r.originalModel, r.actualModel]).filter(Boolean) as string[],
    ),
  ).sort();
  const seenProviders = Array.from(new Set(s.requests.map((r) => r.provider)));
  const appIds = Array.from(new Set([...s.agents.map((a) => a.id), "unknown"]));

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
        <div className="ml-auto flex items-center gap-2">
          <span className="text-[11.5px] text-fg-3 tabular">{data.length} 条</span>
          <Button size="sm" onClick={() => s.setPaused(!s.pausedAt)}>
            {s.pausedAt ? <Play className="size-3" /> : <Pause className="size-3" />}
            {s.pausedAt ? "继续实时" : "暂停实时"}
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
                onClick={() => s.openRequest(row.original.id)}
                className={cn(
                  "h-[30px] cursor-default hover:bg-hover",
                  i % 2 && "bg-black/[0.018] dark:bg-white/[0.015]",
                  s.drawerReqId === row.original.id && "bg-accent-soft!",
                  s.now - row.original.ts < 1600 && "qq-row-in",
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
        {data.length === 0 && (
          <div className="py-12 text-center text-[12px] text-fg-3">没有符合筛选条件的请求</div>
        )}
      </div>
    </div>
  );
}

function seeded(n: number) {
  const x = Math.sin(n * 9301 + 49297) * 233280;
  return x - Math.floor(x);
}

function UsageTab() {
  const s = useQio();
  const [range, setRange] = React.useState<"today" | "7d" | "30d">("7d");
  const ids = ["claude-code", "codex", "zed", "gemini-cli", "aider", "unknown"];
  const colors: Record<string, string> = {
    "claude-code": "#d97757",
    codex: "#6b6b73",
    zed: "#2f6df0",
    "gemini-cli": "#8b6cf0",
    aider: "#22a855",
    unknown: "#b0b0b8",
  };
  const n = range === "today" ? 12 : range === "7d" ? 7 : 30;
  const scale = range === "today" ? 0.12 : 1;
  const buckets = Array.from({ length: n }, (_, b) => {
    const vals = ids.map((id, k) => {
      const w = [5.2, 3.4, 0.8, 1.2, 0.6, 0.5][k];
      const off = id === "aider" && b % 3 ? 0 : 1;
      return Math.round(w * (0.5 + seeded(b * 7 + k + n) * 0.9) * 1_000_000 * scale * off);
    });
    return { b, vals, total: vals.reduce((a, v) => a + v, 0) };
  });
  const max = Math.max(...buckets.map((x) => x.total));
  const label = (b: number) => {
    if (range === "today") return `${String(b * 2).padStart(2, "0")}时`;
    const d = new Date(Date.now() - (n - 1 - b) * 86_400_000);
    return `${d.getMonth() + 1}/${d.getDate()}`;
  };
  const totals = ids.map((id, k) => ({ id, total: buckets.reduce((a, x) => a + x.vals[k], 0) }));
  const sum = totals.reduce((a, t) => a + t.total, 0);

  const byModel = new Map<
    string,
    { app: string; model: string; reqs: number; tin: number; tout: number }
  >();
  for (const r of s.requests) {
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
        </span>
      </div>
      <div className="rounded-[12px] p-4 shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <div className="mb-3 flex flex-wrap gap-x-4 gap-y-1 text-[11.5px]">
          {totals.map((t) => (
            <span key={t.id} className="flex items-center gap-1.5 text-fg-2">
              <span className="size-2 rounded-[2px]" style={{ background: colors[t.id] }} />
              {t.id === "unknown" ? "未知来源" : s.agents.find((a) => a.id === t.id)?.name}
              <span className="text-fg tabular">{tokens(t.total)}</span>
            </span>
          ))}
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
                {bk.vals.map((v, k) => (
                  <div
                    key={k}
                    style={{ height: `${(v / bk.total) * 100}%`, background: colors[ids[k]] }}
                  />
                ))}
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
          原型使用轻量 SVG/CSS 图表；正式版使用 ECharts。
        </p>
      </div>
      <h3 className="mt-5 mb-2 text-[13px] font-semibold">Agent × 模型（本次会话的请求）</h3>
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
                      {a?.name}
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
          </tbody>
        </table>
      </div>
      <div className="mt-3">
        <Chip>透传请求不解密，不计入 Token</Chip>
      </div>
    </div>
  );
}
