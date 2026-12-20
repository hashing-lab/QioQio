import type { LucideIcon } from "lucide-react";

export const shellIconFocus =
  "focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--qio-accent)]";

export function ShellIcon({ icon: Icon, className = "" }: { icon: LucideIcon; className?: string }) {
  return <Icon aria-hidden="true" size={14} strokeWidth={2} className={`shrink-0 ${className}`} />;
}
