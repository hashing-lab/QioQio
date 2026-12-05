import * as React from "react";
import { DEFAULT_FONT_SCALE_NUMBER } from "./fontScaleCss";

export const FONT_SCALE_STORAGE_KEY = "qioqio-font-scale-v1";
export const BASE_BODY_FONT_PX = 13;

export type FontSizePreset = "compact" | "standard" | "large" | "xlarge";

export type FontSizeOption = {
  id: FontSizePreset;
  label: string;
  scale: number;
  bodyPx: number;
  summary: string;
};

export const DEFAULT_FONT_SIZE_PRESET: FontSizePreset = "standard";

export const FONT_SIZE_PRESETS: readonly FontSizeOption[] = [
  {
    id: "compact",
    label: "紧凑",
    scale: 0.94,
    bodyPx: 12,
    summary: "94% · 高密度（正文 10.5–12px）",
  },
  {
    id: "standard",
    label: "标准",
    scale: DEFAULT_FONT_SCALE_NUMBER,
    bodyPx: 13.5,
    summary: "104% · 标准桌面密度（正文 11.5–13.5px）",
  },
  {
    id: "large",
    label: "较大",
    scale: 1.16,
    bodyPx: 15,
    summary: "116% · 舒适放大（正文 13–15px）",
  },
  {
    id: "xlarge",
    label: "特大",
    scale: 1.28,
    bodyPx: 17,
    summary: "128% · 醒目放大（正文 14–17px）",
  },
] as const;

const listeners = new Set<() => void>();
let currentPreset: FontSizePreset = readFontSizePreset();

export function isFontSizePreset(v: unknown): v is FontSizePreset {
  return v === "compact" || v === "standard" || v === "large" || v === "xlarge";
}

export function getFontSizeOption(preset: FontSizePreset): FontSizeOption {
  return (
    FONT_SIZE_PRESETS.find((opt) => opt.id === preset) ??
    FONT_SIZE_PRESETS.find((opt) => opt.id === DEFAULT_FONT_SIZE_PRESET)!
  );
}

export function readFontSizePreset(
  storage?: Pick<Storage, "getItem"> | null,
): FontSizePreset {
  try {
    const store =
      storage !== undefined
        ? storage
        : typeof localStorage !== "undefined"
          ? localStorage
          : null;
    const raw = store?.getItem(FONT_SCALE_STORAGE_KEY);
    return isFontSizePreset(raw) ? raw : DEFAULT_FONT_SIZE_PRESET;
  } catch {
    return DEFAULT_FONT_SIZE_PRESET;
  }
}

export function applyFontSizePresetToDom(
  preset: FontSizePreset,
  root?: HTMLElement | null,
): void {
  const target =
    root !== undefined
      ? root
      : typeof document !== "undefined"
        ? document.documentElement
        : null;
  if (!target) return;
  const opt = getFontSizeOption(preset);
  target.style.setProperty("--qq-font-scale", String(opt.scale));
  target.dataset.fontSize = opt.id;
}

function notifyListeners(): void {
  for (const listener of listeners) {
    listener();
  }
}

export function getFontSizePreset(): FontSizePreset {
  return currentPreset;
}

export function setFontSizePreset(preset: FontSizePreset): void {
  const next = isFontSizePreset(preset) ? preset : DEFAULT_FONT_SIZE_PRESET;
  currentPreset = next;
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(FONT_SCALE_STORAGE_KEY, next);
    }
  } catch {
    /* ignore storage errors */
  }
  applyFontSizePresetToDom(next);
  notifyListeners();
}

export function resetFontSizePreset(): void {
  setFontSizePreset(DEFAULT_FONT_SIZE_PRESET);
}

/**
 * Applies the persisted font scale preset immediately and keeps main/menubar windows synchronized.
 */
export function initFontSizeSync(): () => void {
  const initial = readFontSizePreset();
  currentPreset = initial;
  applyFontSizePresetToDom(initial);

  if (typeof window === "undefined") {
    return () => {};
  }

  const onStorage = (e: StorageEvent) => {
    if (e.key !== FONT_SCALE_STORAGE_KEY) return;
    const next = isFontSizePreset(e.newValue) ? e.newValue : DEFAULT_FONT_SIZE_PRESET;
    if (next !== currentPreset) {
      currentPreset = next;
      applyFontSizePresetToDom(next);
      notifyListeners();
    }
  };
  window.addEventListener("storage", onStorage);
  return () => window.removeEventListener("storage", onStorage);
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useFontSizePreset(): [FontSizePreset, (next: FontSizePreset) => void] {
  const preset = React.useSyncExternalStore(subscribe, getFontSizePreset, () => DEFAULT_FONT_SIZE_PRESET);
  return [preset, setFontSizePreset];
}
