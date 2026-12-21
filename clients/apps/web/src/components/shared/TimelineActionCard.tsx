import type { ReactNode } from "react";

const cardTones = {
  accent: "border-[var(--qio-accent)] bg-[var(--qio-surface)]",
  warning: "border-[var(--qio-warning)] bg-[var(--qio-warning-soft)]",
  danger: "border-[var(--qio-danger)] bg-[var(--qio-danger-soft)]",
};

interface TimelineActionCardProps {
  tone?: keyof typeof cardTones;
  header: ReactNode;
  children: ReactNode;
  footer?: ReactNode;
}

/** Shared chrome only; the caller owns all content, visibility and interactions. */
export function TimelineActionCard({ tone = "accent", header, children, footer }: TimelineActionCardProps) {
  return (
    <div className={`min-w-0 rounded-[var(--qio-radius-lg)] border p-3 space-y-2.5 ${cardTones[tone]}`}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-2 gap-y-1 wrap-anywhere">
        {header}
      </div>
      <div className="min-w-0 space-y-2.5 wrap-anywhere empty:hidden">{children}</div>
      <div className="min-w-0 space-y-2 wrap-anywhere empty:hidden">{footer}</div>
    </div>
  );
}
