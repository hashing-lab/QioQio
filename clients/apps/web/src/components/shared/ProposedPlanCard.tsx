import type { DeviceRole, RemoteTimelineItem } from "@qioqio/protocol";
import { CheckCircle2, Circle, ClipboardList } from "lucide-react";
import { MarkdownRenderer } from "../../dom-widgets/MarkdownRenderer";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { TimelineActionCard } from "./TimelineActionCard";

type ProposedPlanItem = Extract<RemoteTimelineItem, { kind: "proposed_plan_card" }>;

export interface ProposedPlanCardProps {
  item: ProposedPlanItem;
  role: DeviceRole | null;
  onResolvePlan: (cardId: string, approve: boolean) => void;
}

export function ProposedPlanCard({ item, role, onResolvePlan }: ProposedPlanCardProps) {
  const { t } = useUiPrefs();
  const canInteract = role === "operator" || role === "admin";
  const isPending = item.status === "pending" || item.status === "proposed" || !item.status;
  const steps = item.steps ?? [];
  const completedCount = steps.filter((s) => s.completed).length;

  return (
    <TimelineActionCard
      header={<>
          <div className="inline-flex min-w-0 items-center gap-1.5 text-xs font-semibold text-[var(--qio-accent)]">
            <ClipboardList className="w-4 h-4 shrink-0" />
            <span>{item.title || t("Proposed Plan", "执行计划")}</span>
            {steps.length > 0 && (
              <span className="font-mono text-[11px] text-[var(--qio-muted)]">
                ({completedCount}/{steps.length})
              </span>
            )}
          </div>
          <span className="text-[11px] font-mono px-2 py-0.5 rounded bg-[var(--qio-sunken)] text-[var(--qio-secondary)]">
            {item.status || "pending"}
          </span>
      </>}
      footer={<>
          {isPending && canInteract && (
            <div className="flex items-center gap-2 pt-1">
              <button
                type="button"
                onClick={() => onResolvePlan(item.id, true)}
                className="min-h-[38px] px-3 py-1.5 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
              >
                {t("Approve Plan", "批准计划")}
              </button>
              <button
                type="button"
                onClick={() => onResolvePlan(item.id, false)}
                className="min-h-[38px] px-3 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-medium text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
              >
                {t("Request Revision", "退回修改")}
              </button>
            </div>
          )}
      </>}
    >
      {steps.length > 0 && (
        <ul className="space-y-1 text-[var(--qio-font-xs)]">
          {steps.map((step) => (
            <li
              key={step.id}
              className="flex items-start gap-2 rounded-[var(--qio-radius-md)] bg-[var(--qio-raised)] px-2.5 py-1.5"
            >
              {step.completed ? (
                <CheckCircle2 className="w-3.5 h-3.5 mt-0.5 text-[var(--qio-success)] shrink-0" />
              ) : (
                <Circle className="w-3.5 h-3.5 mt-0.5 text-[var(--qio-muted)] shrink-0" />
              )}
              <span
                className={
                  step.completed ? "line-through text-[var(--qio-muted)]" : "text-[var(--qio-text)]"
                }
              >
                {step.title}
              </span>
            </li>
          ))}
        </ul>
      )}

      {item.markdown && <MarkdownRenderer markdown={item.markdown} />}
    </TimelineActionCard>
  );
}
