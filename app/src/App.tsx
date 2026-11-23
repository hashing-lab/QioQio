import * as React from "react";
import { useQio, cleanupLegacyPersist } from "@/store/useQio";
import { connectRuntime, refreshAll } from "@/store/serverSync";
import { TooltipProvider } from "@/components/ui/controls";
import { windowRef } from "@/components/ui/window-ref";
import { ClosedView } from "@/components/shell/ClosedView";
import { Sidebar, NAV } from "@/components/shell/Sidebar";
import { Toolbar } from "@/components/shell/Toolbar";
import { IncidentBanner } from "@/components/shell/IncidentBanner";
import { Toasts } from "@/components/shell/Toasts";
import { CommandPalette } from "@/components/shell/CommandPalette";
import { LayoutContext, layoutFor, useElementWidth } from "@/components/shell/layout";
import { RequestDrawer } from "@/components/requests/RequestDrawer";
import { AddAgentDialog, EditAgentDialog } from "@/components/agents/AgentDialog";
import { Onboarding } from "@/onboarding/Onboarding";
import { Home } from "@/pages/Home";
import { Traffic } from "@/pages/Traffic";
import { Routing } from "@/pages/Routing";
import { Providers } from "@/pages/Providers";
import { Agents } from "@/pages/Agents";
import { Diagnostics } from "@/pages/Diagnostics";
import { Settings } from "@/pages/Settings";
import { DesignNotes } from "@/pages/DesignNotes";
import { cn } from "@/lib/cn";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import type { Page } from "@/data/types";


function useDarkMode() {
  const appearance = useQio((s) => s.settings.appearance);
  const [sysDark, setSysDark] = React.useState(
    () => window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? false,
  );
  React.useEffect(() => {
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    if (!mq) return;
    const f = () => setSysDark(mq.matches);
    mq.addEventListener("change", f);
    return () => mq.removeEventListener("change", f);
  }, []);
  const dark = appearance === "dark" || (appearance === "system" && sysDark);
  React.useLayoutEffect(() => {
    document.documentElement.classList.toggle("dark", dark);
  }, [dark]);
  return dark;
}

const PAGES: Record<Page, React.ComponentType> = {
  home: Home,
  traffic: Traffic,
  routing: Routing,
  providers: Providers,
  agents: Agents,
  diagnostics: Diagnostics,
  settings: Settings,
  notes: DesignNotes,
};

export default function App() {
  const dark = useDarkMode();
  const windowState = useQio((s) => s.windowState);

  // 数据源装配（00-ui-migration-map.md §1「tick 删除，改 SSE 驱动」）：
  // - 生产：SSE /api/events 增量驱动 + REST 拉取（store/serverSync.ts）；此处只剩 UI 时钟。
  // - Demo（VITE_DEMO_MODE=1）：动态加载模拟器；生产构建该分支被静态消除。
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

  // UI 时钟：仅驱动「x 分钟前」等相对时间渲染，与业务数据无关。
  React.useEffect(() => {
    const t = window.setInterval(() => useQio.getState().setNow(), 1000);
    return () => clearInterval(t);
  }, []);

  // Keep multiple open copies of the prototype in sync (UI 暂态跨窗口同步；业务状态已在 daemon)。
  React.useEffect(() => {
    const onStorage = (e: StorageEvent) => {
      if (e.key === useQio.persist.getOptions().name) void useQio.persist.rehydrate();
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  // First launch: show onboarding once persisted state is known.
  React.useEffect(() => {
    const open = () => !useQio.getState().onboarded && useQio.getState().setOnboarding(true);
    if (useQio.persist.hasHydrated()) open();
    else return useQio.persist.onFinishHydration(open);
  }, []);

  // Hash sync (works under file://).
  React.useEffect(() => {
    const HASH_ALIASES: Record<string, Page> = {
      overview: "home",
      requests: "traffic",
      network: "diagnostics",
    };
    const fromHash = () => {
      const raw = location.hash.replace("#", "");
      const h = (HASH_ALIASES[raw] ?? raw) as Page;
      if (h && h in PAGES) useQio.setState({ page: h });
    };
    fromHash();
    window.addEventListener("hashchange", fromHash);
    const unsub = useQio.subscribe((s, prev) => {
      if (s.page !== prev.page) {
        try {
          history.replaceState(null, "", "#" + s.page);
        } catch {
          /* ignore */
        }
      }
    });
    return () => {
      window.removeEventListener("hashchange", fromHash);
      unsub();
    };
  }, []);

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const s = useQio.getState();
      if (!(e.metaKey || e.ctrlKey) || s.windowState !== "open") return;
      const k = e.key.toLowerCase();
      if (k === "k") {
        e.preventDefault();
        s.setPalette(!s.paletteOpen);
      } else if (k === ",") {
        e.preventDefault();
        s.setPage("settings");
      } else {
        const n = NAV.find((x) => x.key === k);
        if (n) {
          e.preventDefault();
          s.setPage(n.page);
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  return (
    <TooltipProvider delay={400}>
      {windowState === "open" ? <AppWindow dark={dark} /> : <ClosedView />}
    </TooltipProvider>
  );
}

function AppWindow({ dark }: { dark: boolean }) {
  const page = useQio((s) => s.page);
  const connection = useQio((s) => s.connection);
  const [ref, w] = useElementWidth<HTMLDivElement>();
  const layout = layoutFor(w);
  const [sidebarOverlay, setSidebarOverlay] = React.useState(false);
  // DesignNotes 是原型演示入口：生产构建隐藏（08_STAGE_7 B），仅 Demo/dev 模式可达。
  const effectivePage: Page = page === "notes" && !DEMO_MODE ? "home" : page;
  const PageComp = PAGES[effectivePage];
  React.useEffect(() => setSidebarOverlay(false), [page, layout.sidebar]);

  return (
    <div
      className={cn(
        "fixed inset-0 flex items-center justify-center",
        "p-0",
      )}
    >
      <div
        ref={(el) => {
          (ref as React.MutableRefObject<HTMLDivElement | null>).current = el;
          windowRef.current = el;
        }}
        className="shadow-win relative flex h-full w-full overflow-hidden rounded-[12px] text-fg"
        style={undefined}
      >
        <LayoutContext.Provider value={layout}>
          {layout.sidebar !== "hidden" && <Sidebar mode={layout.sidebar} />}
          {layout.sidebar === "hidden" && sidebarOverlay && (
            <>
              <div
                className="absolute inset-0 z-[58] bg-black/10"
                onClick={() => setSidebarOverlay(false)}
              />
              <div className="shadow-pop absolute inset-y-0 left-0 z-[59] qq-fade-in">
                <Sidebar mode="full" onNavigate={() => setSidebarOverlay(false)} />
              </div>
            </>
          )}
          <div className="flex min-w-0 flex-1 flex-col bg-surface">
            <Toolbar onToggleSidebar={() => setSidebarOverlay((v) => !v)} dark={dark} />
            {DEMO_MODE ? (
              <div className="bg-amber-100 px-4 py-1 text-xs text-amber-950" role="status">
                演示模式：界面数据和操作均为模拟，尚未连接本机网关。
              </div>
            ) : (
              connection !== "open" && <ConnectionBar state={connection} />
            )}
            <IncidentBanner />
            <main key={effectivePage} className="qq-fade-in min-h-0 flex-1">
              <PageComp />
            </main>
          </div>
          <RequestDrawer />
          <CommandPalette />
          <AddAgentDialog />
          <EditAgentDialog />
          <Onboarding />
          <Toasts />
        </LayoutContext.Provider>
      </div>
    </div>
  );
}

/** 未连接后台服务时的真实状态条（不显示假绿灯；migration map §2.3 判收）。 */
function ConnectionBar({ state }: { state: "connecting" | "reconnecting" | "offline" }) {
  const label =
    state === "offline"
      ? "后台服务未运行或不可达"
      : state === "connecting"
        ? "正在连接后台服务…"
        : "与后台服务的连接中断，正在重连…";
  return (
    <div
      role="status"
      className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-warn/20 bg-warn-soft px-4 py-1 text-xs text-warn"
    >
      <span>{label}（Control API 127.0.0.1:18082 · 界面不显示模拟数据）</span>
      <button
        className="underline underline-offset-2 hover:opacity-80"
        onClick={() => void refreshAll()}
      >
        重试
      </button>
    </div>
  );
}
