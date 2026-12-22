import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteThreadSnapshot } from "@qioqio/protocol";
import {
  Activity,
  CheckSquare,
  Diff,
  FolderOpen,
  GitFork,
  Layers,
  Plus,
  X,
} from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ShellIcon, shellIconFocus } from "../ui/ShellIcon";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BlackboardDockTab } from "./BlackboardDockTab";
import { FilesDockTab, type FileTabSnapshot } from "./FilesDockTab";
import { GitDiffDockTab } from "./GitDiffDockTab";
import { SessionTreeDockTab } from "./SessionTreeDockTab";
import { TasksDockTab } from "./TasksDockTab";

export type DockTabId = "diff" | "files" | "blackboard" | "tasks" | "tree" | "activity";

// The inspector remembers only a small set of recent conversations in memory.
const REMEMBERED_FILE_DOCKS = 8;

export interface ThreadDockPanelProps {
  snapshot: RemoteThreadSnapshot | null;
  dock: UseThreadDockResult;
  role: DeviceRole | null;
  compact?: boolean;
  onClose?: () => void;
  visible?: boolean;
  onEmpty?: () => void;
  fileExpanded?: boolean;
  onFileExpandedChange?: (expanded: boolean) => void;
  onReferenceFile?: (relativePath: string) => void;
}

export function ThreadDockPanel({
  snapshot,
  dock,
  role,
  compact = false,
  onClose,
  visible = true,
  onEmpty,
  fileExpanded,
  onFileExpandedChange,
  onReferenceFile,
}: ThreadDockPanelProps) {
  const { t } = useUiPrefs();
  const [tab, setTab] = useState<DockTabId | null>("diff");
  const [openSections, setOpenSections] = useState<DockTabId[]>(["diff", "files"]);
  const [addOpen, setAddOpen] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const header = useRef<HTMLDivElement>(null);
  const sectionStrip = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const strip = sectionStrip.current;
    if (!strip) return;
    // Match the native inspector: a mouse wheel reveals offscreen tabs.
    const onWheel = (event: WheelEvent) => {
      if (!event.cancelable || event.ctrlKey || event.shiftKey || event.metaKey || event.altKey ||
          !event.deltaY || Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return;
      const max = strip.scrollWidth - strip.clientWidth;
      if (max <= 0) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? strip.clientWidth : 1;
      const next = Math.min(max, Math.max(0, strip.scrollLeft + event.deltaY * unit));
      if (next === strip.scrollLeft) return;
      event.preventDefault();
      strip.scrollLeft = next;
    };
    strip.addEventListener("wheel", onWheel, { passive: false });
    return () => strip.removeEventListener("wheel", onWheel);
  }, []);

  const tabButtons = useRef(new Map<DockTabId, HTMLButtonElement>());
  const pendingFocus = useRef<DockTabId | "add" | null>(null);
  const addOptions = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (addOpen) addOptions.current?.querySelector<HTMLButtonElement>("button")?.focus();
    if (!pendingFocus.current) return;
    const next = pendingFocus.current;
    pendingFocus.current = null;
    const target = next === "add" ? addButton.current : tabButtons.current.get(next);
    target?.focus({ preventScroll: true });
    if (next !== "add") target?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [addOpen, openSections]);

  useEffect(() => {
    if (!addOpen) return;
    const closeOutside = (event: PointerEvent) => {
      if (!header.current?.contains(event.target as Node)) setAddOpen(false);
    };
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [addOpen]);

  function selectSection(id: DockTabId | null) {
    if (id !== "files" && fileExpanded) onFileExpandedChange?.(false);
    setTab(id);
  }

  function closeSection(id: DockTabId, keyboard = false) {
    const index = openSections.indexOf(id);
    const remaining = openSections.filter((entry) => entry !== id);
    const neighbor = remaining[Math.min(index, remaining.length - 1)] ?? null;
    if (!remaining.length && onEmpty) {
      // Retain the last tool as the next launch target; its nested file state stays mounted.
      setAddOpen(false);
      if (fileExpanded) onFileExpandedChange?.(false);
      onEmpty();
      return;
    }
    if (keyboard) pendingFocus.current = neighbor ?? "add";
    setOpenSections(remaining);
    setAddOpen(false);
    if (id === tab) selectSection(neighbor);
  }
  const threadId = snapshot?.thread.id ?? null;

  const fileTabs = useRef(new Map<string, FileTabSnapshot>());
  const rememberTabs = useCallback((tabs: FileTabSnapshot) => {
    if (!threadId) return;
    const cache = fileTabs.current;
    cache.delete(threadId);
    cache.set(threadId, tabs);
    if (cache.size > REMEMBERED_FILE_DOCKS) {
      const leastRecent = cache.keys().next();
      if (!leastRecent.done) cache.delete(leastRecent.value);
    }
  }, [threadId]);

  useEffect(() => {
    if (!visible || !threadId) return;
    if (tab === "diff") void dock.refreshGitStatus();
    else if (tab === "files") void dock.listFiles(dock.currentDir || null);
    else if (tab === "blackboard") void dock.refreshBlackboard();
    else if (tab === "tasks") void dock.refreshTasks();
    else if (tab === "tree") void dock.refreshSessionTree();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, threadId, visible]);

  const tabs: Array<{
    id: DockTabId;
    label: string;
    icon: typeof Diff;
    badge?: number;
  }> = [
    { id: "diff", label: t("Diff", "变更"), icon: Diff, badge: snapshot?.diffs.length ?? 0 },
    { id: "files", label: t("Files", "文件"), icon: FolderOpen },
    { id: "blackboard", label: t("Board", "黑板"), icon: Layers, badge: dock.blackboard.length },
    { id: "tasks", label: t("Tasks", "任务"), icon: CheckSquare, badge: dock.tasks.length },
    { id: "tree", label: t("Tree", "事件树"), icon: GitFork },
    { id: "activity", label: t("Logs", "工具"), icon: Activity },
  ];

  const assistantTurns = (snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "assistant_turn" }> =>
      item.kind === "assistant_turn"
  );

  return (
    <div className="flex flex-col h-full min-h-0">
      <div ref={header} className="relative z-10 shrink-0 flex items-center gap-1.5 px-2.5 py-2 border-b border-[var(--qio-line-subtle)]"
        onKeyDown={(event) => {
          if (!addOpen || event.key !== "Escape") return;
          event.stopPropagation();
          setAddOpen(false);
          addButton.current?.focus();
        }}
      >
        <div ref={sectionStrip} role="group" aria-label={t("Inspector sections", "检视栏分类")} className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto qio-scrollbar text-[11.5px]">
          {openSections.map((id) => {
            const item = tabs.find((section) => section.id === id)!;
            const Icon = item.icon;
            const active = tab === item.id;
            return (
              <div key={item.id}
                onMouseDown={(event) => { if (event.button === 1) event.preventDefault(); }}
                onAuxClick={(event) => {
                  if (event.button !== 1) return;
                  event.preventDefault();
                  closeSection(id);
                }}
                className={`flex shrink-0 items-center gap-0.5 rounded-[var(--qio-radius-sm)] transition-colors ${active ? "bg-[var(--qio-selection)] text-[var(--qio-text)]" : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"}`}
              >
                <button
                  ref={(node) => { if (node) tabButtons.current.set(id, node); else tabButtons.current.delete(id); }}
                  type="button"
                  aria-label={item.label}
                  aria-pressed={active}
                  onClick={() => { setAddOpen(false); selectSection(item.id); }}
                  className={`inline-flex items-center gap-1 rounded-[var(--qio-radius-sm)] py-1 pl-2 pr-0.5 [@media(pointer:coarse)]:min-h-11 cursor-pointer ${shellIconFocus}`}
                >
                  {item.id === "diff" || item.id === "files" ? <ShellIcon icon={Icon} /> : <Icon aria-hidden="true" className="w-3.5 h-3.5 shrink-0" />}
                  <span>{item.label}</span>
                  {item.badge !== undefined && item.badge > 0 && (
                    <span className="font-mono text-[10px] text-[var(--qio-accent)]">{item.badge}</span>
                  )}
                </button>
                <button
                  type="button"
                  aria-label={t(`Close ${item.label} section`, `关闭${item.label}分类`)}
                  onClick={(event) => closeSection(id, event.detail === 0)}
                  className={`mr-0.5 inline-flex size-5 shrink-0 [@media(pointer:coarse)]:size-11 items-center justify-center rounded-[var(--qio-radius-sm)] hover:bg-[color-mix(in_srgb,var(--qio-text)_18%,transparent)] cursor-pointer ${shellIconFocus}`}
                >
                  <X aria-hidden="true" className="size-3" />
                </button>
              </div>
            );
          })}
        </div>
        <button
          ref={addButton}
          type="button"
          aria-label={t("Open inspector section", "打开右栏项目")}
          aria-expanded={addOpen}
          onClick={() => setAddOpen((open) => !open)}
          className={`inline-flex size-7 shrink-0 [@media(pointer:coarse)]:size-11 items-center justify-center rounded-[var(--qio-radius-sm)] hover:bg-[var(--qio-action-hover)] text-[var(--qio-secondary)] cursor-pointer ${shellIconFocus}`}
        >
          <Plus aria-hidden="true" className="size-4" />
        </button>
        {addOpen && (
          <div ref={addOptions} role="group" aria-label={t("Inspector options", "右栏项目")}
            className="absolute right-2 top-full z-20 mt-1 flex w-40 max-w-[calc(100%-1rem)] flex-col gap-0.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] p-1 shadow-[var(--qio-shadow-card)]"
          >
            {tabs.map(({ id, label, icon: Icon }) => (
              <button key={id} type="button" onClick={() => {
                pendingFocus.current = id;
                setOpenSections((opened) => opened.includes(id) ? opened : [...opened, id]);
                selectSection(id);
                setAddOpen(false);
              }}
                className={`flex items-center gap-1.5 rounded-[var(--qio-radius-sm)] p-1.5 text-left text-[var(--qio-font-xs)] hover:bg-[var(--qio-action-hover)] cursor-pointer ${shellIconFocus}`}
              >
                <Icon aria-hidden="true" className="size-3.5" />{label}
              </button>
            ))}
          </div>
        )}

        {onClose && (
          <button
            type="button"
            onClick={onClose}
            className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center hover:bg-[var(--qio-action-hover)] text-[var(--qio-secondary)] cursor-pointer transition-colors shrink-0 ${shellIconFocus}`}
            aria-label={t("Close inspector", "关闭右侧栏")}
          >
            <X className="w-4 h-4" />
          </button>
        )}
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto qio-scrollbar p-3.5">
        {threadId && (
          <div hidden={tab !== "files"}>
            <FilesDockTab
              key={threadId}
              dock={dock}
              restoredTabs={fileTabs.current.get(threadId)}
              onRememberTabs={rememberTabs}
              fileExpanded={fileExpanded}
              onFileExpandedChange={onFileExpandedChange}
              onReferenceFile={onReferenceFile}
            />
          </div>
        )}
        {tab === null ? (
          <p className="py-10 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">{t("Use + to open an inspector section.", "点击 + 打开右栏项目。")}</p>
        ) : !snapshot ? (
          <div className="text-[var(--qio-font-xs)] text-[var(--qio-muted)] text-center py-10">
            {t("Select a thread to inspect workspace details.", "选择一个会话以查看工作区详情。")}
          </div>
        ) : tab === "diff" ? (
          <GitDiffDockTab diffs={snapshot.diffs} dock={dock} role={role} compact={compact} />
        ) : tab === "files" ? null : tab === "blackboard" ? (
          <BlackboardDockTab dock={dock} />
        ) : tab === "tasks" ? (
          <TasksDockTab dock={dock} role={role} />
        ) : tab === "tree" ? (
          <SessionTreeDockTab dock={dock} role={role} />
        ) : (
          <div className="space-y-3">
            {assistantTurns.length === 0 ? (
              <div className="text-[var(--qio-font-xs)] text-[var(--qio-muted)] text-center py-10">
                {t("No assistant reasoning or tool logs yet.", "暂无推理或工具执行记录。")}
              </div>
            ) : (
              assistantTurns.map((turn, idx) => (
                <div
                  key={turn.id}
                  className="rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-canvas)] p-3 space-y-2"
                >
                  <div className="text-[var(--qio-font-micro)] font-mono text-[var(--qio-muted)] flex justify-between">
                    <span>
                      #{idx + 1} · {turn.model_id}
                    </span>
                    <span>
                      {turn.work_log?.length ?? 0} {t("tools", "项工具")}
                    </span>
                  </div>
                  {turn.thinking_text && (
                    <pre className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] p-2.5 text-[var(--qio-font-micro)] font-mono text-[var(--qio-secondary)] whitespace-pre-wrap max-h-40 overflow-y-auto qio-scrollbar">
                      {turn.thinking_text}
                    </pre>
                  )}
                  {(turn.work_log ?? []).map((w) => (
                    <div
                      key={w.id}
                      className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] p-2 text-[var(--qio-font-micro)] space-y-1"
                    >
                      <div className="flex justify-between font-mono font-medium text-[var(--qio-text)]">
                        <span className="truncate">{w.title || w.kind}</span>
                        <span className="text-[var(--qio-muted)] shrink-0">{w.status}</span>
                      </div>
                      {w.target && (
                        <div className="font-mono text-[var(--qio-secondary)] truncate">
                          {w.target}
                        </div>
                      )}
                      {w.detail_output && (
                        <pre className="font-mono text-[10.5px] text-[var(--qio-secondary)] whitespace-pre-wrap max-h-28 overflow-y-auto qio-scrollbar">
                          {w.detail_output}
                        </pre>
                      )}
                    </div>
                  ))}
                </div>
              ))
            )}
          </div>
        )}
      </div>
    </div>
  );
}
