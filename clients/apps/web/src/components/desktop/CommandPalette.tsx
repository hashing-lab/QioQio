import type { RemoteThreadSummary } from "@qioqio/protocol";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { Command, defaultFilter } from "cmdk";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Archive, Columns2, MessageSquare, Plus, RefreshCw, Smartphone, Wrench } from "lucide-react";

// Keep pasted and IME input intact; only normalize the lookup, like Desktop.
const filterPalette: typeof defaultFilter = (value, query, keywords) => {
  const normalized = query.trim();
  return normalized ? defaultFilter(value, normalized, keywords) : 1;
};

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
  const { t } = useUiPrefs();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const composing = useRef(false);
  const [query, setQuery] = useState("");
  // An empty palette is a recent list. Archived conversations are deliberately
  // searchable, but must not displace active conversations on first open.
  const recentThreads = useMemo(() => threads.filter((thread) => !thread.archived)
    .sort((a, b) => b.last_activity_ms - a.last_activity_ms)
    .slice(0, 30), [threads]);
  const visibleThreads = query.trim() ? threads : recentThreads;

  const [modifiers, setModifiers] = useState({ ctrl: false, shift: false });
  useLayoutEffect(() => {
    function update(event: KeyboardEvent) {
      const ctrl = event.ctrlKey && !event.metaKey;
      const shift = event.shiftKey;
      setModifiers((previous) => previous.ctrl === ctrl && previous.shift === shift ? previous : { ctrl, shift });
    }
    function reset() { setModifiers({ ctrl: false, shift: false }); }
    window.addEventListener("keydown", update, true);
    window.addEventListener("keyup", update, true);
    window.addEventListener("blur", reset);
    return () => {
      window.removeEventListener("keydown", update, true);
      window.removeEventListener("keyup", update, true);
      window.removeEventListener("blur", reset);
    };
  }, []);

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
      aria-label={t("QioQio Command Palette", "QioQio 命令面板")}
      className="fixed inset-0 m-0 h-full max-h-none w-full max-w-none items-start justify-center border-0 bg-black/45 px-4 py-3 sm:pt-[min(5rem,12dvh)] open:flex"
      onClick={(event) => { if (event.target === event.currentTarget) onOpenChange(false); }}
      onCancel={(event) => {
        event.preventDefault();
        // The dialog cancel event has no keyboard/IME metadata.
        if (!composing.current) onOpenChange(false);
      }}
      onKeyDown={(event) => {
        if (event.key === "Tab") event.stopPropagation();
        if (event.key === "Escape" && !composing.current && !event.nativeEvent.isComposing && event.keyCode !== 229) {
          event.preventDefault();
          event.stopPropagation();
          onOpenChange(false);
        }
      }}
    >
      <div
        className="min-h-0 max-h-full w-full max-w-lg flex flex-col rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        <Command filter={filterPalette} label={t("QioQio Command Palette", "QioQio 命令面板")} className="flex min-h-0 w-full flex-col">
          <div className="shrink-0 border-b border-[var(--qio-line)] px-3 py-2.5">
            <Command.Input
              ref={searchRef}
              value={query}
              onValueChange={setQuery}
              onCompositionStart={() => { composing.current = true; }}
              onCompositionEnd={() => { composing.current = false; }}
              placeholder={t("Type a command or search threads…", "输入命令或搜索会话…")}
              className="w-full bg-transparent text-sm text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none"
            />
          </div>
          <Command.List ref={listRef} className="min-h-0 max-h-80 overflow-y-auto overscroll-y-contain qio-scrollbar p-2 text-xs">
            <Command.Empty className="py-10 text-center text-[length:var(--qio-font-sm)] text-[var(--qio-muted)]">
              {t("No matching results", "没有匹配的结果")}
            </Command.Empty>

            <Command.Group heading={t("Actions", "操作")} className="text-[11px] font-medium text-[var(--qio-muted)] px-2 py-1">
              <Command.Item
                value="New Thread"
                keywords={["新对话"]}
                onSelect={() => runAndClose(onOpenNewThread)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Plus className="w-4 h-4 text-[var(--qio-accent)]" />
                <span>{t("New Thread", "新对话")}</span>
              </Command.Item>
              <Command.Item
                value="Cycle Work Mode (act / plan / auto)"
                keywords={["切换工作模式（执行 / 计划 / 自动）", "Shift+Tab"]}
                onSelect={() => runAndClose(onCycleWorkMode)}
                className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <span className="inline-flex items-center gap-2">
                  <RefreshCw className="w-4 h-4 text-[var(--qio-accent)]" />
                  <span>{t("Cycle Work Mode (act / plan / auto)", "切换工作模式（执行 / 计划 / 自动）")}</span>
                </span>
                <kbd aria-hidden={!modifiers.shift} className={`shrink-0 font-mono text-[10px] text-[var(--qio-muted)] ${modifiers.shift ? "" : "invisible"}`}>Shift+Tab</kbd>
              </Command.Item>
              <Command.Item
                value="Toggle Expanded Tool Logs"
                keywords={["展开或收起工具日志", "Ctrl+O"]}
                onSelect={() => runAndClose(onToggleToolLogs)}
                className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <span className="inline-flex items-center gap-2">
                  <Wrench className="w-4 h-4 text-[var(--qio-secondary)]" />
                  <span>{t("Toggle Expanded Tool Logs", "展开或收起工具日志")}</span>
                </span>
                <kbd aria-hidden={!modifiers.ctrl} className={`shrink-0 font-mono text-[10px] text-[var(--qio-muted)] ${modifiers.ctrl ? "" : "invisible"}`}>Ctrl+O</kbd>
              </Command.Item>
              <Command.Item
                value="Toggle Diff & Log Inspector"
                keywords={["打开或关闭差异与日志面板"]}
                onSelect={() => runAndClose(onToggleInspector)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Columns2 className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>{t("Toggle Diff & Log Inspector", "打开或关闭差异与日志面板")}</span>
              </Command.Item>
              <Command.Item
                value="Compact Active Thread"
                keywords={["压缩当前会话"]}
                onSelect={() => runAndClose(onCompactThread)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Archive className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>{t("Compact Active Thread", "压缩当前会话")}</span>
              </Command.Item>
              <Command.Item
                value="Switch Desktop / Mobile Shell"
                keywords={["切换桌面 / 移动布局"]}
                onSelect={() => runAndClose(onCycleLayout)}
                className="flex items-center gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
              >
                <Smartphone className="w-4 h-4 text-[var(--qio-secondary)]" />
                <span>{t("Switch Desktop / Mobile Shell", "切换桌面 / 移动布局")}</span>
              </Command.Item>
            </Command.Group>

            {visibleThreads.length > 0 && (
              <Command.Group heading={t("Threads", "会话")} className="text-[11px] font-medium text-[var(--qio-muted)] px-2 py-1 mt-1">
                {visibleThreads.map((thread) => (
                  <Command.Item
                    key={thread.id}
                    value={`${thread.title} ${thread.project_name} ${thread.id}`}
                    onSelect={() => runAndClose(() => onSelectThread(thread.id))}
                    className="flex items-center justify-between gap-2 px-2.5 py-2 rounded-lg text-[var(--qio-text)] data-[selected=true]:bg-[var(--qio-selection)] cursor-pointer"
                  >
                    <span className="inline-flex flex-1 items-center gap-2 min-w-0">
                      <MessageSquare aria-hidden="true" className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                      <span className="min-w-0 flex flex-col">
                        <span className="truncate" title={thread.title}>{thread.title}</span>
                        {thread.project_name && (
                          <span className="truncate text-[10px] text-[var(--qio-muted)]" title={thread.project_name}>
                            {thread.project_name}
                          </span>
                        )}
                      </span>
                    </span>
                    {thread.archived && <span className="shrink-0 text-[10px] text-[var(--qio-muted)]">{t("Archived", "已归档")}</span>}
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
