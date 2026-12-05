import * as React from "react";
import { cn } from "@/lib/cn";

type Variant = "default" | "primary" | "ghost" | "danger" | "plain" | "tinted";
type Size = "xs" | "sm" | "md";

const variants: Record<Variant, string> = {
  default:
    "border border-[var(--qq-control-border)] bg-[var(--qq-control)] text-fg-2 shadow-[0_1px_1px_rgba(0,0,0,0.025)] hover:border-[var(--qq-control-border-hover)] hover:bg-[var(--qq-control-hover)] hover:text-fg active:bg-[var(--qq-control-active)] dark:shadow-none",
  primary:
    "bg-[var(--qq-primary-bg)] text-[var(--qq-primary-fg)] hover:bg-[var(--qq-primary-hover)] active:bg-[var(--qq-primary-active)]",
  ghost:
    "text-fg-2 hover:bg-hover hover:text-fg active:bg-[var(--qq-control-active)]",
  plain:
    "text-fg-2 hover:text-fg hover:underline px-0! h-auto!",
  danger:
    "border border-red-500/30 bg-transparent text-red-600 hover:border-red-500/45 hover:bg-red-500/10 active:bg-red-500/15 dark:border-red-500/30 dark:text-red-400 dark:hover:border-red-400/50 dark:hover:bg-red-500/15",
  tinted:
    "border border-[color-mix(in_srgb,var(--qq-brand-tint)_22%,transparent)] bg-[color-mix(in_srgb,var(--qq-brand-tint)_11%,transparent)] text-[var(--qq-brand-tint-fg)] hover:bg-[color-mix(in_srgb,var(--qq-brand-tint)_18%,transparent)]",
};
const sizes: Record<Size, string> = {
  xs: "min-h-[24px] py-0.5 px-2 text-[11px] gap-1 rounded-[6px]",
  sm: "min-h-[27px] py-0.5 px-2.5 text-[11.5px] gap-1.5 rounded-[7px]",
  md: "min-h-[30px] py-0.5 px-3 text-[12px] gap-1.5 rounded-lg",
};

export type ButtonProps = React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: Variant;
  size?: Size;
  icon?: boolean;
};

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "default", size = "sm", icon, className, type = "button", ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      className={cn(
        "inline-flex shrink-0 cursor-pointer items-center justify-center font-medium whitespace-nowrap transition-colors duration-150 select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--qq-accent-soft)] disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-45",
        variants[variant],
        sizes[size],
        icon && "aspect-square px-0!",
        className,
      )}
      {...rest}
    />
  );
});
