import * as React from "react";

export type Layout = {
  w: number;
  sidebar: "full" | "hidden";
  inspector: "fixed" | "drawer";
  compactStatus: boolean;
  dockIcon: number;
  narrow: boolean;
};

export function layoutFor(w: number): Layout {
  return {
    w,
    sidebar: w >= 840 ? "full" : "hidden",
    inspector: w >= 920 ? "fixed" : "drawer",
    compactStatus: w < 960,
    dockIcon: w >= 920 ? 52 : 44,
    narrow: w < 780,
  };
}

export const LayoutContext = React.createContext<Layout>(layoutFor(1040));
export const useLayout = () => React.useContext(LayoutContext);

export function useElementWidth<T extends HTMLElement>() {
  const ref = React.useRef<T>(null);
  const [w, setW] = React.useState(1040);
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
