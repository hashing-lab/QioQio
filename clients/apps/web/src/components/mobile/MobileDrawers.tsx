import type {
  UseActiveThreadResult,
  UseComposerResult,
  UseWorkspaceResult,
} from "@qioqio/client-core";
import { Plus, RotateCcw, Sparkles, FileText } from "lucide-react";
import { useEffect, useState } from "react";
import { Drawer } from "vaul";
import { DEFAULT_SLASH_COMMANDS } from "../../adapters/createBrowserClient";
import { DiffViewer } from "../../dom-widgets/DiffViewer";
import { BrowseHostDirPanel } from "../shared/BrowseHostDirPanel";
import type { MobileQuickDrawerKind } from "./MobileComposerDock";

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
  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[82dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="flex items-center justify-between px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)]">
              Threads ({workspace.threads.length})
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
                <span>New Thread</span>
              </button>
            )}
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-3 space-y-1.5">
            {workspace.threads.map((t) => (
              <button
                key={t.id}
                type="button"
                onClick={() => {
                  void workspace.selectThread(t.id);
                  onOpenChange(false);
                }}
                className={`w-full text-left rounded-xl border px-3 py-2.5 space-y-1 cursor-pointer ${
                  t.id === activeThreadId
                    ? "border-[var(--qio-accent)] bg-[var(--qio-selection)]"
                    : "border-[var(--qio-line)] bg-[var(--qio-raised)]"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold text-[var(--qio-text)] truncate">
                    {t.title}
                  </span>
                  {t.pending_approval_count > 0 && (
                    <span className="px-2 py-0.5 rounded-full bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] text-[10px] font-mono">
                      {t.pending_approval_count} pending
                    </span>
                  )}
                </div>
                <div className="text-[11px] font-mono text-[var(--qio-muted)] truncate">
                  {t.project_name} · {t.work_mode} · {t.scenario ?? "minimal"}
                </div>
              </button>
            ))}
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}

export interface MobileDiffsDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  activeThread: UseActiveThreadResult;
}

export function MobileDiffsDrawer({ open, onOpenChange, activeThread }: MobileDiffsDrawerProps) {
  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[85dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)]">
              Thread Diffs ({activeThread.snapshot?.diffs.length ?? 0})
            </Drawer.Title>
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-3">
            <DiffViewer
              files={activeThread.snapshot?.diffs ?? []}
              defaultViewMode="unified"
              allowSideBySide={false}
              compact
            />
          </div>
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
  const catalog = workspace.catalog;
  const [projectId, setProjectId] = useState(workspace.projects[0]?.id ?? "");
  const [workdirOverride, setWorkdirOverride] = useState<string | null>(null);
  const [scenario, setScenario] = useState(catalog?.default_scenario ?? "minimal");
  const [workMode, setWorkMode] = useState("act");
  const [useWorktree, setUseWorktree] = useState(false);
  const [prompt, setPrompt] = useState("");

  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qioqio-line)] border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[88dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)]">
              New Remote Thread
            </Drawer.Title>
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-4 space-y-3 text-xs">
            <div className="space-y-1.5">
              <div className="font-medium text-[var(--qio-secondary)]">Pinned Workspaces</div>
              <div className="flex flex-wrap gap-1.5">
                {workspace.projects.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    onClick={() => {
                      setWorkdirOverride(null);
                      setProjectId(p.id);
                    }}
                    className={`min-h-[38px] px-3 rounded-xl border text-xs cursor-pointer ${
                      !workdirOverride && projectId === p.id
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
                Browse Host Directory {workdirOverride ? `(${workdirOverride})` : ""}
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
              <select
                value={scenario}
                onChange={(e) => setScenario(e.target.value)}
                className="min-h-[40px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2.5 text-xs"
              >
                {(catalog?.scenarios?.length
                  ? catalog.scenarios
                  : [{ id: "minimal", label: "minimal" }]
                ).map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.label}
                  </option>
                ))}
              </select>
              <select
                value={workMode}
                onChange={(e) => setWorkMode(e.target.value)}
                className="min-h-[40px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2.5 text-xs font-mono"
              >
                {(catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]).map(
                  (m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  )
                )}
              </select>
            </div>

            <label className="flex items-center gap-2 text-xs text-[var(--qio-text)]">
              <input
                type="checkbox"
                checked={useWorktree}
                onChange={(e) => setUseWorktree(e.target.checked)}
              />
              <span>Create Git Worktree</span>
            </label>

            <textarea
              rows={2}
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              placeholder="Optional initial prompt…"
              className="w-full rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] p-2.5 text-xs"
            />

            <button
              type="button"
              onClick={() => {
                void workspace.createThread({
                  project_id: workdirOverride ? null : projectId || workspace.projects[0]?.id || null,
                  workdir_override: workdirOverride,
                  scenario,
                  work_mode: workMode,
                  use_git_worktree: useWorktree,
                  initial_prompt: prompt.trim() || null,
                });
                onOpenChange(false);
              }}
              className="w-full min-h-[44px] rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-sm font-medium cursor-pointer"
            >
              Create Thread
            </button>
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}

export interface MobileQuickActionDrawerProps {
  kind: MobileQuickDrawerKind | null;
  onClose: () => void;
  threadId: string;
  workspace: UseWorkspaceResult;
  activeThread: UseActiveThreadResult;
  composer: UseComposerResult;
}

export function MobileQuickActionDrawer({
  kind,
  onClose,
  threadId,
  workspace,
  activeThread,
  composer,
}: MobileQuickActionDrawerProps) {
  const [query, setQuery] = useState("");
  const [revertFiles, setRevertFiles] = useState(false);
  const catalog = workspace.catalog;

  useEffect(() => {
    if (kind === "mention" && threadId) {
      void workspace.searchWorkspaceEntries(threadId, query, "all", 40);
    }
  }, [kind, query, threadId, workspace]);

  const userMessages = (activeThread.snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "user_message" }> =>
      item.kind === "user_message"
  );

  return (
    <Drawer.Root open={kind !== null} onOpenChange={(o) => !o && onClose()}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[75dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)] capitalize">
              {kind === "mention"
                ? "Insert @File or @Skill"
                : kind === "slash"
                  ? "Slash Commands"
                  : kind ?? ""}
            </Drawer.Title>
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-3 space-y-2 text-xs">
            {kind === "mention" && (
              <>
                <input
                  type="search"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Search workspace files & skills…"
                  className="w-full min-h-[40px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 text-xs"
                />
                {workspace.searchEntries.map((entry) => (
                  <button
                    key={`${entry.kind}:${entry.name}`}
                    type="button"
                    onClick={() => {
                      composer.setText(
                        `${composer.text}${composer.text && !composer.text.endsWith(" ") ? " " : ""}@${entry.name} `
                      );
                      onClose();
                    }}
                    className="w-full flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-left cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2 min-w-0">
                      {entry.kind === "skill" ? (
                        <Sparkles className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
                      ) : (
                        <FileText className="w-4 h-4 text-[var(--qio-secondary)] shrink-0" />
                      )}
                      <span className="font-mono truncate">{entry.name}</span>
                    </span>
                    <span className="text-[10px] text-[var(--qio-muted)]">{entry.source}</span>
                  </button>
                ))}
              </>
            )}

            {kind === "slash" &&
              DEFAULT_SLASH_COMMANDS.map((cmd) => (
                <button
                  key={cmd.name}
                  type="button"
                  onClick={() => {
                    composer.setText(`/${cmd.name} ${composer.text}`);
                    onClose();
                  }}
                  className="w-full flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-left cursor-pointer"
                >
                  <span className="font-mono font-semibold text-[var(--qio-accent)]">
                    /{cmd.name}
                  </span>
                  <span className="text-[var(--qio-secondary)] truncate">{cmd.description}</span>
                </button>
              ))}

            {kind === "scenario" &&
              (catalog?.scenarios?.length
                ? catalog.scenarios
                : [{ id: "minimal", label: "minimal", description: "Minimal default scenario" }]
              ).map((s) => (
                <button
                  key={s.id}
                  type="button"
                  onClick={() => {
                    void activeThread.setThreadConfig({ scenario: s.id });
                    onClose();
                  }}
                  className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer"
                >
                  <div className="font-medium text-[var(--qio-text)]">{s.label}</div>
                  {s.description && (
                    <div className="text-[var(--qio-secondary)] mt-0.5">{s.description}</div>
                  )}
                </button>
              ))}

            {kind === "mode" &&
              (catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]).map(
                (m) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => {
                      void activeThread.setThreadConfig({ work_mode: m });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-3 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono font-medium cursor-pointer"
                  >
                    {m}
                  </button>
                )
              )}

            {kind === "model" && (
              <div className="space-y-3">
                <div className="font-medium text-[var(--qio-secondary)]">Models</div>
                {(catalog?.models ?? []).map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    onClick={() => {
                      void activeThread.setThreadConfig({ model_id: m.id });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer"
                  >
                    {m.label}
                  </button>
                ))}
                <div className="font-medium text-[var(--qio-secondary)] pt-1">Agents</div>
                {(catalog?.agents ?? []).map((a) => (
                  <button
                    key={a.id}
                    type="button"
                    disabled={!a.available}
                    onClick={() => {
                      void activeThread.setThreadConfig({ agent_backend: a.id });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] disabled:opacity-45 cursor-pointer"
                  >
                    {a.label} {!a.available ? "(unavailable)" : ""}
                  </button>
                ))}
              </div>
            )}

            {kind === "rewind" && (
              <div className="space-y-2">
                <label className="flex items-center gap-2 text-xs text-[var(--qio-text)]">
                  <input
                    type="checkbox"
                    checked={revertFiles}
                    onChange={(e) => setRevertFiles(e.target.checked)}
                  />
                  <span>Also revert git files to checkpoint</span>
                </label>
                {userMessages.length === 0 ? (
                  <div className="text-[var(--qio-muted)] py-4 text-center">
                    No user messages to rewind to.
                  </div>
                ) : (
                  userMessages.map((msg) => (
                    <button
                      key={msg.id}
                      type="button"
                      onClick={() => {
                        void activeThread.rewindThread(msg.id, revertFiles);
                        onClose();
                      }}
                      className="w-full flex items-center gap-2 text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer"
                    >
                      <RotateCcw className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                      <span className="truncate">{msg.text}</span>
                    </button>
                  ))
                )}
              </div>
            )}
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}
