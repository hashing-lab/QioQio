import type { Ref } from "react";
import type { UseQioConnectionResult } from "@qioqio/client-core";
import type { RemoteThreadSummary } from "@qioqio/protocol";
import {
  Bell,
  Command as CommandIcon,
  Globe,
  Lock,
  LogOut,
  PanelLeft,
  PanelRight,
  RefreshCw,
  Smartphone,
  SquarePen,
  PanelBottom,
} from "lucide-react";
import { ShellIcon, shellIconFocus } from "../ui/ShellIcon";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BubbleDivider, BubbleMenuRow, FloatingPopover } from "../ui/FloatingMenu";

export interface DesktopHeaderProps {
  connection: UseQioConnectionResult;
  summary: RemoteThreadSummary | undefined;
  sidebarOpen: boolean;
  canInteract: boolean;
  pendingApprovalCount: number;
  diffCount: number;
  showInspector: boolean;
  inspectorToggleRef?: Ref<HTMLButtonElement>;
  showTerminal: boolean;
  terminalActive: boolean;
  onShowSidebar: () => void;
  onOpenNewThread: () => void;
  onRefreshWorkspace: () => void;
  onOpenPalette: () => void;
  onCycleLayout: () => void;
  onOpenApprovals: () => void;
  terminalTriggerRef?: Ref<HTMLButtonElement>;
  onToggleTerminal: () => void;
  onToggleInspector: () => void;
}

export function DesktopHeader({
  connection,
  summary,
  sidebarOpen,
  canInteract,
  pendingApprovalCount,
  diffCount,
  showInspector,
  inspectorToggleRef,
  showTerminal,
  terminalActive,
  onShowSidebar,
  onOpenNewThread,
  onRefreshWorkspace,
  onOpenPalette,
  onCycleLayout,
  onOpenApprovals,
  terminalTriggerRef,
  onToggleTerminal,
  onToggleInspector,
}: DesktopHeaderProps) {
  const { locale, toggleLocale, t } = useUiPrefs();
  const isConnected = connection.status === "connected";

  return (
    <header className="h-12 shrink-0 px-4 flex items-center justify-between gap-3 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-canvas)]">
      <div className="flex items-center gap-2 min-w-0">
        {!sidebarOpen && (
          <>
            <button
              type="button"
              onClick={onShowSidebar}
              title={t("Show Sidebar", "显示侧边栏")}
              aria-label={t("Show Sidebar", "显示侧边栏")}
              className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer shrink-0 ${shellIconFocus}`}
            >
              <ShellIcon icon={PanelLeft} />
            </button>
            {canInteract && (
              <button
                type="button"
                onClick={onOpenNewThread}
                title={t("New Thread", "新对话")}
                aria-label={t("New Thread", "新对话")}
                className={`w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer shrink-0 ${shellIconFocus}`}
              >
                <ShellIcon icon={SquarePen} />
              </button>
            )}
          </>
        )}

        <div className="flex items-center gap-1.5 min-w-0 text-[length:var(--qio-font-sm)]">
          {summary?.project_name && (
            <>
              <span className="text-[var(--qio-muted)] truncate max-w-[160px]">
                {summary.project_name}
              </span>
              <span className="text-[var(--qio-muted)] opacity-50">/</span>
            </>
          )}
          <span className="font-medium text-[var(--qio-text)] truncate">
            {summary?.title ?? connection.hostName}
          </span>
        </div>
      </div>

      <div className="flex items-center gap-1 shrink-0">
        <FloatingPopover
          placement="bottom"
          align="end"
          fitViewport
          widthClass="w-[248px]"
          trigger={({ open, toggle }) => (
            <button
              type="button"
              onClick={toggle}
              aria-expanded={open}
              className={`h-7 px-2.5 rounded-full inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] font-medium transition-colors cursor-pointer ${
                isConnected
                  ? "bg-[var(--qio-success-soft)] text-[var(--qio-success)] hover:opacity-85"
                  : "bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] hover:opacity-85"
              }`}
            >
              <span
                className={`w-1.5 h-1.5 rounded-full ${
                  isConnected ? "bg-[var(--qio-success)]" : "bg-[var(--qio-warning)] animate-pulse"
                }`}
              />
              <span>
                {!isConnected
                  ? t("Reconnecting…", "重连中…")
                  : connection.transportPath === "p2p_stun" ||
                      connection.transportPath === "lan_direct"
                    ? t("Direct", "已直连")
                    : t("Connected", "已连接")}
              </span>
            </button>
          )}
        >
          {({ close }) => (
            <>
              <div className="px-2.5 py-1.5 space-y-1">
                <div className="text-[var(--qio-font-xs)] font-medium text-[var(--qio-text)] truncate">
                  {connection.hostName}
                </div>
                <div className="flex items-center gap-1.5 text-[var(--qio-font-micro)] text-[var(--qio-muted)]">
                  <Lock className="w-3 h-3 shrink-0" />
                  <span>
                    {!isConnected
                      ? t("Reconnecting…", "正在重新连接…")
                      : connection.transportPath === "p2p_stun" ||
                          connection.transportPath === "lan_direct"
                        ? t("Encrypted direct · Auto fastest route", "加密直连 · 自动优选最快线路")
                        : t("Encrypted · Auto fastest route", "加密连接 · 自动优选最快线路")}
                  </span>
                </div>
              </div>
              <BubbleDivider />
              <BubbleMenuRow
                label={t("Refresh Workspace", "刷新工作区")}
                leading={<RefreshCw className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                onClick={() => {
                  onRefreshWorkspace();
                  close();
                }}
              />
              <BubbleMenuRow
                label={t("Command Palette", "命令面板")}
                meta="⌘K"
                leading={<CommandIcon className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                onClick={() => {
                  onOpenPalette();
                  close();
                }}
              />
              <BubbleMenuRow
                label={t("Switch to Mobile View", "切换到移动端视图")}
                leading={<Smartphone className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                onClick={() => {
                  onCycleLayout();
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
              <BubbleDivider />
              <BubbleMenuRow
                label={t("Disconnect & Forget", "断开连接并移除设备")}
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

        <button
          type="button"
          onClick={onOpenApprovals}
          title={t("Pending Approvals", "待审批队列")}
          aria-label={t("Pending Approvals", "待审批队列")}
          className={`h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-font-xs)] transition-colors cursor-pointer ${shellIconFocus} ${
            pendingApprovalCount > 0
              ? "bg-[var(--qio-warning-soft)] text-[var(--qio-warning)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          <ShellIcon icon={Bell} />
          {pendingApprovalCount > 0 && (
            <span className="font-mono text-[length:var(--qio-font-micro)] font-semibold">
              {pendingApprovalCount}
            </span>
          )}
        </button>

        <button
          type="button"
          ref={terminalTriggerRef}
          onClick={onToggleTerminal}
          title={t("Host Terminal (Ctrl+`)", "宿主机终端 (Ctrl+`)")}
          aria-label={t("Host Terminal", "宿主机终端")}
          className={`h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] transition-colors cursor-pointer ${shellIconFocus} ${
            showTerminal
              ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          <ShellIcon icon={PanelBottom} />
          {terminalActive && <span className="w-1.5 h-1.5 rounded-full bg-[var(--qio-success)]" />}
        </button>

        <button
          type="button"
          ref={inspectorToggleRef}
          aria-expanded={showInspector}
          onClick={onToggleInspector}
          title={t("Toggle Right Sidebar", "切换右侧检视栏")}
          aria-label={t("Toggle Right Sidebar", "切换右侧检视栏")}
          className={`h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] transition-colors cursor-pointer ${shellIconFocus} ${
            showInspector
              ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          <ShellIcon icon={PanelRight} />
          {diffCount > 0 && (
            <span className="font-mono text-[length:var(--qio-font-micro)] text-[var(--qio-accent)]">
              {diffCount}
            </span>
          )}
        </button>
      </div>
    </header>
  );
}
