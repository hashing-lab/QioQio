import type { UseWorkspaceResult } from "@qioqio/client-core";
import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Archive, ArchiveRestore, ChevronDown, ChevronRight, Pin, PinOff, Plus, Trash2 } from "lucide-react";
import { ConversationConfirmation } from "../shared/ConversationConfirmation";
import { useEffect, useState } from "react";
import { Drawer } from "vaul";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BrowseHostDirPanel } from "../shared/BrowseHostDirPanel";
import { FloatingSelect } from "../ui/FloatingMenu";

export interface MobileSessionsDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  workspace: UseWorkspaceResult;
  activeThreadId: string | null;
  canInteract: boolean;
  onOpenNewThread: () => void;
}

export function MobileSessionsDrawer({
  open,
  onOpenChange,
  workspace,
  activeThreadId,
  canInteract,
  onOpenNewThread,
}: MobileSessionsDrawerProps) {
  const { t } = useUiPrefs();
  const [archivedOpen, setArchivedOpen] = useState(false);

  const [pending, setPending] = useState<{id: string; opener: HTMLButtonElement} | null>(null);
  useEffect(() => { setPending(null); }, [activeThreadId, open, canInteract]);
  const target = pending && workspace.threads.find(th => th.id === pending.id);

  const [query, setQuery] = useState("");
  useEffect(() => { if (!open) setQuery(""); }, [open]);
  const needle = query.trim().toLowerCase();
  const matches = needle ? workspace.threads.filter(th =>
    [th.title, th.project_name].some(value => value?.toLowerCase().includes(needle))
  ) : workspace.threads;
  const activeThreads = matches.filter((th) => !th.archived);
  const pinned = activeThreads.filter((th) => Boolean(th.pinned));
  const normal = activeThreads.filter((th) => !th.pinned);
  const archived = matches.filter((th) => Boolean(th.archived));

  useEffect(() => {
    if (pending && !target) setPending(null);
  }, [pending, target]);

  const renderCard = (th: RemoteThreadSummary) => (
    <div
      key={th.id}
      className={`rounded-xl border px-3 py-2.5 space-y-1.5 ${
        th.id === activeThreadId
          ? "border-[var(--qio-accent)] bg-[var(--qio-selection)]"
          : "border-[var(--qio-line)] bg-[var(--qio-raised)]"
      }`}
    >
      <button
        type="button"
        aria-current={activeThreadId === th.id ? "true" : undefined}
        onClick={() => {
          void workspace.selectThread(th.id);
          onOpenChange(false);
        }}
        className="w-full text-left space-y-1 cursor-pointer"
      >
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs font-semibold text-[var(--qio-text)] truncate">{th.title}</span>
          {th.pending_approval_count > 0 && (
            <span className="px-2 py-0.5 rounded-full bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] text-[10px] font-mono shrink-0">
              {th.pending_approval_count} {t("pending", "待审批")}
            </span>
          )}
        </div>
        <div className="text-[11px] font-mono text-[var(--qio-muted)] truncate">
          {th.project_name} · {th.work_mode} · {th.scenario ?? "minimal"}
        </div>
      </button>

      {canInteract && (
        <div className="flex items-center gap-1 pt-1 border-t border-[var(--qio-line-subtle)] text-[11px]">
          <button
            type="button"
            onClick={() => void workspace.updateThreadMeta(th.id, { pinned: !th.pinned })}
            className="min-h-[30px] px-2 rounded-lg text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] inline-flex items-center gap-1 cursor-pointer"
          >
            {th.pinned ? <PinOff className="w-3 h-3" /> : <Pin className="w-3 h-3" />}
            <span>{th.pinned ? t("Unpin", "取消置顶") : t("Pin", "置顶")}</span>
          </button>
          <button
            type="button"
            onClick={() => void workspace.updateThreadMeta(th.id, { archived: !th.archived })}
            className="min-h-[30px] px-2 rounded-lg text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] inline-flex items-center gap-1 cursor-pointer"
          >
            {th.archived ? (
              <ArchiveRestore className="w-3 h-3" />
            ) : (
              <Archive className="w-3 h-3" />
            )}
            <span>{th.archived ? t("Restore", "恢复") : t("Archive", "归档")}</span>
          </button>
          <button
            type="button"
            onClick={e => setPending({id: th.id, opener: e.currentTarget})}
            className="ml-auto min-h-[30px] px-2 rounded-lg text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)] inline-flex items-center gap-1 cursor-pointer"
          >
            <Trash2 className="w-3 h-3" />
            <span>{t("Delete", "删除")}</span>
          </button>
        </div>
      )}
    </div>
  );

  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content onEscapeKeyDown={e => { if (open && canInteract && target) e.preventDefault(); }} className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[82dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="flex items-center justify-between px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)]">
              {needle ? t(`Matches (${matches.length})`, `匹配会话 (${matches.length})`) : t(`Threads (${activeThreads.length})`, `会话列表 (${activeThreads.length})`)}
            </Drawer.Title>
            {canInteract && (
              <button
                type="button"
                onClick={() => {
                  onOpenChange(false);
                  onOpenNewThread();
                }}
                className="min-h-[36px] px-3 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium inline-flex items-center gap-1 cursor-pointer"
              >
                <Plus className="w-3.5 h-3.5" />
                <span>{t("New Thread", "新对话")}</span>
              </button>
            )}
          </div>
          {workspace.threads.length > 0 && (
            <input type="search" aria-label={t("Filter by title or project", "按标题或项目筛选")}
              placeholder={t("Filter by title or project", "按标题或项目筛选")}
              value={query} onChange={e => setQuery(e.target.value)}
              className="mx-3 mt-2 shrink-0 min-w-0 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-surface)] px-3 py-2 text-sm text-[var(--qio-text)]" />
          )}
          <div className="flex-1 overflow-y-auto qio-scrollbar p-3 space-y-2">
            {needle && matches.length === 0 && <div role="status" className="text-sm text-[var(--qio-muted)]">{t("No matching sessions", "没有匹配的会话")}</div>}
            {pinned.length > 0 && (
              <div className="space-y-1.5">
                <div className="text-[11px] font-medium text-[var(--qio-muted)] px-1">
                  {t("Pinned", "已置顶")}
                </div>
                {pinned.map(renderCard)}
              </div>
            )}
            <div className="space-y-1.5">{normal.map(renderCard)}</div>
            {archived.length > 0 && (
              <div className="pt-2 border-t border-[var(--qio-line-subtle)] space-y-1.5">
                <button
                  type="button"
                  aria-expanded={archivedOpen}
                  onClick={() => setArchivedOpen((o) => !o)}
                  className="w-full px-1 py-1 flex items-center justify-between text-xs font-medium text-[var(--qio-muted)] cursor-pointer"
                >
                  <span className="inline-flex items-center gap-1.5">
                    {archivedOpen ? (
                      <ChevronDown className="w-3.5 h-3.5" />
                    ) : (
                      <ChevronRight className="w-3.5 h-3.5" />
                    )}
                    <span>{t("Archived", "已归档")}</span>
                  </span>
                  <span className="font-mono">{archived.length}</span>
                </button>
                {archivedOpen && archived.map(renderCard)}
              </div>
            )}
          </div>
          {open && canInteract && target && pending && (
            <ConversationConfirmation
              headline={t("Delete conversation?", "删除会话？")} subject={target.title}
              description={t("This cannot be undone.", "此操作无法撤销。")}
              confirmLabel={t("Delete", "删除")} danger opener={pending.opener}
              onClose={() => setPending(null)}
              onConfirm={() => { setPending(null); void workspace.deleteThread(target.id); }}
            />
          )}
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}

export interface MobileNewThreadDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  workspace: UseWorkspaceResult;
}

export function MobileNewThreadDrawer({
  open,
  onOpenChange,
  workspace,
}: MobileNewThreadDrawerProps) {
  const { t } = useUiPrefs();
  const catalog = workspace.catalog;
  const [projectId, setProjectId] = useState<string | null | undefined>(workspace.projects[0]?.id);
  const [workdirOverride, setWorkdirOverride] = useState<string | null>(null);
  const [scenario, setScenario] = useState(catalog?.default_scenario ?? "minimal");
  const [workMode, setWorkMode] = useState("act");
  const [useWorktree, setUseWorktree] = useState(false);
  const [prompt, setPrompt] = useState("");

  // undefined: no project has loaded yet; null: the displayed project disappeared.
  const firstProjectId = workspace.projects[0]?.id;
  const selectedProjectId = projectId === undefined ? firstProjectId
    : workspace.projects.some((p) => p.id === projectId) ? projectId : null;
  useEffect(() => {
    if (selectedProjectId !== projectId) setProjectId(selectedProjectId);
  }, [projectId, selectedProjectId]);
  const needsWorkspace = selectedProjectId === null && !workdirOverride;

  const scenarioOptions = (
    catalog?.scenarios?.length ? catalog.scenarios : [{ id: "minimal", label: "Minimal" }]
  ).map((s) => ({ value: s.id, label: s.label }));
  const modeOptions = (
    catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]
  ).map((m) => ({ value: m, label: m }));

  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[88dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)]">
              {t("New Remote Thread", "新建远程对话")}
            </Drawer.Title>
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-4 space-y-3 text-xs">
            <div className="space-y-1.5">
              <div className="font-medium text-[var(--qio-secondary)]">
                {t("Pinned Workspaces", "常用工作区")}
              </div>
              <div className="flex flex-wrap gap-1.5">
                {workspace.projects.map((p) => (
                  <button
                    key={p.id}
                    aria-pressed={!workdirOverride && selectedProjectId === p.id}
                    type="button"
                    onClick={() => {
                      setWorkdirOverride(null);
                      setProjectId(p.id);
                    }}
                    className={`min-h-[38px] px-3 rounded-xl border text-xs cursor-pointer ${
                      !workdirOverride && selectedProjectId === p.id
                        ? "border-[var(--qio-accent)] bg-[var(--qio-selection)] font-medium text-[var(--qio-text)]"
                        : "border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)]"
                    }`}
                  >
                    {p.name}
                  </button>
                ))}
              </div>
            </div>

            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">
                {t("Browse Host Directory", "浏览宿主机目录")}{" "}
                {workdirOverride ? `(${workdirOverride})` : ""}
              </div>
              <BrowseHostDirPanel
                allowedRoots={workspace.allowedRoots}
                listing={workspace.dirListing}
                loading={workspace.dirLoading}
                error={workspace.dirError}
                selectedPath={workdirOverride}
                onBrowse={(path) => void workspace.browseHostDir(path)}
                onSelectPath={(path) => setWorkdirOverride(path)}
              />
            </div>

            <div className="grid grid-cols-2 gap-2">
              <div className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2 py-1 flex items-center">
                <FloatingSelect
                  ariaLabel={t("Scenario", "场景")}
                  value={scenario}
                  options={scenarioOptions}
                  onChange={setScenario}
                />
              </div>
              <div className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2 py-1 flex items-center">
                <FloatingSelect
                  ariaLabel={t("Work Mode", "执行挡位")}
                  value={workMode}
                  options={modeOptions}
                  onChange={setWorkMode}
                />
              </div>
            </div>

            {needsWorkspace && <p role="status" className="text-xs text-[var(--qio-secondary)]">{t("Workspace unavailable. Choose a workspace or directory.", "原工作区不可用，请重新选择工作区或目录。")}</p>}
            <label className="flex items-center gap-2 text-xs text-[var(--qio-text)]">
              <input
                type="checkbox"
                checked={useWorktree}
                onChange={(e) => setUseWorktree(e.target.checked)}
              />
              <span>{t("Create Git Worktree", "创建独立 Git Worktree")}</span>
            </label>

            <textarea
              rows={2}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              placeholder={t("Optional initial prompt…", "可选的初始提示词…")}
              className="w-full rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] p-2.5 text-xs"
            />

            <button
              type="button"
              disabled={needsWorkspace}
              onClick={() => {
                if (needsWorkspace) return;
                void workspace.createThread({
                  project_id: workdirOverride
                    ? null
                    : selectedProjectId ?? null,
                  workdir_override: workdirOverride,
                  scenario,
                  work_mode: workMode,
                  use_git_worktree: useWorktree,
                  initial_prompt: prompt.trim() || null,
                });
                onOpenChange(false);
              }}
              className="w-full min-h-[44px] rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-sm font-medium cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
            >
              {t("Create Thread", "创建对话")}
            </button>
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}
