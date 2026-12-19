import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import { GitFork, RefreshCw, RotateCcw } from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface SessionTreeDockTabProps {
  dock: UseThreadDockResult;
  role: DeviceRole | null;
}

export function SessionTreeDockTab({ dock, role }: SessionTreeDockTabProps) {
  const { t } = useUiPrefs();
  const canInteract = role === "operator" || role === "admin";

  return (
    <div className="space-y-2.5 text-[var(--qio-font-xs)]">
      <div className="flex items-center justify-between gap-2">
        <span className="font-semibold text-[var(--qio-text)] flex items-center gap-1.5">
          <GitFork className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>
            {t("Session Event Tree", "会话事件树")} ({dock.sessionEvents.length})
          </span>
        </span>
        <button
          type="button"
          onClick={() => void dock.refreshSessionTree()}
          aria-label={t("Refresh event tree", "刷新事件树")}
          className="w-6 h-6 rounded inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
        >
          <RefreshCw className="w-3.5 h-3.5" />
        </button>
      </div>

      {dock.sessionEvents.length === 0 ? (
        <div className="py-10 text-center text-[var(--qio-muted)]">
          {t("No events.jsonl nodes recorded yet.", "当前会话暂无事件树记录。")}
        </div>
      ) : (
        <div className="space-y-1">
          {dock.sessionEvents.map((ev) => (
            <div
              key={ev.event_id}
              style={{ marginLeft: `${Math.min(ev.depth ?? 0, 6) * 10}px` }}
              className={`rounded-[var(--qio-radius-md)] border px-2.5 py-1.5 space-y-0.5 ${
                ev.is_head
                  ? "border-[var(--qio-accent)] bg-[var(--qio-selection)]"
                  : "border-[var(--qio-line-subtle)] bg-[var(--qio-raised)]"
              }`}
            >
              <div className="flex items-center justify-between gap-2 font-mono text-[11px]">
                <span className="inline-flex items-center gap-1.5 min-w-0">
                  <span className="font-semibold text-[var(--qio-text)] truncate">{ev.kind}</span>
                  {ev.is_head && (
                    <span className="px-1 py-0.2 rounded bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[9.5px] font-bold">
                      HEAD
                    </span>
                  )}
                </span>
                {canInteract && !ev.is_head && (
                  <button
                    type="button"
                    onClick={() => void dock.rewindSessionEvent(ev.event_id)}
                    title={t("Move HEAD to this event", "将 HEAD 回退到此事件")}
                    className="h-5 px-1.5 rounded text-[10.5px] text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] inline-flex items-center gap-1 cursor-pointer shrink-0"
                  >
                    <RotateCcw className="w-2.5 h-2.5" />
                    <span>{t("Checkout", "回退")}</span>
                  </button>
                )}
              </div>
              {ev.preview && (
                <div className="text-[11px] text-[var(--qio-secondary)] truncate">{ev.preview}</div>
              )}
              <div className="font-mono text-[10px] text-[var(--qio-muted)]">
                {ev.event_id.slice(0, 12)}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
