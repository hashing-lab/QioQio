import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteTimelineItem,
} from "@qioqio/protocol";
import {
  AlertOctagon,
  Archive,
  ArrowRightLeft,
  Check,
  ChevronRight,
  Copy,
  FileText,
  GitCommitHorizontal,
  RotateCcw,
  Sparkles,
  X,
} from "lucide-react";
import { memo, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { ApprovalCard } from "./ApprovalCard";
import { AskUserCard } from "./AskUserCard";
import { AssistantTurnCard } from "./AssistantTurnCard";
import { ProposedPlanCard } from "./ProposedPlanCard";

function messageClock(timestamp: string) {
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i.test(timestamp)) return timestamp;
  const time = new Date(timestamp);
  if (!Number.isFinite(time.getTime())) return timestamp;
  return `${String(time.getHours()).padStart(2, "0")}:${String(time.getMinutes()).padStart(2, "0")}`;
}

export interface TimelineItemViewProps {
  item: RemoteTimelineItem;
  role: DeviceRole | null;
  isMobile: boolean;
  showToolLogsExpanded?: boolean;
  onResolveApproval: (cardId: string, decision: RemoteApprovalDecision) => void;
  onAnswerQuestion: (cardId: string, selectedIds: string[], customNote: string) => void;
  onResolvePlan: (cardId: string, approve: boolean) => void;
  onRewind?: (messageId: string, revertFiles: boolean) => void;
  onOpenRewindDialog?: (targetMessageId?: string) => void;
  onDismissErrorBanner?: (bannerId: string) => void;
}

export const TimelineItemView = memo(function TimelineItemView({
  item,
  role,
  isMobile,
  showToolLogsExpanded = false,
  onResolveApproval,
  onAnswerQuestion,
  onResolvePlan,
  onRewind,
  onOpenRewindDialog,
  onDismissErrorBanner,
}: TimelineItemViewProps) {
  const { t } = useUiPrefs();
  const [copied, setCopied] = useState(false);
  const canInteract = role === "operator" || role === "admin";

  switch (item.kind) {
    case "user_message": {
      const chips = item.chips ?? [];
      const handleCopy = async () => {
        try {
          await navigator.clipboard?.writeText(item.text);
          setCopied(true);
          setTimeout(() => setCopied(false), 1400);
        } catch {
          // Ignore clipboard errors.
        }
      };

      return (
        <div className="group/message flex w-full min-w-0 flex-col items-end gap-1 py-1">
          {chips.length > 0 && (
            <div className="flex flex-wrap justify-end gap-1 w-fit max-w-[min(100%,600px)]">
              {chips.map((chip) => (
                <span
                  key={chip.id}
                  title={chip.detail || chip.label}
                  className="inline-flex items-center gap-1 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] px-2 py-0.5 text-[11px] font-mono text-[var(--qio-secondary)]"
                >
                  {chip.kind === "skill" ? (
                    <Sparkles className="w-3 h-3 text-[var(--qio-accent)] shrink-0" />
                  ) : (
                    <FileText className="w-3 h-3 text-[var(--qio-muted)] shrink-0" />
                  )}
                  <span className="truncate max-w-[180px]">{chip.label}</span>
                </span>
              ))}
            </div>
          )}
          <div className="w-fit min-w-0 max-w-[min(100%,600px)] rounded-[var(--qio-radius-composer)] border border-[var(--qio-line-subtle)] bg-[var(--qio-hover)] px-4 py-3 text-[var(--qio-font-body)] leading-[1.6] text-[var(--qio-text)] whitespace-pre-wrap wrap-anywhere">
            {item.text}
          </div>
          <div className="flex max-w-full min-w-0 items-center gap-1 px-1 text-[var(--qio-font-micro)] text-[var(--qio-muted)] opacity-100 pointer-fine:sm:opacity-0 group-hover/message:opacity-100 group-focus-within/message:opacity-100 transition-opacity">
            {item.timestamp && <span className="min-w-0 truncate tabular-nums" title={item.timestamp}>{messageClock(item.timestamp)}</span>}
            <button
              type="button"
              onClick={() => void handleCopy()}
              className="h-6 min-w-6 pointer-coarse:min-w-8 shrink-0 justify-center px-1.5 rounded-[var(--qio-radius-sm)] inline-flex items-center gap-1 hover:text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)] cursor-pointer transition-colors"
              title={t("Copy message", "复制消息")}
              aria-label={copied ? t("Copied", "已复制") : t("Copy message", "复制消息")}
            >
              {copied ? (
                <Check className="w-3 h-3 text-[var(--qio-success)]" />
              ) : (
                <Copy className="w-3 h-3" />
              )}
              <span className={isMobile ? undefined : "sr-only pointer-coarse:not-sr-only"}>{copied ? t("Copied", "已复制") : t("Copy", "复制")}</span>
            </button>
            {canInteract && (onOpenRewindDialog || onRewind) && (
              <button
                type="button"
                onClick={() =>
                  onOpenRewindDialog ? onOpenRewindDialog(item.id) : onRewind?.(item.id, false)
                }
                title={t("Rewind thread to this message", "回退对话到此消息前")}
                aria-label={t("Rewind thread to this message", "回退对话到此消息前")}
                className="h-6 min-w-6 pointer-coarse:min-w-8 shrink-0 justify-center px-1.5 rounded-[var(--qio-radius-sm)] inline-flex items-center gap-1 hover:text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] cursor-pointer transition-colors"
              >
                <RotateCcw className="w-3 h-3" />
                <span className={isMobile ? undefined : "sr-only pointer-coarse:not-sr-only"}>{t("Rewind", "回退")}</span>
              </button>
            )}
          </div>
        </div>
      );
    }

    case "assistant_turn":
      return <AssistantTurnCard item={item} showToolLogExpanded={showToolLogsExpanded} />;

    case "approval_card":
      return (
        <ApprovalCard
          item={item}
          role={role}
          isMobile={isMobile}
          onResolve={onResolveApproval}
        />
      );

    case "ask_user_card":
      return <AskUserCard item={item} role={role} onAnswer={onAnswerQuestion} />;

    case "proposed_plan_card":
      return <ProposedPlanCard item={item} role={role} onResolvePlan={onResolvePlan} />;

    case "checkpoint_marker":
      return (
        <div className="my-1.5 flex items-center justify-between gap-2 rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)]/70 px-3 py-1.5 text-[var(--qio-font-micro)] text-[var(--qio-secondary)] flex-wrap">
          <div className="inline-flex items-center gap-2 font-mono min-w-0">
            <GitCommitHorizontal className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
            <span className="font-sans font-medium text-[var(--qio-text)]">
              {t(`Checkpoint #${item.turn_index}`, `检查点 #${item.turn_index}`)}
            </span>
            {item.git_ref && <span>{item.git_ref.slice(0, 8)}</span>}
            <span>
              {item.files_changed} {t("files", "文件")}
            </span>
            <span className="text-[var(--qio-success)]">+{item.added}</span>
            <span className="text-[var(--qio-danger)]">-{item.removed}</span>
          </div>
          {canInteract && onOpenRewindDialog && (
            <button
              type="button"
              onClick={() => onOpenRewindDialog()}
              className="h-6 px-2 rounded-[var(--qio-radius-sm)] inline-flex items-center gap-1 text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
            >
              <RotateCcw className="w-3 h-3" />
              <span>{t("Rewind", "回退")}</span>
            </button>
          )}
        </div>
      );

    case "session_handoff":
      return (
        <details className="group/handoff my-2 rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] px-3.5 py-2 text-[var(--qio-font-xs)]">
          <summary className="list-none cursor-pointer select-none flex items-center justify-between gap-2 text-[var(--qio-secondary)]">
            <span className="inline-flex items-center gap-1.5 min-w-0">
              <ChevronRight className="w-3.5 h-3.5 transition-transform group-open/handoff:rotate-90 shrink-0" />
              <ArrowRightLeft className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
              <span className="font-medium text-[var(--qio-text)] truncate">
                {item.from_backend} → {item.to_backend}
              </span>
              {item.source_title && (
                <span className="text-[var(--qio-muted)] truncate">· {item.source_title}</span>
              )}
            </span>
            <span className="font-mono text-[var(--qio-font-micro)] text-[var(--qio-muted)] shrink-0">
              {item.message_count ?? 0} {t("msgs", "条消息")}
              {item.timestamp ? ` · ${item.timestamp}` : ""}
            </span>
          </summary>
          {item.summary && (
            <pre className="mt-2 pt-2 border-t border-[var(--qio-line-subtle)] whitespace-pre-wrap font-mono text-[11px] text-[var(--qio-secondary)] max-h-48 overflow-auto qio-scrollbar">
              {item.summary}
            </pre>
          )}
        </details>
      );

    case "context_compaction":
      return (
        <div className="my-2 rounded-[var(--qio-radius-lg)] border border-dashed border-[var(--qio-line)] bg-[var(--qio-surface)]/70 px-3.5 py-2 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] flex items-center justify-between gap-2 flex-wrap">
          <span className="inline-flex items-center gap-1.5">
            <Archive className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
            <span>
              {t(
                `Compacted context (${item.before_messages} → ${item.after_messages} msgs): ${item.summary}`,
                `已压缩上下文（${item.before_messages} → ${item.after_messages} 条消息）：${item.summary}`
              )}
            </span>
          </span>
          {item.timestamp && (
            <span className="font-mono text-[var(--qio-font-micro)] text-[var(--qio-muted)]">
              {item.timestamp}
            </span>
          )}
        </div>
      );

    case "error_banner":
      if (item.dismissed) return null;
      return (
        <div className="my-2 rounded-[var(--qio-radius-lg)] border border-[var(--qio-danger)]/45 bg-[var(--qio-danger-soft)] px-3.5 py-2.5 text-[var(--qio-font-xs)] text-[var(--qio-danger)] space-y-1">
          <div className="font-semibold flex items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5">
              <AlertOctagon className="w-4 h-4 shrink-0" />
              <span>{item.title}</span>
            </span>
            {canInteract && onDismissErrorBanner && (
              <button
                type="button"
                onClick={() => onDismissErrorBanner(item.id)}
                aria-label={t("Dismiss error", "关闭错误提示")}
                className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center hover:bg-black/10 cursor-pointer shrink-0"
              >
                <X className="w-3.5 h-3.5" />
              </button>
            )}
          </div>
          {item.detail && (
            <div className="font-mono text-[var(--qio-font-micro)] whitespace-pre-wrap opacity-90">
              {item.detail}
            </div>
          )}
        </div>
      );
  }
});
