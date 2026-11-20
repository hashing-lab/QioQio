import * as React from "react";
import { useQio } from "@/store/useQio";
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

  React.useEffect(() => {
    const t = window.setInterval(() => useQio.getState().tick(), 1000);
    return () => clearInterval(t);
  }, []);

  // Keep multiple open copies of the prototype in sync (mirrors a single shared daemon config).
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
    const fromHash = () => {
      const h = location.hash.replace("#", "") as Page;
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
  const [ref, w] = useElementWidth<HTMLDivElement>();
  const layout = layoutFor(w);
  const [sidebarOverlay, setSidebarOverlay] = React.useState(false);
  const PageComp = PAGES[page];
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
            <div className="bg-amber-100 px-4 py-1 text-xs text-amber-950" role="status">演示模式：界面数据和操作均为模拟，尚未连接本机网关。</div>
            <IncidentBanner />
            <main key={page} className="qq-fade-in min-h-0 flex-1">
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
