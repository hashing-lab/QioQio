import * as React from "react";
import {
  Clock,
  Columns3,
  Copy,
  Eye,
  FileJson,
  Filter,
  MoreHorizontal,
  Pause,
  Play,
  Plus,
  Search,
  ShieldOff,
} from "lucide-react";
import type { RequestLog } from "@/data/types";
import { useQio } from "@/store/useQio";
import { UNKNOWN_AGENT } from "@/store/selectors";
import { ApiError, api } from "@/lib/api/client";
import { requestFromCanonical } from "@/lib/api/adapters";
import type {
  SessionDetail,
  SessionSummary,
  UsageBucket,
  UsageCoverageSummary,
  UsageGroupBy,
} from "@/lib/api/schema";
import { formatRedactedExportJsonl } from "@/core/redaction";
import { formatCostHonest, formatSessionSourceLabel } from "@/core/requestMonitor";
import { clock, ms, tokens } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Pop, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import {
  DataTable,
  useTableColumnPrefs,
  type DataTableColumn,
  type DataTableSort,
} from "@/components/ui/DataTable";
import { DropdownMenu, type MenuEntry } from "@/components/ui/menu";
import { DisclosureSection } from "@/components/ui/Primitives";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "@/components/requests/cells";
import { AgentIcon } from "@/components/agents/AgentIcon";
import {
  CustomProtocolModal,
  type CustomProtocolModalState,
} from "@/components/network/CustomProtocolModal";
import {
  CUSTOM_OPERATION_META,
  appendOperationToProtocol,
  buildCustomProtocolDraftFromRequest,
  inferOperationKindFromRequest,
  stripQuery,
} from "@/core/customProtocolPresets";

const PAGE_LIMIT = 200;

export function Traffic() {
  const tab = useQio((s) => s.trafficTab);
  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 px-4 pt-3 pb-2.5">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => useQio.setState({ trafficTab: v })}
          options={[
            { value: "requests", label: "请求监控" },
            { value: "usage", label: "用量分析" },
            { value: "sessions", label: "会话追踪" },
          ]}
        />
      </div>
      <div key={tab} className="qio-anim-view flex min-h-0 flex-1 flex-col">
        {tab === "requests" ? <RequestsTab /> : tab === "usage" ? <UsageTab /> : <SessionsTab />}
      </div>
    </div>
  );
}

/** 判断是否属于模型调用请求。 */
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
  const connection = useQio((s) => s.connection);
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
  const [sort, setSort] = React.useState<DataTableSort>(null);
  const [rows, setRows] = React.useState<RequestLog[]>([]);
  const [nextSinceId, setNextSinceId] = React.useState<string | undefined>();
  const [totalMatched, setTotalMatched] = React.useState<number | undefined>();
  const [loading, setLoading] = React.useState(true);
  const [appending, setAppending] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [modalState, setModalState] = React.useState<CustomProtocolModalState>({ kind: "closed" });
  const customProtocols = useQio((s) => s.customProtocols);
  const saveCustomProtocol = useQio((s) => s.saveCustomProtocol);
  const setHosts = useQio((s) => s.setHosts);
  const bypassList = useQio((s) => s.bypass);
  const toast = useQio((s) => s.toast);

  React.useEffect(() => setApp(trafficApp ?? "all"), [trafficApp]);

  React.useEffect(() => {
    const t = window.setTimeout(() => setQueryQ(q.trim()), 300);
    return () => window.clearTimeout(t);
  }, [q]);

  const agentName = (id: string) =>
    id === "unknown" ? "未知来源" : (agents.find((a) => a.id === id)?.name ?? id);
  const providerName = (id: string) => providers.find((p) => p.id === id)?.name ?? id;

  const rangeMs =
    timeRange === "15m"
      ? 15 * 60_000
      : timeRange === "1h"
        ? 3_600_000
        : timeRange === "24h"
          ? 86_400_000
          : null;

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
        const fromTs = rangeMs !== null ? Date.now() - rangeMs : undefined;
        const page = await api.requests(
          {
            limit: PAGE_LIMIT,
            sinceId,
            agentId: app === "all" ? undefined : app,
            status: status === "all" ? undefined : (status as RequestLog["status"]),
            modifiedOnly: rewrittenOnly || undefined,
            modelOnly: showNonModel ? undefined : true,
            q: queryQ || undefined,
            from: fromTs,
            provider: provider === "all" ? undefined : provider,
            model: model === "all" ? undefined : model,
            protocol: protocolFilter === "all" ? undefined : protocolFilter,
          },
          ac.signal,
        );
        const mapped = page.requests.map(requestFromCanonical);
        setRows((prev) => (mode === "more" ? [...prev, ...mapped] : mapped));
        setNextSinceId(page.nextSinceId);
        setTotalMatched(page.totalMatched);
      } catch (e) {
        if (e instanceof ApiError && e.kind === "aborted") return;
        setError(e instanceof ApiError ? e.userMessage : String(e));
      } finally {
        setLoading(false);
        setAppending(false);
      }
    },
    [app, status, rewrittenOnly, showNonModel, queryQ, nextSinceId, rangeMs, provider, model, protocolFilter],
  );

  React.useEffect(() => {
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [app, status, rewrittenOnly, showNonModel, queryQ, timeRange, provider, model, protocolFilter]);
  React.useEffect(() => {
    if (pausedAt) return;
    if (!version) return;
    void load("reset");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version]);
  React.useEffect(() => {
    if (connection === "open") {
      void load("reset");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connection]);

  const hasFilters =
    q !== "" ||
    timeRange !== "all" ||
    app !== "all" ||
    model !== "all" ||
    provider !== "all" ||
    protocolFilter !== "all" ||
    status !== "all" ||
    rewrittenOnly ||
    showNonModel;

  const resetFilters = () => {
    setQ("");
    setQueryQ("");
    setTimeRange("all");
    setApp("all");
    useQio.setState({ trafficApp: null });
    setModel("all");
    setProvider("all");
    setProtocolFilter("all");
    setStatus("all");
    setRewrittenOnly(false);
    setShowNonModel(false);
  };

  const baseRows = React.useMemo(
    () => (showNonModel ? rows : rows.filter(isModelInvocationRequest)),
    [rows, showNonModel],
  );

  const data = React.useMemo(
    () =>
      baseRows.filter((r) => {
        if (rangeMs !== null && now - r.ts > rangeMs) return false;
        if (model !== "all" && r.originalModel !== model && r.actualModel !== model) return false;
        if (provider !== "all" && r.provider !== provider) return false;
        if (protocolFilter === "tunnel" && r.status !== "tunnel" && r.action !== "passthrough" && r.protocol !== "tunnel") {
          return false;
        }
        if (
          protocolFilter === "ws" &&
          r.protocol !== "ws" &&
          !r.path.includes("realtime") &&
          !r.path.includes("/ws")
        ) {
          return false;
        }
        if (protocolFilter === "http" && (r.status === "tunnel" || r.protocol === "tunnel")) return false;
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

  const requestColumns = React.useMemo<DataTableColumn<RequestLog>[]>(
    () => [
      {
        id: "ts",
        label: "时间",
        sortable: true,
        defaultWeight: 14,
        minPx: 60,
        renderCell: (r) => (
          <span className="font-mono text-[11px] text-fg-2 tabular">{clock(r.ts)}</span>
        ),
      },
      {
        id: "app",
        label: "应用",
        sortable: true,
        defaultWeight: 22,
        minPx: 80,
        renderCell: (r) => <AppCell r={r} />,
      },
      {
        id: "endpoint",
        label: "Endpoint",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 26,
        minPx: 88,
        renderCell: (r) => (
          <span className="block truncate font-mono text-[11px] text-fg-2">{r.endpoint}</span>
        ),
      },
      {
        id: "model",
        label: "模型",
        sortable: true,
        defaultWeight: 34,
        minPx: 100,
        renderCell: (r) => <ModelFlow r={r} />,
      },
      {
        id: "provider",
        label: "Provider",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 18,
        minPx: 72,
        renderCell: (r) => <ProviderCell r={r} />,
      },
      {
        id: "protocol",
        label: "协议",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 14,
        minPx: 56,
        renderCell: (r) => {
          const proto = r.protocol ?? (r.status === "tunnel" ? "tunnel" : "http");
          return (
            <Chip mono tone={proto === "sse" ? "info" : proto === "tunnel" ? "violet" : "neutral"}>
              {String(proto).toUpperCase()}
            </Chip>
          );
        },
      },
      {
        id: "ruleName",
        label: "命中规则",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 22,
        minPx: 76,
        renderCell: (r) => <span className="block truncate text-fg-2">{r.ruleName}</span>,
      },
      {
        id: "status",
        label: "状态",
        sortable: true,
        defaultWeight: 15,
        minPx: 62,
        renderCell: (r) => <StatusCell r={r} />,
      },
      {
        id: "latency",
        label: "延迟",
        sortable: true,
        defaultWeight: 13,
        minPx: 54,
        align: "right",
        renderCell: (r) => (
          <span className="font-mono text-[11px] tabular">
            {r.status === "streaming" ? "…" : r.latencyMeasured ? ms(r.latency) : "—"}
          </span>
        ),
      },
      {
        id: "ttft",
        label: "TTFT",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 13,
        minPx: 54,
        align: "right",
        renderCell: (r) => (
          <span className="font-mono text-[11px] text-fg-2 tabular">
            {r.ttftMeasured ? ms(r.ttft) : "—"}
          </span>
        ),
      },
      {
        id: "tokens",
        label: "Token",
        sortable: true,
        defaultWeight: 18,
        minPx: 72,
        align: "right",
        renderCell: (r) =>
          r.action === "passthrough" || !r.hasUsage ? (
            <span className="text-fg-3">—</span>
          ) : (
            <span className="font-mono text-[11px] tabular">
              {tokens(r.tokensIn)} / {tokens(r.tokensOut)}
            </span>
          ),
      },
      {
        id: "cost",
        label: "费用",
        defaultVisible: false,
        sortable: true,
        defaultWeight: 15,
        minPx: 60,
        align: "right",
        renderCell: (r) => (
          <span
            className={cn(
              "font-mono text-[11px] tabular",
              r.costEstimate == null ? "text-fg-3" : "text-fg",
            )}
          >
            {formatCostHonest(r.costEstimate)}
          </span>
        ),
      },
    ],
    [],
  );

  const colPrefs = useTableColumnPrefs("traffic-requests", requestColumns);

  const sortedData = React.useMemo(() => {
    if (!sort) return data;
    const dir = sort.desc ? -1 : 1;
    const val = (r: RequestLog): number | string => {
      switch (sort.id) {
        case "ts":
          return r.ts;
        case "app":
          return r.app;
        case "endpoint":
          return r.endpoint;
        case "model":
          return r.originalModel ?? r.actualModel ?? "";
        case "provider":
          return r.provider;
        case "protocol":
          return r.protocol ?? (r.status === "tunnel" ? "tunnel" : "http");
        case "ruleName":
          return r.ruleName;
        case "status":
          return r.status;
        case "latency":
          return r.latencyMeasured ? r.latency : -1;
        case "ttft":
          return r.ttftMeasured ? r.ttft : -1;
        case "tokens":
          return r.tokensIn + r.tokensOut;
        case "cost":
          return r.costEstimate ?? -1;
        default:
          return 0;
      }
    };
    return [...data].sort((a, b) => {
      const av = val(a);
      const bv = val(b);
      if (typeof av === "number" && typeof bv === "number") return (av - bv) * dir;
      return String(av).localeCompare(String(bv)) * dir;
    });
  }, [data, sort]);

  const exportRedacted = () => {
    const content = formatRedactedExportJsonl(sortedData);
    const blob = new Blob([content], { type: "application/x-ndjson;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `qioqio-requests-redacted-${Date.now()}.jsonl`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const getRowContextMenu = React.useCallback(
    (target: RequestLog): MenuEntry[] => {
      const host = target.endpoint.trim().toLowerCase();
      const existingCustom = customProtocols.find((p) =>
        p.hosts.some((h) => h.toLowerCase() === host),
      );
      const inferredKind = inferOperationKindFromRequest(
        target.method,
        target.path,
        target.protocol,
      );
      const cleanPath = stripQuery(target.path);
      return [
        { type: "label", label: `${target.method ?? "POST"} ${host}${cleanPath}` },
        {
          type: "item",
          label: "快速加入 LLM 注册表…",
          icon: <Plus className="text-accent" />,
          onSelect: () => setModalState({ kind: "quick-endpoint", request: target }),
        },
        ...(existingCustom
          ? [
              {
                type: "item" as const,
                label: `追加到「${existingCustom.name}」(${CUSTOM_OPERATION_META[inferredKind].short})`,
                icon: <FileJson className="text-ok" />,
                onSelect: () => {
                  const updated = appendOperationToProtocol(existingCustom, target);
                  void saveCustomProtocol(updated, true);
                },
              },
            ]
          : []),
        {
          type: "item",
          label: existingCustom ? "编辑自定义协议 JSON…" : "创建自定义 Web/LLM 协议…",
          icon: <FileJson />,
          onSelect: () => {
            const draft = existingCustom
              ? appendOperationToProtocol(existingCustom, target)
              : buildCustomProtocolDraftFromRequest(target);
            setModalState({ kind: "custom-protocol", initialSpec: draft, isNew: !existingCustom });
          },
        },
        { type: "separator" },
        {
          type: "item",
          label: "查看请求详情",
          icon: <Eye />,
          onSelect: () => openRequest(target.id),
        },
        {
          type: "item",
          label: `按主机 ${host} 筛选`,
          icon: <Filter />,
          onSelect: () => setQ(host),
        },
        {
          type: "item",
          label: "复制 Host + Path",
          icon: <Copy />,
          onSelect: () => {
            void navigator.clipboard?.writeText(`${host}${cleanPath}`);
            toast({ tone: "ok", title: "已复制主机与路径" });
          },
        },
        {
          type: "item",
          label: "加入 Bypass 绕过表",
          icon: <ShieldOff className="text-warn" />,
          onSelect: () => {
            if (!host) return;
            if (bypassList.some((b) => b.host === host && b.enabled)) {
              toast({ tone: "info", title: `${host} 已在 Bypass 绕过表中` });
              return;
            }
            setHosts("bypass", [...bypassList, { id: `bp-${Date.now()}`, host, enabled: true }]);
          },
        },
      ];
    },
    [customProtocols, saveCustomProtocol, openRequest, toast, bypassList, setHosts],
  );

  const moreFilterCount = [
    timeRange !== "all",
    model !== "all",
    provider !== "all",
    protocolFilter !== "all",
    rewrittenOnly,
    showNonModel,
  ].filter(Boolean).length;

  return (
    <div className="flex min-h-0 flex-1 flex-col px-5 pb-4">
      <div className="mb-3 flex items-start justify-between gap-2.5">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <div className="relative min-w-[140px] max-w-[210px] flex-1">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-3" />
            <Input
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder="搜索应用、模型或域名"
              className="w-full pl-8"
              aria-label="搜索请求"
            />
          </div>
          <Select
            ariaLabel="应用"
            value={app}
            onChange={(v) => {
              setApp(v);
              useQio.setState({ trafficApp: v === "all" ? null : v });
            }}
            options={[
              { value: "all", label: "全部应用" },
              ...appIds.map((id) => ({ value: id, label: agentName(id) })),
            ]}
            className="w-[115px]"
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
            className="w-[96px]"
          />
          <Pop
            align="start"
            className="w-[280px] border border-line p-3"
            trigger={
              <Button size="sm" variant={moreFilterCount > 0 ? "primary" : "default"}>
                <Filter className="size-3" /> 筛选
                {moreFilterCount > 0 ? ` (${moreFilterCount})` : ""}
              </Button>
            }
          >
            <div className="flex flex-col gap-2.5 text-[12px]">
              <div className="grid grid-cols-[64px_1fr] items-center gap-2">
                <span className="text-fg-2">时间</span>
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
                  className="w-full"
                />
                <span className="text-fg-2">模型</span>
                <Select
                  ariaLabel="模型"
                  value={model}
                  onChange={setModel}
                  options={[
                    { value: "all", label: "全部模型" },
                    ...seenModels.map((m) => ({ value: m, label: m })),
                  ]}
                  className="w-full"
                />
                <span className="text-fg-2">Provider</span>
                <Select
                  ariaLabel="Provider"
                  value={provider}
                  onChange={setProvider}
                  options={[
                    { value: "all", label: "全部 Provider" },
                    ...seenProviders.map((p) => ({ value: p, label: providerName(p) })),
                  ]}
                  className="w-full"
                />
                <span className="text-fg-2">协议</span>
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
                  className="w-full"
                />
              </div>
              <div className="flex flex-col gap-2 border-t border-line pt-2.5">
                <label className="flex items-center justify-between text-fg-2">
                  <span>仅查看已改写请求</span>
                  <Switch
                    size="sm"
                    checked={rewrittenOnly}
                    onChange={setRewrittenOnly}
                    label="仅查看已改写请求"
                  />
                </label>
                <label className="flex items-center justify-between text-fg-2">
                  <span>显示非模型调用请求</span>
                  <Switch
                    size="sm"
                    checked={showNonModel}
                    onChange={setShowNonModel}
                    label="显示非模型调用请求"
                  />
                </label>
              </div>
            </div>
          </Pop>
          {hasFilters && (
            <Button size="sm" variant="ghost" onClick={resetFilters}>
              清除筛选
            </Button>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <span className="text-[11.5px] text-fg-3 tabular">
            {sortedData.length}
            {totalMatched != null && totalMatched > sortedData.length ? ` / ${totalMatched}` : ""} 条
            {nextSinceId ? "+" : ""}
          </span>
          <Button size="sm" onClick={() => setPaused(!pausedAt)}>
            {pausedAt ? <Play className="size-3" /> : <Pause className="size-3" />}
            {pausedAt ? "继续" : "暂停"}
          </Button>
          <DropdownMenu
            align="end"
            trigger={
              <Button size="sm" icon aria-label="更多操作">
                <MoreHorizontal className="size-3.5" />
              </Button>
            }
            entries={[
              {
                type: "sub",
                label: "显示列",
                icon: <Columns3 />,
                entries: colPrefs.buildColumnMenuEntries(),
              },
              { type: "separator" },
              {
                type: "item",
                label: "刷新列表",
                onSelect: () => void load("reset"),
              },
              {
                type: "item",
                label: "导出脱敏日志",
                disabled: sortedData.length === 0,
                onSelect: exportRedacted,
              },
            ]}
          />
        </div>
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-x-hidden overflow-y-auto rounded-xl border border-line bg-raised">
        <DataTable
          tableId="traffic-requests"
          stickyHeader
          columnPrefs={colPrefs}
          columns={requestColumns}
          rows={sortedData}
          rowKey={(r) => r.id}
          sort={sort}
          onSortChange={setSort}
          onRowClick={(r) => openRequest(r.id)}
          getRowContextMenu={getRowContextMenu}
          tableClassName="text-[12px]"
          rowClassName={(r, i) =>
            cn(
              "h-8.5 border-b border-line/60",
              i % 2 === 1 && "bg-black/[0.014] dark:bg-white/[0.012]",
              drawerReqId === r.id && "bg-accent-soft!",
              now - r.ts < 1600 && "qq-row-in",
            )
          }
          empty={
            loading && rows.length === 0 ? (
              <div className="flex items-center justify-center gap-2 py-12 text-[12px] text-fg-3">
                <Spinner className="size-3.5" /> 正在从后台加载请求…
              </div>
            ) : !loading && error && rows.length === 0 ? (
              <div className="flex flex-col items-center gap-2 py-12 text-[12px] text-fg-2">
                <span>加载请求失败：{error}</span>
                <Button size="sm" onClick={() => void load("reset")}>
                  重试
                </Button>
              </div>
            ) : !loading && !error ? (
              <div className="py-12 text-center text-[12px] text-fg-3">
                {showNonModel ? "没有匹配的请求" : "暂无模型请求"}
              </div>
            ) : null
          }
          footer={
            nextSinceId && sortedData.length > 0 ? (
              <div className="flex items-center justify-center gap-2 border-t border-line py-2">
                <Button size="sm" disabled={appending} onClick={() => void load("more")}>
                  {appending ? <Spinner className="size-3" /> : null} 加载更多
                </Button>
              </div>
            ) : null
          }
        />
      </div>

      <CustomProtocolModal state={modalState} onClose={() => setModalState({ kind: "closed" })} />
    </div>
  );
}

const PALETTE = ["#d97757", "#2f6df0", "#8b6cf0", "#22a855", "#e0a63f", "#5bb8d4", "#b0b0b8", "#6b6b73"];

function UsageTab() {
  const s = useQio();
  const [range, setRange] = React.useState<"today" | "7d" | "30d">("7d");
  const [groupBy, setGroupBy] = React.useState<UsageGroupBy>("model");
  const [totals, setTotals] = React.useState<UsageBucket[] | null>(null);
  const [coverage, setCoverage] = React.useState<UsageCoverageSummary | null>(null);
  const [timeBucketsServer, setTimeBucketsServer] = React.useState<UsageBucket[] | null>(null);
  const [usageErr, setUsageErr] = React.useState<string | null>(null);
  const [loadingUsage, setLoadingUsage] = React.useState(true);

  const n = range === "today" ? 12 : range === "7d" ? 7 : 30;
  const spanMs = range === "today" ? 2 * 3_600_000 : 86_400_000;
  const usageAbortRef = React.useRef<AbortController | null>(null);

  const loadUsage = React.useCallback(() => {
    usageAbortRef.current?.abort();
    const ac = new AbortController();
    usageAbortRef.current = ac;
    setLoadingUsage(true);
    setUsageErr(null);
    const to = Date.now();
    const from = to - n * spanMs;
    Promise.all([
      api.usage({ from, to, groupBy }, ac.signal),
      api.usage({ from, to, groupBy: "time" }, ac.signal),
    ])
      .then(([mainRes, timeRes]) => {
        setTotals(mainRes.buckets);
        setCoverage(mainRes.coverage ?? null);
        setTimeBucketsServer(timeRes.buckets);
      })
      .catch((e) => {
        if (e instanceof ApiError && e.kind === "aborted") return;
        setUsageErr(e instanceof ApiError ? e.userMessage : String(e));
        setTotals(null);
        setCoverage(null);
        setTimeBucketsServer(null);
      })
      .finally(() => setLoadingUsage(false));
  }, [n, spanMs, groupBy]);

  React.useEffect(() => {
    loadUsage();
    return () => usageAbortRef.current?.abort();
  }, [loadUsage, s.connection, s.requestsVersion]);

  const bucketLabel = (key: string) => {
    if (groupBy === "agent") {
      return key === "unknown" ? "未知来源" : (s.agents.find((a) => a.id === key)?.name ?? key);
    }
    if (groupBy === "provider") {
      return s.providers.find((p) => p.id === key)?.name ?? key;
    }
    return key;
  };

  const sortedBuckets = React.useMemo(
    () =>
      [...(totals ?? [])].sort((a, b) =>
        groupBy === "time"
          ? a.key.localeCompare(b.key)
          : b.tokensIn + b.tokensOut - (a.tokensIn + a.tokensOut),
      ),
    [totals, groupBy],
  );
  const totalTokens = sortedBuckets.reduce((acc, b) => acc + b.tokensIn + b.tokensOut, 0);
  const totalRequests = sortedBuckets.reduce((acc, b) => acc + b.requests, 0);
  const totalErrors = sortedBuckets.reduce((acc, b) => acc + b.errors, 0);
  const pricedSum = sortedBuckets.reduce((acc, b) => acc + (b.costEstimate ?? 0), 0);
  const hasAnyPriced = sortedBuckets.some((b) => b.costEstimate != null);

  const chartBuckets = [...(timeBucketsServer ?? [])].sort((a, b) => a.key.localeCompare(b.key));
  const chartMax = Math.max(...chartBuckets.map((x) => x.tokensIn + x.tokensOut), 1);
  const groupLabel =
    groupBy === "agent"
      ? "按 Agent"
      : groupBy === "provider"
        ? "按 Provider"
        : groupBy === "model"
          ? "按模型"
          : "按时间";

  return (
    <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 pb-6">
      <div className="mb-4 flex flex-wrap items-center gap-3">
        <Segmented
          value={range}
          onChange={setRange}
          options={[
            { value: "today", label: "今天" },
            { value: "7d", label: "7 天" },
            { value: "30d", label: "30 天" },
          ]}
        />
        <Segmented
          value={groupBy}
          onChange={setGroupBy}
          options={[
            { value: "agent", label: "按 Agent" },
            { value: "provider", label: "按 Provider" },
            { value: "model", label: "按模型" },
            { value: "time", label: "按时间" },
          ]}
        />
        <span className="ml-auto text-[12px] text-fg-2 tabular">
          {loadingUsage
            ? "加载中…"
            : `${totalRequests} 次请求 · ${tokens(totalTokens)} tokens · 错误率 ${totalRequests > 0 ? ((totalErrors / totalRequests) * 100).toFixed(1) : "0.0"}% · 费用 ${hasAnyPriced ? formatCostHonest(pricedSum) : "Unknown"}`}
          {usageErr && <span className="ml-2 text-warn">（{usageErr}）</span>}
        </span>
        <Button size="sm" onClick={loadUsage} disabled={loadingUsage}>
          刷新
        </Button>
      </div>

      {coverage &&
        (coverage.missingUsageRequests > 0 ||
          coverage.unpricedRequests > 0 ||
          coverage.unparsedOrPassthroughRequests > 0) && (
          <div className="mb-4 flex flex-wrap items-center gap-2 rounded-lg border border-amber-500/25 bg-amber-500/[0.06] px-3 py-2 text-[11.5px] text-fg-2">
            <span>统计覆盖提示：</span>
            {coverage.missingUsageRequests > 0 && (
              <span>{coverage.missingUsageRequests} 次缺失用量</span>
            )}
            {coverage.unpricedRequests > 0 && (
              <span>· {coverage.unpricedRequests} 次未定价显示 Unknown</span>
            )}
            {coverage.unparsedOrPassthroughRequests > 0 && (
              <span>· {coverage.unparsedOrPassthroughRequests} 次未解密透传已跳过</span>
            )}
          </div>
        )}

      <div className="rounded-xl border border-line bg-raised p-4">
        <div className="mb-2 flex items-center justify-between text-[12px]">
          <span className="font-medium text-fg">Token 用量趋势</span>
        </div>
        {chartBuckets.length === 0 ? (
          <div className="py-10 text-center text-[12px] text-fg-3">暂无用量样本</div>
        ) : (
          <div className="flex h-[150px] items-end gap-2">
            {chartBuckets.map((b, idx) => {
              const tot = b.tokensIn + b.tokensOut;
              return (
                <div key={b.key} className="flex h-full min-w-[28px] flex-1 flex-col items-center gap-1">
                  <div className="flex w-full flex-1 flex-col justify-end overflow-hidden rounded-t-[4px] bg-black/[0.03] dark:bg-white/[0.03]">
                    <div
                      style={{
                        height: `${Math.max(4, (tot / chartMax) * 100)}%`,
                        background: PALETTE[idx % PALETTE.length],
                      }}
                      title={`${b.key}: ${tokens(tot)} tokens (${b.requests} reqs)`}
                    />
                  </div>
                  <span className="truncate text-[10px] text-fg-3 tabular">{b.key}</span>
                </div>
              );
            })}
          </div>
        )}
      </div>

      <h3 className="mt-5 mb-2 text-[13px] font-semibold">分组明细 · {groupLabel}</h3>
      <div className="overflow-hidden rounded-xl border border-line bg-raised">
        <DataTable
          tableId="traffic-usage"
          columns={[
            {
              id: "dimension",
              label: "维度",
              hideable: false,
              defaultWeight: 32,
              minPx: 100,
              cellClassName: "font-mono text-[11.5px]",
              renderCell: (b) => {
                const agentObj =
                  groupBy === "agent"
                    ? b.key === "unknown"
                      ? UNKNOWN_AGENT
                      : s.agents.find((x) => x.id === b.key || x.name === b.key)
                    : undefined;
                return (
                  <div className="flex min-w-0 items-center gap-2">
                    {agentObj && <AgentIcon agent={agentObj} size={15} />}
                    <span className="truncate">{bucketLabel(b.key)}</span>
                  </div>
                );
              },
            },
            {
              id: "requests",
              label: "请求",
              defaultWeight: 14,
              minPx: 54,
              align: "right",
              cellClassName: "tabular",
              renderCell: (b) => b.requests,
            },
            {
              id: "errRate",
              label: "错误率",
              defaultVisible: false,
              defaultWeight: 14,
              minPx: 58,
              align: "right",
              cellClassName: "tabular",
              renderCell: (b) => {
                const errRate =
                  b.requests > 0 ? `${((b.errors / b.requests) * 100).toFixed(1)}%` : "0.0%";
                return <span className={b.errors > 0 ? "text-err" : "text-fg-3"}>{errRate}</span>;
              },
            },
            {
              id: "tokensIn",
              label: "输入",
              defaultWeight: 16,
              minPx: 60,
              align: "right",
              cellClassName: "tabular",
              renderCell: (b) => tokens(b.tokensIn),
            },
            {
              id: "cached",
              label: "缓存",
              defaultVisible: false,
              defaultWeight: 16,
              minPx: 60,
              align: "right",
              cellClassName: "tabular",
              renderCell: (b) => tokens(b.cached),
            },
            {
              id: "tokensOut",
              label: "输出",
              defaultWeight: 16,
              minPx: 60,
              align: "right",
              cellClassName: "tabular",
              renderCell: (b) => tokens(b.tokensOut),
            },
            {
              id: "cost",
              label: "费用",
              defaultWeight: 20,
              minPx: 72,
              align: "right",
              cellClassName: "font-mono text-[11.5px] tabular",
              renderCell: (b) => {
                const partialUnpriced = b.costEstimate != null && (b.unpricedRequests ?? 0) > 0;
                return (
                  <span className={b.costEstimate == null ? "text-fg-3" : "text-fg"}>
                    {formatCostHonest(b.costEstimate)}
                    {partialUnpriced ? ` (+${b.unpricedRequests} Unknown)` : ""}
                  </span>
                );
              },
            },
          ]}
          rows={sortedBuckets}
          rowKey={(b) => b.key}
          tableClassName="text-[12px]"
          headerRowClassName="h-7.5"
          rowClassName={() => "h-8.5"}
          empty={<div className="px-3 py-8 text-center text-[12px] text-fg-3">暂无用量记录</div>}
        />
      </div>
    </div>
  );
}

function SessionsTab() {
  const s = useQio();
  const [range, setRange] = React.useState<"today" | "7d" | "30d" | "all">("7d");
  const [agentId, setAgentId] = React.useState("all");
  const [q, setQ] = React.useState("");
  const [sessions, setSessions] = React.useState<SessionSummary[]>([]);
  const [total, setTotal] = React.useState(0);
  const [selectedId, setSelectedId] = React.useState<string | null>(null);
  const [detail, setDetail] = React.useState<SessionDetail | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [sessionsError, setSessionsError] = React.useState<string | null>(null);
  const [detailLoading, setDetailLoading] = React.useState(false);
  const [detailError, setDetailError] = React.useState<string | null>(null);

  const loadList = React.useCallback(async () => {
    setLoading(true);
    setSessionsError(null);
    try {
      const from =
        range === "all"
          ? undefined
          : Date.now() - (range === "today" ? 86_400_000 : range === "7d" ? 7 * 86_400_000 : 30 * 86_400_000);
      const res = await api.sessions({
        from,
        agentId: agentId === "all" ? undefined : agentId,
        q: q.trim() || undefined,
        limit: 100,
      });
      setSessions(res.sessions);
      setTotal(res.total);
      setSelectedId((prev) => {
        if (res.sessions.length === 0) return null;
        return res.sessions.some((x) => x.sessionId === prev) ? prev : res.sessions[0].sessionId;
      });
    } catch (e) {
      setSessions([]);
      setTotal(0);
      setSessionsError(e instanceof ApiError ? e.userMessage : String(e));
    } finally {
      setLoading(false);
    }
  }, [range, agentId, q]);

  React.useEffect(() => {
    void loadList();
  }, [loadList, s.connection]);

  React.useEffect(() => {
    if (!selectedId) {
      setDetail(null);
      setDetailError(null);
      return;
    }
    const ac = new AbortController();
    setDetailLoading(true);
    setDetailError(null);
    api
      .session(selectedId, ac.signal)
      .then((res) => setDetail(res))
      .catch((e) => {
        if (!(e instanceof ApiError && e.kind === "aborted")) {
          setDetail(null);
          setDetailError(e instanceof ApiError ? e.userMessage : String(e));
        }
      })
      .finally(() => setDetailLoading(false));
    return () => ac.abort();
  }, [selectedId]);

  return (
    <div className="flex min-h-0 flex-1 flex-col px-5 pb-5">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <Input
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder="搜索会话 ID / Agent / 模型"
          className="w-[210px]"
          aria-label="搜索会话"
        />
        <Segmented
          value={range}
          onChange={setRange}
          options={[
            { value: "today", label: "24h" },
            { value: "7d", label: "7 天" },
            { value: "30d", label: "30 天" },
            { value: "all", label: "全部" },
          ]}
        />
        <Select
          ariaLabel="筛选会话 Agent"
          value={agentId}
          onChange={setAgentId}
          options={[
            { value: "all", label: "全部应用" },
            ...s.agents.map((a) => ({ value: a.id, label: a.name })),
            { value: "unknown", label: "未知来源" },
          ]}
          className="w-[140px]"
        />
        <span className="ml-auto text-[11.5px] text-fg-3 tabular">共 {total} 个会话</span>
        <Button size="sm" onClick={() => void loadList()}>
          刷新
        </Button>
      </div>

      <div className="grid min-h-0 flex-1 gap-4 lg:grid-cols-[1.05fr_1.25fr]">
        {/* 会话列表 */}
        <div className="thin-scroll overflow-y-auto rounded-xl border border-line bg-raised">
          {loading ? (
            <div className="flex items-center justify-center gap-2 py-12 text-[12px] text-fg-3">
              <Spinner className="size-3.5" /> 加载中…
            </div>
          ) : sessionsError ? (
            <div className="flex flex-col items-center gap-2 py-12 text-center text-[12px] text-err">
              <span>加载失败：{sessionsError}</span>
              <Button size="xs" onClick={() => void loadList()}>
                重试
              </Button>
            </div>
          ) : sessions.length === 0 ? (
            <div className="py-12 text-center text-[12px] text-fg-3">暂无会话记录</div>
          ) : (
            <div className="divide-y divide-line">
              {sessions.map((sess) => {
                const selected = sess.sessionId === selectedId;
                return (
                  <button
                    key={sess.sessionId}
                    type="button"
                    onClick={() => setSelectedId(sess.sessionId)}
                    className={cn(
                      "flex w-full flex-col gap-1 px-3.5 py-2.5 text-left transition-colors hover:bg-hover",
                      selected && "bg-accent-soft/60",
                    )}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate font-medium text-fg">{sess.agentLabel}</span>
                    </div>
                    <div className="truncate font-mono text-[11px] text-fg-3">{sess.sessionId}</div>
                    <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-[11px] text-fg-2 tabular">
                      <span>{sess.requestCount} 次请求</span>
                      <span>{tokens(sess.tokensIn + sess.tokensOut)} tokens</span>
                      <span>费用 {formatCostHonest(sess.costEstimate)}</span>
                      {sess.errorCount > 0 && <span className="text-err">{sess.errorCount} 错误</span>}
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* 单会话关联时间线 */}
        <div className="thin-scroll overflow-y-auto rounded-xl border border-line bg-raised p-4">
          {!selectedId ? (
            <div className="py-12 text-center text-[12px] text-fg-3">选择左侧会话查看时间线</div>
          ) : detailLoading ? (
            <div className="flex items-center justify-center gap-2 py-12 text-[12px] text-fg-3">
              <Spinner className="size-3.5" /> 加载中…
            </div>
          ) : detailError || !detail ? (
            <div className="py-12 text-center text-[12px] text-err">
              {detailError ? `加载失败：${detailError}` : "会话详情不可用"}
            </div>
          ) : (
            <div className="flex flex-col gap-3 text-[12px]">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line pb-2.5">
                <div>
                  <div className="font-semibold text-fg">{detail.session.agentLabel}</div>
                  <div className="mt-0.5 font-mono text-[11px] text-fg-3 break-all">
                    {detail.session.sessionId}
                  </div>
                </div>
                <div className="text-right font-mono text-[11px] text-fg-2 tabular">
                  <div>{detail.session.requestCount} 次请求 · 费用 {formatCostHonest(detail.session.costEstimate)}</div>
                  <div>{tokens(detail.session.tokensIn + detail.session.tokensOut)} tokens</div>
                </div>
              </div>
              <DisclosureSection
                variant="plain"
                title="会话归因详情"
                summary={formatSessionSourceLabel(detail.session.sessionSource).label}
              >
                <div className="flex flex-wrap items-center gap-2 text-[11.5px] text-fg-2">
                  <Chip tone={formatSessionSourceLabel(detail.session.sessionSource).tone}>
                    {formatSessionSourceLabel(detail.session.sessionSource).label}
                  </Chip>
                  {detail.session.sessionSourceNote && <span>{detail.session.sessionSourceNote}</span>}
                </div>
              </DisclosureSection>
              <ol className="flex flex-col gap-2">
                {detail.requests.map((cr) => {
                  const row = requestFromCanonical(cr);
                  return (
                    <li key={row.id}>
                      <button
                        type="button"
                        onClick={() => s.openRequest(row.id)}
                        className="flex w-full items-center gap-2.5 rounded-lg border border-line px-3 py-2 text-left hover:bg-hover"
                      >
                        <Clock className="size-3.5 shrink-0 text-fg-3" />
                        <span className="w-[60px] shrink-0 font-mono text-[11px] text-fg-3 tabular">
                          {clock(row.ts)}
                        </span>
                        <span className="min-w-0 flex-1 truncate font-mono text-[11.5px]">
                          {row.actualModel ?? row.originalModel ?? row.endpoint}
                        </span>
                        <StatusCell r={row} />
                        <span className="font-mono text-[11px] text-fg-2 tabular">
                          {row.latencyMeasured ? ms(row.latency) : "—"}
                        </span>
                      </button>
                    </li>
                  );
                })}
              </ol>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
