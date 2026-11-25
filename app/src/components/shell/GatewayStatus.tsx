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
  // 「接管」语义 = 系统代理是否指向 QioQio（RuntimeStatus.systemProxy），
  // 与「Gateway 服务在运行」分开（CLI-only 接入时 Gateway 照样运行）。
  const on = s.proxy.status === "active" || s.proxy.status === "conflict";
  const starting = s.gateway.status === "starting";
  const pending = s.takeoverPending;
  const offline = s.connection !== "open";
  return (
    <div className="flex shrink-0 items-center gap-2 rounded-[8px] py-1 pr-1 pl-2 text-[12.5px] font-medium select-none">
      {starting || pending ? (
        <span className="flex items-center gap-1.5 text-fg-2">
          <Spinner className="size-2.5" />
          {!compact && (starting ? s.gateway.step : "切换中…")}
        </span>
      ) : (
        <span className={cn(on ? "text-fg" : "text-fg-2")}>
          {compact ? "接管" : on ? "接管中" : "已停止接管"}
        </span>
      )}
      <Tip
        content={
          offline
            ? "后台服务未连接，无法修改接管状态（见顶部状态条）"
            : pending
              ? "正在切换系统代理接管，请稍候"
              : "启用或停止接管"
        }
      >
        <Switch
          checked={on}
          onChange={(v) => s.setTakeover(v)}
          disabled={starting || pending || offline}
          label="启用或停止接管"
        />
      </Tip>
    </div>
  );
}

function Pill({ name, st, onlyDot }: { name: string; st: Status; onlyDot?: boolean }) {
  return (
    <span className="flex items-center gap-1.5">
      <Dot tone={st.tone} pulse={st.tone === "err"} />
      {!onlyDot && (
        <>
          <span className="text-fg-2">{name}</span>
          <span
            className={cn(
              "font-medium",
              st.tone === "warn" ? "text-warn" : st.tone === "err" ? "text-err" : "text-fg",
            )}
          >
            {st.label}
          </span>
        </>
      )}
    </span>
  );
}

export function StatusPills({ compact }: { compact: boolean }) {
  const s = useQio();
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const pillCls =
    "flex h-full cursor-pointer items-center gap-2.5 rounded-[7px] px-2.5 text-[12px] transition-colors hover:bg-zinc-100 data-popup-open:bg-zinc-100 dark:hover:bg-white/[0.06] dark:data-popup-open:bg-white/[0.08] outline-none";
  if (compact)
    return (
      <Pop
        align="end"
        className="w-[340px]"
        trigger={
          <button
            className={cn(
              "flex h-[30px] cursor-pointer items-center gap-2 rounded-lg border border-zinc-200/90 bg-zinc-50/80 px-2.5 text-[12px] transition-colors hover:bg-zinc-100 data-popup-open:border-zinc-300 data-popup-open:bg-zinc-100 dark:border-white/[0.08] dark:bg-white/[0.03] dark:hover:bg-white/[0.06] dark:data-popup-open:border-white/[0.16] dark:data-popup-open:bg-white/[0.08] outline-none",
            )}
            aria-label={`状态：Gateway ${g.label}，系统代理 ${p.label}，网络 ${n.label}`}
          >
            <span className="flex items-center gap-1">
              <Dot tone={g.tone} />
              <Dot tone={p.tone} />
              <Dot tone={n.tone} />
            </span>
            <span className="text-fg-2">状态</span>
          </button>
        }
      >
        <StatusDetails s={s} focus="all" />
      </Pop>
    );
  return (
    <div className="flex h-[30px] items-center rounded-lg border border-zinc-200/90 bg-zinc-50/80 p-0.5 dark:border-white/[0.08] dark:bg-white/[0.03]">
      {(
        [
          ["gateway", "Gateway", g],
          ["proxy", "系统代理", p],
          ["network", "网络", n],
        ] as const
      ).map(([k, name, st]) => (
        <Pop
          key={k}
          align="end"
          className="w-[340px]"
          trigger={
            <button className={pillCls} aria-label={`${name}：${st.label}，${st.detail}`}>
              <Pill name={name} st={st} />
            </button>
          }
        >
          <StatusDetails s={s} focus={k} />
        </Pop>
      ))}
    </div>
  );
}

function StatusDetails({ s, focus }: { s: Store; focus: "all" | "gateway" | "proxy" | "network" }) {
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const rt = s.runtime;
  const pid = (v: number | undefined) => (v ? `PID ${v}` : "—");
  const sections = [
    {
      k: "gateway",
      title: "Gateway",
      st: g,
      lines: [
        ["监听", `127.0.0.1:${s.settings.ports.gateway}`],
        [
          "进程",
          rt?.gateway.state === "ok" || rt?.gateway.state === "degraded"
            ? `qioqiod · ${pid(rt.gateway.pid)}${s.gateway.startedAt ? ` · 已运行 ${duration(s.gateway.startedAt, s.now)}` : ""}`
            : (g.detail ?? "—"),
        ],
        [
          "HTTP Frontend",
          `${rt ? `${labelOf(rt.frontend.state)} · 127.0.0.1:${rt.frontend.port}` : `127.0.0.1:${s.settings.ports.frontend}`}`,
        ],
        ["说明", "独立 Daemon，关闭窗口不影响"],
      ],
    },
    {
      k: "proxy",
      title: "系统代理",
      st: p,
      lines: [
        [
          "当前",
          s.proxy.current.length
            ? s.proxy.current[0]?.https === "关闭"
              ? "关闭（原始配置）"
              : `HTTP/HTTPS ${s.proxy.current[0]?.https}`
            : "快照不可用",
        ],
        [
          "服务",
          (rt?.systemProxy.services.length
            ? rt.systemProxy.services
            : s.proxy.current.map((x) => x.name)
          ).join("、") || "—",
        ],
        [
          "备份",
          s.proxy.backupAt
            ? `已保存 · ${new Date(s.proxy.backupAt).toLocaleString("zh-CN", { hour12: false, month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}`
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
            : (rt ? labelOf(rt.upstream.state) : "—"),
        ],
        ["Internet", rt ? labelOf(rt.internet.state) : "—"],
        ...s.providers
          .filter((x) => x.enabled)
          .map(
            (x) =>
              [x.name, x.health === "down" ? "超时" : x.health === "unknown" ? "未测试" : `${x.p50} ms · 错误率 ${x.errRate}%`] as [
                string,
                string,
              ],
          ),
      ],
    },
  ].filter((x) => focus === "all" || x.k === focus);
  return (
    <div className="flex flex-col">
      {sections.map((sec, i) => (
        <div key={sec.k} className={cn("px-3.5 py-3", i > 0 && "border-t border-line")}>
          <div className="mb-1.5 flex items-center gap-2">
            <Dot tone={sec.st.tone} />
            <span className="text-[13px] font-semibold">{sec.title}</span>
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
        <Button size="xs" onClick={() => s.setPage("diagnostics")}>
          <Stethoscope className="size-3" /> 网络诊断
        </Button>
        {(focus === "all" || focus === "proxy") &&
          (s.proxy.status === "active" || s.proxy.status === "conflict") && (
            <Button size="xs" onClick={() => s.restoreProxy()}>
              <RotateCcw className="size-3" /> 恢复原始代理
            </Button>
          )}
        {(focus === "all" || focus === "proxy") &&
          s.proxy.status === "inactive" &&
          s.gateway.status === "running" &&
          s.settings.ingress.some((i) => i.mode === "system_proxy" && i.enabled) && (
            <Button size="xs" variant="tinted" onClick={() => s.retakeProxy()}>
              重新接管系统代理
            </Button>
          )}
        {(focus === "all" || focus === "network") && (
          <Button size="xs" variant="ghost" onClick={() => s.setPage("providers")}>
            Provider <ArrowUpRight className="size-3" />
          </Button>
        )}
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
