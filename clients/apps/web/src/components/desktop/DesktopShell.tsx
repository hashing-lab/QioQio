import {
  type QioClient,
  useActiveThread,
  useComposer,
  useQioConnection,
  useWorkspace,
} from "@qioqio/client-core";
import { Command as CommandIcon, Columns2, Lock, LogOut, RefreshCw, Smartphone } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { BannerBar } from "../shared/BannerBar";
import { TimelineList } from "../shared/TimelineList";
import { CommandPalette } from "./CommandPalette";
import { DesktopComposer } from "./DesktopComposer";
import { DesktopInspector } from "./DesktopInspector";
import { DesktopSidebar } from "./DesktopSidebar";
import { NewThreadDialog } from "./NewThreadDialog";

export interface DesktopShellProps {
  client: QioClient;
  onCycleLayout: () => void;
}

export function DesktopShell({ client, onCycleLayout }: DesktopShellProps) {
  const connection = useQioConnection(client);
  const workspace = useWorkspace(client);
  const activeThread = useActiveThread(client);
  const threadId = activeThread.activeThreadId ?? "";
  const composer = useComposer(client, threadId);

  const [showInspector, setShowInspector] = useState(true);
  const [showToolLogsExpanded, setShowToolLogsExpanded] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [newThreadOpen, setNewThreadOpen] = useState(false);

  const canInteract = connection.role === "operator" || connection.role === "admin";

  const cycleWorkMode = useCallback(() => {
    if (!canInteract || !activeThread.activeThreadId) return;
    const modes = workspace.catalog?.work_modes?.length
      ? workspace.catalog.work_modes
      : ["act", "plan", "auto"];
    const cur = activeThread.snapshot?.thread.work_mode ?? "act";
    const idx = modes.indexOf(cur);
    const next = modes[(idx + 1) % modes.length] ?? "act";
    void activeThread.setThreadConfig({ work_mode: next });
  }, [activeThread, canInteract, workspace.catalog?.work_modes]);

  useEffect(() => {
    if (!activeThread.activeThreadId && workspace.threads.length > 0) {
      void workspace.selectThread(workspace.threads[0]!.id);
    }
  }, [activeThread.activeThreadId, workspace]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((p) => !p);
        return;
      }
      if (e.shiftKey && e.key === "Tab") {
        e.preventDefault();
        cycleWorkMode();
        return;
      }
      if (e.ctrlKey && !e.metaKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        setShowToolLogsExpanded((p) => !p);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cycleWorkMode]);

  const summary = activeThread.snapshot?.thread;

  return (
    <div className="h-[100dvh] flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden">
      <header className="h-12 shrink-0 border-b border-[var(--qio-line)] bg-[var(--qio-surface)] px-3 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2.5 min-w-0">
          <span className="font-semibold text-sm tracking-tight">QioQio</span>
          <span className="text-xs text-[var(--qio-secondary)] truncate">
            {summary?.title ?? connection.hostName}
          </span>
          <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-sunken)] text-[11px] font-mono text-[var(--qio-accent)]">
            <Lock className="w-3 h-3" />
            <span>
              {connection.mode === "relay" ? "E2EE" : "Direct"} · {connection.status}
            </span>
          </span>
          {connection.sasCode && (
            <span className="hidden md:inline-block px-2 py-0.5 rounded-full border border-[var(--qio-line)] text-[11px] font-mono text-[var(--qio-secondary)]">
              SAS {connection.sasCode}
            </span>
          )}
          {connection.role && (
            <span className="px-2 py-0.5 rounded-full bg-[var(--qio-selection)] text-[11px] font-mono text-[var(--qio-text)]">
              {connection.role}
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            onClick={() => setPaletteOpen(true)}
            className="px-2.5 py-1 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1 cursor-pointer"
          >
            <CommandIcon className="w-3.5 h-3.5" />
            <span>Cmd+K</span>
          </button>
          <button
            type="button"
            onClick={() => void workspace.refreshWorkspace()}
            className="p-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
            aria-label="Refresh workspace"
          >
            <RefreshCw className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={() => setShowInspector((s) => !s)}
            className={`px-2.5 py-1 rounded-lg border text-xs inline-flex items-center gap-1 cursor-pointer ${
              showInspector
                ? "border-[var(--qio-accent)] bg-[var(--qio-selection)] text-[var(--qio-text)]"
                : "border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)]"
            }`}
          >
            <Columns2 className="w-3.5 h-3.5" />
            <span>Inspector</span>
          </button>
          <button
            type="button"
            onClick={onCycleLayout}
            title="Switch to Mobile Layout"
            className="p-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
            aria-label="Switch layout"
          >
            <Smartphone className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={() => void connection.logout()}
            title="Disconnect & Forget Device"
            className="p-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)] cursor-pointer"
            aria-label="Logout"
          >
            <LogOut className="w-3.5 h-3.5" />
          </button>
        </div>
      </header>

      <BannerBar banner={connection.banner} onDismiss={connection.clearBanner} />

      <div className="flex-1 flex min-h-0">
        <DesktopSidebar
          threads={workspace.threads}
          activeThreadId={activeThread.activeThreadId}
          canInteract={canInteract}
          onSelectThread={(tid) => void workspace.selectThread(tid)}
          onOpenNewThread={() => setNewThreadOpen(true)}
        />

        <main className="flex-1 flex flex-col min-w-0 min-h-0">
          {!activeThread.activeThreadId ? (
            <div className="flex-1 flex flex-col items-center justify-center p-6 text-center space-y-3">
              <div className="text-sm font-medium text-[var(--qio-text)]">
                No active thread selected
              </div>
              <p className="text-xs text-[var(--qio-secondary)] max-w-sm">
                Pick a thread from the left sidebar or create a new remote thread.
              </p>
              {canInteract && (
                <button
                  type="button"
                  onClick={() => setNewThreadOpen(true)}
                  className="px-4 py-2 rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
                >
                  New Thread
                </button>
              )}
            </div>
          ) : (
            <>
              <TimelineList
                items={activeThread.snapshot?.timeline ?? []}
                isLoading={activeThread.isLoading}
                role={connection.role}
                isMobile={false}
                showToolLogsExpanded={showToolLogsExpanded}
                onResolveApproval={(cid, dec) => void activeThread.resolveApproval(cid, dec)}
                onAnswerQuestion={(cid, ids, note) =>
                  void activeThread.answerQuestion(cid, ids, note)
                }
                onResolvePlan={(cid, ok) => void activeThread.resolvePlan(cid, ok)}
                onRewind={(mid, revert) => void activeThread.rewindThread(mid, revert)}
              />
              <DesktopComposer
                threadId={activeThread.activeThreadId}
                role={connection.role}
                activeThread={activeThread}
                workspace={workspace}
                composer={composer}
              />
            </>
          )}
        </main>

        {showInspector && (
          <DesktopInspector
            snapshot={activeThread.snapshot}
            onClose={() => setShowInspector(false)}
          />
        )}
      </div>

      <CommandPalette
        open={paletteOpen}
        onOpenChange={setPaletteOpen}
        threads={workspace.threads}
        onSelectThread={(tid) => void workspace.selectThread(tid)}
        onOpenNewThread={() => setNewThreadOpen(true)}
        onCycleWorkMode={cycleWorkMode}
        onToggleInspector={() => setShowInspector((s) => !s)}
        onToggleToolLogs={() => setShowToolLogsExpanded((s) => !s)}
        onCompactThread={() => void activeThread.compactThread()}
        onCycleLayout={onCycleLayout}
      />

      <NewThreadDialog
        open={newThreadOpen}
        workspace={workspace}
        onClose={() => setNewThreadOpen(false)}
      />
    </div>
  );
}
