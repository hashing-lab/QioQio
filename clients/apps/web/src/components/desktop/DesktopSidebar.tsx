import type { RemoteThreadSummary } from "@qioqio/protocol";
import {
  Archive, ArrowUpDown, CalendarClock, Check, CircleHelp, ChevronDown, ChevronRight, Folder, Globe,
  Layers, Palette, PanelLeft, Pin, Search, Settings, ShieldAlert, SquarePen, X,
} from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ShellIcon, shellIconFocus } from "../ui/ShellIcon";
import { useUiPrefs, WEB_THEME_OPTIONS } from "../../hooks/useThemeAndLocale";
import { ConversationConfirmation } from "../shared/ConversationConfirmation";
import { ThreadRowMenu } from "../shared/ThreadRowMenu";
import { QioQioWordmark } from "../ui/BrandMark";
import { BubbleDivider, BubbleMenuRow, BubbleSectionLabel, FloatingPopover } from "../ui/FloatingMenu";

export const DEFAULT_SIDEBAR_WIDTH = 264;
const MIN_SIDEBAR_WIDTH = 210;
const MAX_SIDEBAR_WIDTH = 380;
const clampSidebarWidth = (width: number) => Math.min(MAX_SIDEBAR_WIDTH, Math.max(MIN_SIDEBAR_WIDTH, width));

function threadAge(lastActivityMs: number, raw: string, justNow: string, yesterday: string) {
  if (Number.isFinite(lastActivityMs) && lastActivityMs > 0) {
    const minutes = Math.floor(Math.max(0, Date.now() - lastActivityMs) / 60_000);
    if (minutes < 1) return justNow;
    if (minutes < 60) return `${minutes}m`;
    if (minutes < 1440) return `${Math.floor(minutes / 60)}h`;
    if (minutes < 2880) return yesterday;
    return `${Math.floor(minutes / 1440)}d`;
  }
  const fallback = raw?.trim() ?? "";
  if (["now", "just now", "刚刚"].includes(fallback.toLowerCase())) return justNow;
  if (["yesterday", "昨天"].includes(fallback.toLowerCase())) return yesterday;
  return fallback;
}

export interface DesktopSidebarProps {
  width?: number;
  onWidthChange?: (width: number) => void;
  threads: RemoteThreadSummary[];
  activeThreadId: string | null;
  activeView?: "workspace" | "schedules" | "settings";
  canInteract: boolean;
  onSelectThread: (threadId: string) => void;
  onOpenNewThread: () => void;
  onOpenSearch: () => void;
  onOpenSchedules?: () => void;
  onOpenSettings?: () => void;
  onCollapse: () => void;
  onUpdateThreadMeta?: (
    threadId: string,
    update: { title?: string | null; pinned?: boolean | null; archived?: boolean | null }
  ) => Promise<boolean>;
  onDeleteThread?: (threadId: string) => void;
}

export function DesktopSidebar({
  width = DEFAULT_SIDEBAR_WIDTH,
  onWidthChange,
  threads,
  activeThreadId,
  activeView = "workspace",
  canInteract,
  onSelectThread,
  onOpenNewThread,
  onOpenSearch,
  onOpenSchedules,
  onOpenSettings,
  onCollapse,
  onUpdateThreadMeta,
  onDeleteThread,
}: DesktopSidebarProps) {
  const { theme, setTheme, locale, toggleLocale, t } = useUiPrefs();
  const projectFilterTrigger = useRef<HTMLButtonElement>(null);
  const restoreProjectFilterFocus = () => projectFilterTrigger.current?.focus({ preventScroll: true });
  const [selectedProject, setSelectedProject] = useState<string | null>(null);
  const [onlyPending, setOnlyPending] = useState(false);
  const [sortBy, setSortBy] = useState<"recent" | "title">("recent");
  const [foldedProjects, setFoldedProjects] = useState<Set<string>>(() => new Set());
  const [pinnedOpen, setPinnedOpen] = useState(true);
  const [archivedOpen, setArchivedOpen] = useState(false);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [range, setRange] = useState<{ anchor: string; end: string; scope: string } | null>(null);
  const sidebarId = useId();
  const drag = useRef<{ pointerId: number; x: number; width: number } | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const archiveTrigger = useRef<HTMLButtonElement>(null);
  const archiveMenuItem = useRef<HTMLButtonElement>(null);
  const batchInProgress = useRef(false);
  const [archiveConfirmation, setArchiveConfirmation] = useState<{ scope: string; ids: string[]; opener: HTMLButtonElement | null } | null>(null);
  const [archiveMenu, setArchiveMenu] = useState<{
    scope: string; x: number; y: number; opener: HTMLButtonElement;
  } | null>(null);
  const [archiveResult, setArchiveResult] = useState<"sending" | { sent: number; failed: number } | null>(null);

  const activeThreads = useMemo(() => threads.filter((th) => !th.archived), [threads]);
  const archivedThreads = useMemo(
    () => threads.filter((th) => th.archived).sort((a, b) => b.last_activity_ms - a.last_activity_ms),
    [threads],
  );

  const projectCounts = useMemo(() => {
    const map = new Map<string, number>();
    for (const th of activeThreads) {
      const name = th.project_name || t("No Project", "无项目");
      map.set(name, (map.get(name) ?? 0) + 1);
    }
    return Array.from(map.entries());
  }, [activeThreads, t]);

  const { pinnedList, grouped } = useMemo(() => {
    const filtered = activeThreads.filter((th) => {
      if (onlyPending && th.pending_approval_count === 0) return false;
      const pname = th.project_name || t("No Project", "无项目");
      if (selectedProject && pname !== selectedProject) return false;
      return true;
    });
    const sortFn = (a: RemoteThreadSummary, b: RemoteThreadSummary) =>
      sortBy === "title"
        ? a.title.localeCompare(b.title)
        : b.last_activity_ms - a.last_activity_ms;

    const pinned = filtered.filter((th) => Boolean(th.pinned)).sort(sortFn);
    const unpinned = filtered.filter((th) => !th.pinned).sort(sortFn);

    const map = new Map<string, RemoteThreadSummary[]>();
    for (const th of unpinned) {
      const key = th.project_name || t("No Project", "无项目");
      const list = map.get(key) ?? [];
      list.push(th);
      map.set(key, list);
    }
    return { pinnedList: pinned, grouped: Array.from(map.entries()) };
  }, [activeThreads, onlyPending, selectedProject, sortBy, t]);

  // Use the rendered order, not the server collection order: pinned rows
  // appear first and project groups can reorder otherwise adjacent rows.
  const visibleThreadIds = (pinnedOpen ? pinnedList : []).concat(grouped.flatMap(([name, items]) => foldedProjects.has(name) ? [] : items)).map(({ id }) => id);
  const selectionScope = JSON.stringify([canInteract, activeThreadId, visibleThreadIds]);
  const currentRange = range?.scope === selectionScope ? range : null;
  useEffect(() => {
    setRange((previous) => previous?.scope === selectionScope ? previous : null);
    setArchiveConfirmation((previous) => previous?.scope === selectionScope ? previous : null);
    setArchiveMenu((previous) => previous?.scope === selectionScope ? previous : null);
  }, [selectionScope]);
  const rangeStart = currentRange ? visibleThreadIds.indexOf(currentRange.anchor) : -1;
  const rangeEnd = currentRange ? visibleThreadIds.indexOf(currentRange.end) : -1;
  const selectedIds = new Set(
    rangeStart < 0 || rangeEnd < 0 ? [] :
      visibleThreadIds.slice(Math.min(rangeStart, rangeEnd), Math.max(rangeStart, rangeEnd) + 1),
  );

  function selectRange(threadId: string) {
    const anchor = currentRange?.anchor ??
      (activeThreadId !== null && visibleThreadIds.includes(activeThreadId) ? activeThreadId : threadId);
    setRange({ anchor, end: threadId, scope: selectionScope });
  }

  function clearRange(restoreFocus = false) {
    setArchiveMenu(null);
    if (restoreFocus && currentRange) {
      Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>("[data-thread-target]") ?? [])
        .find((button) => button.dataset.threadTarget === currentRange.end)
        ?.focus({ preventScroll: true });
    }
    setRange(null);
  }

  const pendingArchive = canInteract && onUpdateThreadMeta && archiveConfirmation?.scope === selectionScope
    ? archiveConfirmation : null;

  const canArchiveRange = Boolean(onUpdateThreadMeta) && selectedIds.size > 1 && archiveResult !== "sending";
  const menu = canArchiveRange && archiveMenu?.scope === selectionScope ? archiveMenu : null;

  useEffect(() => {
    if (!menu) return;
    archiveMenuItem.current?.focus({ preventScroll: true });
    function closeOutside(event: PointerEvent) {
      if (!archiveMenuItem.current?.contains(event.target as Node)) setArchiveMenu(null);
    }
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [menu]);

  function showArchiveMenu(opener: HTMLButtonElement, x: number, y: number) {
    setArchiveMenu({
      scope: selectionScope,
      x: Math.max(8, Math.min(x, window.innerWidth - 184)),
      y: Math.max(8, Math.min(y, window.innerHeight - 48)),
      opener,
    });
  }

  function confirmRange(opener: HTMLButtonElement | null) {
    setArchiveMenu(null);
    setArchiveConfirmation({ scope: selectionScope, ids: [...selectedIds], opener });
  }

  async function archiveSelected() {
    if (!pendingArchive || !onUpdateThreadMeta || batchInProgress.current) return;
    batchInProgress.current = true;
    setArchiveConfirmation(null);
    clearRange();
    setArchiveResult("sending");
    let sent = 0;
    let failed = 0;
    for (const id of pendingArchive.ids) {
      try {
        if (await onUpdateThreadMeta(id, { archived: true })) sent += 1;
        else failed += 1;
      } catch {
        failed += 1;
      }
    }
    batchInProgress.current = false;
    // The existing action reports transport submission, not a server acknowledgement.
    setArchiveResult({ sent, failed });
  }

  const totalPending = activeThreads.reduce((acc, th) => acc + th.pending_approval_count, 0);

  const commitRename = (threadId: string) => {
    const trimmed = renameDraft.trim();
    if (trimmed && onUpdateThreadMeta) {
      void onUpdateThreadMeta(threadId, { title: trimmed });
    }
    setRenamingId(null);
  };

  const statusPrefix = useId();

  const renderRow = (thread: RemoteThreadSummary) => {
    const active = thread.id === activeThreadId;
    const canRangeSelect = canInteract && !thread.archived;
    const rangeSelected = selectedIds.has(thread.id);
    const hasPending = thread.pending_approval_count > 0;
    const status = hasPending
      ? { icon: CircleHelp, label: t("Pending approval", "待审批"), color: "text-[var(--qio-warning)]" }
      : thread.is_streaming
        ? { icon: null, label: t("Running", "运行中"), color: "bg-[var(--qio-accent)] size-[7.5px]" }
        : thread.unread && !active
          ? { icon: null, label: t("Unread update", "有新动态"), color: "bg-[var(--qio-accent)] size-1.5" }
          : null;
    const statusId = `${statusPrefix}-${thread.id}`;
    const isRenaming = renamingId === thread.id;

    if (isRenaming) {
      return (
        <div
          key={thread.id}
          className="rounded-[var(--qio-radius-md)] px-2 py-1 bg-[var(--qio-surface)] border border-[var(--qio-focus)] flex items-center gap-1"
        >
          <input
            type="text"
            autoFocus
            aria-label={t("Conversation title", "会话标题")}
            placeholder={t("Conversation title…", "输入会话标题…")}
            value={renameDraft}
            onChange={(e) => setRenameDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter" && e.key !== "Escape") return;
              e.stopPropagation();
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              e.preventDefault();
              if (e.key === "Enter") commitRename(thread.id);
              else setRenamingId(null);
            }}
            className="flex-1 min-w-0 bg-transparent text-[var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none"
          />
          <button
            type="button"
            onClick={() => commitRename(thread.id)}
            aria-label={t("Save title", "保存名称")}
            className="w-5 h-5 rounded inline-flex items-center justify-center text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
          >
            <Check className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={() => setRenamingId(null)}
            aria-label={t("Cancel rename", "取消重命名")}
            className="w-5 h-5 rounded inline-flex items-center justify-center text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      );
    }

    return (
      <div
        key={thread.id}
        className={`group/row w-full rounded-[var(--qio-radius-md)] px-2 py-[6px] transition-colors flex items-center justify-between gap-1 ${
          active || rangeSelected
            ? `bg-[var(--qio-selection)] text-[var(--qio-text)] ${active ? "font-medium" : ""}`
            : "text-[var(--qio-text)] hover:bg-[var(--qio-hover)]"
        }`}
      >
        <button
          type="button"
          data-thread-target={thread.id}
          aria-current={active ? "true" : undefined}
          aria-describedby={status ? statusId : undefined}
          aria-pressed={canRangeSelect && selectedIds.size > 0 ? rangeSelected : undefined}
          onClick={(event) => {
            if (canRangeSelect && event.shiftKey) {
              selectRange(thread.id);
              return;
            }
            clearRange();
            onSelectThread(thread.id);
          }}
          onContextMenu={(event) => {
            if (!canArchiveRange || !rangeSelected) return;
            event.preventDefault();
            showArchiveMenu(event.currentTarget, event.clientX, event.clientY);
          }}
          onKeyDown={(event) => {
            if (canArchiveRange && rangeSelected &&
                (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10"))) {
              event.preventDefault();
              const rect = event.currentTarget.getBoundingClientRect();
              showArchiveMenu(event.currentTarget, rect.left + 8, rect.bottom + 2);
              return;
            }
            if (canRangeSelect && event.shiftKey && (event.key === "Enter" || event.key === " ")) {
              event.preventDefault();
              selectRange(thread.id);
            }
          }}
          className="min-w-0 flex-1 text-left flex items-center gap-2 rounded-[var(--qio-radius-sm)] cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--qio-focus)]"
        >
          <span className="text-[var(--qio-font-sm)] truncate">
            {thread.title || t("Untitled thread", "未命名对话")}
          </span>
        </button>

        {status && <span id={statusId} hidden>{status.label}</span>}
        <div className="flex items-center gap-0.5 shrink-0">
          {status && (
            <span className="inline-flex size-3.5 shrink-0 items-center justify-center" aria-hidden="true" title={status.label}>
              {status.icon ? <ShellIcon icon={status.icon} className={status.color} /> :
                <span aria-hidden="true" className={`rounded-full ${status.color}`} />}
            </span>
          )}
          {rangeSelected && <Check aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-[var(--qio-accent)]" />}
          {hasPending ? (
            <span className="px-1.5 py-0.5 rounded-full bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] text-[10.5px] font-mono">
              {thread.pending_approval_count}
            </span>
          ) : (
            <span className="w-[5ch] truncate text-right tabular-nums text-[var(--qio-font-micro)] text-[var(--qio-muted)] group-hover/row:invisible group-focus-within/row:invisible"
              title={thread.updated_at}
            >
              {threadAge(thread.last_activity_ms, thread.updated_at, t("now", "刚刚"), t("1d", "昨天"))}
            </span>
          )}
          {selectedIds.size === 0 && (
            <ThreadRowMenu
              thread={thread}
              canInteract={canInteract && Boolean(onUpdateThreadMeta)}
              onStartRename={() => {
                clearRange();
                setRenameDraft(thread.title);
                setRenamingId(thread.id);
              }}
              onTogglePin={() => void onUpdateThreadMeta?.(thread.id, { pinned: !thread.pinned })}
              onToggleArchive={() =>
                void onUpdateThreadMeta?.(thread.id, { archived: !thread.archived })
              }
              onDelete={() => onDeleteThread?.(thread.id)}
            />
          )}
        </div>
      </div>
    );
  };

  return (
    <aside id={sidebarId} style={{ "--sidebar-width": `${width}px` } as React.CSSProperties} className="relative w-[264px] shrink-0 lg:w-[var(--sidebar-width)] border-r border-[var(--qio-line-subtle)] bg-[var(--qio-sidebar)] flex flex-col min-h-0 select-none">
      {/* Top 48px Brand Header */}
      <div className="h-12 shrink-0 px-3.5 flex items-center justify-between gap-2">
        <div className="inline-flex items-center px-1 text-[var(--qio-text)]">
          <QioQioWordmark className="h-[20px] w-auto" />
        </div>
        <div className="flex items-center gap-0.5">
          <button
            type="button"
            onClick={onOpenSearch}
            title={t("Search QioQio (Ctrl/⌘+K)", "搜索 QioQio (Ctrl/⌘+K)")}
            aria-label={t("Search", "搜索")}
            aria-keyshortcuts="Control+K Meta+K"
            className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer ${shellIconFocus}`}
          >
            <ShellIcon icon={Search} />
          </button>
          <button
            type="button"
            onClick={onCollapse}
            title={t("Hide Sidebar", "隐藏侧边栏")}
            aria-label={t("Hide Sidebar", "隐藏侧边栏")}
            className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer ${shellIconFocus}`}
          >
            <ShellIcon icon={PanelLeft} />
          </button>
        </div>
      </div>

      {/* Primary Action: SurfaceCard New Thread + Schedules nav */}
      <div className="px-3 pt-1 pb-2 space-y-1.5">
        <button
          type="button"
          disabled={!canInteract}
          onClick={onOpenNewThread}
          className={`w-full h-9 px-3 rounded-[10px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] hover:bg-[var(--qio-hover)] disabled:opacity-45 transition-colors flex items-center justify-between cursor-pointer ${shellIconFocus}`}
        >
          <span className="inline-flex items-center gap-2.5 min-w-0">
            <ShellIcon icon={SquarePen} className="text-[var(--qio-accent)]" />
            <span className="text-[var(--qio-font-sm)] font-semibold text-[var(--qio-text)] truncate">
              {t("New Thread", "新对话")}
            </span>
          </span>
        </button>

        {onOpenSchedules && (
          <button
            type="button"
            onClick={onOpenSchedules}
            className={`w-full h-8 px-2.5 rounded-[var(--qio-radius-md)] inline-flex items-center gap-2 text-[var(--qio-font-sm)] transition-colors cursor-pointer ${
              activeView === "schedules"
                ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium"
                : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"
            }`}
          >
            <CalendarClock className="w-4 h-4 shrink-0" />
            <span className="truncate">{t("Schedules", "定时计划")}</span>
          </button>
        )}
      </div>

      {/* Projects Filter & Sort Bar */}
      <div className="px-3 pb-1.5 flex items-center justify-between gap-1">
        <FloatingPopover
          placement="bottom"
          align="start"
          onEscapeInside={restoreProjectFilterFocus}
          widthClass="w-[228px]"
          trigger={({ open, toggle }) => (
            <button
              ref={projectFilterTrigger}
              type="button"
              onClick={toggle}
              className={`h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] transition-colors cursor-pointer max-w-[160px] ${
                open
                  ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
                  : selectedProject
                    ? "text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)]"
                    : "text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
              }`}
            >
              {selectedProject && (
                <Folder className="w-3.5 h-3.5 shrink-0 text-[var(--qio-secondary)]" />
              )}
              <span className="truncate font-medium">
                {selectedProject ?? t("Projects", "项目")}
              </span>
              <ChevronDown className="w-3 h-3 shrink-0 opacity-70" />
            </button>
          )}
        >
          {({ close }) => (
            <>
              <BubbleMenuRow
                label={t("All Projects", "所有项目")}
                meta={String(activeThreads.length)}
                leading={<Layers className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                selected={selectedProject === null}
                onClick={() => {
                  setSelectedProject(null);
                  close();
                  restoreProjectFilterFocus();
                }}
              />
              {projectCounts.length > 0 && <BubbleDivider />}
              {projectCounts.map(([name, count]) => (
                <BubbleMenuRow
                  key={name}
                  label={name}
                  meta={String(count)}
                  leading={<Folder className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  selected={selectedProject === name}
                  onClick={() => {
                    setSelectedProject(name);
                    close();
                    restoreProjectFilterFocus();
                  }}
                />
              ))}
            </>
          )}
        </FloatingPopover>

        <div className="flex items-center gap-0.5">
          <button
            type="button"
            onClick={() => setSortBy((s) => (s === "recent" ? "title" : "recent"))}
            title={
              sortBy === "recent"
                ? t("Sorted by recent activity (click for A-Z)", "按最近活跃排序（点击切换名称排序）")
                : t("Sorted by title A-Z (click for recent)", "按标题排序（点击切换最近活跃）")
            }
            aria-label={t("Sort by title A-Z", "按标题排序")}
            aria-pressed={sortBy === "title"}
            className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer ${shellIconFocus}`}
          >
            <ArrowUpDown className="w-3.5 h-3.5" />
          </button>

          {(totalPending > 0 || onlyPending) && (
            <button
              type="button"
              onClick={() => setOnlyPending((p) => !p)}
              title={t("Filter pending approvals", "仅看待审批会话")}
              className={`h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-font-micro)] font-medium transition-colors cursor-pointer ${
                onlyPending
                  ? "bg-[var(--qio-warning-soft)] text-[var(--qio-warning)]"
                  : "text-[var(--qio-warning)] hover:bg-[var(--qio-action-hover)]"
              }`}
            >
              <ShieldAlert className="w-3.5 h-3.5" />
              <span className="font-mono">{totalPending}</span>
            </button>
          )}
        </div>
      </div>

      {selectedIds.size > 0 && (
        <div className="mx-2 mb-1 flex shrink-0 items-center justify-between gap-2 rounded-[var(--qio-radius-md)] bg-[var(--qio-sunken)] px-2 py-1 text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
          <span role="status">{t(`${selectedIds.size} selected`, `已选 ${selectedIds.size} 条`)}</span>
          <div className="flex flex-wrap items-center justify-end gap-1">
            <button
              type="button"
              onClick={() => clearRange(true)}
              className="rounded-[var(--qio-radius-sm)] px-1.5 py-1 text-[var(--qio-text)] hover:bg-[var(--qio-hover)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            >
              {t("Clear selection", "清除选择")}
            </button>
            {onUpdateThreadMeta && selectedIds.size > 1 && (
              <button
                ref={archiveTrigger}
                type="button"
                disabled={archiveResult === "sending"}
                onClick={() => confirmRange(archiveTrigger.current)}
                className="inline-flex items-center gap-1 rounded-[var(--qio-radius-sm)] bg-[var(--qio-raised)] px-1.5 py-1 text-[var(--qio-text)] hover:bg-[var(--qio-hover)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] disabled:opacity-50 cursor-pointer"
              >
                <Archive className="h-3 w-3" />
                {t("Archive selected", "归档所选")}
              </button>
            )}
          </div>
        </div>
      )}

      {menu && createPortal(
        <div
          role="menu"
          aria-label={t("Selected conversation actions", "所选会话操作")}
          style={{ left: menu.x, top: menu.y }}
          className="fixed z-50 w-44 rounded-[var(--qio-radius-bubble)] border border-[var(--qio-line)] bg-[var(--qio-raised)] p-1 shadow-[var(--qio-shadow-bubble)]"
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              setArchiveMenu(null);
              menu.opener.focus({ preventScroll: true });
            } else if (event.key === "Tab") {
              event.preventDefault();
              setArchiveMenu(null);
              menu.opener.focus({ preventScroll: true });
            }
          }}
        >
          <button
            ref={archiveMenuItem}
            type="button"
            role="menuitem"
            onClick={() => confirmRange(menu.opener)}
            className="flex min-h-7 w-full items-center gap-2 rounded-[var(--qio-radius-bubble-row)] px-2.5 py-1 text-left text-[var(--qio-font-xs)] text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)] focus-visible:bg-[var(--qio-selection)] focus-visible:outline-none cursor-pointer"
          >
            <Archive className="h-3.5 w-3.5" />
            {t("Archive selected", "归档所选")}
          </button>
        </div>,
        document.body,
      )}
      {pendingArchive && (
        <ConversationConfirmation
          headline={t(`Archive ${pendingArchive.ids.length} conversations?`, `归档 ${pendingArchive.ids.length} 条会话？`)}
          description={t("These conversations will move to Archived. You can restore them later.", "这些会话将移到「已归档」，之后可恢复。")}
          confirmLabel={t(`Archive ${pendingArchive.ids.length} conversations`, `归档 ${pendingArchive.ids.length} 条会话`)}
          opener={pendingArchive.opener}
          onClose={() => setArchiveConfirmation(null)}
          onConfirm={() => void archiveSelected()}
        />
      )}
      {archiveResult && (
        <div role="status" className="mx-2 mb-1 rounded-[var(--qio-radius-md)] bg-[var(--qio-sunken)] px-2 py-1.5 text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
          {archiveResult === "sending" ? (
            <span>{t("Sending archive requests…", "正在发送归档请求…")}</span>
          ) : (
            <>
              {archiveResult.sent > 0 && (
                <p>{t(`Archive requests sent: ${archiveResult.sent}. Archiving is not yet confirmed.`, `已发送 ${archiveResult.sent} 条归档请求，尚未确认完成。`)}</p>
              )}
              {archiveResult.failed > 0 && (
                <p className="text-[var(--qio-warning)]">{t(`Could not send ${archiveResult.failed} archive requests.`, `${archiveResult.failed} 条归档请求未能发送。`)}</p>
              )}
            </>
          )}
        </div>
      )}

      {/* Scrollable Thread List */}
      <div
        ref={listRef}
        onKeyDown={(event) => {
          if (event.key === "Escape" && selectedIds.size > 0 && !event.nativeEvent.isComposing) {
            event.preventDefault();
            event.stopPropagation();
            clearRange();
          }
        }}
        className="flex-1 min-h-0 overflow-y-auto qio-scrollbar px-2 py-1 space-y-3"
      >
        {pinnedList.length > 0 && (
          <div className="space-y-0.5">
            <button
              type="button"
              aria-label={t("Pinned", "已置顶")}
              aria-expanded={pinnedOpen}
              aria-controls={`${sidebarId}-pinned`}
              onClick={() => setPinnedOpen((open) => !open)}
              className={`flex w-full min-w-0 items-center justify-between gap-1.5 rounded-[var(--qio-radius-sm)] px-2 py-1 text-left text-[var(--qio-font-micro)] font-medium text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer ${shellIconFocus}`}
            >
              <span className="inline-flex min-w-0 items-center gap-1.5">
                <Pin aria-hidden="true" className="size-3 shrink-0 opacity-80" />
                <span className="truncate">{t("Pinned", "已置顶")}</span>
              </span>
              <span className="inline-flex shrink-0 items-center gap-1">
                <span className="font-mono">{pinnedList.length}</span>
                {pinnedOpen ? <ChevronDown aria-hidden="true" className="size-3" /> : <ChevronRight aria-hidden="true" className="size-3" />}
              </span>
            </button>
            <div id={`${sidebarId}-pinned`} hidden={!pinnedOpen} className="space-y-0.5">
              {pinnedOpen && pinnedList.map(renderRow)}
            </div>
          </div>
        )}

        {pinnedList.length === 0 && grouped.length === 0 ? (
          <div className="px-3 py-8 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
            {t("No matching threads", "暂无匹配的对话")}
          </div>
        ) : (
          grouped.map(([projectName, items], index) => {
            const expanded = !foldedProjects.has(projectName);
            const groupId = `${sidebarId}-project-${index}`;
            const Chevron = expanded ? ChevronDown : ChevronRight;
            return (
              <div key={projectName} className="space-y-0.5">
                <button
                  type="button"
                  aria-label={projectName}
                  aria-expanded={expanded}
                  aria-controls={groupId}
                  title={projectName}
                  onClick={() => setFoldedProjects((previous) => {
                    const next = new Set(previous);
                    if (next.has(projectName)) next.delete(projectName); else next.add(projectName);
                    return next;
                  })}
                  className={`flex w-full min-w-0 items-center justify-between gap-1.5 rounded-[var(--qio-radius-sm)] px-2 py-1 text-left text-[var(--qio-font-micro)] font-medium text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer ${shellIconFocus}`}
                >
                  <span className="inline-flex min-w-0 items-center gap-1.5">
                    <Folder aria-hidden="true" className="size-3 shrink-0 opacity-80" />
                    <span className="truncate">{projectName}</span>
                  </span>
                  <span className="inline-flex shrink-0 items-center gap-1">
                    <span className="font-mono">{items.length}</span>
                    <Chevron aria-hidden="true" className="size-3" />
                  </span>
                </button>
                <div id={groupId} hidden={!expanded} className="space-y-0.5">
                  {expanded && items.map(renderRow)}
                </div>
              </div>
            );
          })
        )}

        {archivedThreads.length > 0 && (
          <div className="pt-1 border-t border-[var(--qio-line-subtle)] space-y-0.5">
            <button
              type="button"
              aria-expanded={archivedOpen}
              aria-controls={`${sidebarId}-archived`}
              onClick={() => setArchivedOpen((o) => !o)}
              className={`w-full px-2 py-1.5 rounded-[var(--qio-radius-md)] flex items-center justify-between text-[var(--qio-font-micro)] font-medium text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer ${shellIconFocus}`}
            >
              <span className="inline-flex items-center gap-1.5">
                {archivedOpen ? (
                  <ChevronDown className="w-3 h-3" />
                ) : (
                  <ChevronRight className="w-3 h-3" />
                )}
                <Archive className="w-3 h-3 opacity-80" />
                <span>{t("Archived", "已归档")}</span>
              </span>
              <span className="font-mono">{archivedThreads.length}</span>
            </button>
            <div id={`${sidebarId}-archived`} hidden={!archivedOpen} className="space-y-0.5">
              {archivedOpen && archivedThreads.map(renderRow)}
            </div>
          </div>
        )}
      </div>

      {/* Bottom Settings & Theme Footer */}
      <div className="shrink-0 p-2 border-t border-[var(--qio-line-subtle)] flex items-center justify-between gap-1">
        {onOpenSettings && (
          <button
            type="button"
            onClick={onOpenSettings}
            className={`flex-1 h-8 px-2.5 rounded-[var(--qio-radius-md)] inline-flex items-center gap-2 text-[var(--qio-font-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer ${shellIconFocus}`}
          >
            <ShellIcon icon={Settings} />
            <span className="truncate font-medium">{t("Settings", "设置")}</span>
          </button>
        )}
        <FloatingPopover
          placement="top"
          align="end"
          widthClass="w-[228px]"
          trigger={({ open, toggle }) => (
            <button
              type="button"
              onClick={toggle}
              title={t("Appearance", "外观与主题")}
              aria-label={t("Appearance", "外观与主题")}
              className={`h-8 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] transition-colors cursor-pointer ${
                open
                  ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
                  : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"
              }`}
            >
              <Palette className="w-4 h-4 shrink-0" />
              {!onOpenSettings && (
                <span className="truncate font-medium">{t("Appearance", "外观与主题")}</span>
              )}
            </button>
          )}
        >
          {({ close }) => (
            <>
              <BubbleSectionLabel>{t("Theme", "主题")}</BubbleSectionLabel>
              {WEB_THEME_OPTIONS.map((opt) => (
                <BubbleMenuRow
                  key={opt.id}
                  label={t(opt.labelEn, opt.labelZh)}
                  leading={
                    <span
                      className="w-3.5 h-3.5 rounded-full border border-[var(--qio-line)] shrink-0"
                      style={{ background: opt.swatch }}
                    />
                  }
                  selected={theme === opt.id}
                  onClick={() => {
                    setTheme(opt.id);
                    close();
                  }}
                />
              ))}
              <BubbleDivider />
              <BubbleMenuRow
                label={t("Switch to 中文", "Switch to English")}
                meta={locale === "zh-CN" ? "中文" : "EN"}
                leading={<Globe className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                onClick={() => {
                  toggleLocale();
                  close();
                }}
              />
            </>
          )}
        </FloatingPopover>
      </div>
      {onWidthChange && (
        <div
          role="separator"
          tabIndex={0}
          aria-label={t("Resize session sidebar", "调整会话侧栏宽度")}
          aria-controls={sidebarId}
          aria-orientation="vertical"
          aria-valuemin={MIN_SIDEBAR_WIDTH}
          aria-valuemax={MAX_SIDEBAR_WIDTH}
          aria-valuenow={width}
          className="absolute inset-y-0 -right-1 z-10 hidden w-2 cursor-col-resize touch-none hover:bg-[var(--qio-action-hover)] focus-visible:bg-[var(--qio-focus)] focus-visible:outline-none lg:block"
          onPointerDown={(event) => {
            if (event.button !== 0 || drag.current) return;
            event.currentTarget.setPointerCapture(event.pointerId);
            drag.current = { pointerId: event.pointerId, x: event.clientX, width };
          }}
          onPointerMove={(event) => {
            const start = drag.current;
            if (start?.pointerId !== event.pointerId) return;
            onWidthChange(clampSidebarWidth(start.width + event.clientX - start.x));
          }}
          onLostPointerCapture={() => { drag.current = null; }}
          onKeyDown={(event) => {
            const widths: Partial<Record<string, number>> = {
              ArrowLeft: width - 10,
              ArrowRight: width + 10,
              Home: MIN_SIDEBAR_WIDTH,
              End: MAX_SIDEBAR_WIDTH,
            };
            const next = widths[event.key];
            if (next === undefined) return;
            event.preventDefault();
            onWidthChange(clampSidebarWidth(next));
          }}
        />
      )}
    </aside>
  );
}
