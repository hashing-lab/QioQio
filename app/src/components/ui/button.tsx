import * as React from "react";
import { cn } from "@/lib/cn";

type Variant = "default" | "primary" | "ghost" | "danger" | "plain" | "tinted";
type Size = "xs" | "sm" | "md";

const variants: Record<Variant, string> = {
  default:
    "border border-zinc-200/95 bg-white/90 text-zinc-700 shadow-[0_1px_1px_rgba(0,0,0,0.025)] hover:border-zinc-300 hover:bg-zinc-100/90 hover:text-zinc-950 active:bg-zinc-200/60 dark:border-white/[0.1] dark:bg-transparent dark:text-zinc-200 dark:shadow-none dark:hover:border-white/[0.16] dark:hover:bg-white/[0.06] dark:hover:text-white dark:active:bg-white/[0.1]",
  primary:
    "bg-zinc-900 text-white hover:bg-zinc-800 active:bg-zinc-950 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-zinc-200 dark:active:bg-white",
  ghost:
    "text-zinc-600 hover:bg-zinc-100 hover:text-zinc-950 active:bg-zinc-200/70 dark:text-zinc-400 dark:hover:bg-white/[0.06] dark:hover:text-zinc-100 dark:active:bg-white/[0.1]",
  plain:
    "text-zinc-700 hover:text-zinc-950 hover:underline dark:text-zinc-300 dark:hover:text-white px-0! h-auto!",
  danger:
    "border border-red-500/30 bg-transparent text-red-600 hover:border-red-500/45 hover:bg-red-500/10 active:bg-red-500/15 dark:border-red-500/30 dark:text-red-400 dark:hover:border-red-400/50 dark:hover:bg-red-500/15",
  tinted:
    "border border-[#3B6B9B]/20 bg-[#3B6B9B]/10 text-[#2E5882] hover:bg-[#3B6B9B]/16 dark:border-[#6AA2DC]/25 dark:bg-[#5282B4]/16 dark:text-[#7BB0E6] dark:hover:bg-[#5282B4]/24",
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
        "inline-flex shrink-0 cursor-pointer items-center justify-center font-medium whitespace-nowrap transition-colors duration-150 select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-zinc-400/50 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-45 dark:focus-visible:ring-white/25",
        variants[variant],
        sizes[size],
        icon && "aspect-square px-0!",
        className,
      )}
      {...rest}
    />
  );
});
