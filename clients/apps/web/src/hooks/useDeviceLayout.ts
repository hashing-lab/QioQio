import { useCallback, useEffect, useState } from "react";

export type DeviceLayout = "desktop" | "mobile";
export type LayoutOverride = "auto" | "desktop" | "mobile";

const LAYOUT_STORAGE_KEY = "qioqio_layout_override_v1";
const MOBILE_BREAKPOINT_PX = 768;

export function resolveDeviceLayout(
  viewportWidth: number,
  isCoarsePointer: boolean,
  isNoHover: boolean,
  override: LayoutOverride
): DeviceLayout {
  if (override === "desktop" || override === "mobile") {
    return override;
  }
  if (viewportWidth < MOBILE_BREAKPOINT_PX || isCoarsePointer || isNoHover) {
    return "mobile";
  }
  return "desktop";
}

function readStoredOverride(): LayoutOverride {
  try {
    const raw = window.localStorage.getItem(LAYOUT_STORAGE_KEY);
    if (raw === "desktop" || raw === "mobile" || raw === "auto") {
      return raw;
    }
  } catch {
    // Ignore storage access errors.
  }
  return "auto";
}

function matchQuery(query: string): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia(query).matches;
}

export interface UseDeviceLayoutResult {
  layout: DeviceLayout;
  override: LayoutOverride;
  setOverride: (next: LayoutOverride) => void;
  cycleOverride: () => void;
  viewportWidth: number;
  isCoarsePointer: boolean;
}

export function useDeviceLayout(): UseDeviceLayoutResult {
  const [override, setOverrideState] = useState<LayoutOverride>(() => readStoredOverride());
  const [viewportWidth, setViewportWidth] = useState<number>(() =>
    typeof window !== "undefined" ? window.innerWidth : 1280
  );
  const [isCoarsePointer, setIsCoarsePointer] = useState<boolean>(() =>
    matchQuery("(pointer: coarse)")
  );
  const [isNoHover, setIsNoHover] = useState<boolean>(() => matchQuery("(hover: none)"));

  useEffect(() => {
    if (typeof window === "undefined") return;

    const handleResize = () => {
      setViewportWidth(window.innerWidth);
    };

    const coarseMq =
      typeof window.matchMedia === "function" ? window.matchMedia("(pointer: coarse)") : null;
    const hoverMq =
      typeof window.matchMedia === "function" ? window.matchMedia("(hover: none)") : null;

    const handleCoarseChange = () => setIsCoarsePointer(coarseMq?.matches ?? false);
    const handleHoverChange = () => setIsNoHover(hoverMq?.matches ?? false);

    window.addEventListener("resize", handleResize);
    coarseMq?.addEventListener?.("change", handleCoarseChange);
    hoverMq?.addEventListener?.("change", handleHoverChange);

    return () => {
      window.removeEventListener("resize", handleResize);
      coarseMq?.removeEventListener?.("change", handleCoarseChange);
      hoverMq?.removeEventListener?.("change", handleHoverChange);
    };
  }, []);

  const setOverride = useCallback((next: LayoutOverride) => {
    setOverrideState(next);
    try {
      window.localStorage.setItem(LAYOUT_STORAGE_KEY, next);
    } catch {
      // Ignore storage access errors.
    }
  }, []);

  const cycleOverride = useCallback(() => {
    setOverride(
      override === "auto"
        ? viewportWidth < MOBILE_BREAKPOINT_PX
          ? "desktop"
          : "mobile"
        : override === "mobile"
          ? "desktop"
          : "auto"
    );
  }, [override, setOverride, viewportWidth]);

  const layout = resolveDeviceLayout(viewportWidth, isCoarsePointer, isNoHover, override);

  return {
    layout,
    override,
    setOverride,
    cycleOverride,
    viewportWidth,
    isCoarsePointer,
  };
}
