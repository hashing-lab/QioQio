import * as React from "react";
import {
  AlertTriangle,
  ExternalLink,
  LogOut,
  RefreshCw,
  RotateCcw,
  Settings,
  ShieldAlert,
  Stethoscope,
} from "lucide-react";
import { useQio, cleanupLegacyPersist } from "@/store/useQio";
import { connectRuntime, refreshAll } from "@/store/serverSync";
import { QioLogo } from "@/components/agents/AgentIcon";
import { Switch } from "@/components/ui/controls";
import { SegmentedControl } from "@/components/ui/Primitives";
import {
  defaultActionForTrafficPolicy,
  deriveMenuBarSnapshot,
  deriveTrayMode,
  type GlobalTrafficPolicy,
  type MenuBarTone,
} from "@/core/menuBarState";
import {
  hideMenubarPopoverFromHost,
  quitAppFromHost,
  refreshBridgeFromHost,
  resizeMenubarPopoverFromHost,
  showMainWindowFromHost,
  syncTrayStateFromHost,
  updateTrayTooltipFromHost,
} from "@/lib/api/bridge";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { cn } from "@/lib/cn";

function usePopoverDarkMode() {
  const appearance = useQio((s) => s.settings.appearance);
  const [sysDark, setSysDark] = React.useState(
    () => window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? false,
  );
  React.useEffect(() => {
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    if (!mq) return;
    const onChange = () => setSysDark(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);
  const dark = appearance === "dark" || (appearance === "system" && sysDark);
  React.useLayoutEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
  }, [dark]);
  return dark;
}

function useReduceMotionPreference(): boolean {
  const [reduceMotion, setReduceMotion] = React.useState(
    () => window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false,
  );
  React.useEffect(() => {
    const mq = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    if (!mq) return;
    const onChange = () => setReduceMotion(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);
  return reduceMotion;
}

function toneDot(tone: MenuBarTone): string {
  switch (tone) {
    case "emerald":
      return "bg-emerald-500";
    case "amber":
      return "bg-amber-500";
    case "red":
      return "bg-red-500";
    default:
      return "bg-zinc-400 dark:bg-zinc-500";
  }
}

function toneText(tone: MenuBarTone): string {
  switch (tone) {
    case "amber":
      return "text-amber-700 dark:text-amber-400";
    case "red":
      return "text-red-600 dark:text-red-400";
    default:
      return "text-zinc-500 dark:text-zinc-400";
  }
}

export function NativeMenuBarApp() {
  usePopoverDarkMode();
  const reduceMotion = useReduceMotionPreference();

  const connection = useQio((s) => s.connection);
  const gateway = useQio((s) => s.gateway);
  const proxy = useQio((s) => s.proxy);
  const runtime = useQio((s) => s.runtime);
  const ingress = useQio((s) => s.ingress);
  const providers = useQio((s) => s.providers);
  const agents = useQio((s) => s.agents);
  const rules = useQio((s) => s.rules);
  const checks = useQio((s) => s.checks);
  const setTakeover = useQio((s) => s.setTakeover);
  const restoreProxy = useQio((s) => s.restoreProxy);
  const setDefaultAction = useQio((s) => s.setDefaultAction);
  const runChecks = useQio((s) => s.runChecks);

  const [reconnecting, setReconnecting] = React.useState(false);
  const rootRef = React.useRef<HTMLDivElement>(null);

  React.useLayoutEffect(() => {
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
    document.body.style.overflow = "hidden";
    document.title = "QioQio Menu Bar";
  }, []);

  React.useEffect(() => {
    cleanupLegacyPersist();
    if (DEMO_MODE) {
      let stop: (() => void) | null = null;
      void import("@/lib/demo/demoRuntime").then((m) => {
        stop = m.startDemo();
      });
      return () => stop?.();
    }
    return connectRuntime();
  }, []);

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void hideMenubarPopoverFromHost();
      } else if ((e.metaKey || e.ctrlKey) && e.key === ",") {
        e.preventDefault();
        void showMainWindowFromHost("settings");
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "q") {
        e.preventDefault();
        void quitAppFromHost();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const snapshot = React.useMemo(
    () =>
      deriveMenuBarSnapshot({
        connection,
        gateway,
        proxy,
        runtime,
        providers,
        agents,
        rules,
      }),
    [connection, gateway, proxy, runtime, providers, agents, rules],
  );

  const trayMode = React.useMemo(
    () =>
      deriveTrayMode({
        connection,
        gateway,
        proxy,
        runtime,
        rules,
        ingress,
        agents,
        reconnecting,
      }),
    [connection, gateway, proxy, runtime, rules, ingress, agents, reconnecting],
  );

  React.useEffect(() => {
    void updateTrayTooltipFromHost(snapshot.tooltip);
  }, [snapshot.tooltip]);

  React.useEffect(() => {
    void syncTrayStateFromHost(trayMode, reduceMotion);
  }, [trayMode, reduceMotion]);

  React.useEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const syncSize = () => {
      const h = el.getBoundingClientRect().height;
      if (h > 0) void resizeMenubarPopoverFromHost(h);
    };
    syncSize();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(syncSize);
    ro.observe(el);
    return () => ro.disconnect();
  }, [snapshot.incident]);

  const isTransitioning = snapshot.iconState === "transitioning" || reconnecting;
  const proxySwitchDisabled =
    !snapshot.proxyTakenOver && (connection !== "open" || gateway.status === "starting");
  const hasDefaultRule = rules.some((r) => r.origin === "default");

  const handleProxySwitch = (nextChecked: boolean) => {
    if (nextChecked) {
      setTakeover(true);
    } else {
      restoreProxy();
    }
  };

  const handleReconnect = async () => {
    setReconnecting(true);
    try {
      await refreshBridgeFromHost();
      await refreshAll();
    } finally {
      setReconnecting(false);
    }
  };

  return (
    <div ref={rootRef} className="w-[324px] bg-transparent px-2 pt-[7px] pb-3 select-none">
      <div
        role="dialog"
        aria-label="QioQio macOS Menu Bar"
        className="relative"
      >
        {/* Native macOS top caret */}
        <div
          aria-hidden="true"
          className="absolute -top-[5px] left-1/2 h-2.5 w-2.5 -translate-x-1/2 rotate-45 rounded-[1.5px] border-t border-l border-zinc-300/85 bg-[#F7F8FA] dark:border-white/[0.14] dark:bg-[#1B1F27]"
        />

        <div className="relative rounded-xl border border-zinc-300/85 bg-[#F7F8FA]/98 p-2 shadow-[0_10px_28px_-8px_rgba(0,0,0,0.22),0_3px_10px_-3px_rgba(0,0,0,0.08)] backdrop-blur-xl dark:border-white/[0.13] dark:bg-[#1B1F27]/98 dark:shadow-[0_14px_34px_-8px_rgba(0,0,0,0.72)]">
          {/* 1. Brand & Concise Runtime Status */}
          <div className="flex items-center gap-2.5 px-2 py-2">
            <QioLogo size={24} className="rounded-[6px]" />
            <div className="min-w-0 flex-1">
              <div className="text-[13px] leading-tight font-semibold text-zinc-900 dark:text-zinc-100">
                QioQio
              </div>
              <div
                className={cn(
                  "mt-0.5 flex items-center gap-1.5 truncate text-[11.5px] leading-tight",
                  toneText(snapshot.compactStatusTone),
                )}
              >
                <span
                  className={cn(
                    "size-1.5 shrink-0 rounded-full",
                    toneDot(snapshot.compactStatusTone),
                    isTransitioning && "animate-pulse",
                  )}
                />
                <span className="truncate">{snapshot.compactStatusSummary}</span>
              </div>
            </div>
          </div>

          {/* 2. Dynamic Incident & Recovery Actions (only on offline/anomaly) */}
          {snapshot.incident && (
            <div
              className={cn(
                "mx-1 mb-1.5 rounded-lg px-2.5 py-2",
                snapshot.incident.severity === "error"
                  ? "bg-red-500/[0.085] dark:bg-red-500/[0.14]"
                  : "bg-amber-500/[0.1] dark:bg-amber-500/[0.14]",
              )}
            >
              <div className="flex items-start gap-2">
                {snapshot.incident.severity === "error" ? (
                  <ShieldAlert className="mt-0.5 size-3.5 shrink-0 text-red-600 dark:text-red-400" />
                ) : (
                  <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
                )}
                <div className="min-w-0 flex-1">
                  <div
                    className={cn(
                      "text-[11.5px] leading-snug font-semibold",
                      snapshot.incident.severity === "error"
                        ? "text-red-800 dark:text-red-300"
                        : "text-amber-900 dark:text-amber-200",
                    )}
                  >
                    {snapshot.incident.title}
                  </div>
                  <p className="mt-0.5 line-clamp-2 text-[11px] leading-snug text-zinc-600 dark:text-zinc-300">
                    {snapshot.incident.detail}
                  </p>

                  <div className="mt-2 flex flex-wrap items-center gap-1.5">
                    {snapshot.incident.canIndependentRestore && (
                      <button
                        type="button"
                        onClick={() => restoreProxy()}
                        className="inline-flex h-[26px] cursor-pointer items-center gap-1 rounded-md bg-amber-600 px-2 text-[11px] font-medium text-white transition-colors hover:bg-amber-700 dark:bg-amber-500 dark:text-zinc-950 dark:hover:bg-amber-400"
                      >
                        <RotateCcw className="size-3" />
                        <span>紧急恢复代理</span>
                      </button>
                    )}

                    {snapshot.incident.isOffline ? (
                      <button
                        type="button"
                        disabled={reconnecting}
                        onClick={() => void handleReconnect()}
                        className="inline-flex h-[26px] cursor-pointer items-center gap-1 rounded-md bg-zinc-900 px-2 text-[11px] font-medium text-white transition-colors hover:bg-zinc-800 disabled:opacity-50 dark:bg-white/[0.14] dark:hover:bg-white/[0.2]"
                      >
                        <RefreshCw className={cn("size-3", reconnecting && "animate-spin")} />
                        <span>重新连接</span>
                      </button>
                    ) : (
                      <button
                        type="button"
                        disabled={checks.running}
                        onClick={() => {
                          runChecks();
                          void showMainWindowFromHost("diagnostics");
                        }}
                        className="inline-flex h-[26px] cursor-pointer items-center gap-1 rounded-md bg-white/85 px-2 text-[11px] font-medium text-zinc-800 transition-colors hover:bg-white disabled:opacity-50 dark:bg-white/[0.08] dark:text-zinc-100 dark:hover:bg-white/[0.14]"
                      >
                        <Stethoscope className="size-3" />
                        <span>检测网络</span>
                      </button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          )}

          <div className="my-1 border-t border-zinc-200/80 dark:border-white/[0.08]" />

          {/* 3. System Proxy Takeover Switch */}
          <div className="flex items-center justify-between gap-3 px-2 py-2">
            <span className="text-[12.5px] font-medium text-zinc-800 dark:text-zinc-100">
              系统代理接管
            </span>
            <Switch
              checked={snapshot.proxyTakenOver}
              disabled={proxySwitchDisabled}
              onChange={handleProxySwitch}
              label="系统代理接管"
            />
          </div>

          {/* 4. Global Traffic Policy Segmented Switcher */}
          <div className="space-y-1.5 px-2 pt-1 pb-2">
            <div className="text-[11.5px] text-zinc-500 dark:text-zinc-400">全局流量策略</div>
            <SegmentedControl<GlobalTrafficPolicy>
              ariaLabel="全局流量策略"
              compact
              fullWidth
              value={snapshot.trafficPolicy}
              onChange={(next) => {
                if (!hasDefaultRule || connection !== "open") return;
                setDefaultAction(defaultActionForTrafficPolicy(next));
              }}
              options={[
                { value: "normal_routing", label: "正常路由" },
                { value: "llm_passthrough", label: "LLM 直通" },
                { value: "full_bypass", label: "完全绕过" },
              ]}
            />
          </div>

          <div className="my-1 border-t border-zinc-200/80 dark:border-white/[0.08]" />

          {/* 5. Native macOS Menu Actions */}
          <div className="space-y-0.5">
            <button
              type="button"
              onClick={() => void showMainWindowFromHost("home")}
              className="flex h-8 w-full cursor-pointer items-center justify-between rounded-lg px-2 text-[12.5px] text-zinc-800 transition-colors hover:bg-zinc-900/[0.06] dark:text-zinc-100 dark:hover:bg-white/[0.08]"
            >
              <span className="flex items-center gap-2">
                <ExternalLink className="size-3.5 text-zinc-500 dark:text-zinc-400" />
                <span>打开 QioQio</span>
              </span>
            </button>

            <button
              type="button"
              onClick={() => void showMainWindowFromHost("settings")}
              className="flex h-8 w-full cursor-pointer items-center justify-between rounded-lg px-2 text-[12.5px] text-zinc-800 transition-colors hover:bg-zinc-900/[0.06] dark:text-zinc-100 dark:hover:bg-white/[0.08]"
            >
              <span className="flex items-center gap-2">
                <Settings className="size-3.5 text-zinc-500 dark:text-zinc-400" />
                <span>偏好设置...</span>
              </span>
              <span className="font-mono text-[10.5px] text-zinc-400 dark:text-zinc-500">⌘,</span>
            </button>

            <div className="my-1 border-t border-zinc-200/80 dark:border-white/[0.08]" />

            <button
              type="button"
              onClick={() => void quitAppFromHost()}
              className="flex h-8 w-full cursor-pointer items-center justify-between rounded-lg px-2 text-[12.5px] text-zinc-700 transition-colors hover:bg-red-500/10 hover:text-red-600 dark:text-zinc-200 dark:hover:text-red-400"
            >
              <span className="flex items-center gap-2">
                <LogOut className="size-3.5 opacity-75" />
                <span>退出 QioQio</span>
              </span>
              <span className="font-mono text-[10.5px] opacity-55">⌘Q</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
