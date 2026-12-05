import * as React from "react";
import { Switch as BSwitch } from "@base-ui/react/switch";
import { Select as BSelect } from "@base-ui/react/select";
import { Tooltip as BTooltip } from "@base-ui/react/tooltip";
import { Popover as BPopover } from "@base-ui/react/popover";
import { Check, ChevronDown } from "lucide-react";
import { inferOptionSemanticTone, type OptionSemanticTone } from "@/core/selectOptions";
import { cn } from "@/lib/cn";

export function Switch({
  checked,
  onChange,
  size = "md",
  disabled,
  label,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  size?: "sm" | "md";
  disabled?: boolean;
  label?: string;
}) {
  const s =
    size === "sm"
      ? { root: "h-[16px] w-[28px]", thumb: "size-[14px] data-checked:translate-x-[12px]" }
      : { root: "h-[20px] w-[36px]", thumb: "size-[18px] data-checked:translate-x-[16px]" };
  return (
    <BSwitch.Root
      checked={checked}
      onCheckedChange={(v) => onChange(v)}
      disabled={disabled}
      aria-label={label}
      className={cn(
        "relative inline-flex shrink-0 cursor-pointer items-center rounded-full bg-[var(--qq-switch-off)] p-px transition-colors duration-180 data-checked:bg-[var(--qq-brand-tint)] data-disabled:cursor-not-allowed data-disabled:opacity-45",
        s.root,
      )}
    >
      <BSwitch.Thumb
        className={cn(
          "block rounded-full bg-white shadow-[0_1px_2px_rgba(0,0,0,0.25),0_0_0_0.5px_rgba(0,0,0,0.06)] transition-transform duration-200 ease-[cubic-bezier(0.34,1.35,0.64,1)] cream:bg-[#FFFDF9]",
          s.thumb,
        )}
      />
    </BSwitch.Root>
  );
}

export type Opt = {
  value: string;
  label: React.ReactNode;
  hint?: React.ReactNode;
  disabled?: boolean;
  text?: string;
};
export type OptGroup = { label: string; options: Opt[] };

const OPTION_TONE_DOT: Record<Exclude<OptionSemanticTone, null>, string> = {
  success: "bg-ok",
  warning: "bg-warn",
  error: "bg-err",
  muted: "bg-fg-3",
};

function resolveOptionTone(opt?: Opt): OptionSemanticTone {
  if (!opt) return null;
  const text = typeof opt.label === "string" ? opt.label : (opt.text ?? opt.value);
  return inferOptionSemanticTone(opt.value, text);
}

export function Select({
  value,
  onChange,
  options,
  groups,
  placeholder = "请选择",
  className,
  size = "sm",
  ariaLabel,
  disabled,
}: {
  value: string;
  onChange: (v: string) => void;
  options?: Opt[];
  groups?: OptGroup[];
  placeholder?: string;
  className?: string;
  size?: "sm" | "md";
  ariaLabel?: string;
  disabled?: boolean;
}) {
  const flat = groups ? groups.flatMap((g) => g.options) : (options ?? []);
  const items = Object.fromEntries(flat.map((o) => [o.value, o.label]));
  const selectedOpt = flat.find((o) => o.value === value);
  const selectedTone = resolveOptionTone(selectedOpt);
  const renderOpt = (o: Opt) => {
    const tone = resolveOptionTone(o);
    return (
      <BSelect.Item
        key={o.value}
        value={o.value}
        disabled={o.disabled}
        className="grid cursor-pointer grid-cols-[14px_1fr_auto] items-center gap-2 rounded-lg py-1.5 pr-3 pl-2 text-[12px] text-fg-2 transition-colors duration-120 outline-none select-none data-disabled:cursor-not-allowed data-disabled:opacity-40 data-highlighted:bg-hover data-highlighted:text-fg data-selected:font-medium data-selected:text-fg"
      >
        <BSelect.ItemIndicator className="col-start-1 text-[var(--qq-brand-tint)]">
          <Check className="size-3.5" strokeWidth={2.5} />
        </BSelect.ItemIndicator>
        <span className="col-start-2 flex min-w-0 items-center gap-1.5">
          {tone && (
            <span
              className={cn("size-1.5 shrink-0 rounded-full", OPTION_TONE_DOT[tone])}
              aria-hidden="true"
            />
          )}
          <BSelect.ItemText className="truncate">{o.label}</BSelect.ItemText>
        </span>
        {o.hint && <span className="col-start-3 text-[11px] opacity-60">{o.hint}</span>}
      </BSelect.Item>
    );
  };
  return (
    <BSelect.Root
      value={value}
      onValueChange={(v) => v != null && onChange(String(v))}
      items={items}
      disabled={disabled}
    >
      <BSelect.Trigger
        aria-label={ariaLabel}
        className={cn(
          "group/select inline-flex min-w-0 cursor-pointer items-center justify-between gap-2 rounded-lg border border-[var(--qq-control-border)] bg-[var(--qq-control-solid)] pr-2 pl-2.5 text-left text-fg shadow-[0_1px_1px_rgba(0,0,0,0.025)] transition-colors duration-150 outline-none select-none hover:border-[var(--qq-control-border-hover)] hover:bg-[var(--qq-control-hover)] data-disabled:cursor-not-allowed data-disabled:opacity-45 data-popup-open:border-[var(--qq-control-border-hover)] data-popup-open:ring-2 data-popup-open:ring-[var(--qq-accent-soft)] dark:shadow-none",
          size === "sm" ? "min-h-[27px] py-0.5 text-[11.5px]" : "min-h-[30px] py-0.5 text-[12px]",
          className,
        )}
      >
        <span className="flex min-w-0 flex-1 items-center gap-1.5">
          {selectedTone && (
            <span
              className={cn("size-1.5 shrink-0 rounded-full", OPTION_TONE_DOT[selectedTone])}
              aria-hidden="true"
            />
          )}
          <BSelect.Value className="truncate data-placeholder:text-fg-3" placeholder={placeholder} />
        </span>
        <BSelect.Icon className="flex shrink-0 items-center text-fg-3 transition-transform duration-150 group-data-popup-open/select:rotate-180 group-data-popup-open/select:text-fg">
          <ChevronDown className="size-3.5" />
        </BSelect.Icon>
      </BSelect.Trigger>
      <BSelect.Portal>
        <BSelect.Positioner
          className="z-[80] outline-none select-none"
          sideOffset={4}
          alignItemWithTrigger={false}
        >
          <BSelect.Popup className="max-h-[var(--available-height)] min-w-[var(--anchor-width)] origin-[var(--transform-origin)] overflow-y-auto rounded-xl border border-[var(--qq-control-border)] bg-[var(--qq-popover)] p-1 text-fg shadow-[0_14px_34px_-10px_rgba(0,0,0,0.16),0_3px_10px_-3px_rgba(0,0,0,0.06)] backdrop-blur-md transition-[opacity,scale] duration-100 data-ending-style:opacity-0 data-starting-style:scale-[0.98] data-starting-style:opacity-0 dark:shadow-[0_18px_44px_-10px_rgba(0,0,0,0.65)] cream:shadow-pop">
            <BSelect.List>
              {groups
                ? groups.map((g, i) => (
                    <BSelect.Group key={g.label}>
                      {i > 0 && <div className="mx-2 my-1 h-px bg-line" />}
                      <BSelect.GroupLabel className="px-2 pt-1 pb-0.5 text-[11px] font-semibold text-fg-3">
                        {g.label}
                      </BSelect.GroupLabel>
                      {g.options.map(renderOpt)}
                    </BSelect.Group>
                  ))
                : flat.map(renderOpt)}
            </BSelect.List>
          </BSelect.Popup>
        </BSelect.Positioner>
      </BSelect.Portal>
    </BSelect.Root>
  );
}

export function Tip({
  content,
  children,
  side = "top",
  delay = 400,
}: {
  content: React.ReactNode;
  children: React.ReactElement;
  side?: "top" | "bottom" | "left" | "right";
  delay?: number;
}) {
  return (
    <BTooltip.Root>
      <BTooltip.Trigger delay={delay} render={children} />
      <BTooltip.Portal>
        <BTooltip.Positioner side={side} sideOffset={6} className="z-[90]">
          <BTooltip.Popup className="shadow-pop max-w-72 rounded-[6px] bg-raised px-2 py-1 text-[12px] text-fg transition-opacity duration-100 data-ending-style:opacity-0 data-starting-style:opacity-0">
            {content}
          </BTooltip.Popup>
        </BTooltip.Positioner>
      </BTooltip.Portal>
    </BTooltip.Root>
  );
}

export const TooltipProvider = BTooltip.Provider;

export function Pop({
  trigger,
  children,
  side = "bottom",
  align = "center",
  className,
  open,
  onOpenChange,
  openOnHover,
}: {
  trigger: React.ReactElement;
  children: React.ReactNode;
  side?: "top" | "bottom" | "left" | "right";
  align?: "start" | "center" | "end";
  className?: string;
  open?: boolean;
  onOpenChange?: (v: boolean) => void;
  openOnHover?: boolean;
}) {
  return (
    <BPopover.Root open={open} onOpenChange={onOpenChange ? (v) => onOpenChange(v) : undefined}>
      <BPopover.Trigger
        render={trigger}
        openOnHover={openOnHover}
        delay={openOnHover ? 550 : undefined}
      />
      <BPopover.Portal>
        <BPopover.Positioner side={side} align={align} sideOffset={8} className="z-[70]">
          <BPopover.Popup
            className={cn(
              "shadow-pop origin-[var(--transform-origin)] rounded-[12px] bg-raised/95 text-fg outline-none backdrop-blur-xl transition-[opacity,scale] duration-120 data-ending-style:scale-[0.98] data-ending-style:opacity-0 data-starting-style:scale-[0.98] data-starting-style:opacity-0",
              className,
            )}
          >
            {children}
          </BPopover.Popup>
        </BPopover.Positioner>
      </BPopover.Portal>
    </BPopover.Root>
  );
}

export const PopClose = BPopover.Close;

export function Segmented<T extends string>({
  value,
  onChange,
  options,
  size = "sm",
  className,
}: {
  value: T;
  onChange: (v: T) => void;
  options: { value: T; label: React.ReactNode }[];
  size?: "sm" | "md";
  className?: string;
}) {
  return (
    <div
      role="tablist"
      className={cn(
        "inline-flex shrink-0 items-center gap-0.5 rounded-lg border border-[var(--qq-track-border)] bg-[var(--qq-track)] p-0.5",
        className,
      )}
    >
      {options.map((o) => (
        <button
          key={o.value}
          role="tab"
          aria-selected={value === o.value}
          onClick={() => onChange(o.value)}
          className={cn(
            "cursor-pointer rounded-md px-2.5 font-medium whitespace-nowrap transition-colors duration-150",
            size === "sm" ? "min-h-[23px] py-0.5 px-2 text-[11.5px]" : "min-h-[26px] py-0.5 text-[12px]",
            value === o.value
              ? "bg-raised text-fg shadow-[0_1px_2px_rgba(0,0,0,0.06)] dark:bg-[#272B33] dark:shadow-none cream:shadow-[0_1px_2px_rgba(120,90,78,0.08)]"
              : "text-fg-2 hover:text-fg",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function Input({ className, ...p }: React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      autoCapitalize="none"
      autoCorrect="off"
      spellCheck={false}
      {...p}
      className={cn(
        "min-h-[27px] py-0.5 min-w-0 rounded-lg border border-[var(--qq-control-border)] bg-[var(--qq-control-solid)] px-2.5 text-[11.5px] text-fg shadow-[0_1px_1px_rgba(0,0,0,0.025)] transition-colors duration-150 outline-none placeholder:text-fg-3 hover:border-[var(--qq-control-border-hover)] focus:border-[var(--qq-control-border-hover)] focus:ring-2 focus:ring-[var(--qq-accent-soft)] dark:shadow-none",
        className,
      )}
    />
  );
}

export function Kbd({ children }: { children: React.ReactNode }) {
  return (
    <kbd className="rounded-[4px] border border-line-strong px-1 font-sans text-[10px] leading-[1.4] text-fg-3">
      {children}
    </kbd>
  );
}

export type Tone = "ok" | "warn" | "err" | "info" | "neutral" | "violet" | "off";

const dotTone: Record<Tone, string> = {
  ok: "bg-ok",
  warn: "bg-warn",
  err: "bg-err",
  info: "bg-accent",
  neutral: "bg-fg-3",
  violet: "bg-violet",
  off: "bg-transparent ring-1 ring-inset ring-fg-3",
};
export function Dot({
  tone,
  pulse,
  className,
}: {
  tone: Tone;
  pulse?: boolean;
  className?: string;
}) {
  return (
    <span
      className={cn(
        "relative inline-flex size-[7px] shrink-0 rounded-full",
        dotTone[tone],
        className,
      )}
    >
      {pulse && (
        <span
          className={cn("absolute inset-0 animate-ping rounded-full opacity-60", dotTone[tone])}
        />
      )}
    </span>
  );
}

const chipTone: Record<Tone, string> = {
  ok: "bg-ok-soft text-ok",
  warn: "bg-warn-soft text-warn",
  err: "bg-err-soft text-err",
  info: "bg-accent-soft text-accent-fg",
  neutral: "bg-black/[0.05] text-fg-2 dark:bg-white/[0.07]",
  violet: "bg-violet-soft text-violet",
  off: "text-fg-3 ring-1 ring-inset ring-line-strong",
};
export function Chip({
  tone = "neutral",
  children,
  className,
  mono,
}: {
  tone?: Tone;
  children: React.ReactNode;
  className?: string;
  mono?: boolean;
}) {
  return (
    <span
      className={cn(
        "inline-flex min-h-[18px] py-[1px] max-w-full shrink-0 items-center gap-1 rounded-[5px] px-1.5 text-[10.5px] leading-[1.2] font-medium whitespace-nowrap",
        chipTone[tone],
        mono && "font-mono",
        className,
      )}
    >
      {children}
    </span>
  );
}

export function Spinner({ className }: { className?: string }) {
  return (
    <span
      className={cn(
        "qq-spin inline-block size-3 rounded-full border-[1.5px] border-current border-r-transparent",
        className,
      )}
    />
  );
}

export function Card({ className, children, ...p }: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      {...p}
      className={cn(
        "rounded-[10px] bg-surface shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]",
        className,
      )}
    >
      {children}
    </div>
  );
}

export function SectionTitle({
  children,
  right,
  className,
}: {
  children: React.ReactNode;
  right?: React.ReactNode;
  className?: string;
}) {
  return (
    <div className={cn("flex items-center justify-between gap-3 px-0.5 pb-2", className)}>
      <h3 className="text-[13px] font-semibold text-fg">{children}</h3>
      {right}
    </div>
  );
}
