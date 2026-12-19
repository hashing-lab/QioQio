import type { RemoteTimelineItem } from "@qioqio/protocol";
import { AlertTriangle, GitCommitHorizontal, RotateCcw, X } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface RewindDialogProps {
  open: boolean;
  onClose: () => void;
  timeline: RemoteTimelineItem[];
  initialTargetId?: string | null;
  onConfirmRewind: (targetMessageId: string, revertFiles: boolean) => void;
}

interface RewindPoint {
  messageId: string;
  preview: string;
  timestamp: string;
  checkpoint?: {
    gitRef: string;
    filesChanged: number;
    added: number;
    removed: number;
  };
}

export function RewindDialog({
  open,
  onClose,
  timeline,
  initialTargetId,
  onConfirmRewind,
}: RewindDialogProps) {
  const { t } = useUiPrefs();
  const points = useMemo<RewindPoint[]>(() => {
    const result: RewindPoint[] = [];
    for (let i = 0; i < timeline.length; i++) {
      const item = timeline[i]!;
      if (item.kind !== "user_message") continue;
      let checkpoint: RewindPoint["checkpoint"];
      for (let j = i - 1; j >= 0; j--) {
        const prev = timeline[j]!;
        if (prev.kind === "checkpoint_marker") {
          checkpoint = {
            gitRef: prev.git_ref,
            filesChanged: prev.files_changed,
            added: prev.added,
            removed: prev.removed,
          };
          break;
        }
        if (prev.kind === "user_message") break;
      }
      result.push({
        messageId: item.id,
        preview: item.text.slice(0, 140),
        timestamp: item.timestamp,
        checkpoint,
      });
    }
    return result.reverse();
  }, [timeline]);

  const [selectedId, setSelectedId] = useState<string>("");
  const [revertFiles, setRevertFiles] = useState(false);

  useEffect(() => {
    if (!open) return;
    setRevertFiles(false);
    if (initialTargetId && points.some((p) => p.messageId === initialTargetId)) {
      setSelectedId(initialTargetId);
    } else {
      setSelectedId(points[0]?.messageId ?? "");
    }
  }, [initialTargetId, open, points]);

  if (!open) return null;

  const selectedPoint = points.find((p) => p.messageId === selectedId);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/45 backdrop-blur-[1px] p-4"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        role="dialog"
        aria-label={t("Rewind Thread", "时间机器回退")}
        className="w-full max-w-[520px] max-h-[82dvh] rounded-[16px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-elevated)] flex flex-col overflow-hidden"
      >
        <div className="px-4 py-3 border-b border-[var(--qio-line-subtle)] flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-[var(--qio-font-sm)] font-semibold text-[var(--qio-text)]">
            <RotateCcw className="w-4 h-4 text-[var(--qio-accent)]" />
            <span>{t("Time-Machine Rewind", "时间机器回退")}</span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("Close rewind dialog", "关闭回退弹窗")}
            className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-4 flex-1 min-h-0 overflow-y-auto qio-scrollbar space-y-2">
          <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
            {t(
              "Select a user prompt to truncate this thread before that turn.",
              "选择一条历史提问，将对话记忆回退到该回合之前。"
            )}
          </p>

          {points.length === 0 ? (
            <div className="py-8 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
              {t("No rewind points available in this thread.", "当前会话暂无可回退节点。")}
            </div>
          ) : (
            points.map((pt) => {
              const active = pt.messageId === selectedId;
              return (
                <button
                  key={pt.messageId}
                  type="button"
                  onClick={() => setSelectedId(pt.messageId)}
                  className={`w-full text-left rounded-[12px] border px-3 py-2.5 space-y-1 transition-colors cursor-pointer ${
                    active
                      ? "border-[var(--qio-accent)] bg-[var(--qio-selection)]"
                      : "border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] hover:bg-[var(--qio-hover)]"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2 text-[var(--qio-font-xs)]">
                    <span className="font-medium text-[var(--qio-text)] truncate">
                      {pt.preview || t("(empty message)", "（空消息）")}
                    </span>
                    {pt.timestamp && (
                      <span className="font-mono text-[var(--qio-font-micro)] text-[var(--qio-muted)] shrink-0">
                        {pt.timestamp}
                      </span>
                    )}
                  </div>
                  {pt.checkpoint && (
                    <div className="flex items-center gap-2 text-[var(--qio-font-micro)] font-mono text-[var(--qio-secondary)]">
                      <GitCommitHorizontal className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                      <span>{pt.checkpoint.gitRef.slice(0, 8)}</span>
                      <span>
                        {pt.checkpoint.filesChanged} {t("files", "个文件")}
                      </span>
                      <span className="text-[var(--qio-success)]">+{pt.checkpoint.added}</span>
                      <span className="text-[var(--qio-danger)]">-{pt.checkpoint.removed}</span>
                    </div>
                  )}
                </button>
              );
            })
          )}
        </div>

        <div className="px-4 py-3 border-t border-[var(--qio-line-subtle)] space-y-3 bg-[var(--qio-raised)]/50">
          <label className="flex items-start gap-2 text-[var(--qio-font-xs)] text-[var(--qio-text)] cursor-pointer select-none">
            <input
              type="checkbox"
              checked={revertFiles}
              disabled={!selectedPoint?.checkpoint}
              onChange={(e) => setRevertFiles(e.target.checked)}
              className="mt-0.5"
            />
            <span className="space-y-0.5">
              <span className="block font-medium">
                {t("Also revert workspace Git files to checkpoint", "同时回退工作区代码到该检查点")}
              </span>
              <span className="block text-[var(--qio-font-micro)] text-[var(--qio-muted)]">
                {selectedPoint?.checkpoint
                  ? t(
                      `Restores git checkpoint ${selectedPoint.checkpoint.gitRef.slice(0, 8)}.`,
                      `将工作区恢复到检查点 ${selectedPoint.checkpoint.gitRef.slice(0, 8)}。`
                    )
                  : t(
                      "No git checkpoint linked to this turn (conversation-only rewind).",
                      "此回合未关联 Git 检查点（仅回退对话记忆）。"
                    )}
              </span>
            </span>
          </label>

          {revertFiles && (
            <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-warning)]/45 bg-[var(--qio-warning-soft)] px-2.5 py-1.5 text-[var(--qio-font-micro)] text-[var(--qio-warning)] flex items-center gap-1.5">
              <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
              <span>
                {t(
                  "Uncommitted changes after this checkpoint will be overwritten.",
                  "该检查点之后的未提交文件改动将被覆盖。"
                )}
              </span>
            </div>
          )}

          <div className="flex items-center justify-end gap-2">
            <button
              type="button"
              onClick={onClose}
              className="h-8 px-3 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
            >
              {t("Cancel", "取消")}
            </button>
            <button
              type="button"
              disabled={!selectedId}
              onClick={() => {
                if (!selectedId) return;
                onConfirmRewind(selectedId, revertFiles);
                onClose();
              }}
              className="h-8 px-3.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[var(--qio-font-xs)] font-medium hover:opacity-90 disabled:opacity-45 cursor-pointer"
            >
              {t("Rewind Here", "确认回退")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
