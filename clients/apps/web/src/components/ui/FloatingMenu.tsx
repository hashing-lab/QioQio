import { Check, ChevronDown } from "lucide-react";
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";

export interface FloatingPopoverProps {
  trigger: (opts: { open: boolean; toggle: () => void }) => ReactNode;
  children: (opts: { close: () => void }) => ReactNode;
  placement?: "top" | "bottom";
  align?: "start" | "end";
  widthClass?: string;
  fitViewport?: boolean | "clip";
  fitVertical?: boolean;
  onEscapeInside?: () => void;
}

/**
 * Mirrors QioQio Desktop `FloatingPopover` + `style_floating_bubble` (`12px` radius, `5px` inner
 * padding, subtle elevation shadow, outside-click & Escape dismiss).
 */
export function FloatingPopover({
  trigger,
  children,
  placement = "bottom",
  align = "start",
  widthClass = "min-w-[216px]",
  fitViewport = false,
  fitVertical = false,
  onEscapeInside,
}: FloatingPopoverProps) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    const root = rootRef.current;
    const menu = popoverRef.current;
    if (!open || !fitVertical || !root || !menu) return;
    const fit = () => {
      let top = 0;
      let bottom = document.documentElement.clientHeight;
      for (let el = root.parentElement; el; el = el.parentElement) {
        if (!/^(auto|scroll|hidden|clip)$/.test(getComputedStyle(el).overflowY)) continue;
        const edge = el.getBoundingClientRect().top + el.clientTop;
        top = Math.max(top, edge);
        bottom = Math.min(bottom, edge + el.clientHeight);
      }
      const anchor = root.getBoundingClientRect();
      const gap = parseFloat(getComputedStyle(menu).marginTop) || 0;
      const above = Math.max(0, anchor.top - top - gap);
      const below = Math.max(0, bottom - anchor.bottom - gap);
      const flip = below < Math.min(300, menu.scrollHeight + 2) && above > below;
      menu.style.top = flip ? "auto" : "100%";
      menu.style.bottom = flip ? "100%" : "auto";
      menu.style.marginBottom = flip ? `${gap}px` : "";
      menu.style.maxHeight = `${Math.floor(Math.min(300, flip ? above : below))}px`;
    };
    fit();
    window.addEventListener("resize", fit);
    document.addEventListener("scroll", fit, true);
    return () => {
      window.removeEventListener("resize", fit);
      document.removeEventListener("scroll", fit, true);
    };
  }, [fitVertical, open]);

  useLayoutEffect(() => {
    const menu = popoverRef.current;
    if (!open || !fitViewport || !menu) return;
    function fit() {
      if (!menu) return;
      menu.style.translate = "none";
      let left = 8;
      let right = document.documentElement.clientWidth - 8;
      if (fitViewport === "clip") {
        for (let el = menu.parentElement; el; el = el.parentElement) {
          if (!/^(auto|scroll|hidden|clip)$/.test(getComputedStyle(el).overflowX)) continue;
          const edge = el.getBoundingClientRect().left + el.clientLeft;
          left = Math.max(left, edge);
          right = Math.min(right, edge + el.clientWidth);
        }
        const width = Math.max(0, Math.floor(right - left));
        menu.style.maxWidth = width + "px";
        menu.style.minWidth = Math.min(216, width) + "px";
      }
      const bounds = menu.getBoundingClientRect();
      const delta = bounds.left < left ? left - bounds.left
        : bounds.right > right ? right - bounds.right : 0;
      menu.style.translate = delta ? `${delta}px 0` : "none";
    }
    fit();
    window.addEventListener("resize", fit);
    if (fitViewport === "clip") document.addEventListener("scroll", fit, true);
    return () => {
      window.removeEventListener("resize", fit);
      document.removeEventListener("scroll", fit, true);
    };
  }, [fitViewport, open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (popoverRef.current?.contains(document.activeElement)) onEscapeInside?.();
      setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open, onEscapeInside]);

  const posClass =
    placement === "top"
      ? `bottom-full mb-1.5 ${align === "end" ? "right-0" : "left-0"}`
      : `top-full mt-1.5 ${align === "end" ? "right-0" : "left-0"}`;

  return (
    <div ref={rootRef} className="relative inline-flex">
      {trigger({ open, toggle: () => setOpen((prev) => !prev) })}
      {open && (
        <div
          ref={popoverRef}
          role="menu"
          className={`absolute z-50 ${posClass} ${widthClass} max-h-[300px] overflow-y-auto qio-scrollbar rounded-[var(--qio-radius-bubble)] border border-[var(--qio-line)] bg-[var(--qio-raised)] p-[5px] shadow-[var(--qio-shadow-bubble)] qio-pop-in space-y-0.5`}
        >
          {children({ close: () => setOpen(false) })}
        </div>
      )}
    </div>
  );
}

export interface BubbleMenuRowProps {
  label: string;
  meta?: string;
  leading?: ReactNode;
  selected?: boolean;
  danger?: boolean;
  disabled?: boolean;
  mono?: boolean;
  onClick: () => void;
}

/** Mirrors Desktop `controls::bubble_menu_row` (`min-h-[28px]`, `rounded-[7px]`, accent check). */
export function BubbleMenuRow({
  label,
  meta,
  leading,
  selected = false,
  danger = false,
  disabled = false,
  mono = false,
  onClick,
}: BubbleMenuRowProps) {
  return (
    <button
      type="button"
      role="menuitem"
      disabled={disabled}
      onClick={onClick}
      className={`w-full min-h-[28px] px-2.5 py-1 rounded-[var(--qio-radius-bubble-row)] flex items-center gap-2 text-left transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed ${
        selected
          ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium"
          : danger
            ? "text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)]"
            : "text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)]"
      }`}
    >
      {leading && <span className="shrink-0 inline-flex items-center">{leading}</span>}
      <span
        className={`flex-1 min-w-0 truncate text-[length:var(--qio-font-xs)] ${mono ? "font-mono" : ""}`}
      >
        {label}
      </span>
      {meta && (
        <span className="shrink-0 text-[length:var(--qio-font-micro)] text-[var(--qio-muted)] truncate max-w-[120px]">
          {meta}
        </span>
      )}
      {selected && <Check className="w-3.5 h-3.5 shrink-0 text-[var(--qio-accent)]" />}
    </button>
  );
}

export function BubbleDivider() {
  return <div className="my-1 mx-1.5 border-t border-[var(--qio-line-subtle)]" />;
}

export function BubbleSectionLabel({ children }: { children: ReactNode }) {
  return (
    <div className="px-2.5 pt-1 pb-0.5 text-[11px] font-medium text-[var(--qio-muted)]">
      {children}
    </div>
  );
}

export interface FloatingSelectOption {
  value: string;
  label: string;
  meta?: string;
  leading?: ReactNode;
}

export interface FloatingSelectProps {
  ariaLabel: string;
  value: string;
  options: FloatingSelectOption[];
  leading?: ReactNode;
  disabled?: boolean;
  fitVertical?: boolean;
  placement?: "top" | "bottom";
  align?: "start" | "end";
  maxLabelWidthClass?: string;
  compactOnNarrow?: boolean;
  mono?: boolean;
  onChange: (value: string) => void;
}

/**
 * Desktop-matched ghost toolbar select (`controls::toolbar_select_trigger` + `FloatingPopover`),
 * replacing jarring OS-native `<select>` boxes.
 */
export function FloatingSelect({
  ariaLabel,
  value,
  options,
  leading,
  disabled = false,
  fitVertical = false,
  placement = "top",
  align = "start",
  maxLabelWidthClass = "max-w-[140px]",
  compactOnNarrow = false,
  mono = false,
  onChange,
}: FloatingSelectProps) {
  const triggerRef = useRef<HTMLButtonElement>(null);
  const activeOption = options.find((o) => o.value === value);
  const displayLabel = activeOption?.label ?? value;

  return (
    <FloatingPopover
      placement={placement}
      align={align}
      fitVertical={fitVertical}
      fitViewport="clip"
      widthClass="w-max"
      onEscapeInside={() => triggerRef.current?.focus()}
      trigger={({ open, toggle }) => (
        <button
          type="button"
          ref={triggerRef}
          aria-label={ariaLabel}
          title={compactOnNarrow ? displayLabel : undefined}
          aria-expanded={open}
          disabled={disabled}
          onClick={toggle}
          className={`h-[var(--qio-control-compact-h)] rounded-[var(--qio-radius-md)] inline-flex items-center transition-colors cursor-pointer disabled:opacity-45 disabled:cursor-not-allowed ${compactOnNarrow ? "gap-1 px-1.5 text-[length:var(--qio-font-xs)] sm:gap-1.5 sm:px-2" : "gap-1.5 px-2 text-[length:var(--qio-font-xs)]"} ${
            open
              ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          {leading && <span className="shrink-0 inline-flex items-center">{leading}</span>}
          <span className={`truncate ${maxLabelWidthClass} ${mono ? "font-mono" : ""}`}>
            {displayLabel}
          </span>
          <ChevronDown aria-hidden="true" className={`w-3 h-3 shrink-0 opacity-65 ${compactOnNarrow ? "hidden min-[360px]:block" : ""}`} />
        </button>
      )}
    >
      {({ close }) =>
        options.map((opt) => (
          <BubbleMenuRow
            key={opt.value}
            label={opt.label}
            meta={opt.meta}
            leading={opt.leading}
            selected={opt.value === value}
            mono={mono}
            onClick={() => {
              onChange(opt.value);
              close();
            }}
          />
        ))
      }
    </FloatingPopover>
  );
}
