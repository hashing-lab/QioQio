import {
  type QioClient,
  useActiveThread,
  useComposer,
  useQioConnection,
  useWorkspace,
} from "@qioqio/client-core";
import { FileDiff, List, Lock, LogOut, Monitor } from "lucide-react";
import { useEffect, useState } from "react";
import { useVisualViewportHeight } from "../../hooks/useVisualViewport";
import { BannerBar } from "../shared/BannerBar";
import { TimelineList } from "../shared/TimelineList";
import { MobileComposerDock, type MobileQuickDrawerKind } from "./MobileComposerDock";
import {
  MobileDiffsDrawer,
  MobileNewThreadDrawer,
  MobileQuickActionDrawer,
  MobileSessionsDrawer,
} from "./MobileDrawers";
import {
  type HighRiskApprovalItem,
  MobileHighRiskApprovalBar,
} from "./MobileHighRiskApprovalBar";

export interface MobileShellProps {
  client: QioClient;
  onCycleLayout: () => void;
}

export function MobileShell({ client, onCycleLayout }: MobileShellProps) {
  const connection = useQioConnection(client);
  const workspace = useWorkspace(client);
  const activeThread = useActiveThread(client);
  const threadId = activeThread.activeThreadId ?? "";
  const composer = useComposer(client, threadId);
  const visualHeight = useVisualViewportHeight();

  const [sessionsOpen, setSessionsOpen] = useState(false);
  const [diffsOpen, setDiffsOpen] = useState(false);
  const [newThreadOpen, setNewThreadOpen] = useState(false);
  const [quickDrawer, setQuickDrawer] = useState<MobileQuickDrawerKind | null>(null);

  const canInteract = connection.role === "operator" || connection.role === "admin";

  useEffect(() => {
    if (!activeThread.activeThreadId && workspace.threads.length > 0) {
      void workspace.selectThread(workspace.threads[0]!.id);
    }
  }, [activeThread.activeThreadId, workspace]);

  const pendingHighRisk = (activeThread.snapshot?.timeline ?? []).find(
    (item): item is HighRiskApprovalItem =>
      item.kind === "approval_card" && item.high_risk && !item.resolution
  );

  const summary = activeThread.snapshot?.thread;

  return (
    <div
      className="flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden"
      style={{ height: visualHeight ? `${visualHeight}px` : "100dvh" }}
    >
      <header className="shrink-0 sticky top-0 z-20 border-b border-[var(--qio-line)] bg-[var(--qio-surface)] px-3 pt-[calc(8px+env(safe-area-inset-top))] pb-2 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={() => setSessionsOpen(true)}
            aria-label="Open sessions"
            className="min-h-[38px] min-w-[38px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] inline-flex items-center justify-center shrink-0 cursor-pointer"
          >
            <List className="w-4 h-4" />
          </button>
          <div className="min-w-0">
            <div className="text-xs font-semibold truncate">
              {summary?.title ?? connection.hostName}
            </div>
            <div className="flex items-center gap-1.5 text-[10px] font-mono text-[var(--qio-secondary)]">
              <span className="inline-flex items-center gap-0.5 text-[var(--qio-accent)]">
                <Lock className="w-2.5 h-2.5" />
                <span>{connection.mode === "relay" ? "E2EE" : "Direct"}</span>
              </span>
              <span>· {connection.status}</span>
              {connection.role && <span>· {connection.role}</span>}
            </div>
          </div>
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          <button
            type="button"
            onClick={() => setDiffsOpen(true)}
            aria-label="Open diffs"
            className="min-h-[38px] px-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs inline-flex items-center gap-1 cursor-pointer"
          >
            <FileDiff className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
            <span className="font-mono">{activeThread.snapshot?.diffs.length ?? 0}</span>
          </button>
          <button
            type="button"
            onClick={onCycleLayout}
            aria-label="Switch layout"
            className="min-h-[38px] min-w-[38px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] inline-flex items-center justify-center cursor-pointer"
          >
            <Monitor className="w-4 h-4" />
          </button>
          <button
            type="button"
            onClick={() => void connection.logout()}
            aria-label="Logout"
            className="min-h-[38px] min-w-[38px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-danger)] inline-flex items-center justify-center cursor-pointer"
          >
            <LogOut className="w-4 h-4" />
          </button>
        </div>
      </header>

      <BannerBar banner={connection.banner} onDismiss={connection.clearBanner} />

      {!activeThread.activeThreadId ? (
        <div className="flex-1 flex flex-col items-center justify-center p-6 text-center space-y-3">
          <div className="text-sm font-medium">No thread selected</div>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setSessionsOpen(true)}
              className="min-h-[44px] px-4 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-medium cursor-pointer"
            >
              Browse Threads
            </button>
            {canInteract && (
              <button
                type="button"
                onClick={() => setNewThreadOpen(true)}
                className="min-h-[44px] px-4 rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
              >
                New Thread
              </button>
            )}
          </div>
        </div>
      ) : (
        <>
          <TimelineList
            items={activeThread.snapshot?.timeline ?? []}
            isLoading={activeThread.isLoading}
            role={connection.role}
            isMobile
            onResolveApproval={(cid, dec) => void activeThread.resolveApproval(cid, dec)}
            onAnswerQuestion={(cid, ids, note) =>
              void activeThread.answerQuestion(cid, ids, note)
            }
            onResolvePlan={(cid, ok) => void activeThread.resolvePlan(cid, ok)}
            onRewind={(mid, revert) => void activeThread.rewindThread(mid, revert)}
          />

          {pendingHighRisk && (
            <MobileHighRiskApprovalBar
              card={pendingHighRisk}
              role={connection.role}
              onResolve={(cid, dec) => void activeThread.resolveApproval(cid, dec)}
            />
          )}

          <MobileComposerDock
            role={connection.role}
            activeThread={activeThread}
            composer={composer}
            onOpenQuickDrawer={setQuickDrawer}
          />
        </>
      )}

      <MobileSessionsDrawer
        open={sessionsOpen}
        onOpenChange={setSessionsOpen}
        workspace={workspace}
        activeThreadId={activeThread.activeThreadId}
        canInteract={canInteract}
        onOpenNewThread={() => setNewThreadOpen(true)}
      />

      <MobileDiffsDrawer
        open={diffsOpen}
        onOpenChange={setDiffsOpen}
        activeThread={activeThread}
      />

      <MobileNewThreadDrawer
        open={newThreadOpen}
        onOpenChange={setNewThreadOpen}
        workspace={workspace}
      />

      <MobileQuickActionDrawer
        kind={quickDrawer}
        onClose={() => setQuickDrawer(null)}
        threadId={threadId}
        workspace={workspace}
        activeThread={activeThread}
        composer={composer}
      />
    </div>
  );
}
