import { ArrowUpRight, Pause, Play } from "lucide-react";
import { useQio } from "@/store/useQio";
import { getAgent } from "@/store/selectors";
import { clock, ms } from "@/lib/format";
import { cn } from "@/lib/cn";
import { isPassthroughRequest } from "@/core/requestFilters";
import { Button } from "@/components/ui/button";
import { Segmented } from "@/components/ui/controls";
import { AppCell, ModelCell, ProviderCell, StatusCell } from "./cells";
import { useLayout } from "@/components/shell/layout";
import * as React from "react";

export function RecentRequests() {
  const s = useQio();
  const { w } = useLayout();
  const [scope, setScope] = React.useState<"all" | "agent">("all");
  const agent = getAgent(s, s.selectedAgentId);
  const visible = s.requests.filter(
    (r) =>
      !isPassthroughRequest(r) &&
      (s.pausedAt ? r.ts <= s.pausedAt : true) &&
      (scope === "all" || r.app === s.selectedAgentId),
  );
  const rows = visible.slice(0, 9);
  const showProvider = w >= 980;
  const showLatency = w >= 860;
  // 真实统计：只基于后台已拉取的请求日志（不编造样本）。
  const dayStart = new Date();
  dayStart.setHours(0, 0, 0, 0);
  const todayCount = s.requests.filter((r) => r.ts >= dayStart.getTime()).length;
  const errs = s.requests.filter((r) => r.status === "error").length;
  const cols = cn(
    "grid items-center gap-3 px-3",
    showProvider && showLatency
      ? "grid-cols-[64px_minmax(96px,1.1fr)_minmax(110px,1fr)_minmax(110px,1fr)_minmax(80px,0.7fr)_64px_60px]"
      : showLatency
        ? "grid-cols-[64px_minmax(96px,1.1fr)_minmax(100px,1fr)_minmax(100px,1fr)_64px_60px]"
        : "grid-cols-[60px_minmax(80px,1fr)_minmax(90px,1fr)_minmax(90px,1fr)_60px]",
  );

  return (
    <section aria-label="最近请求" className="flex min-h-0 flex-col">
      <div className="mb-2 flex flex-wrap items-center gap-2 px-0.5">
        <h2 className="text-[15px] font-semibold tracking-tight">最近请求</h2>
        {s.pausedAt ? (
          <span className="text-[11.5px] text-warn">已暂停于 {clock(s.pausedAt)}</span>
        ) : s.gateway.status === "running" ? (
          <span className="flex items-center gap-1 text-[11.5px] text-fg-3">
            <span className="size-1.5 animate-pulse rounded-full bg-ok" />
            实时
          </span>
        ) : null}
        <div className="ml-auto flex items-center gap-1.5">
          <Segmented
            value={scope}
            onChange={setScope}
            options={[
              { value: "all", label: "全部" },
              { value: "agent", label: `仅 ${agent?.name ?? ""}` },
            ]}
          />
          <Button
            size="sm"
            variant="ghost"
            icon
            onClick={() => s.setPaused(!s.pausedAt)}
            aria-label={s.pausedAt ? "继续实时" : "暂停实时"}
            title={s.pausedAt ? "继续实时" : "暂停实时"}
          >
            {s.pausedAt ? <Play className="size-3.5" /> : <Pause className="size-3.5" />}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => s.showTraffic(scope === "agent" ? s.selectedAgentId : null)}
            className="gap-0.5"
          >
            请求记录 <ArrowUpRight className="size-3" />
          </Button>
        </div>
      </div>
      <div className="overflow-hidden rounded-[10px] bg-surface shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.02]">
        <div
          className={cn(cols, "h-7 border-b border-line text-[11px] font-medium text-fg-3")}
          role="row"
        >
          <span>时间</span>
          <span>应用</span>
          <span>原始模型</span>
          <span>实际模型</span>
          {showProvider && <span>Provider</span>}
          <span>状态</span>
          {showLatency && <span className="text-right">延迟</span>}
        </div>
        {rows.length === 0 && (
          <div className="px-3 py-8 text-center text-[12px] text-fg-3">
            {s.connection !== "open"
              ? "后台服务未连接"
              : s.gateway.status !== "running"
                ? "Gateway 未运行，暂无新请求"
                : scope === "agent"
                  ? "暂无该 Agent 的请求"
                  : "暂无请求"}
          </div>
        )}
        {rows.map((r, i) => (
          <button
            key={r.id}
            onClick={() => s.openRequest(r.id)}
            className={cn(
              cols,
              "h-[30px] w-full text-left text-[12px] outline-none hover:bg-hover focus-visible:bg-accent-soft",
              i % 2 === 1 && "bg-black/[0.018] dark:bg-white/[0.015]",
              s.now - r.ts < 1600 && "qq-row-in",
            )}
          >
            <span className="font-mono text-[11px] text-fg-2 tabular">{clock(r.ts)}</span>
            <AppCell r={r} />
            <ModelCell id={r.originalModel} muted />
            {r.action === "passthrough" ? (
              <span className="text-fg-3">—</span>
            ) : (
              <ModelCell id={r.actualModel} highlight={r.actualModel !== r.originalModel} />
            )}
            {showProvider && <ProviderCell r={r} />}
            <StatusCell r={r} />
            {showLatency && (
              <span className="text-right font-mono text-[11px] text-fg-2 tabular">
                {r.status === "streaming" ? "…" : ms(r.latency)}
              </span>
            )}
          </button>
        ))}
        <div className="flex items-center gap-3 border-t border-line px-3 py-1.5 text-[11.5px] whitespace-nowrap text-fg-3">
          <span className="tabular">今日 {todayCount.toLocaleString()} 次（已拉取 {s.requests.length} 条）</span>
          <span className="tabular">
            错误率 {((errs / Math.max(1, s.requests.length)) * 100).toFixed(1)}%
          </span>
          {/* 正文捕获开关（storeBodies / devMode）决定这条提示，不再硬编码「未保存」。 */}
          {showLatency && (
            <span>{s.settings.storeBodies || s.settings.devMode ? "正文已保存" : "正文未保存"}</span>
          )}
          <button
            className="ml-auto inline-flex items-center gap-0.5 font-medium text-accent-fg hover:underline"
            onClick={() => useQio.setState({ page: "traffic", trafficTab: "usage" })}
          >
            查看用量 <ArrowUpRight className="size-3" />
          </button>
        </div>
      </div>
    </section>
  );
}
