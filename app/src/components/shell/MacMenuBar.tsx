import * as React from "react";
import { Apple, BatteryFull, Wifi } from "lucide-react";
import { useQio } from "@/store/useQio";
import { gatewayStatus, hasIncident, networkStatus, proxyStatus } from "@/store/selectors";
import { QioGlyph } from "@/components/agents/AgentIcon";
import { Pop, Dot, Switch } from "@/components/ui/controls";
import { AppCell, StatusCell } from "@/components/requests/cells";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";

export function MacMenuBar() {
  const s = useQio();
  const quit = s.windowState === "quit";
  const glyph = s.gateway.status !== "running" ? "paused" : hasIncident(s) ? "alert" : "ok";
  const [time, setTime] = React.useState("");
  React.useEffect(() => {
    const f = () =>
      setTime(
        new Date().toLocaleString("zh-CN", {
          weekday: "short",
          month: "numeric",
          day: "numeric",
          hour: "2-digit",
          minute: "2-digit",
          hour12: false,
        }),
      );
    f();
    const t = window.setInterval(f, 15_000);
    return () => clearInterval(t);
  }, []);
  return (
    <div className="fixed inset-x-0 top-0 z-[100] flex h-6 items-center gap-4 bg-white/45 px-3.5 text-[13px] text-black/85 backdrop-blur-2xl dark:bg-black/35 dark:text-white/90">
      <Apple className="size-[14px] fill-current" />
      <span className="font-semibold">
        {quit || s.windowState === "closed" ? "访达" : "QioQio"}
      </span>
      {["文件", "编辑", "显示", "窗口", "帮助"].map((m) => (
        <span key={m} className="hidden opacity-90 sm:inline">
          {m}
        </span>
      ))}
      <div className="flex-1" />
      {!quit && s.settings.menubarIcon && (
        <Pop
          open={s.menubarOpen}
          onOpenChange={s.setMenubar}
          align="end"
          className="w-[320px] rounded-[12px]"
          trigger={
            <button
              aria-label="QioQio 菜单栏"
              className={cn(
                "flex h-[22px] items-center rounded-[5px] px-1.5",
                s.menubarOpen && "bg-black/10 dark:bg-white/20",
              )}
            >
              <QioGlyph state={glyph} />
            </button>
          }
        >
          <MenuBarExtra />
        </Pop>
      )}
      <Wifi className="size-[15px]" />
      <BatteryFull className="size-[17px]" />
      <span className="tabular">{time}</span>
    </div>
  );
}

function MenuBarExtra() {
  const s = useQio();
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const recent = s.requests.slice(0, 3);
  const row =
    "flex h-7 w-full cursor-pointer items-center gap-2 rounded-lg px-2 text-left text-[12.5px] text-zinc-800 transition-colors hover:bg-zinc-900/[0.06] dark:text-zinc-100 dark:hover:bg-white/[0.08]";
  const open = (fn?: () => void) => {
    s.setWindow("open");
    fn?.();
  };
  return (
    <div className="p-1.5 text-[13px]">
      <div className="flex items-center justify-between px-2 pt-1 pb-2">
        <div>
          <div className="font-semibold">QioQio</div>
          <div className="text-[11px] text-fg-3">qioqiod · HTTP 127.0.0.1:{s.settings.ports.frontend} · Gateway 127.0.0.1:{s.settings.ports.gateway}</div>
        </div>
        <Switch
          checked={s.proxy.status === "active" || s.proxy.status === "conflict"}
          onChange={(v) => s.setTakeover(v)}
          disabled={s.gateway.status === "starting" || s.takeoverPending || s.connection !== "open"}
          label="接管"
        />
      </div>
      <div className="mx-2 mb-1.5 flex flex-col gap-1 rounded-[8px] bg-black/[0.04] px-2.5 py-2 text-[12px] dark:bg-white/[0.06]">
        {(
          [
            ["Gateway", g],
            ["系统代理", p],
            ["网络", n],
          ] as const
        ).map(([k, st]) => (
          <div key={k} className="flex items-center gap-2">
            <Dot tone={st.tone} />
            <span className="w-14 text-fg-2">{k}</span>
            <span className="font-medium">{st.label}</span>
            <span className="ml-auto truncate text-[11px] text-fg-3">{st.detail}</span>
          </div>
        ))}
      </div>
      <div className="px-2 pt-1 pb-0.5 text-[11px] font-semibold text-fg-3">最近请求</div>
      {recent.map((r) => (
        <button
          key={r.id}
          className={cn(row, "group h-[28px] text-[12px]")}
          onClick={() => open(() => s.openRequest(r.id))}
        >
          <span className="w-14 font-mono text-[11px] opacity-70">{clock(r.ts)}</span>
          <span className="min-w-0 flex-1 truncate">
            <AppCell r={r} />
          </span>
          <span>
            <StatusCell r={r} />
          </span>
        </button>
      ))}
      <div className="mx-2 my-1.5 h-px bg-line-strong" />
      <button className={row} onClick={() => open(() => s.setPage("home"))}>
        打开主控制台
      </button>
      <button
        className={row}
        onClick={() =>
          open(() => {
            s.setPage("diagnostics");
            s.runChecks();
          })
        }
      >
        检查网络状态
      </button>
      <button
        className={row}
        onClick={() => s.restoreProxy()}
        disabled={s.proxy.status === "inactive"}
      >
        恢复原始代理配置
      </button>
      <div className="mx-2 my-1.5 h-px bg-line-strong" />
      <button
        className={row}
        onClick={() => {
          if (window.confirm("退出 QioQio？\n\n将停止 Gateway，并把系统代理恢复为备份的原始配置。"))
            s.setWindow("quit");
        }}
      >
        退出 QioQio
        <span className="ml-auto text-[11px] opacity-60">⌘Q</span>
      </button>
    </div>
  );
}
