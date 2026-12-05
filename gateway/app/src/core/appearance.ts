import * as React from "react";
import { isMenubarWindow } from "@/lib/api/bridge";
import { useQio } from "@/store/useQio";

export type Appearance = "system" | "light" | "dark" | "cream";
export type ResolvedTheme = "light" | "dark" | "cream";

export const APPEARANCE_STORAGE_KEY = "qioqio-appearance-cache-v1";

export const APPEARANCE_OPTIONS: readonly { value: Appearance; label: string }[] = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
  { value: "cream", label: "奶油" },
] as const;

export function isAppearance(v: unknown): v is Appearance {
  return v === "system" || v === "light" || v === "dark" || v === "cream";
}

export function resolveTheme(appearance: Appearance, systemPrefersDark: boolean): ResolvedTheme {
  if (appearance === "cream") return "cream";
  if (appearance === "dark") return "dark";
  if (appearance === "light") return "light";
  return systemPrefersDark ? "dark" : "light";
}

export function readCachedAppearance(
  storage?: Pick<Storage, "getItem"> | null,
): Appearance | null {
  try {
    const store =
      storage !== undefined
        ? storage
        : typeof localStorage !== "undefined"
          ? localStorage
          : null;
    const raw = store?.getItem(APPEARANCE_STORAGE_KEY);
    return isAppearance(raw) ? raw : null;
  } catch {
    return null;
  }
}

export function writeCachedAppearance(
  appearance: Appearance,
  storage?: Pick<Storage, "setItem"> | null,
  options?: { skipMenubarGuard?: boolean },
): void {
  if (!options?.skipMenubarGuard && isMenubarWindow()) return;
  try {
    const store =
      storage !== undefined
        ? storage
        : typeof localStorage !== "undefined"
          ? localStorage
          : null;
    if (!store) return;
    store.setItem(APPEARANCE_STORAGE_KEY, appearance);
  } catch {
    /* ignore storage errors */
  }
}

export function applyThemeToDom(theme: ResolvedTheme, root?: HTMLElement | null): void {
  const target =
    root !== undefined
      ? root
      : typeof document !== "undefined"
        ? document.documentElement
        : null;
  if (!target) return;
  target.classList.toggle("dark", theme === "dark");
  target.classList.toggle("cream", theme === "cream");
  target.dataset.theme = theme;
}

const storageListeners = new Set<() => void>();
let cachedAppearanceSnapshot: Appearance | null = readCachedAppearance();

function getSystemPrefersDark(): boolean {
  if (typeof window === "undefined") return false;
  return window.matchMedia?.("(prefers-color-scheme: dark)").matches ?? false;
}

function notifyStorageListeners(): void {
  for (const listener of storageListeners) {
    listener();
  }
}

function subscribeStorage(listener: () => void): () => void {
  storageListeners.add(listener);
  return () => {
    storageListeners.delete(listener);
  };
}

function getCachedSnapshot(): Appearance | null {
  return cachedAppearanceSnapshot;
}

/**
 * Applies the cached appearance immediately at startup to prevent cold-start flashes
 * and keeps secondary windows (such as the menubar popover) synchronized across storage events.
 */
export function initAppearanceSync(): () => void {
  const cached = readCachedAppearance();
  cachedAppearanceSnapshot = cached;
  if (cached) {
    applyThemeToDom(resolveTheme(cached, getSystemPrefersDark()));
  }

  if (typeof window === "undefined") {
    return () => {};
  }

  const onStorage = (e: StorageEvent) => {
    if (e.key !== APPEARANCE_STORAGE_KEY) return;
    const next = isAppearance(e.newValue) ? e.newValue : null;
    cachedAppearanceSnapshot = next;
    if (next) {
      applyThemeToDom(resolveTheme(next, getSystemPrefersDark()));
    }
    notifyStorageListeners();
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

/**
 * Resolves the active theme for the current window, applies DOM classes synchronously,
 * and caches the authoritative setting from the main window.
 */
export function useAppearanceTheme(): ResolvedTheme {
  const storeAppearance = useQio((s) => s.settings.appearance);
  const connection = useQio((s) => s.connection);
  const cachedAppearance = React.useSyncExternalStore(
    subscribeStorage,
    getCachedSnapshot,
    () => null,
  );
  const [sysDark, setSysDark] = React.useState(getSystemPrefersDark);

  React.useEffect(() => {
    const mq = window.matchMedia?.("(prefers-color-scheme: dark)");
    if (!mq) return;
    const onChange = () => setSysDark(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // During cold start before the daemon connection opens, keep the last cached appearance
  // so we never flash back to the default "system" theme.
  const effectiveAppearance: Appearance =
    connection !== "open" && storeAppearance === "system" && cachedAppearance
      ? cachedAppearance
      : isMenubarWindow() && cachedAppearance
        ? cachedAppearance
        : storeAppearance;

  const theme = resolveTheme(effectiveAppearance, sysDark);

  React.useLayoutEffect(() => {
    applyThemeToDom(theme);
    if (connection === "open" && !isMenubarWindow()) {
      cachedAppearanceSnapshot = storeAppearance;
      writeCachedAppearance(storeAppearance);
    }
  }, [theme, connection, storeAppearance]);

  return theme;
}
