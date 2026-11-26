import * as React from "react";
import { Dialog } from "@base-ui/react/dialog";
import { X } from "lucide-react";
import { cn } from "@/lib/cn";
import { windowRef } from "./window-ref";

/** macOS-style sheet: drops from the window's title bar, dims the window only. */
export function Sheet({
  open,
  onOpenChange,
  title,
  description,
  children,
  footer,
  className,
  hideClose,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  title?: React.ReactNode;
  description?: React.ReactNode;
  children: React.ReactNode;
  footer?: React.ReactNode;
  className?: string;
  hideClose?: boolean;
}) {
  return (
    <Dialog.Root open={open} onOpenChange={(v) => onOpenChange(v)}>
      <Dialog.Portal container={windowRef}>
        <Dialog.Backdrop className="absolute inset-0 z-[60] bg-black/15 transition-opacity duration-150 data-ending-style:opacity-0 data-starting-style:opacity-0 dark:bg-black/40" />
        <Dialog.Popup
          className={cn(
            "shadow-pop absolute top-[52px] left-1/2 z-[61] flex max-h-[calc(100%-72px)] w-[min(520px,calc(100%-32px))] -translate-x-1/2 flex-col overflow-hidden rounded-[12px] bg-raised text-fg outline-none transition-[opacity,transform] duration-180 ease-out data-ending-style:-translate-y-2 data-ending-style:opacity-0 data-starting-style:-translate-y-2 data-starting-style:opacity-0",
            className,
          )}
        >
          {(title || !hideClose) && (
            <div className="flex items-start gap-3 px-5 pt-4 pb-2">
              <div className="min-w-0 flex-1">
                {title && (
                  <Dialog.Title className="text-[15px] font-semibold">{title}</Dialog.Title>
                )}
                {description && (
                  <Dialog.Description className="mt-1 text-[12px] leading-relaxed text-fg-2">
                    {description}
                  </Dialog.Description>
                )}
              </div>
              {!hideClose && (
                <Dialog.Close
                  aria-label="关闭"
                  className="-mr-1 flex size-6 items-center justify-center rounded-full text-fg-3 hover:bg-hover hover:text-fg"
                >
                  <X className="size-3.5" />
                </Dialog.Close>
              )}
            </div>
          )}
          <div className="thin-scroll min-h-0 flex-1 overflow-y-auto">{children}</div>
          {footer && (
            <div className="flex items-center justify-end gap-2 border-t border-line bg-sunken/60 px-5 py-3">
              {footer}
            </div>
          )}
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** Right-hand drawer inside the window (request details, rule editor, narrow-width inspector). */
export function Drawer({
  open,
  onOpenChange,
  children,
  width = 440,
  modal = true,
  label,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  children: React.ReactNode;
  width?: number;
  modal?: boolean;
  label: string;
}) {
  return (
    <Dialog.Root open={open} onOpenChange={(v) => onOpenChange(v)} modal={modal}>
      <Dialog.Portal container={windowRef}>
        <Dialog.Backdrop className="absolute inset-0 top-12 z-[55] bg-black/[0.06] transition-opacity duration-150 data-ending-style:opacity-0 data-starting-style:opacity-0 dark:bg-black/25" />
        <Dialog.Popup
          aria-label={label}
          initialFocus={false}
          style={{ width: `min(${width}px, calc(100% - 24px))` }}
          className="shadow-pop absolute top-12 right-0 bottom-0 z-[56] flex flex-col overflow-hidden rounded-tl-[10px] bg-raised text-fg outline-none transition-[opacity,transform] duration-200 ease-out data-ending-style:translate-x-6 data-ending-style:opacity-0 data-starting-style:translate-x-6 data-starting-style:opacity-0 [&>*]:min-h-0"
        >
          {children}
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

export const DialogClose = Dialog.Close;
export const DialogTitle = Dialog.Title;
