import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteTimelineItem,
} from "@qioqio/protocol";
import { AlertOctagon, Archive, RotateCcw, User } from "lucide-react";
import { memo } from "react";
import { ApprovalCard } from "./ApprovalCard";
import { AskUserCard } from "./AskUserCard";
import { AssistantTurnCard } from "./AssistantTurnCard";
import { ProposedPlanCard } from "./ProposedPlanCard";

export interface TimelineItemViewProps {
  item: RemoteTimelineItem;
  role: DeviceRole | null;
  isMobile: boolean;
  showToolLogsExpanded?: boolean;
  onResolveApproval: (cardId: string, decision: RemoteApprovalDecision) => void;
  onAnswerQuestion: (cardId: string, selectedIds: string[], customNote: string) => void;
  onResolvePlan: (cardId: string, approve: boolean) => void;
  onRewind?: (messageId: string, revertFiles: boolean) => void;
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
}: TimelineItemViewProps) {
  const canInteract = role === "operator" || role === "admin";

  switch (item.kind) {
    case "user_message":
      return (
        <div className="flex justify-end">
          <div className="max-w-[88%] sm:max-w-[78%] rounded-2xl bg-[var(--qio-sunken)] border border-[var(--qio-line)] px-3.5 py-2.5 space-y-1.5">
            <div className="flex items-center justify-between gap-3 text-[11px] text-[var(--qio-muted)]">
              <span className="inline-flex items-center gap-1 font-medium text-[var(--qio-secondary)]">
                <User className="w-3 h-3" />
                <span>You</span>
              </span>
              <div className="inline-flex items-center gap-2">
                {item.timestamp && <span>{item.timestamp}</span>}
                {canInteract && onRewind && (
                  <button
                    type="button"
                    onClick={() => onRewind(item.id, false)}
                    title="Rewind thread to this message"
                    className="inline-flex items-center gap-0.5 text-[11px] text-[var(--qio-secondary)] hover:text-[var(--qio-accent)] cursor-pointer"
                  >
                    <RotateCcw className="w-3 h-3" />
                    <span>Rewind</span>
                  </button>
                )}
              </div>
            </div>
            <div className="text-sm text-[var(--qio-text)] whitespace-pre-wrap break-words">
              {item.text}
            </div>
          </div>
        </div>
      );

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

    case "context_compaction":
      return (
        <div className="rounded-xl border border-dashed border-[var(--qio-line)] bg-[var(--qio-sunken)]/50 px-3 py-2 text-xs text-[var(--qio-secondary)] flex items-center justify-between gap-2 flex-wrap">
          <span className="inline-flex items-center gap-1.5">
            <Archive className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
            <span>
              Compacted context ({item.before_messages} → {item.after_messages} msgs):{" "}
              {item.summary}
            </span>
          </span>
          {item.timestamp && (
            <span className="font-mono text-[11px] text-[var(--qio-muted)]">{item.timestamp}</span>
          )}
        </div>
      );

    case "error_banner":
      if (item.dismissed) return null;
      return (
        <div className="rounded-xl border border-[var(--qio-danger)] bg-[var(--qio-danger-soft)] px-3 py-2 text-xs text-[var(--qio-danger)] space-y-1">
          <div className="font-semibold flex items-center gap-1.5">
            <AlertOctagon className="w-4 h-4" />
            <span>{item.title}</span>
          </div>
          {item.detail && <div className="font-mono text-[11px] whitespace-pre-wrap">{item.detail}</div>}
        </div>
      );
  }
});
