import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemotePendingApprovalSummary,
} from "@qioqio/protocol";
import { ArrowRight, Bell, Check, ShieldAlert, X } from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface ApprovalsDrawerProps {
  open: boolean;
  onClose: () => void;
  approvals: RemotePendingApprovalSummary[];
  role: DeviceRole | null;
  onJumpToThread: (threadId: string) => void;
  onResolve: (threadId: string, cardId: string, decision: RemoteApprovalDecision) => void;
}

export function ApprovalsDrawer({
  open,
  onClose,
  approvals,
  role,
  onJumpToThread,
  onResolve,
}: ApprovalsDrawerProps) {
  const { t } = useUiPrefs();
  if (!open) return null;

  const canInteract = role === "operator" || role === "admin";
  const isAdmin = role === "admin";

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-black/40 backdrop-blur-[1px]"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <aside
        role="dialog"
        aria-label={t("Pending Approvals", "待审批队列")}
        className="w-full max-w-[420px] h-full bg-[var(--qio-surface)] border-l border-[var(--qio-line)] shadow-[var(--qio-shadow-elevated)] flex flex-col min-h-0"
      >
        <div className="h-12 shrink-0 px-4 border-b border-[var(--qio-line-subtle)] flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-[var(--qio-font-sm)] font-semibold text-[var(--qio-text)]">
            <Bell className="w-4 h-4 text-[var(--qio-warning)]" />
            <span>{t("Pending Approvals", "待审批队列")}</span>
            <span className="px-1.5 py-0.5 rounded-full bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] text-[11px] font-mono">
              {approvals.length}
            </span>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("Close approvals", "关闭待审批队列")}
            className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto qio-scrollbar p-3 space-y-2.5">
          {approvals.length === 0 ? (
            <div className="py-12 text-center space-y-2 text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
              <Check className="w-6 h-6 mx-auto text-[var(--qio-success)] opacity-80" />
              <div>{t("All clear — no pending approvals.", "暂无待审批项。")}</div>
            </div>
          ) : (
            approvals.map((ap) => {
              const allowBlocked = ap.high_risk && !isAdmin;
              return (
                <div
                  key={`${ap.thread_id}:${ap.card_id}`}
                  className={`rounded-[var(--qio-radius-lg)] border p-3 space-y-2 ${
                    ap.high_risk
                      ? "border-[var(--qio-danger)]/50 bg-[var(--qio-danger-soft)]/50"
                      : "border-[var(--qio-warning)]/45 bg-[var(--qio-raised)]"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <button
                      type="button"
                      onClick={() => {
                        onJumpToThread(ap.thread_id);
                        onClose();
                      }}
                      className="inline-flex items-center gap-1 text-[var(--qio-font-xs)] font-semibold text-[var(--qio-text)] hover:text-[var(--qio-accent)] truncate cursor-pointer"
                    >
                      <span className="truncate">{ap.thread_title || ap.thread_id}</span>
                      <ArrowRight className="w-3 h-3 shrink-0" />
                    </button>
                    {ap.high_risk && (
                      <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-[var(--qio-danger)] text-white text-[10px] font-semibold shrink-0">
                        <ShieldAlert className="w-3 h-3" />
                        <span>{t("HIGH RISK", "高危")}</span>
                      </span>
                    )}
                  </div>

                  <div className="text-[var(--qio-font-xs)] font-mono text-[var(--qio-text)] break-all">
                    <span className="text-[var(--qio-accent)] font-semibold">{ap.tool_name}</span>
                    {ap.target ? ` · ${ap.target}` : ""}
                  </div>

                  {ap.reason && (
                    <div className="text-[var(--qio-font-micro)] text-[var(--qio-secondary)]">
                      {ap.reason}
                    </div>
                  )}

                  {canInteract && (
                    <div className="flex items-center gap-1.5 pt-1 flex-wrap">
                      <button
                        type="button"
                        disabled={allowBlocked}
                        title={
                          allowBlocked
                            ? t("High-risk approval requires Admin role", "高危操作仅管理员可批准")
                            : undefined
                        }
                        onClick={() => onResolve(ap.thread_id, ap.card_id, "allow_once")}
                        className="h-7 px-2.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[var(--qio-font-xs)] font-medium hover:opacity-90 disabled:opacity-40 cursor-pointer"
                      >
                        {t("Allow Once", "允许一次")}
                      </button>
                      {ap.supports_session && !ap.high_risk && (
                        <button
                          type="button"
                          onClick={() => onResolve(ap.thread_id, ap.card_id, "allow_session")}
                          className="h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-font-xs)] text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
                        >
                          {t("Allow Session", "本会话允许")}
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => onResolve(ap.thread_id, ap.card_id, "deny")}
                        className="h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-danger)]/45 text-[var(--qio-danger)] text-[var(--qio-font-xs)] font-medium hover:bg-[var(--qio-danger-soft)] cursor-pointer"
                      >
                        {t("Deny", "拒绝")}
                      </button>
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </aside>
    </div>
  );
}
