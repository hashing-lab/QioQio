import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteDiffFile } from "@qioqio/protocol";
import { Check, GitBranch, GitCommitHorizontal, Plus, RefreshCw, ShieldAlert } from "lucide-react";
import { useState } from "react";
import { DiffViewer } from "../../dom-widgets/DiffViewer";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { FloatingSelect } from "../ui/FloatingMenu";

export interface GitDiffDockTabProps {
  diffs: RemoteDiffFile[];
  dock: UseThreadDockResult;
  role: DeviceRole | null;
  compact?: boolean;
}

export function GitDiffDockTab({ diffs, dock, role, compact = false }: GitDiffDockTabProps) {
  const { t } = useUiPrefs();
  const [commitMsg, setCommitMsg] = useState("");
  const [stageAll, setStageAll] = useState(true);
  const [newBranch, setNewBranch] = useState("");
  const [showNewBranch, setShowNewBranch] = useState(false);

  const canInteract = role === "operator" || role === "admin";
  const isAdmin = role === "admin";
  const git = dock.gitStatus;
  const stagedSet = new Set(git?.staged_paths ?? []);
  const branches = git?.branches ?? [];

  const handleCommit = () => {
    const trimmed = commitMsg.trim();
    if (!trimmed || !isAdmin) return;
    void dock.gitAction("commit", { message: trimmed, stageAllIfNone: stageAll });
    setCommitMsg("");
  };

  const handleCreateBranch = () => {
    const trimmed = newBranch.trim();
    if (!trimmed || !isAdmin) return;
    void dock.gitAction("create_branch", { branch: trimmed });
    setNewBranch("");
    setShowNewBranch(false);
  };

  return (
    <div className="space-y-3 text-[var(--qio-font-xs)]">
      {/* Git Header & Branch Controls */}
      <div className="rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] p-2.5 space-y-2">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 min-w-0">
            <GitBranch className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
            {git?.is_git_repo && branches.length > 0 && isAdmin ? (
              <FloatingSelect
                ariaLabel={t("Git branch", "Git 分支")}
                value={git.branch ?? ""}
                options={branches.map((b) => ({ value: b, label: b }))}
                maxLabelWidthClass="max-w-[160px]"
                onChange={(b) => void dock.gitAction("checkout_branch", { branch: b })}
              />
            ) : (
              <span className="font-mono font-medium text-[var(--qio-text)] truncate">
                {git?.is_git_repo ? git.branch || "HEAD" : t("No Git repo", "非 Git 仓库")}
              </span>
            )}
          </div>
          <div className="flex items-center gap-1 shrink-0">
            {git?.is_git_repo && isAdmin && (
              <button
                type="button"
                onClick={() => setShowNewBranch((s) => !s)}
                title={t("Create & checkout new branch", "新建并切换分支")}
                className="h-6 px-2 rounded-[var(--qio-radius-sm)] border border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1 cursor-pointer"
              >
                <Plus className="w-3 h-3" />
                <span>{t("Branch", "新分支")}</span>
              </button>
            )}
            <button
              type="button"
              onClick={() => void dock.gitAction("refresh")}
              title={t("Refresh Git status", "刷新 Git 状态")}
              className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
            >
              <RefreshCw className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {showNewBranch && isAdmin && (
          <div className="flex items-center gap-1.5">
            <input
              type="text"
              value={newBranch}
              onChange={(e) => setNewBranch(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleCreateBranch()}
              placeholder={t("feat/my-branch", "输入新分支名…")}
              className="flex-1 h-7 px-2 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] font-mono text-[var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
            />
            <button
              type="button"
              onClick={handleCreateBranch}
              className="h-7 px-2.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium cursor-pointer"
            >
              {t("Create", "创建")}
            </button>
          </div>
        )}

        {/* File Staging List */}
        {diffs.length > 0 && canInteract && (
          <div className="space-y-1 pt-1 border-t border-[var(--qio-line-subtle)]">
            {diffs.map((f) => {
              const isStaged = Boolean(f.staged) || stagedSet.has(f.path);
              return (
                <div
                  key={f.id}
                  className="flex items-center justify-between gap-2 py-0.5 text-[11px] font-mono"
                >
                  <button
                    type="button"
                    onClick={() =>
                      void dock.gitAction(isStaged ? "unstage_file" : "stage_file", {
                        path: f.path,
                      })
                    }
                    className="inline-flex items-center gap-1.5 min-w-0 text-left cursor-pointer hover:text-[var(--qio-accent)]"
                  >
                    <span
                      className={`w-3.5 h-3.5 rounded-[4px] border inline-flex items-center justify-center shrink-0 ${
                        isStaged
                          ? "bg-[var(--qio-accent)] border-[var(--qio-accent)] text-[var(--qio-on-accent)]"
                          : "border-[var(--qio-line)] bg-[var(--qio-surface)]"
                      }`}
                    >
                      {isStaged && <Check className="w-2.5 h-2.5" />}
                    </span>
                    <span className="truncate text-[var(--qio-text)]">{f.path}</span>
                  </button>
                  <span className="shrink-0 space-x-1">
                    <span className="text-[var(--qio-success)]">+{f.added}</span>
                    <span className="text-[var(--qio-danger)]">-{f.removed}</span>
                  </span>
                </div>
              );
            })}
          </div>
        )}

        {/* Admin-Only Commit Form */}
        {git?.is_git_repo && diffs.length > 0 && (
          <div className="pt-1.5 border-t border-[var(--qio-line-subtle)] space-y-1.5">
            {isAdmin ? (
              <>
                <div className="flex items-center gap-1.5">
                  <input
                    type="text"
                    value={commitMsg}
                    onChange={(e) => setCommitMsg(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && handleCommit()}
                    placeholder={t("Commit message…", "输入提交说明…")}
                    className="flex-1 h-7 px-2 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                  />
                  <button
                    type="button"
                    disabled={!commitMsg.trim()}
                    onClick={handleCommit}
                    className="h-7 px-2.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium disabled:opacity-40 cursor-pointer shrink-0"
                  >
                    {t("Commit", "提交")}
                  </button>
                </div>
                <label className="inline-flex items-center gap-1.5 text-[11px] text-[var(--qio-muted)] cursor-pointer">
                  <input
                    type="checkbox"
                    checked={stageAll}
                    onChange={(e) => setStageAll(e.target.checked)}
                  />
                  <span>{t("Stage all if nothing staged", "无暂存项时自动暂存全部")}</span>
                </label>
              </>
            ) : (
              <div className="flex items-center gap-1.5 text-[11px] text-[var(--qio-muted)]">
                <ShieldAlert className="w-3.5 h-3.5 shrink-0" />
                <span>
                  {t(
                    "Git commit & branch switches require Admin role.",
                    "提交与切换分支仅限管理员设备执行。"
                  )}
                </span>
              </div>
            )}
          </div>
        )}
      </div>

      {/* Unified / Side-by-Side Diff Viewer */}
      <DiffViewer
        files={diffs}
        defaultViewMode={compact ? "unified" : "side-by-side"}
        allowSideBySide={!compact}
        compact={compact}
      />

      {/* Recent Commits */}
      {(git?.recent_commits?.length ?? 0) > 0 && (
        <details className="rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] px-2.5 py-2">
          <summary className="cursor-pointer select-none font-medium text-[var(--qio-secondary)] flex items-center gap-1.5">
            <GitCommitHorizontal className="w-3.5 h-3.5" />
            <span>
              {t("Recent Commits", "最近提交")} ({git!.recent_commits!.length})
            </span>
          </summary>
          <div className="mt-2 space-y-1 font-mono text-[11px]">
            {git!.recent_commits!.map((c) => (
              <div key={c.hash} className="flex items-baseline gap-2">
                <span className="text-[var(--qio-accent)] shrink-0">{c.hash}</span>
                <span className="text-[var(--qio-text)] truncate">{c.subject}</span>
              </div>
            ))}
          </div>
        </details>
      )}
    </div>
  );
}
