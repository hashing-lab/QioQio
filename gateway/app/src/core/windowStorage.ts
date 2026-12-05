import type { StateStorage } from "zustand/middleware";

/**
 * 仅允许主窗口读写 UI 暂态持久化存储（localStorage）。
 * 次级/菜单栏 WebView（window=menubar）不得读取或覆写主窗口的页面导航暂态，
 * 避免后台窗口收到 SSE 状态同步时将过期 page 写回并劫持主窗口路由。
 */
export function createWindowScopedStorage(
  isSecondaryWindow: () => boolean,
  getBackingStorage: () => Storage | null = () =>
    typeof localStorage !== "undefined" ? localStorage : null,
): StateStorage {
  const safeGetStorage = (): Storage | null => {
    try {
      return getBackingStorage();
    } catch {
      return null;
    }
  };

  return {
    getItem: (k) => {
      if (isSecondaryWindow()) return null;
      try {
        return safeGetStorage()?.getItem(k) ?? null;
      } catch {
        return null;
      }
    },
    setItem: (k, v) => {
      if (isSecondaryWindow()) return;
      try {
        const storage = safeGetStorage();
        if (!storage) return;
        if (storage.getItem(k) !== v) storage.setItem(k, v);
      } catch {
        /* storage unavailable (file:// in some browsers) */
      }
    },
    removeItem: (k) => {
      if (isSecondaryWindow()) return;
      try {
        safeGetStorage()?.removeItem(k);
      } catch {
        /* ignore */
      }
    },
  };
}
