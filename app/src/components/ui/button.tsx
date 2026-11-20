import * as React from "react";
import { cn } from "@/lib/cn";

type Variant = "default" | "primary" | "ghost" | "danger" | "plain" | "tinted";
type Size = "xs" | "sm" | "md";

const variants: Record<Variant, string> = {
  default:
    "bg-raised text-fg shadow-[0_0_0_0.5px_rgba(0,0,0,0.16),0_1px_1.5px_rgba(0,0,0,0.08)] dark:bg-[#4a4a4e] dark:shadow-[0_0_0_0.5px_rgba(255,255,255,0.08),0_1px_1px_rgba(0,0,0,0.3)] hover:brightness-[0.98] active:brightness-95 dark:hover:brightness-110",
  primary:
    "bg-accent text-white shadow-[0_1px_1.5px_rgba(0,0,0,0.12)] hover:brightness-105 active:brightness-95",
  ghost: "text-fg-2 hover:bg-hover hover:text-fg active:bg-line",
  plain: "text-accent-fg hover:underline px-0! h-auto!",
  danger: "bg-err text-white hover:brightness-105 active:brightness-95",
  tinted: "bg-accent-soft text-accent-fg hover:brightness-95 dark:hover:brightness-125",
};
const sizes: Record<Size, string> = {
  xs: "h-[22px] px-2 text-[12px] gap-1 rounded-[5px]",
  sm: "h-6 px-2.5 text-[12px] gap-1.5 rounded-[6px]",
  md: "h-7 px-3 text-[13px] gap-1.5 rounded-[7px]",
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
        "inline-flex shrink-0 items-center justify-center font-medium whitespace-nowrap transition-[filter,background-color,color] duration-100 select-none disabled:pointer-events-none disabled:opacity-45",
        variants[variant],
        sizes[size],
        icon && "aspect-square px-0!",
        className,
      )}
      {...rest}
    />
  );
});
