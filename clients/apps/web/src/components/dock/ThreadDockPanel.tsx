import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteThreadSnapshot } from "@qioqio/protocol";
import {
  Activity,
  CheckSquare,
  Diff,
  FolderOpen,
  GitFork,
  Layers,
  X,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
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
}

export function ThreadDockPanel({
  snapshot,
  dock,
  role,
  compact = false,
  onClose,
}: ThreadDockPanelProps) {
  const { t } = useUiPrefs();
  const [tab, setTab] = useState<DockTabId>("diff");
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
    if (!threadId) return;
    if (tab === "diff") void dock.refreshGitStatus();
    else if (tab === "files") void dock.listFiles(dock.currentDir || null);
    else if (tab === "blackboard") void dock.refreshBlackboard();
    else if (tab === "tasks") void dock.refreshTasks();
    else if (tab === "tree") void dock.refreshSessionTree();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, threadId]);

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
      <div className="shrink-0 flex items-center justify-between gap-1.5 px-2.5 py-2 border-b border-[var(--qio-line-subtle)]">
        <div role="group" aria-label={t("Inspector sections", "检视栏分类")} className="flex min-w-0 items-center gap-0.5 overflow-x-auto qio-scrollbar rounded-[var(--qio-radius-md)] bg-[var(--qio-sunken)] p-0.5 text-[11.5px]">
          {tabs.map((item) => {
            const Icon = item.icon;
            const active = tab === item.id;
            return (
              <button
                key={item.id}
                type="button"
                aria-pressed={active}
                onClick={() => setTab(item.id)}
                className={`shrink-0 inline-flex items-center gap-1 px-2 py-1 rounded-[var(--qio-radius-sm)] transition-colors cursor-pointer ${shellIconFocus} ${
                  active
                    ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                    : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
                }`}
              >
                {item.id === "diff" || item.id === "files" ? <ShellIcon icon={Icon} /> : <Icon className="w-3.5 h-3.5 shrink-0" />}
                <span>{item.label}</span>
                {item.badge !== undefined && item.badge > 0 && (
                  <span className="font-mono text-[10px] text-[var(--qio-accent)]">
                    {item.badge}
                  </span>
                )}
              </button>
            );
          })}
        </div>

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
            />
          </div>
        )}
        {!snapshot ? (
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
