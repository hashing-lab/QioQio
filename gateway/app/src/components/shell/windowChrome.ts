import * as React from "react";
import { getBridge, type BridgeConfig } from "@/lib/api/bridge";

/** macOS 18px 起始 + 三个原生信号灯（约 52px）+ 右侧间距，共计预留 84px 安全区。 */
export const MACOS_TRAFFIC_LIGHT_INSET_PX = 84;

export type WindowChromeState = {
  isDesktopTauri: boolean;
  isMacOverlay: boolean;
  isFullscreen: boolean;
  showTrafficLightInset: boolean;
};

export function hasMacOverlayTitlebar(bridge?: BridgeConfig): boolean {
  return bridge?.overlayTitlebar === true;
}

export function shouldReserveTrafficLightSpace(isMacOverlay: boolean, isFullscreen: boolean): boolean {
  return isMacOverlay && !isFullscreen;
}

export function isDesktopTauriEnv(bridge?: BridgeConfig): boolean {
  return (
    Boolean(bridge?.platform) ||
    (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window)
  );
}

/**
 * 感知桌面宿主环境与 macOS 原生全屏状态：
 * - 普通窗口显示原生红黄绿信号灯，顶部左侧自动预留安全区；
 * - 原生全屏下系统自动隐藏/收起窗口栏内的信号灯，同步收起左侧预留间距并在退出全屏后恢复。
 */
export function useWindowChrome(): WindowChromeState {
  const bridge = getBridge();
  const isDesktopTauri = isDesktopTauriEnv(bridge);
  const isMacOverlay = hasMacOverlayTitlebar(bridge);
  const [isFullscreen, setIsFullscreen] = React.useState(false);

  React.useEffect(() => {
    if (!isMacOverlay) {
      setIsFullscreen(false);
      return;
    }

    let cancelled = false;
    let settleTimer: number | undefined;

    const syncFullscreen = async () => {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        const next = await getCurrentWindow().isFullscreen();
        if (!cancelled) {
          setIsFullscreen(next);
        }
      } catch {
        if (!cancelled) {
          setIsFullscreen(false);
        }
      }
    };

    const onResize = () => {
      void syncFullscreen();
      window.clearTimeout(settleTimer);
      settleTimer = window.setTimeout(() => {
        void syncFullscreen();
      }, 120);
    };

    void syncFullscreen();
    window.addEventListener("resize", onResize);
    return () => {
      cancelled = true;
      window.clearTimeout(settleTimer);
      window.removeEventListener("resize", onResize);
    };
  }, [isMacOverlay]);

  return {
    isDesktopTauri,
    isMacOverlay,
    isFullscreen,
    showTrafficLightInset: shouldReserveTrafficLightSpace(isMacOverlay, isFullscreen),
  };
}
