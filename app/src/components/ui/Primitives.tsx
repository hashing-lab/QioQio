import * as React from "react";
import { ChevronDown, ChevronRight, Info, Search, X } from "lucide-react";
import { cn } from "@/lib/cn";

export function SectionCard({
  title,
  subtitle,
  action,
  className,
  children,
}: {
  title?: React.ReactNode;
  subtitle?: React.ReactNode;
  action?: React.ReactNode;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <section
      className={cn(
        "rounded-xl border border-line bg-raised shadow-[0_1px_2px_rgba(15,23,42,0.03)]",
        className,
      )}
    >
      {(title || action) && (
        <div className="flex items-center justify-between gap-3 border-b border-line px-4 py-3">
          <div className="min-w-0">
            {title && (
              <h3 className="flex min-w-0 items-center gap-2 truncate text-[13px] font-semibold text-fg">
                {title}
              </h3>
            )}
            {subtitle && <p className="mt-0.5 truncate text-[11.5px] text-fg-3">{subtitle}</p>}
          </div>
          {action && <div className="shrink-0">{action}</div>}
        </div>
      )}
      {children}
    </section>
  );
}

export function StatPill({
  label,
  value,
  hint,
  tone = "neutral",
}: {
  label: string;
  value: string;
  hint?: string;
  tone?: "neutral" | "ok" | "warn" | "err";
}) {
  const valCls =
    tone === "ok"
      ? "text-ok"
      : tone === "warn"
        ? "text-warn"
        : tone === "err"
          ? "text-err"
          : "text-fg";
  return (
    <div className="rounded-xl border border-line bg-raised px-3.5 py-2.5">
      <div className="text-[11px] font-medium text-fg-3">{label}</div>
      <div className={cn("mt-1 text-[18px] font-semibold tracking-tight tabular", valCls)}>
        {value}
      </div>
      {hint && <div className="mt-0.5 truncate text-[11px] text-fg-3">{hint}</div>}
    </div>
  );
}

export function SearchInput({
  value,
  onChange,
  placeholder,
  ariaLabel,
  className,
}: {
  value: string;
  onChange: (next: string) => void;
  placeholder: string;
  ariaLabel?: string;
  className?: string;
}) {
  return (
    <div className={cn("relative inline-flex items-center", className)}>
      <Search className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-3" />
      <input
        type="text"
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        aria-label={ariaLabel ?? placeholder}
        className={cn(
          "min-h-[30px] py-1 w-full rounded-lg border border-zinc-200/95 bg-white text-[12px] text-zinc-900 shadow-[0_1px_1px_rgba(0,0,0,0.025)] transition-colors duration-150 outline-none placeholder:text-zinc-400 hover:border-zinc-300 focus:border-zinc-400 focus:ring-2 focus:ring-zinc-900/[0.06] dark:border-white/[0.09] dark:bg-[#101216] dark:text-zinc-100 dark:shadow-none dark:hover:border-white/[0.16] dark:focus:border-white/[0.22] dark:focus:ring-white/[0.08]",
          value ? "pr-7 pl-8" : "pr-2.5 pl-8",
        )}
      />
      {value && (
        <button
          type="button"
          onClick={() => onChange("")}
          aria-label="清除搜索"
          className="absolute top-1/2 right-1.5 -translate-y-1/2 cursor-pointer rounded p-0.5 text-fg-3 hover:bg-zinc-100 hover:text-fg dark:hover:bg-white/[0.08]"
        >
          <X className="size-3" />
        </button>
      )}
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
}: {
  icon: React.ReactNode;
  title: string;
  description: string;
  action?: React.ReactNode;
}) {
  return (
    <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-line-strong bg-black/[0.015] px-6 py-12 text-center dark:bg-white/[0.015]">
      <div className="mb-3 flex size-10 items-center justify-center rounded-lg bg-black/[0.05] text-fg-2 dark:bg-white/[0.06]">
        {icon}
      </div>
      <h3 className="text-[13.5px] font-semibold text-fg">{title}</h3>
      <p className="mt-1 max-w-md text-[12px] leading-relaxed text-fg-3">{description}</p>
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

export function LoadingSkeletonRows({ count = 4 }: { count?: number }) {
  return (
    <div className="space-y-2 py-2" aria-busy="true" aria-label="加载中">
      {Array.from({ length: count }).map((_, i) => (
        <div
          key={i}
          className="h-9 animate-pulse rounded-lg bg-black/[0.05] dark:bg-white/[0.05]"
        />
      ))}
    </div>
  );
}

export function DisclosureSection({
  title,
  summary,
  badge,
  open,
  onToggle,
  children,
}: {
  title: string;
  summary?: string;
  badge?: React.ReactNode;
  open: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}) {
  return (
    <div className="overflow-hidden rounded-xl border border-line bg-raised">
      <button
        type="button"
        aria-expanded={open}
        onClick={onToggle}
        className="flex w-full items-center justify-between gap-3 bg-black/[0.02] px-4 py-2.5 text-left transition-colors hover:bg-hover dark:bg-white/[0.02]"
      >
        <span className="flex min-w-0 items-center gap-2">
          {open ? (
            <ChevronDown className="size-3.5 shrink-0 text-fg-3" />
          ) : (
            <ChevronRight className="size-3.5 shrink-0 text-fg-3" />
          )}
          <span className="truncate text-[12.5px] font-semibold text-fg">{title}</span>
          {badge}
        </span>
        {summary && <span className="truncate text-[11.5px] text-fg-3">{summary}</span>}
      </button>
      {open && <div className="border-t border-line px-4 py-3">{children}</div>}
    </div>
  );
}

export function SegmentedControl<T extends string>({
  value,
  onChange,
  options,
  ariaLabel,
  compact = false,
  fullWidth = false,
  disabled = false,
  className,
}: {
  value: T;
  onChange: (next: T) => void;
  options: Array<{ value: T; label: string; count?: number }>;
  ariaLabel?: string;
  compact?: boolean;
  fullWidth?: boolean;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <div
      role="tablist"
      aria-label={ariaLabel}
      aria-disabled={disabled || undefined}
      className={cn(
        fullWidth ? "flex w-full" : "inline-flex flex-wrap",
        "items-center gap-0.5 rounded-lg border border-zinc-300/60 bg-zinc-200/70 p-0.5 dark:border-white/[0.06] dark:bg-[#1B1E24]",
        disabled && "opacity-55",
        className,
      )}
    >
      {options.map((opt) => {
        const active = value === opt.value;
        return (
          <button
            key={opt.value}
            type="button"
            role="tab"
            disabled={disabled}
            aria-selected={active}
            onClick={() => {
              if (!disabled) onChange(opt.value);
            }}
            className={cn(
              "inline-flex items-center justify-center gap-1.5 rounded-md font-medium whitespace-nowrap transition-colors duration-150",
              disabled ? "cursor-not-allowed" : "cursor-pointer",
              fullWidth && "flex-1",
              compact ? "min-h-[24px] py-0.5 px-2 text-[11px]" : "min-h-[26px] py-0.5 px-2.5 text-[12px]",
              active
                ? "bg-white text-zinc-900 shadow-[0_1px_2px_rgba(0,0,0,0.06)] dark:bg-[#272B33] dark:text-zinc-100 dark:shadow-none"
                : "text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200",
            )}
          >
            <span>{opt.label}</span>
            {opt.count !== undefined && (
              <span
                className={cn(
                  "rounded-full px-1.5 py-[1px] font-mono text-[10.5px] tabular",
                  active
                    ? "bg-zinc-900/[0.06] text-zinc-800 dark:bg-white/[0.12] dark:text-zinc-100"
                    : "bg-zinc-900/[0.045] text-zinc-500 dark:bg-white/[0.06] dark:text-zinc-400",
                )}
              >
                {opt.count}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}

export function NotImplementedBanner({
  title,
  detail,
}: {
  title: string;
  detail: string;
}) {
  return (
    <div
      role="status"
      className="flex items-start gap-2.5 rounded-xl border border-line bg-black/[0.02] px-3.5 py-2.5 text-[12px] text-fg-2 dark:bg-white/[0.03]"
    >
      <Info className="mt-0.5 size-4 shrink-0 text-accent-fg" />
      <div className="min-w-0">
        <span className="font-medium text-fg">{title}</span>
        <span className="mx-1.5 text-fg-3">·</span>
        <span>{detail}</span>
      </div>
    </div>
  );
}
