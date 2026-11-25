import * as React from "react";
import { ArrowUpRight, RotateCcw, Stethoscope } from "lucide-react";
import { useQio, type Store } from "@/store/useQio";
import { gatewayStatus, networkStatus, proxyStatus, type Status } from "@/store/selectors";
import { Dot, Pop, Spinner, Switch, Tip } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { duration } from "@/lib/format";

export function TakeoverSwitch({ compact }: { compact?: boolean }) {
  const s = useQio();
  const on = s.proxy.status === "active" || s.proxy.status === "conflict";
  const starting = s.gateway.status === "starting";
  const pending = s.takeoverPending;
  const offline = s.connection !== "open";
  const labelText = compact ? "接管" : on ? "已接管系统代理" : "接管系统代理";
  return (
    <div className="flex shrink-0 items-center gap-2 rounded-[8px] py-1 pr-1 pl-2 text-[12px] font-medium select-none">
      {starting || pending ? (
        <span className="flex items-center gap-1.5 text-fg-2">
          <Spinner className="size-2.5" />
          {!compact && (starting ? s.gateway.step : "切换中…")}
        </span>
      ) : (
        <span className={cn(on ? "text-fg" : "text-fg-2")}>{labelText}</span>
      )}
      <Tip
        content={
          offline
            ? "后台服务未连接"
            : pending
              ? "正在切换系统代理"
              : on
                ? "点击停止系统代理接管"
                : "点击开启系统代理接管"
        }
      >
        <Switch
          checked={on}
          onChange={(v) => s.setTakeover(v)}
          disabled={starting || pending || offline}
          label="系统代理接管"
        />
      </Tip>
    </div>
  );
}

function summarizeGlobalStatus(s: Store): Status {
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  if (s.connection !== "open") {
    return { tone: "err", label: "服务离线", detail: "后台服务未连接" };
  }
  if (g.tone === "err" || g.label === "无响应") {
    return { tone: "err", label: "Gateway 无响应", detail: g.detail };
  }
  if (p.tone === "warn" && s.proxy.status === "conflict") {
    return { tone: "warn", label: "代理冲突", detail: p.detail };
  }
  if (p.tone === "warn" && s.proxy.status === "temp-restored") {
    return { tone: "warn", label: "代理已临时恢复", detail: p.detail };
  }
  if (n.tone === "err") {
    return { tone: "err", label: "网络中断", detail: n.detail };
  }
  if (n.tone === "warn") {
    return { tone: "warn", label: "网络降级", detail: n.detail };
  }
  if (s.gateway.status === "starting") {
    return { tone: "info", label: "启动中", detail: g.detail };
  }
  if (s.gateway.status !== "running") {
    return { tone: "neutral", label: "已停止", detail: g.detail };
  }
  if (s.proxy.status === "active") {
    return { tone: "ok", label: "运行中 · 已接管", detail: p.detail };
  }
  return { tone: "ok", label: "运行中 · 未接管", detail: n.detail };
}

export function StatusPills({ compact }: { compact: boolean }) {
  const s = useQio();
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const summary = summarizeGlobalStatus(s);
  return (
    <Pop
      align="end"
      className="w-[332px]"
      trigger={
        <button
          className="flex h-[30px] cursor-pointer items-center gap-2 rounded-lg border border-zinc-200/90 bg-zinc-50/80 px-2.5 text-[12px] transition-colors outline-none hover:bg-zinc-100 data-popup-open:border-zinc-300 data-popup-open:bg-zinc-100 dark:border-white/[0.08] dark:bg-white/[0.03] dark:hover:bg-white/[0.06] dark:data-popup-open:border-white/[0.16] dark:data-popup-open:bg-white/[0.08]"
          aria-label={`运行状态：Gateway ${g.label}，系统代理 ${p.label}，网络 ${n.label}`}
        >
          <Dot tone={summary.tone} pulse={summary.tone === "err"} />
          <span
            className={cn(
              "font-medium whitespace-nowrap",
              summary.tone === "err"
                ? "text-err"
                : summary.tone === "warn"
                  ? "text-warn"
                  : "text-fg-2",
            )}
          >
            {compact
              ? summary.tone === "ok"
                ? s.proxy.status === "active"
                  ? "已接管"
                  : "运行中"
                : summary.label
              : summary.label}
          </span>
        </button>
      }
    >
      <StatusDetails s={s} />
    </Pop>
  );
}

function StatusDetails({ s }: { s: Store }) {
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const rt = s.runtime;
  const pid = (v: number | undefined) => (v ? `PID ${v}` : "—");
  const downProviders = s.providers.filter((x) => x.enabled && x.health === "down");
  const enabledProviders = s.providers.filter((x) => x.enabled);
  const sections = [
    {
      k: "gateway",
      title: "Gateway",
      st: g,
      lines: [
        ["端口", `127.0.0.1:${s.settings.ports.gateway}`],
        [
          "进程",
          rt?.gateway.state === "ok" || rt?.gateway.state === "degraded"
            ? `${pid(rt.gateway.pid)}${s.gateway.startedAt ? ` · 已运行 ${duration(s.gateway.startedAt, s.now)}` : ""}`
            : (g.detail || "—"),
        ],
        [
          "HTTP",
          `${rt ? `${labelOf(rt.frontend.state)} · 127.0.0.1:${rt.frontend.port}` : `127.0.0.1:${s.settings.ports.frontend}`}`,
        ],
      ],
    },
    {
      k: "proxy",
      title: "系统代理",
      st: p,
      lines: [
        [
          "状态",
          s.proxy.current.length
            ? s.proxy.current[0]?.https === "关闭"
              ? "关闭"
              : `HTTP/HTTPS ${s.proxy.current[0]?.https}`
            : "暂无快照",
        ],
        [
          "网卡",
          (rt?.systemProxy.services.length
            ? rt.systemProxy.services
            : s.proxy.current.map((x) => x.name)
          ).join("、") || "—",
        ],
        [
          "备份",
          s.proxy.backupAt
            ? `已备份 · ${new Date(s.proxy.backupAt).toLocaleString("zh-CN", { hour12: false, month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}`
            : "尚未备份",
        ],
      ],
    },
    {
      k: "network",
      title: "网络",
      st: n,
      lines: [
        [
          "上游",
          rt?.upstream.url
            ? `${labelOf(rt.upstream.state)} · ${rt.upstream.url}`
            : rt
              ? labelOf(rt.upstream.state)
              : "—",
        ],
        ["网络", rt ? labelOf(rt.internet.state) : "—"],
        ...(downProviders.length > 0
          ? downProviders.map((x) => [x.name, "超时"] as [string, string])
          : enabledProviders.length > 0
            ? [["Provider", `${enabledProviders.length} 个已启用`] as [string, string]]
            : []),
      ],
    },
  ];
  return (
    <div className="flex flex-col">
      {sections.map((sec, i) => (
        <div key={sec.k} className={cn("px-3.5 py-2.5", i > 0 && "border-t border-line")}>
          <div className="mb-1 flex items-center gap-2">
            <Dot tone={sec.st.tone} />
            <span className="text-[12.5px] font-semibold">{sec.title}</span>
            <span
              className={cn(
                "text-[12px] font-medium",
                sec.st.tone === "warn"
                  ? "text-warn"
                  : sec.st.tone === "err"
                    ? "text-err"
                    : "text-fg-2",
              )}
            >
              {sec.st.label}
            </span>
          </div>
          <dl className="grid grid-cols-[52px_1fr] gap-x-2 gap-y-0.5 pl-[15px] text-[12px]">
            {sec.lines.map(([k, v]) => (
              <React.Fragment key={k}>
                <dt className="text-fg-3">{k}</dt>
                <dd className={cn("truncate", v === "超时" ? "text-err" : "text-fg")}>{v}</dd>
              </React.Fragment>
            ))}
          </dl>
        </div>
      ))}
      <div className="flex flex-wrap gap-1.5 border-t border-line bg-black/[0.02] px-3.5 py-2.5 dark:bg-white/[0.02]">
        <Button
          size="xs"
          onClick={() => {
            s.setNetworkTab("diagnostics");
            s.setPage("diagnostics");
          }}
        >
          <Stethoscope className="size-3" /> 网络诊断
        </Button>
        {(s.proxy.status === "active" || s.proxy.status === "conflict") && (
          <Button size="xs" onClick={() => s.restoreProxy()}>
            <RotateCcw className="size-3" /> 恢复代理
          </Button>
        )}
        {s.proxy.status === "inactive" &&
          s.gateway.status === "running" &&
          s.settings.ingress.some((i) => i.mode === "system_proxy" && i.enabled) && (
            <Button size="xs" variant="tinted" onClick={() => s.retakeProxy()}>
              重新接管
            </Button>
          )}
        <Button size="xs" variant="ghost" onClick={() => s.setPage("providers")}>
          供应商 <ArrowUpRight className="size-3" />
        </Button>
      </div>
    </div>
  );
}

/** HealthState → 简短中文（RuntimeStatus 分项展示用，不做前端健康推断）。 */
function labelOf(state: "ok" | "degraded" | "down" | "disabled"): string {
  switch (state) {
    case "ok":
      return "正常";
    case "degraded":
      return "降级";
    case "down":
      return "不可达";
    default:
      return "未启用";
  }
}
