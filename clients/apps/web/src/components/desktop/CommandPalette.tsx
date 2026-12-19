import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Command } from "cmdk";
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

export function CommandPalette({
  open,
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
  if (!open) return null;

  const runAndClose = (fn: () => void) => {
    fn();
    onOpenChange(false);
  };

  return (
    <div
      className="fixed inset-0 z-50 bg-black/45 flex items-start justify-center pt-20 px-4"
      onClick={() => onOpenChange(false)}
    >
      <div
        className="w-full max-w-lg rounded-2xl border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <Command label="QioQio Command Palette" className="w-full">
          <div className="border-b border-[var(--qio-line)] px-3 py-2.5">
            <Command.Input
              autoFocus
              placeholder="Type a command or search threads…"
              className="w-full bg-transparent text-sm text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none"
            />
          </div>
          <Command.List className="max-h-80 overflow-y-auto qio-scrollbar p-2 text-xs">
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
                      <span className="truncate">{t.title}</span>
                    </span>
                    <span className="font-mono text-[10px] text-[var(--qio-muted)] shrink-0">
                      {t.project_name}
                    </span>
                  </Command.Item>
                ))}
              </Command.Group>
            )}
          </Command.List>
        </Command>
      </div>
    </div>
  );
}
