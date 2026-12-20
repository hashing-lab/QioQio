import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Command } from "cmdk";
import { useLayoutEffect, useRef } from "react";
import { Archive, Columns2, MessageSquare, Plus, RefreshCw, Smartphone, Wrench } from "lucide-react";

export interface CommandPaletteProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  threads: RemoteThreadSummary[];
  onSelectThread: (threadId: string) => void;
  onOpenNewThread: () => void;
  onCycleWorkMode: () => void;
  onToggleInspector: () => void;
  onToggleToolLogs: () => void;
  onCompactThread: () => void;
  onCycleLayout: () => void;
}

export function CommandPalette(props: CommandPaletteProps) {
  return props.open ? <OpenCommandPalette {...props} /> : null;
}

function OpenCommandPalette({
  onOpenChange,
  threads,
  onSelectThread,
  onOpenNewThread,
  onCycleWorkMode,
  onToggleInspector,
  onToggleToolLogs,
  onCompactThread,
  onCycleLayout,
}: CommandPaletteProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const previousFocus = document.activeElement;
    const previousInput = previousFocus instanceof HTMLTextAreaElement || previousFocus instanceof HTMLInputElement
      ? previousFocus : null;
    const selection = previousInput && previousInput.selectionStart !== null && previousInput.selectionEnd !== null
      ? {
          value: previousInput.value,
          start: previousInput.selectionStart,
          end: previousInput.selectionEnd,
          direction: previousInput.selectionDirection ?? undefined,
        }
      : null;
    // A native modal makes the background inert but doesn't lock viewport wheel scrolling.
    function stopBackdropWheel(event: WheelEvent) {
      if (!event.ctrlKey && !listRef.current?.contains(event.target as Node)) event.preventDefault();
    }
    dialog.addEventListener("wheel", stopBackdropWheel, { passive: false });
    dialog.showModal();
    searchRef.current?.focus({ preventScroll: true });
    return () => {
      // Closing during a command may deliberately move focus to another surface.
      const currentlyFocused = document.activeElement;
      const restore = currentlyFocused === document.body || dialog.contains(currentlyFocused);
      dialog.removeEventListener("wheel", stopBackdropWheel);
      dialog.close();
      if (restore && previousFocus instanceof HTMLElement && previousFocus.isConnected) {
        previousFocus.focus({ preventScroll: true });
        if (selection && previousInput?.value === selection.value) {
          previousInput.setSelectionRange(selection.start, selection.end, selection.direction);
        }
      }
    };
  }, []);

  const runAndClose = (fn: () => void) => {
    fn();
    onOpenChange(false);
  };

  return (
    <dialog
      ref={dialogRef}
      aria-label="QioQio Command Palette"
      className="fixed inset-0 m-0 h-full max-h-none w-full max-w-none items-start justify-center border-0 bg-black/45 px-4 pt-20 open:flex"
      onClick={(event) => { if (event.target === event.currentTarget) onOpenChange(false); }}
      onCancel={(event) => {
        event.preventDefault();
        onOpenChange(false);
      }}
      onKeyDown={(event) => {
        if (event.key === "Tab") event.stopPropagation();
        if (event.key === "Escape" && !event.nativeEvent.isComposing && event.keyCode !== 229) {
          event.preventDefault();
          event.stopPropagation();
          onOpenChange(false);
        }
      }}
    >
      <div
        className="w-full max-w-lg rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <Command label="QioQio Command Palette" className="w-full">
          <div className="border-b border-[var(--qio-line)] px-3 py-2.5">
            <Command.Input
              ref={searchRef}
              placeholder="Type a command or search threads…"
              className="w-full bg-transparent text-sm text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none"
            />
          </div>
          <Command.List ref={listRef} className="max-h-80 overflow-y-auto overscroll-y-contain qio-scrollbar p-2 text-xs">
            <Command.Empty className="py-6 text-center text-[var(--qio-muted)]">
              No matching commands.
            </Command.Empty>

            <Command.Group heading="Actions" className="text-[11px] font-medium text-[var(--qio-muted)] px-2 py-1">
              <Command.Item
                onSelect={() => runAndClose(onOpenNewThread)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Plus className="w-4 h-4 text-[var(--qio-accent)]" />
                <span>New Thread</span>
              </Command.Item>
              <Command.Item
                onSelect={() => runAndClose(onCycleWorkMode)}
                className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <span className="inline-flex items-center gap-2">
                  <RefreshCw className="w-4 h-4 text-[var(--qio-accent)]" />
                  <span>Cycle Work Mode (act / plan / auto)</span>
                </span>
                <kbd className="font-mono text-[10px] text-[var(--qio-muted)]">Shift+Tab</kbd>
              </Command.Item>
              <Command.Item
                onSelect={() => runAndClose(onToggleToolLogs)}
                className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <span className="inline-flex items-center gap-2">
                  <Wrench className="w-4 h-4 text-[var(--qio-secondary)]" />
                  <span>Toggle Expanded Tool Logs</span>
                </span>
                <kbd className="font-mono text-[10px] text-[var(--qio-muted)]">Ctrl+O</kbd>
              </Command.Item>
              <Command.Item
                onSelect={() => runAndClose(onToggleInspector)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Columns2 className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>Toggle Diff & Log Inspector</span>
              </Command.Item>
              <Command.Item
                onSelect={() => runAndClose(onCompactThread)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Archive className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>Compact Active Thread</span>
              </Command.Item>
              <Command.Item
                onSelect={() => runAndClose(onCycleLayout)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Smartphone className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>Switch Desktop / Mobile Shell</span>
              </Command.Item>
            </Command.Group>

            {threads.length > 0 && (
              <Command.Group heading="Threads" className="text-[11px] font-medium text-[var(--qio-muted)] px-2 py-1 mt-1">
                {threads.slice(0, 20).map((t) => (
                  <Command.Item
                    key={t.id}
                    value={`${t.title} ${t.project_name} ${t.id}`}
                    onSelect={() => runAndClose(() => onSelectThread(t.id))}
                    className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2 min-w-0">
                      <MessageSquare className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                      <span className="truncate" title={t.title}>{t.title}</span>
                    </span>
                    <span className="max-w-[36%] shrink-0 truncate font-mono text-[10px] text-[var(--qio-muted)]" title={t.project_name}>
                      {t.project_name}
                    </span>
                  </Command.Item>
                ))}
              </Command.Group>
            )}
          </Command.List>
        </Command>
      </div>
    </dialog>
  );
}
