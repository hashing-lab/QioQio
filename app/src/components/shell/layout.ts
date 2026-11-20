import * as React from "react";

export type Layout = {
  w: number;
  sidebar: "full" | "icons" | "hidden";
  inspector: "fixed" | "drawer";
  compactStatus: boolean;
  dockIcon: number;
  narrow: boolean;
};

export function layoutFor(w: number): Layout {
  return {
    w,
    sidebar: w >= 1280 ? "full" : w >= 1080 ? "icons" : "hidden",
    inspector: w >= 1080 ? "fixed" : "drawer",
    compactStatus: w < 1180,
    dockIcon: w >= 1080 ? 52 : 44,
    narrow: w < 900,
  };
}

export const LayoutContext = React.createContext<Layout>(layoutFor(1400));
export const useLayout = () => React.useContext(LayoutContext);

export function useElementWidth<T extends HTMLElement>() {
  const ref = React.useRef<T>(null);
  const [w, setW] = React.useState(1400);
  React.useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => setW(Math.round(el.getBoundingClientRect().width));
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    window.addEventListener("resize", measure);
    measure();
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, []);
  return [ref, w] as const;
}
