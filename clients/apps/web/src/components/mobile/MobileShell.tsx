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
import {
  Bell,
  CalendarClock,
  FileDiff,
  Globe,
  List,
  LogOut,
  Monitor,
  Palette,
  Settings,
  SquarePen,
  Terminal,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useUiPrefs, WEB_THEME_OPTIONS } from "../../hooks/useThemeAndLocale";
import { useVisualViewportHeight } from "../../hooks/useVisualViewport";
import { SchedulesView } from "../schedules/SchedulesView";
import { SettingsView } from "../settings/SettingsView";
import { ApprovalsDrawer } from "../shared/ApprovalsDrawer";
import { BannerBar } from "../shared/BannerBar";
import { RewindDialog } from "../shared/RewindDialog";
import { TimelineList } from "../shared/TimelineList";
import { WebTerminalDrawer } from "../terminal/WebTerminalDrawer";
import { QioQioCatIcon } from "../ui/BrandMark";
import {
  BubbleDivider,
  BubbleMenuRow,
  BubbleSectionLabel,
  FloatingPopover,
} from "../ui/FloatingMenu";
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
  const { theme, setTheme, locale, toggleLocale, applyHostDefaults, t } = useUiPrefs();
  const connection = useQioConnection(client);
  const workspace = useWorkspace(client);
  const activeThread = useActiveThread(client);
  const threadId = activeThread.activeThreadId ?? "";
  const composer = useComposer(client, threadId);
  const dock = useThreadDock(client, activeThread.activeThreadId);
  const terminal = useRemoteTerminal(client, activeThread.activeThreadId);
  const schedAndSettings = useSchedulesAndSettings(client);
  const visualHeight = useVisualViewportHeight();

  const [mobileView, setMobileView] = useState<"workspace" | "schedules" | "settings">("workspace");
  const [sessionsOpen, setSessionsOpen] = useState(false);
  const [diffsOpen, setDiffsOpen] = useState(false);
  const appearanceTriggerRef = useRef<HTMLButtonElement>(null);
  const [terminalOpen, setTerminalOpen] = useState(false);
  const [newThreadOpen, setNewThreadOpen] = useState(false);
  const [approvalsOpen, setApprovalsOpen] = useState(false);
  const [rewindTargetId, setRewindTargetId] = useState<string | null>(null);
  const [rewindOpen, setRewindOpen] = useState(false);
  const [quickDrawer, setQuickDrawer] = useState<MobileQuickDrawerKind | null>(null);

  const canInteract = connection.role === "operator" || connection.role === "admin";

  useEffect(() => {
    if (workspace.catalog) {
      applyHostDefaults(workspace.catalog.desktop_theme, workspace.catalog.desktop_locale);
    }
  }, [applyHostDefaults, workspace.catalog]);

  useEffect(() => {
    if (!activeThread.activeThreadId && workspace.threads.length > 0) {
      const firstActive = workspace.threads.find((th) => !th.archived) ?? workspace.threads[0]!;
      void workspace.selectThread(firstActive.id);
    }
  }, [activeThread.activeThreadId, workspace]);

  const pendingHighRisk = (activeThread.snapshot?.timeline ?? []).find(
    (item): item is HighRiskApprovalItem =>
      item.kind === "approval_card" && item.high_risk && !item.resolution
  );

  const summary = activeThread.snapshot?.thread;
  const isConnected = connection.status === "connected";

  if (mobileView === "schedules") {
    return (
      <div
        className="flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden"
        style={{ height: visualHeight ? `${visualHeight}px` : "100dvh" }}
      >
        <SchedulesView
          role={connection.role}
          state={schedAndSettings}
          workspace={workspace}
          activeThreadId={activeThread.activeThreadId}
          onBack={() => setMobileView("workspace")}
        />
      </div>
    );
  }

  if (mobileView === "settings") {
    return (
      <div
        className="flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden"
        style={{ height: visualHeight ? `${visualHeight}px` : "100dvh" }}
      >
        <SettingsView
          role={connection.role}
          currentDeviceId={connection.deviceId}
          state={schedAndSettings}
          compact
          onBack={() => setMobileView("workspace")}
          onCycleLayout={onCycleLayout}
        />
      </div>
    );
  }

  return (
    <div
      className="flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden"
      style={{ height: visualHeight ? `${visualHeight}px` : "100dvh" }}
    >
      <header className="shrink-0 sticky top-0 z-20 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-canvas)]/95 backdrop-blur-sm px-2.5 pt-[calc(8px+env(safe-area-inset-top))] pb-2 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          <button
            type="button"
            onClick={() => setSessionsOpen(true)}
            aria-label={t("Open sessions", "打开会话列表")}
            className="min-h-[40px] min-w-[40px] rounded-[var(--qio-radius-md)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] inline-flex items-center justify-center shrink-0 cursor-pointer transition-colors"
          >
            <List className="w-5 h-5" />
          </button>
          <div className="min-w-0">
            <div className="text-[length:var(--qio-font-sm)] font-semibold truncate text-[var(--qio-text)]">
              {summary?.title ?? connection.hostName}
            </div>
            <div className="flex items-center gap-1.5 text-[11px] text-[var(--qio-muted)]">
              <span
                className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                  isConnected ? "bg-[var(--qio-success)]" : "bg-[var(--qio-warning)] animate-pulse"
                }`}
              />
              <span className="truncate">
                {!isConnected
                  ? t("Reconnecting…", "重连中…")
                  : connection.transportPath === "p2p_stun" ||
                      connection.transportPath === "lan_direct"
                    ? t("Direct · Encrypted", "已直连 · 加密")
                    : t("Connected · Encrypted", "已连接 · 加密")}
              </span>
            </div>
          </div>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {canInteract && (
            <button
              type="button"
              onClick={() => setNewThreadOpen(true)}
              aria-label={t("New Thread", "新对话")}
              className="min-h-[40px] min-w-[40px] rounded-[var(--qio-radius-md)] text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] inline-flex items-center justify-center cursor-pointer transition-colors"
            >
              <SquarePen className="w-[18px] h-[18px]" />
            </button>
          )}
          <button
            type="button"
            onClick={() => {
              void workspace.refreshPendingApprovals();
              setApprovalsOpen(true);
            }}
            aria-label={t("Pending Approvals", "待审批队列")}
            className={`min-h-[40px] px-2 rounded-[var(--qio-radius-md)] text-[var(--qio-font-xs)] inline-flex items-center gap-1 cursor-pointer transition-colors ${
              workspace.pendingApprovals.length > 0
                ? "bg-[var(--qio-warning-soft)] text-[var(--qio-warning)]"
                : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)]"
            }`}
          >
            <Bell className="w-4 h-4" />
            {workspace.pendingApprovals.length > 0 && (
              <span className="font-mono font-semibold">{workspace.pendingApprovals.length}</span>
            )}
          </button>
          <button
            type="button"
            onClick={() => setDiffsOpen(true)}
            aria-label={t("Open diffs", "查看文件变更")}
            className="min-h-[40px] px-2.5 rounded-[var(--qio-radius-md)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] text-[var(--qio-font-xs)] inline-flex items-center gap-1 cursor-pointer transition-colors"
          >
            <FileDiff className="w-4 h-4" />
            <span className="font-mono">{activeThread.snapshot?.diffs.length ?? 0}</span>
          </button>

          <FloatingPopover
            placement="bottom"
            align="end"
            widthClass="w-[236px]"
            trigger={({ open, toggle }) => (
              <button
                type="button"
                onClick={toggle}
                ref={appearanceTriggerRef}
                aria-label={t("Appearance & Connection", "外观与连接")}
                aria-expanded={open}
                className={`min-h-[40px] min-w-[40px] rounded-[var(--qio-radius-md)] inline-flex items-center justify-center cursor-pointer transition-colors ${
                  open
                    ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
                    : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)]"
                }`}
              >
                <Palette className="w-[18px] h-[18px]" />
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
                  label={t("Computer Terminal", "电脑终端")}
                  leading={<Terminal className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    setTerminalOpen(true);
                    close();
                  }}
                />
                <BubbleMenuRow
                  label={t("Scheduled Tasks", "定时计划")}
                  leading={<CalendarClock className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    setMobileView("schedules");
                    close();
                  }}
                />
                <BubbleMenuRow
                  label={t("Settings Center", "设置中心")}
                  leading={<Settings className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    setMobileView("settings");
                    close();
                  }}
                />
                <BubbleMenuRow
                  label={t("Switch to 中文", "Switch to English")}
                  meta={locale === "zh-CN" ? "中文" : "EN"}
                  leading={<Globe className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    toggleLocale();
                    close();
                  }}
                />
                <BubbleMenuRow
                  label={t("Desktop Layout", "桌面完整工作台")}
                  leading={<Monitor className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    onCycleLayout();
                    close();
                  }}
                />
                <BubbleDivider />
                <BubbleMenuRow
                  label={t("Disconnect", "断开连接")}
                  leading={<LogOut className="w-3.5 h-3.5" />}
                  danger
                  onClick={() => {
                    close();
                    void connection.logout();
                  }}
                />
              </>
            )}
          </FloatingPopover>
        </div>
      </header>

      <BannerBar banner={connection.banner} onDismiss={connection.clearBanner} />

      {!activeThread.activeThreadId ? (
        <div className="flex-1 flex flex-col items-center justify-center p-6 text-center space-y-4">
          <div className="w-12 h-12 rounded-2xl bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center">
            <QioQioCatIcon className="w-7 h-7" />
          </div>
          <div className="text-[var(--qio-font-lg)] font-semibold text-[var(--qio-text)]">
            {t("No thread selected", "未选择会话")}
          </div>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => setSessionsOpen(true)}
              className="min-h-[44px] px-4 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] text-[var(--qio-font-sm)] font-medium cursor-pointer"
            >
              {t("Browse Threads", "浏览会话")}
            </button>
            {canInteract && (
              <button
                type="button"
                onClick={() => setNewThreadOpen(true)}
                className="min-h-[44px] px-4 rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[var(--qio-font-sm)] font-medium cursor-pointer"
              >
                {t("New Thread", "新对话")}
              </button>
            )}
          </div>
        </div>
      ) : (
        <>
          <TimelineList
            key={threadId}
            items={activeThread.snapshot?.timeline ?? []}
            isLoading={activeThread.isLoading}
            role={connection.role}
            isMobile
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
        dock={dock}
        role={connection.role}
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
        timeline={activeThread.snapshot?.timeline ?? []}
        initialTargetId={rewindTargetId}
        onConfirmRewind={(mid, revert) => void activeThread.rewindThread(mid, revert)}
      />

      <WebTerminalDrawer
        open={terminalOpen}
        role={connection.role}
        threadId={activeThread.activeThreadId}
        terminal={terminal}
        compact
        onClose={() => {
          setTerminalOpen(false);
          appearanceTriggerRef.current?.focus({ preventScroll: true });
        }}
      />
    </div>
  );
}
