import { cn } from "@/lib/cn";

export type IndicatorTone = "emerald" | "amber" | "red" | "blue" | "zinc" | "violet";

const TONE_MAP: Record<IndicatorTone, { dot: string; text: string }> = {
  emerald: { dot: "bg-ok", text: "text-ok" },
  amber: { dot: "bg-warn", text: "text-warn" },
  red: { dot: "bg-err", text: "text-err" },
  blue: { dot: "bg-accent", text: "text-accent-fg" },
  violet: { dot: "bg-violet", text: "text-violet" },
  zinc: { dot: "bg-fg-3", text: "text-fg-2" },
};

export function StatusIndicator({
  tone,
  label,
  compact = false,
  className,
}: {
  tone: IndicatorTone;
  label: string;
  compact?: boolean;
  className?: string;
}) {
  const c = TONE_MAP[tone];
  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center gap-1.5 font-medium whitespace-nowrap",
        compact ? "text-[11px]" : "text-[12px]",
        c.text,
        className,
      )}
    >
      <span className={cn("size-1.5 shrink-0 rounded-full", c.dot)} aria-hidden="true" />
      <span>{label}</span>
    </span>
  );
}

export function healthStateMeta(state: "ok" | "degraded" | "down" | "disabled" | "unknown" | undefined): {
  tone: IndicatorTone;
  label: string;
} {
  switch (state) {
    case "ok":
      return { tone: "emerald", label: "正常" };
    case "degraded":
      return { tone: "amber", label: "降级" };
    case "down":
      return { tone: "red", label: "异常 / 离线" };
    case "disabled":
      return { tone: "zinc", label: "未启用" };
    default:
      return { tone: "zinc", label: "未知" };
  }
}
