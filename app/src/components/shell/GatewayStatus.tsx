import * as React from "react";
import { ArrowUpRight, RotateCcw, Stethoscope } from "lucide-react";
import { useQio, type Store } from "@/store/useQio";
import { gatewayStatus, networkStatus, proxyStatus, type Status } from "@/store/selectors";
import { Dot, Pop, Spinner, Switch } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { duration } from "@/lib/format";

export function TakeoverSwitch({ compact }: { compact?: boolean }) {
  const s = useQio();
  const on = s.gateway.status !== "stopped";
  const starting = s.gateway.status === "starting";
  return (
    <label className="flex shrink-0 items-center gap-2 rounded-[8px] py-1 pr-1 pl-2 text-[12.5px] font-medium select-none">
      {starting ? (
        <span className="flex items-center gap-1.5 text-fg-2">
          <Spinner className="size-2.5" />
          {!compact && s.gateway.step}
        </span>
      ) : (
        <span className={cn(on ? "text-fg" : "text-fg-2")}>
          {compact ? "接管" : on ? "接管中" : "已停止接管"}
        </span>
      )}
      <Switch
        checked={on}
        onChange={(v) => s.setTakeover(v)}
        disabled={starting || s.gateway.status === "unresponsive"}
        label="启用或停止接管"
      />
    </label>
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
    "flex h-[26px] items-center gap-3 rounded-[7px] px-2.5 text-[12px] hover:bg-hover data-popup-open:bg-hover outline-none";
  if (compact)
    return (
      <Pop
        align="end"
        className="w-[340px]"
        trigger={
          <button
            className={pillCls}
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
    <div className="flex items-center rounded-[8px] bg-black/[0.035] p-[2px] dark:bg-white/[0.05]">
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
  const sections = [
    {
      k: "gateway",
      title: "Gateway",
      st: g,
      lines: [
        ["监听", `127.0.0.1:${s.settings.port}`],
        [
          "进程",
          s.gateway.status === "running"
            ? `qioqiod · PID 5012 · 已运行 ${duration(s.gateway.startedAt, s.now)}`
            : g.detail || "—",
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
          s.proxy.current[0]?.https === "关闭"
            ? "关闭（原始配置）"
            : `HTTP/HTTPS ${s.proxy.current[0]?.https}`,
        ],
        ["服务", s.proxy.current.map((x) => x.name).join("、")],
        [
          "备份",
          `已保存 · ${new Date(s.proxy.backupAt).toLocaleString("zh-CN", { hour12: false, month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}`,
        ],
      ],
    },
    {
      k: "network",
      title: "网络",
      st: n,
      lines: s.providers
        .filter((x) => x.enabled)
        .map(
          (x) =>
            [x.name, x.health === "down" ? "超时" : `${x.p50} ms · 错误率 ${x.errRate}%`] as [
              string,
              string,
            ],
        ),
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
          s.settings.accessMode === "system" && (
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
