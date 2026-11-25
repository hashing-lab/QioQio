import * as React from "react";
import { useQio, cleanupLegacyPersist } from "@/store/useQio";
import { connectRuntime, refreshAll } from "@/store/serverSync";
import { TooltipProvider } from "@/components/ui/controls";
import { windowRef } from "@/components/ui/window-ref";
import { ClosedView } from "@/components/shell/ClosedView";
import { Sidebar, SidebarToggleButton, NAV } from "@/components/shell/Sidebar";
import { AppErrorBoundary } from "@/components/shell/AppErrorBoundary";
import { Toolbar } from "@/components/shell/Toolbar";
import { IncidentBanner } from "@/components/shell/IncidentBanner";
import { Toasts } from "@/components/shell/Toasts";
import { CommandPalette } from "@/components/shell/CommandPalette";
import { LayoutContext, layoutFor, useElementWidth } from "@/components/shell/layout";
import { useWindowChrome } from "@/components/shell/windowChrome";
import { RequestDrawer } from "@/components/requests/RequestDrawer";
import { AddAgentDialog, EditAgentDialog } from "@/components/agents/AgentDialog";
import { Onboarding } from "@/onboarding/Onboarding";
import { Home } from "@/pages/Home";
import { Traffic } from "@/pages/Traffic";
import { Routing } from "@/pages/Routing";
import { Providers } from "@/pages/Providers";
import { Agents } from "@/pages/Agents";
import { Capabilities } from "@/pages/Capabilities";
import { Diagnostics } from "@/pages/Diagnostics";
import { Settings } from "@/pages/Settings";
import { DesignNotes } from "@/pages/DesignNotes";
import { cn } from "@/lib/cn";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { setTrayVisibleFromHost } from "@/lib/api/bridge";
import { logAppInfo, logAppWarn } from "@/lib/diagnostics/appLogger";
import type { Page } from "@/data/types";
import {
  buildAppHash,
  parseAppHash,
  type AgentsTab,
  type CapabilityTab,
  type NetworkTab,
  type ProvidersTab,
  type RoutingTab,
  type TrafficTab,
} from "@/core/hashRouting";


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
  agents: Agents,
  capabilities: Capabilities,
  traffic: Traffic,
  routing: Routing,
  providers: Providers,
  diagnostics: Diagnostics,
  settings: Settings,
  notes: DesignNotes,
};

const PAGE_TITLES: Record<Page, string> = {
  home: "总览",
  agents: "Agents",
  capabilities: "能力中心",
  traffic: "请求监控",
  routing: "路由规则",
  providers: "模型供应商",
  diagnostics: "网络与接入",
  settings: "偏好设置",
  notes: "设计说明",
};

function currentSubTab(s: {
  page: Page;
  agentsTab: AgentsTab;
  capabilitiesTab: CapabilityTab;
  trafficTab: TrafficTab;
  routingTab: RoutingTab;
  providersTab: ProvidersTab;
  networkTab: NetworkTab;
}): string | undefined {
  switch (s.page) {
    case "agents":
      return s.agentsTab;
    case "capabilities":
      return s.capabilitiesTab;
    case "traffic":
      return s.trafficTab;
    case "routing":
      return s.routingTab;
    case "providers":
      return s.providersTab;
    case "diagnostics":
      return s.networkTab;
    default:
      return undefined;
  }
}

export default function App() {
  useDarkMode();
  const windowState = useQio((s) => s.windowState);
  const menubarIcon = useQio((s) => s.settings.menubarIcon);

  React.useEffect(() => {
    void setTrayVisibleFromHost(menubarIcon);
  }, [menubarIcon]);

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

  // Hash sync with sub-tabs + Back/Forward navigation + document.title (works under file:// and Vite).
  React.useEffect(() => {
    let applyingFromHash = false;
    const syncTitle = (p: Page) => {
      document.title = `QioQio · ${PAGE_TITLES[p] ?? p}`;
    };
    const applyFromHash = () => {
      const parsed = parseAppHash(location.hash);
      if (!parsed || !(parsed.page in PAGES)) {
        syncTitle(useQio.getState().page);
        return;
      }
      applyingFromHash = true;
      try {
        const patch: Record<string, unknown> = { page: parsed.page };
        if (parsed.subTab) {
          switch (parsed.page) {
            case "agents":
              patch.agentsTab = parsed.subTab as AgentsTab;
              break;
            case "capabilities":
              patch.capabilitiesTab = parsed.subTab as CapabilityTab;
              break;
            case "traffic":
              patch.trafficTab = parsed.subTab as TrafficTab;
              break;
            case "routing":
              patch.routingTab = parsed.subTab as RoutingTab;
              if (parsed.routingAdvancedTab) {
                patch.routingAdvancedTab = parsed.routingAdvancedTab;
              }
              break;
            case "providers":
              patch.providersTab = parsed.subTab as ProvidersTab;
              break;
            case "diagnostics":
              patch.networkTab = parsed.subTab as NetworkTab;
              break;
          }
        }
        useQio.setState(patch);
        syncTitle(parsed.page);
      } finally {
        applyingFromHash = false;
      }
    };

    applyFromHash();
    const unsubHydrate = useQio.persist.onFinishHydration(() => applyFromHash());
    window.addEventListener("hashchange", applyFromHash);
    window.addEventListener("popstate", applyFromHash);

    const unsub = useQio.subscribe((s, prev) => {
      const changed =
        s.page !== prev.page ||
        s.agentsTab !== prev.agentsTab ||
        s.capabilitiesTab !== prev.capabilitiesTab ||
        s.trafficTab !== prev.trafficTab ||
        s.routingTab !== prev.routingTab ||
        s.providersTab !== prev.providersTab ||
        s.networkTab !== prev.networkTab;
      if (!changed) return;
      syncTitle(s.page);
      if (applyingFromHash) return;
      const targetHash = buildAppHash(s.page, currentSubTab(s));
      if (location.hash !== targetHash) {
        try {
          history.pushState(null, "", targetHash);
        } catch {
          location.hash = targetHash;
        }
      }
    });

    return () => {
      unsubHydrate();
      window.removeEventListener("hashchange", applyFromHash);
      window.removeEventListener("popstate", applyFromHash);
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
      {windowState === "open" ? <AppWindow /> : <ClosedView />}
    </TooltipProvider>
  );
}

function AppWindow() {
  const page = useQio((s) => s.page);
  const connection = useQio((s) => s.connection);
  const sidebarCollapsed = useQio((s) => s.sidebarCollapsed);
  const toggleSidebar = useQio((s) => s.toggleSidebar);
  const chrome = useWindowChrome();
  const [ref, w] = useElementWidth<HTMLDivElement>();
  const layout = layoutFor(w);
  const [sidebarOverlay, setSidebarOverlay] = React.useState(false);
  // DesignNotes 是原型演示入口：生产构建隐藏（08_STAGE_7 B），仅 Demo/dev 模式可达。
  const effectivePage: Page = page === "notes" && !DEMO_MODE ? "home" : page;
  const PageComp = PAGES[effectivePage];
  React.useEffect(() => setSidebarOverlay(false), [page, layout.sidebar]);
  React.useEffect(() => {
    logAppInfo("nav.page", `active page=${effectivePage}`, { hash: location.hash });
  }, [effectivePage]);
  React.useEffect(() => {
    if (connection === "offline" || connection === "reconnecting") {
      logAppWarn("runtime.connection", `connection state=${connection}`);
    } else if (connection === "open") {
      logAppInfo("runtime.connection", "connection state=open");
    }
  }, [connection]);

  const isOverlayMode = layout.sidebar === "hidden";
  const dockedSidebarOpen = !isOverlayMode && !sidebarCollapsed;
  const sidebarOpen = isOverlayMode ? sidebarOverlay : dockedSidebarOpen;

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
        className={cn(
          "relative flex h-full w-full overflow-hidden text-fg",
          chrome.isDesktopTauri ? "bg-surface" : "shadow-win rounded-[12px]",
        )}
        style={undefined}
      >
        <LayoutContext.Provider value={layout}>
          <div
            data-tauri-drag-region="false"
            className={cn(
              "absolute top-0 z-[62] flex h-12 items-center",
              chrome.showTrafficLightInset ? "left-[84px]" : "left-3",
            )}
          >
            <SidebarToggleButton
              collapsed={!sidebarOpen}
              onClick={() => (isOverlayMode ? setSidebarOverlay((v) => !v) : toggleSidebar())}
            />
          </div>

          {!isOverlayMode && (
            <div
              aria-hidden={!dockedSidebarOpen}
              className={cn(
                "h-full shrink-0 overflow-hidden transition-[width,opacity] duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]",
                dockedSidebarOpen
                  ? chrome.showTrafficLightInset
                    ? "w-[224px] opacity-100"
                    : "w-[212px] opacity-100"
                  : "pointer-events-none w-0 opacity-0",
              )}
            >
              <Sidebar showTrafficLightInset={chrome.showTrafficLightInset} />
            </div>
          )}

          {isOverlayMode && sidebarOverlay && (
            <>
              <div
                className="absolute inset-0 z-[58] bg-black/10"
                onClick={() => setSidebarOverlay(false)}
              />
              <div className="shadow-pop qio-anim-drawer absolute inset-y-0 left-0 z-[59]">
                <Sidebar
                  showTrafficLightInset={chrome.showTrafficLightInset}
                  onNavigate={() => setSidebarOverlay(false)}
                />
              </div>
            </>
          )}
          <div className="flex min-w-0 flex-1 flex-col bg-surface">
            <Toolbar
              showTrafficLightInset={chrome.showTrafficLightInset}
              sidebarDockedOpen={dockedSidebarOpen}
            />
            {DEMO_MODE ? (
              <div className="bg-amber-100 px-4 py-1 text-xs text-amber-950" role="status">
                演示模式：界面数据和操作均为模拟，尚未连接本机网关。
              </div>
            ) : (
              connection !== "open" && <ConnectionBar state={connection} />
            )}
            <IncidentBanner />
            <main key={effectivePage} className="qio-anim-view min-h-0 flex-1">
              <AppErrorBoundary
                key={effectivePage}
                scope={`page:${effectivePage}`}
                onRecoverHome={() => useQio.getState().setPage("home")}
              >
                <PageComp />
              </AppErrorBoundary>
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
      ? "后台服务未连接"
      : state === "connecting"
        ? "正在连接后台服务…"
        : "与后台服务连接中断，正在重连…";
  return (
    <div
      role="status"
      className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-warn/20 bg-warn-soft px-4 py-1 text-xs text-warn"
    >
      <span>{label}</span>
      <button
        className="underline underline-offset-2 hover:opacity-80"
        onClick={() => void refreshAll()}
      >
        重试
      </button>
    </div>
  );
}
