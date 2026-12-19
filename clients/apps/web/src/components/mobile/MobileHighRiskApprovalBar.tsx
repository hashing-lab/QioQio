import type { DeviceRole, RemoteApprovalDecision, RemoteTimelineItem } from "@qioqio/protocol";
import { ShieldAlert, XCircle } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

export type HighRiskApprovalItem = Extract<RemoteTimelineItem, { kind: "approval_card" }>;

export const HIGH_RISK_HOLD_DURATION_MS = 1200;

export interface MobileHighRiskApprovalBarProps {
  card: HighRiskApprovalItem;
  role: DeviceRole | null;
  onResolve: (cardId: string, decision: RemoteApprovalDecision) => void;
}

export function MobileHighRiskApprovalBar({
  card,
  role,
  onResolve,
}: MobileHighRiskApprovalBarProps) {
  const isAdmin = role === "admin";
  const [progress, setProgress] = useState(0);
  const [holding, setHolding] = useState(false);
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const startMsRef = useRef<number>(0);
  const firedRef = useRef(false);

  const stopHold = useCallback(() => {
    if (timerRef.current !== null) {
      clearInterval(timerRef.current);
      timerRef.current = null;
    }
    setHolding(false);
    setProgress(0);
  }, []);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        clearInterval(timerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    firedRef.current = false;
    stopHold();
  }, [card.id, stopHold]);

  const startHold = () => {
    if (!isAdmin || firedRef.current) return;
    stopHold();
    startMsRef.current = Date.now();
    setHolding(true);
    timerRef.current = setInterval(() => {
      const elapsed = Date.now() - startMsRef.current;
      const pct = Math.min(100, (elapsed / HIGH_RISK_HOLD_DURATION_MS) * 100);
      setProgress(pct);
      if (elapsed >= HIGH_RISK_HOLD_DURATION_MS && !firedRef.current) {
        firedRef.current = true;
        stopHold();
        onResolve(card.id, "allow_once");
      }
    }, 30);
  };

  return (
    <div
      data-testid="mobile-high-risk-bar"
      className="shrink-0 border-t border-[var(--qio-danger)] bg-[var(--qio-danger-soft)] px-3 py-2.5 space-y-2"
    >
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--qio-danger)] min-w-0">
          <ShieldAlert className="w-4 h-4 shrink-0" />
          <span className="truncate">
            High-Risk: {card.tool_name} {card.target ? `(${card.target})` : ""}
          </span>
        </span>
        {role && (
          <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-[var(--qio-raised)] text-[var(--qio-secondary)] shrink-0">
            {role}
          </span>
        )}
      </div>

      {!isAdmin && (
        <div
          data-testid="high-risk-role-disabled-hint"
          className="text-[11px] text-[var(--qio-danger)]"
        >
          Admin role required to approve High-Risk actions (current role: {role ?? "viewer"}).
        </div>
      )}

      <div className="flex items-center gap-2">
        <button
          type="button"
          onClick={() => onResolve(card.id, "deny")}
          className="min-h-[44px] px-3.5 rounded-xl border border-[var(--qio-danger)] bg-[var(--qio-raised)] text-xs font-semibold text-[var(--qio-danger)] inline-flex items-center gap-1 cursor-pointer shrink-0"
        >
          <XCircle className="w-4 h-4" />
          <span>Deny</span>
        </button>

        <button
          type="button"
          disabled={!isAdmin}
          data-testid="high-risk-hold-button"
          onPointerDown={startHold}
          onPointerUp={stopHold}
          onPointerCancel={stopHold}
          onPointerLeave={stopHold}
          className="relative flex-1 min-h-[44px] rounded-xl overflow-hidden border border-[var(--qio-danger)] bg-[var(--qio-raised)] text-xs font-semibold text-[var(--qio-danger)] disabled:opacity-45 disabled:cursor-not-allowed select-none touch-none cursor-pointer"
        >
          <div
            data-testid="high-risk-hold-progress"
            className="absolute inset-y-0 left-0 bg-[var(--qio-danger)]/25 transition-none"
            style={{ width: `${progress}%` }}
          />
          <span className="relative z-10 px-3">
            {!isAdmin
              ? "Approve Disabled (Admin Only)"
              : holding
                ? `Hold to Approve (${Math.round(progress)}%)`
                : "Hold 1.2s to Approve High-Risk"}
          </span>
        </button>
      </div>
    </div>
  );
}
