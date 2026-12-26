import { useRef } from "react";
import type { RemoteQueueAction, RemoteQueuedMessage } from "@qioqio/protocol";
import { Clock, Play, Trash2, X } from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface QueueTrayProps {
  messages: RemoteQueuedMessage[];
  canInteract: boolean;
  onAction: (action: RemoteQueueAction, msgId?: string | null) => void;
}

export function QueueTray({ messages, canInteract, onAction }: QueueTrayProps) {
  const { t } = useUiPrefs();
  const keyboardRemoval = useRef<HTMLButtonElement | null>(null);
  if (messages.length === 0) return null;

  return (
    <div className="mb-2 rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 space-y-1.5">
      <div className="flex items-center justify-between gap-2 text-[length:var(--qio-font-micro)]">
        <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--qio-secondary)]">
          <Clock className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>{t(`Queued (${messages.length})`, `排队中 (${messages.length})`)}</span>
        </span>
        {canInteract && (
          <button
            type="button"
            onClick={() => onAction("clear", null)}
            className="inline-flex items-center gap-1 text-[var(--qio-muted)] hover:text-[var(--qio-danger)] cursor-pointer"
          >
            <Trash2 className="w-3 h-3" />
            <span>{t("Clear", "清空")}</span>
          </button>
        )}
      </div>

      <div className="max-h-[min(140px,35dvh)] space-y-1 overflow-y-auto overscroll-y-contain qio-scrollbar" tabIndex={0} role="region" aria-label={t("Queued messages", "排队消息")}>
        {messages.map((qm) => (
          <div
            key={qm.id}
            ref={row => {
              if (!row) return;
              return () => {
                const button = keyboardRemoval.current;
                if (!button || !row.contains(button) || document.activeElement !== button) return;
                const sibling = row.nextElementSibling ?? row.previousElementSibling;
                const region = row.parentElement;
                queueMicrotask(() => {
                  if (row.isConnected || !sibling?.isConnected || sibling.parentElement !== region) return;
                  if (!sibling.querySelector("button")) return;
                  if (document.activeElement === document.body && document.hasFocus()) region?.focus({ preventScroll: true });
                });
              };
            }}
            className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-2.5 py-1.5 flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[length:var(--qio-font-xs)]"
          >
            <div className="flex min-w-0 flex-[1_1_8rem] items-center gap-1.5 text-[var(--qio-text)]">
              <span className="min-w-0 truncate" title={qm.text}>{qm.text}</span>
              {(qm.chip_count ?? 0) > 0 && (
                <span className="shrink-0 whitespace-nowrap font-mono text-[10.5px] text-[var(--qio-muted)]">
                  +{qm.chip_count} {t("chips", "附件")}
                </span>
              )}
            </div>
            {canInteract && (
              <div className="ml-auto flex items-center gap-1 shrink-0">
                <button
                  type="button"
                  onClick={() => onAction("send_now", qm.id)}
                  title={t("Interrupt & send now", "立即发送")}
                  className="h-6 px-2 rounded-[var(--qio-radius-sm)] bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] hover:opacity-85 inline-flex items-center gap-1 text-[11px] font-medium cursor-pointer"
                >
                  <Play className="w-2.5 h-2.5 fill-current" />
                  <span>{t("Now", "插队")}</span>
                </button>
                <button
                  type="button"
                  onBlur={() => { keyboardRemoval.current = null; }}
                  onClick={event => {
                    keyboardRemoval.current = event.detail === 0 ? event.currentTarget : null;
                    onAction("remove", qm.id);
                  }}
                  aria-label={t("Remove queued message", "移除排队消息")}
                  className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-danger)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
                >
                  <X className="w-3.5 h-3.5" />
                </button>
              </div>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
