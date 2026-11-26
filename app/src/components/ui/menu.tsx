import * as React from "react";
import { Menu } from "@base-ui/react/menu";
import { ContextMenu } from "@base-ui/react/context-menu";
import { Check, ChevronRight } from "lucide-react";
import { cn } from "@/lib/cn";

/**
 * A single declarative menu model rendered either as a dropdown (··· button) or a context menu
 * (right click). Keeping one definition guarantees both entry points always offer the same actions.
 */
export type MenuEntry =
  | {
      type: "item";
      label: React.ReactNode;
      icon?: React.ReactNode;
      onSelect: () => void;
      disabled?: boolean;
      hint?: React.ReactNode;
      danger?: boolean;
    }
  | {
      type: "checkbox";
      label: React.ReactNode;
      checked: boolean;
      onCheckedChange: (checked: boolean) => void;
      disabled?: boolean;
      hint?: React.ReactNode;
    }
  | {
      type: "radio";
      label: string;
      value: string;
      options: {
        value: string;
        label: React.ReactNode;
        hint?: React.ReactNode;
        disabled?: boolean;
        sub?: MenuEntry[];
      }[];
      onChange: (v: string) => void;
    }
  | { type: "separator" }
  | { type: "label"; label: React.ReactNode }
  | { type: "sub"; label: React.ReactNode; icon?: React.ReactNode; entries: MenuEntry[] };

export const popupCls =
  "min-w-[220px] origin-[var(--transform-origin)] rounded-xl border border-zinc-200/95 bg-white/98 p-1.5 text-[12.5px] text-fg shadow-[0_14px_36px_-10px_rgba(0,0,0,0.16),0_3px_10px_-3px_rgba(0,0,0,0.06)] outline-none backdrop-blur-md transition-[opacity,scale] duration-100 data-ending-style:opacity-0 data-starting-style:scale-[0.98] data-starting-style:opacity-0 dark:border-white/[0.11] dark:bg-[#181C23]/98 dark:shadow-[0_18px_46px_-10px_rgba(0,0,0,0.65)]";
const itemCls =
  "flex min-h-7 py-1 cursor-pointer items-center gap-2 rounded-lg pr-2.5 pl-2 text-[12px] text-zinc-700 transition-colors duration-120 outline-none select-none data-disabled:cursor-not-allowed data-disabled:opacity-40 data-highlighted:bg-zinc-100/95 data-highlighted:text-zinc-950 data-popup-open:bg-zinc-100/90 dark:text-zinc-300 dark:data-highlighted:bg-white/[0.07] dark:data-highlighted:text-white dark:data-popup-open:bg-white/[0.07]";

type Kit = typeof Menu | typeof ContextMenu;

function Entries({ kit: K, entries }: { kit: Kit; entries: MenuEntry[] }) {
  return (
    <>
      {entries.map((e, i) => {
        if (e.type === "separator")
          return <K.Separator key={i} className="mx-2 my-[5px] h-px bg-line-strong" />;
        if (e.type === "label")
          return (
            <div key={i} className="px-2 pt-1 pb-0.5 text-[11px] font-semibold text-fg-3">
              {e.label}
            </div>
          );
        if (e.type === "item")
          return (
            <K.Item
              key={i}
              disabled={e.disabled}
              onClick={e.onSelect}
              className={cn(
                itemCls,
                e.danger &&
                  "text-red-600 data-highlighted:bg-red-500/10 data-highlighted:text-red-600 dark:text-red-400 dark:data-highlighted:text-red-400",
              )}
            >
              <span className="flex w-4 justify-center opacity-80 [&_svg]:size-[14px]">
                {e.icon}
              </span>
              <span className="flex-1 truncate">{e.label}</span>
              {e.hint && <span className="pl-4 text-[11px] opacity-55">{e.hint}</span>}
            </K.Item>
          );
        if (e.type === "checkbox")
          return (
            <K.CheckboxItem
              key={i}
              checked={e.checked}
              disabled={e.disabled}
              closeOnClick={false}
              onCheckedChange={(checked) => e.onCheckedChange(Boolean(checked))}
              className={itemCls}
            >
              <span className="flex w-4 justify-center">
                <K.CheckboxItemIndicator>
                  <Check className="size-3.5" strokeWidth={2.5} />
                </K.CheckboxItemIndicator>
              </span>
              <span className="flex-1 truncate">{e.label}</span>
              {e.hint && <span className="pl-4 text-[11px] opacity-55">{e.hint}</span>}
            </K.CheckboxItem>
          );
        if (e.type === "sub")
          return (
            <K.SubmenuRoot key={i}>
              <K.SubmenuTrigger className={itemCls}>
                <span className="flex w-4 justify-center opacity-80 [&_svg]:size-[14px]">
                  {e.icon}
                </span>
                <span className="flex-1">{e.label}</span>
                <ChevronRight className="size-3.5 opacity-60" />
              </K.SubmenuTrigger>
              <K.Portal>
                <K.Positioner className="z-[85] outline-none" alignOffset={-5} sideOffset={2}>
                  <K.Popup className={popupCls}>
                    <Entries kit={K} entries={e.entries} />
                  </K.Popup>
                </K.Positioner>
              </K.Portal>
            </K.SubmenuRoot>
          );
        return (
          <K.Group key={i}>
            <K.GroupLabel className="px-2 pt-1 pb-0.5 text-[11px] font-semibold text-fg-3">
              {e.label}
            </K.GroupLabel>
            <K.RadioGroup value={e.value} onValueChange={(v) => e.onChange(String(v))}>
              {e.options.map((o) =>
                o.sub ? (
                  <K.SubmenuRoot key={o.value}>
                    <K.SubmenuTrigger className={itemCls}>
                      <span className="flex w-4 justify-center">
                        {e.value === o.value && <Check className="size-3.5" strokeWidth={2.5} />}
                      </span>
                      <span className="flex-1">{o.label}</span>
                      {o.hint && (
                        <span className="max-w-[150px] truncate pl-3 text-[11px] opacity-55">
                          {o.hint}
                        </span>
                      )}
                      <ChevronRight className="size-3.5 opacity-60" />
                    </K.SubmenuTrigger>
                    <K.Portal>
                      <K.Positioner className="z-[85] outline-none" alignOffset={-5} sideOffset={2}>
                        <K.Popup className={popupCls}>
                          <Entries kit={K} entries={o.sub} />
                        </K.Popup>
                      </K.Positioner>
                    </K.Portal>
                  </K.SubmenuRoot>
                ) : (
                  <K.RadioItem
                    key={o.value}
                    value={o.value}
                    disabled={o.disabled}
                    className={itemCls}
                  >
                    <span className="flex w-4 justify-center">
                      <K.RadioItemIndicator>
                        <Check className="size-3.5" strokeWidth={2.5} />
                      </K.RadioItemIndicator>
                    </span>
                    <span className="flex-1">{o.label}</span>
                    {o.hint && (
                      <span className="max-w-[170px] truncate pl-3 text-[11px] opacity-55">
                        {o.hint}
                      </span>
                    )}
                  </K.RadioItem>
                ),
              )}
            </K.RadioGroup>
          </K.Group>
        );
      })}
    </>
  );
}

export function DropdownMenu({
  trigger,
  entries,
  open,
  onOpenChange,
  align = "start",
  side = "bottom",
}: {
  trigger: React.ReactElement;
  entries: MenuEntry[];
  open?: boolean;
  onOpenChange?: (v: boolean) => void;
  align?: "start" | "center" | "end";
  side?: "top" | "bottom" | "left" | "right";
}) {
  return (
    <Menu.Root open={open} onOpenChange={onOpenChange ? (v) => onOpenChange(v) : undefined}>
      <Menu.Trigger render={trigger} />
      <Menu.Portal>
        <Menu.Positioner className="z-[85] outline-none" sideOffset={6} align={align} side={side}>
          <Menu.Popup className={popupCls}>
            <Entries kit={Menu} entries={entries} />
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
}

export function ContextMenuArea({
  entries,
  children,
  className,
}: {
  entries: MenuEntry[];
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger className={className}>{children}</ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Positioner className="z-[85] outline-none">
          <ContextMenu.Popup className={popupCls}>
            <Entries kit={ContextMenu} entries={entries} />
          </ContextMenu.Popup>
        </ContextMenu.Positioner>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
}

export function FloatingMenu({
  open,
  anchorPoint,
  onOpenChange,
  entries,
}: {
  open: boolean;
  anchorPoint: { x: number; y: number } | null;
  onOpenChange: (v: boolean) => void;
  entries: MenuEntry[];
}) {
  const anchor = React.useMemo(() => {
    if (!anchorPoint) return null;
    const { x, y } = anchorPoint;
    return {
      getBoundingClientRect: () => ({
        width: 0,
        height: 0,
        top: y,
        bottom: y,
        left: x,
        right: x,
        x,
        y,
        toJSON: () => ({}),
      }),
    };
  }, [anchorPoint]);

  return (
    <Menu.Root open={open} onOpenChange={(v) => onOpenChange(v)}>
      <Menu.Portal>
        <Menu.Positioner
          anchor={anchor}
          side="bottom"
          align="start"
          sideOffset={2}
          collisionPadding={8}
          className="z-[90] outline-none"
        >
          <Menu.Popup className={popupCls}>
            <Entries kit={Menu} entries={entries} />
          </Menu.Popup>
        </Menu.Positioner>
      </Menu.Portal>
    </Menu.Root>
  );
}
