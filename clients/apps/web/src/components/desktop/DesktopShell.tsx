import {
  type QioClient,
  useActiveThread,
  useComposer,
  useQioConnection,
  useRemoteTerminal,
  useSchedulesAndSettings,
  useThreadDock,
  useWorkspace,
} from "@qioqio/client-core";
import { SquarePen } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { SchedulesView } from "../schedules/SchedulesView";
import { SettingsView } from "../settings/SettingsView";
import { ApprovalsDrawer } from "../shared/ApprovalsDrawer";
import { BannerBar } from "../shared/BannerBar";
import { RewindDialog } from "../shared/RewindDialog";
import { TimelineList } from "../shared/TimelineList";
import { WebTerminalDrawer } from "../terminal/WebTerminalDrawer";
import { QioQioCatIcon } from "../ui/BrandMark";
import { CommandPalette } from "./CommandPalette";
import { DesktopComposer } from "./DesktopComposer";
import { DesktopHeader } from "./DesktopHeader";
import { usePreviewFileReference } from "./usePreviewFileReference";
import { DesktopInspector } from "./DesktopInspector";
import { DEFAULT_SIDEBAR_WIDTH, DesktopSidebar } from "./DesktopSidebar";
import { NewThreadDialog } from "./NewThreadDialog";

export interface DesktopShellProps {
  client: QioClient;
  onCycleLayout: () => void;
}

/**
 * Mirrors QioQio Desktop's pure workspace shell:
 * - Full-height collapsible `264px` left sidebar (`--qio-sidebar`)
 * - Calm right main column on `--qio-canvas` with minimalist `48px` breadcrumb bar
 * - Collapsible 6-tab Right Dock + Admin-only bottom E2EE Web Terminal drawer
 */
export function DesktopShell({ client, onCycleLayout }: DesktopShellProps) {
  const { applyHostDefaults, t } = useUiPrefs();
  const connection = useQioConnection(client);
  const workspace = useWorkspace(client);
  const activeThread = useActiveThread(client);
  const threadId = activeThread.activeThreadId ?? "";
  const composer = useComposer(client, threadId);
  const dock = useThreadDock(client, activeThread.activeThreadId);
  const terminal = useRemoteTerminal(client, activeThread.activeThreadId);
  const schedAndSettings = useSchedulesAndSettings(client);

  const [primaryView, setPrimaryView] = useState<"workspace" | "schedules" | "settings">(
    "workspace"
  );
  const [sidebarWidth, setSidebarWidth] = useState(DEFAULT_SIDEBAR_WIDTH);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [showInspector, setShowInspector] = useState(false);
  const inspectorToggle = useRef<HTMLButtonElement>(null);
  function closeInspector() {
    setShowInspector(false);
    inspectorToggle.current?.focus({ preventScroll: true });
  }
  const [expandedInspectorThread, setExpandedInspectorThread] = useState<string | null>(null);
  const inspectorExpanded = Boolean(showInspector && threadId && expandedInspectorThread === threadId);
  useEffect(() => {
    setExpandedInspectorThread(null);
  }, [threadId, showInspector, primaryView]);
  const terminalTriggerRef = useRef<HTMLButtonElement>(null);
  const [showTerminal, setShowTerminal] = useState(false);
  const [showToolLogsExpanded, setShowToolLogsExpanded] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [newThreadOpen, setNewThreadOpen] = useState(false);
  const [approvalsOpen, setApprovalsOpen] = useState(false);
  const [rewindTargetId, setRewindTargetId] = useState<string | null>(null);
  const [rewindOpen, setRewindOpen] = useState(false);

  const canInteract = connection.role === "operator" || connection.role === "admin";
  const { composerInput, referencePreviewFile } = usePreviewFileReference(
    composer, threadId, canInteract, inspectorExpanded, () => setExpandedInspectorThread(null),
  );

  useEffect(() => {
    if (workspace.catalog) {
      applyHostDefaults(workspace.catalog.desktop_theme, workspace.catalog.desktop_locale);
    }
  }, [applyHostDefaults, workspace.catalog]);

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
      const firstActive = workspace.threads.find((th) => !th.archived) ?? workspace.threads[0]!;
      void workspace.selectThread(firstActive.id);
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
        return;
      }
      if (e.ctrlKey && !e.metaKey && e.key === "`") {
        e.preventDefault();
        setShowTerminal((p) => !p);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cycleWorkMode]);

  const summary = activeThread.snapshot?.thread;
  const timeline = activeThread.snapshot?.timeline ?? [];
  const diffCount = activeThread.snapshot?.diffs.length ?? 0;
  const isEmptyThread =
    Boolean(activeThread.activeThreadId) && !activeThread.isLoading && timeline.length === 0;

  if (primaryView === "settings") {
    return (
      <div className="h-[100dvh] flex bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden">
        <SettingsView
          role={connection.role}
          currentDeviceId={connection.deviceId}
          state={schedAndSettings}
          onBack={() => setPrimaryView("workspace")}
          onCycleLayout={onCycleLayout}
        />
      </div>
    );
  }

  return (
    <div className="h-[100dvh] flex bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden">
      {sidebarOpen && (
        <DesktopSidebar
          width={sidebarWidth}
          onWidthChange={setSidebarWidth}
          threads={workspace.threads}
          activeThreadId={activeThread.activeThreadId}
          activeView={primaryView}
          canInteract={canInteract}
          onSelectThread={(tid) => {
            setPrimaryView("workspace");
            void workspace.selectThread(tid);
          }}
          onOpenNewThread={() => setNewThreadOpen(true)}
          onOpenSearch={() => setPaletteOpen(true)}
          onOpenSchedules={() => setPrimaryView("schedules")}
          onOpenSettings={() => setPrimaryView("settings")}
          onCollapse={() => setSidebarOpen(false)}
          onUpdateThreadMeta={workspace.updateThreadMeta}
          onDeleteThread={(tid) => void workspace.deleteThread(tid)}
        />
      )}

      {primaryView === "schedules" ? (
        <SchedulesView
          role={connection.role}
          state={schedAndSettings}
          workspace={workspace}
          activeThreadId={activeThread.activeThreadId}
          onBack={() => setPrimaryView("workspace")}
        />
      ) : (
        <div className="flex-1 flex flex-col min-w-0 min-h-0">
          <DesktopHeader
            connection={connection}
            summary={summary}
            sidebarOpen={sidebarOpen}
            canInteract={canInteract}
            pendingApprovalCount={workspace.pendingApprovals.length}
            diffCount={diffCount}
            showInspector={showInspector}
            inspectorToggleRef={inspectorToggle}
            showTerminal={showTerminal}
            terminalTriggerRef={terminalTriggerRef}
            terminalActive={terminal.session.status === "open"}
            onShowSidebar={() => setSidebarOpen(true)}
            onOpenNewThread={() => setNewThreadOpen(true)}
            onRefreshWorkspace={() => void workspace.refreshWorkspace()}
            onOpenPalette={() => setPaletteOpen(true)}
            onCycleLayout={onCycleLayout}
            onOpenApprovals={() => {
              void workspace.refreshPendingApprovals();
              setApprovalsOpen(true);
            }}
            onToggleTerminal={() => setShowTerminal((s) => !s)}
            onToggleInspector={() => setShowInspector((s) => !s)}
          />

          <BannerBar banner={connection.banner} onDismiss={connection.clearBanner} />

          <div className="flex-1 flex min-h-0">
            <main className={inspectorExpanded ? "hidden" : "flex-1 flex flex-col min-w-0 min-h-0"}>
              {!activeThread.activeThreadId ? (
                <div className="flex-1 flex flex-col items-center justify-center p-6 text-center space-y-4">
                  <div className="w-12 h-12 rounded-2xl bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center">
                    <QioQioCatIcon className="w-7 h-7" />
                  </div>
                  <div className="space-y-1">
                    <h2 className="text-[var(--qio-font-lg)] font-semibold text-[var(--qio-text)]">
                      {t("Start a conversation", "开始一段新对话")}
                    </h2>
                    <p className="text-[var(--qio-font-xs)] text-[var(--qio-muted)] max-w-sm">
                      {t(
                        "Select a thread from the sidebar or create a new remote thread.",
                        "从左侧选择一个已有会话，或新建远程对话。"
                      )}
                    </p>
                  </div>
                  {canInteract && (
                    <button
                      type="button"
                      onClick={() => setNewThreadOpen(true)}
                      className="h-9 px-4 rounded-[10px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] hover:bg-[var(--qio-hover)] text-[var(--qio-font-sm)] font-medium text-[var(--qio-text)] inline-flex items-center gap-2 cursor-pointer transition-colors"
                    >
                      <SquarePen className="w-4 h-4 text-[var(--qio-accent)]" />
                      <span>{t("New Thread", "新对话")}</span>
                    </button>
                  )}
                </div>
              ) : isEmptyThread ? (
                <div className="flex-1 flex flex-col items-center justify-center px-4 pb-12 gap-6 min-h-0 overflow-y-auto">
                  <div className="flex flex-col items-center text-center gap-3">
                    <div className="w-11 h-11 rounded-2xl bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center">
                      <QioQioCatIcon className="w-6 h-6" />
                    </div>
                    <h1 className="text-[var(--qio-font-hero)] font-semibold tracking-tight text-[var(--qio-text)]">
                      {t("What can I help you build?", "有什么可以帮你？")}
                    </h1>
                  </div>
                  <DesktopComposer
                    threadId={activeThread.activeThreadId}
                    role={connection.role}
                    activeThread={activeThread}
                    workspace={workspace}
                    composer={composer}
                    inputRef={composerInput}
                    centered
                  />
                </div>
              ) : (
                <>
                  <TimelineList
                    key={threadId}
                    items={timeline}
                    isLoading={activeThread.isLoading}
                    role={connection.role}
                    isMobile={false}
                    showToolLogsExpanded={showToolLogsExpanded}
                    onResolveApproval={(cid, dec) => void activeThread.resolveApproval(cid, dec)}
                    onAnswerQuestion={(cid, ids, note) =>
                      activeThread.answerQuestion(cid, ids, note)
                    }
                    onResolvePlan={(cid, ok) => void activeThread.resolvePlan(cid, ok)}
                    onRewind={(mid, revert) => void activeThread.rewindThread(mid, revert)}
                    onOpenRewindDialog={(mid) => {
                      setRewindTargetId(mid ?? null);
                      setRewindOpen(true);
                    }}
                    onDismissErrorBanner={(bid) => void activeThread.dismissErrorBanner(bid)}
                  />
                  <DesktopComposer
                    threadId={activeThread.activeThreadId}
                    role={connection.role}
                    activeThread={activeThread}
                    workspace={workspace}
                    composer={composer}
                    inputRef={composerInput}
                    onOpenRewind={() => {
                      setRewindTargetId(null);
                      setRewindOpen(true);
                    }}
                  />
                </>
              )}

              <WebTerminalDrawer
                open={showTerminal}
                role={connection.role}
                threadId={activeThread.activeThreadId}
                terminal={terminal}
                onClose={() => {
                  setShowTerminal(false);
                  terminalTriggerRef.current?.focus({ preventScroll: true });
                }}
              />
            </main>

            <DesktopInspector
              visible={showInspector}
              snapshot={activeThread.snapshot}
              dock={dock}
              role={connection.role}
              fileExpanded={inspectorExpanded}
              onFileExpandedChange={(expanded) => setExpandedInspectorThread(expanded ? threadId : null)}
              onClose={closeInspector}
              onReferenceFile={referencePreviewFile}
            />
          </div>
        </div>
      )}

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

      <ApprovalsDrawer
        open={approvalsOpen}
        onClose={() => setApprovalsOpen(false)}
        approvals={workspace.pendingApprovals}
        role={connection.role}
        onJumpToThread={(tid) => void workspace.selectThread(tid)}
        onResolve={(tid, cid, dec) => void workspace.resolveApprovalForThread(tid, cid, dec)}
      />

      <RewindDialog
        open={rewindOpen}
        onClose={() => setRewindOpen(false)}
        timeline={timeline}
        initialTargetId={rewindTargetId}
        onConfirmRewind={(mid, revert) => void activeThread.rewindThread(mid, revert)}
      />
    </div>
  );
}
