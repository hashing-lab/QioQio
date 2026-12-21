import type { DeviceRole, RemoteApprovalDecision, RemoteTimelineItem } from "@qioqio/protocol";
import { ShieldAlert, ShieldCheck } from "lucide-react";
import { useState } from "react";
import { TimelineActionCard } from "./TimelineActionCard";

type ApprovalItem = Extract<RemoteTimelineItem, { kind: "approval_card" }>;

export interface ApprovalCardProps {
  item: ApprovalItem;
  role: DeviceRole | null;
  isMobile: boolean;
  onResolve: (cardId: string, decision: RemoteApprovalDecision) => void;
}

export function ApprovalCard({ item, role, isMobile, onResolve }: ApprovalCardProps) {
  const [confirmHighRisk, setConfirmHighRisk] = useState(false);

  const canInteract = role === "operator" || role === "admin";
  const canApproveHighRisk = role === "admin";
  const resolved = Boolean(item.resolution);

  return (
    <TimelineActionCard tone={item.high_risk ? "danger" : "warning"}
      header={<>
          <div className="inline-flex min-w-0 items-center gap-1.5 text-xs font-semibold">
            {item.high_risk ? (
              <ShieldAlert className="w-4 h-4 shrink-0 text-[var(--qio-danger)]" />
            ) : (
              <ShieldCheck className="w-4 h-4 shrink-0 text-[var(--qio-warning)]" />
            )}
            <span className={item.high_risk ? "text-[var(--qio-danger)]" : "text-[var(--qio-warning)]"}>
              {item.high_risk ? "HIGH-RISK APPROVAL REQUIRED" : "Tool Approval Required"}
            </span>
          </div>
          <span className="font-mono text-[11px] px-2 py-0.5 rounded bg-[var(--qio-raised)] border border-[var(--qio-line)] text-[var(--qio-text)]">
            {item.tool_name}
          </span>
      </>}
      footer={<>
          {resolved ? (
            <div className="text-xs font-mono text-[var(--qio-secondary)]">
              Resolution: <span className="font-semibold text-[var(--qio-text)]">{item.resolution}</span>
            </div>
          ) : !canInteract ? (
            <div className="text-xs text-[var(--qio-muted)]">
              Read-only ({role ?? "viewer"}) cannot approve or deny actions.
            </div>
          ) : item.high_risk && isMobile ? (
            <div className="flex items-center justify-between gap-2 flex-wrap">
              <span className="text-xs text-[var(--qio-secondary)]">
                {canApproveHighRisk
                  ? "Use the sticky thumb-zone 1.2s Hold bar below to approve."
                  : "Operator role cannot approve High-Risk actions (Admin required)."}
              </span>
              <button
                type="button"
                onClick={() => onResolve(item.id, "deny")}
                className="min-h-[40px] px-3 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-medium text-[var(--qio-text)] cursor-pointer"
              >
                Deny
              </button>
            </div>
          ) : item.high_risk ? (
            <div className="space-y-2">
              {!canApproveHighRisk && (
                <div className="text-xs text-[var(--qio-danger)]">
                  Role `{role}` cannot approve High-Risk actions (Admin required). You can still Deny.
                </div>
              )}
              <div className="flex items-center gap-2 flex-wrap">
                <button
                  type="button"
                  autoFocus
                  onClick={() => onResolve(item.id, "deny")}
                  className="px-3 py-1.5 rounded-lg bg-[var(--qio-raised)] border border-[var(--qio-danger)] text-xs font-semibold text-[var(--qio-danger)] hover:bg-[var(--qio-hover)] cursor-pointer"
                >
                  Deny
                </button>
                {canApproveHighRisk && !confirmHighRisk && (
                  <button
                    type="button"
                    onClick={() => setConfirmHighRisk(true)}
                    className="px-3 py-1.5 rounded-lg bg-[var(--qio-danger)] text-white text-xs font-medium hover:opacity-90 cursor-pointer"
                  >
                    Allow Once…
                  </button>
                )}
                {canApproveHighRisk && confirmHighRisk && (
                  <>
                    <button
                      type="button"
                      onClick={() => onResolve(item.id, "allow_once")}
                      className="px-3 py-1.5 rounded-lg bg-[var(--qio-danger)] text-white text-xs font-semibold cursor-pointer"
                    >
                      Confirm High-Risk Allow
                    </button>
                    <button
                      type="button"
                      onClick={() => setConfirmHighRisk(false)}
                      className="px-2.5 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-secondary)] cursor-pointer"
                    >
                      Cancel
                    </button>
                  </>
                )}
              </div>
            </div>
          ) : (
            <div className="flex items-center gap-2 flex-wrap">
              <button
                type="button"
                onClick={() => onResolve(item.id, "allow_once")}
                className="min-h-[38px] px-3 py-1.5 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
              >
                Allow Once
              </button>
              {item.supports_session && (
                <button
                  type="button"
                  onClick={() => onResolve(item.id, "allow_session")}
                  className="min-h-[38px] px-3 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-medium text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
                >
                  Allow Session
                </button>
              )}
              <button
                type="button"
                onClick={() => onResolve(item.id, "deny")}
                className="min-h-[38px] px-3 py-1.5 rounded-lg border border-[var(--qio-danger)] bg-[var(--qio-raised)] text-xs font-medium text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)] cursor-pointer"
              >
                Deny
              </button>
            </div>
          )}
      </>}
    >
      {item.target && (
        <div className="font-mono text-xs text-[var(--qio-text)] break-all">{item.target}</div>
      )}

      {item.preview && (
        <pre className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-surface)] p-2.5 text-xs font-mono text-[var(--qio-text)] overflow-x-auto max-h-40 qio-scrollbar">
          {item.preview}
        </pre>
      )}

      {item.reason && <div className="text-xs text-[var(--qio-secondary)]">{item.reason}</div>}
    </TimelineActionCard>
  );
}
