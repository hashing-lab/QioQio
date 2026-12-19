import type { DeviceRole, RemoteTimelineItem } from "@qioqio/protocol";
import { ClipboardList } from "lucide-react";
import { MarkdownRenderer } from "../../dom-widgets/MarkdownRenderer";

type ProposedPlanItem = Extract<RemoteTimelineItem, { kind: "proposed_plan_card" }>;

export interface ProposedPlanCardProps {
  item: ProposedPlanItem;
  role: DeviceRole | null;
  onResolvePlan: (cardId: string, approve: boolean) => void;
}

export function ProposedPlanCard({ item, role, onResolvePlan }: ProposedPlanCardProps) {
  const canInteract = role === "operator" || role === "admin";
  const isPending = item.status === "pending" || item.status === "proposed" || !item.status;

  return (
    <div className="rounded-2xl border border-[var(--qio-accent)] bg-[var(--qio-surface)] p-3.5 space-y-2.5">
      <div className="flex items-center justify-between gap-2">
        <div className="inline-flex items-center gap-1.5 text-xs font-semibold text-[var(--qio-accent)]">
          <ClipboardList className="w-4 h-4" />
          <span>{item.title || "Proposed Plan"}</span>
        </div>
        <span className="text-[11px] font-mono px-2 py-0.5 rounded bg-[var(--qio-sunken)] text-[var(--qio-secondary)]">
          {item.status || "pending"}
        </span>
      </div>

      <MarkdownRenderer markdown={item.markdown} />

      {isPending && canInteract && (
        <div className="flex items-center gap-2 pt-1">
          <button
            type="button"
            onClick={() => onResolvePlan(item.id, true)}
            className="min-h-[38px] px-3 py-1.5 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
          >
            Approve Plan
          </button>
          <button
            type="button"
            onClick={() => onResolvePlan(item.id, false)}
            className="min-h-[38px] px-3 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-medium text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
          >
            Request Revision
          </button>
        </div>
      )}
    </div>
  );
}
