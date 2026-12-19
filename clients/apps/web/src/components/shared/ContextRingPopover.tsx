import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Archive, Loader2 } from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BubbleDivider, FloatingPopover } from "../ui/FloatingMenu";

export interface ContextRingPopoverProps {
  summary: RemoteThreadSummary | undefined;
  canInteract: boolean;
  onCompact: () => void;
}

function fmtTokens(n: number | null | undefined): string {
  if (!n || n <= 0) return "0";
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

export function ContextRingPopover({ summary, canInteract, onCompact }: ContextRingPopoverProps) {
  const { t } = useUiPrefs();
  const used = summary?.active_context_tokens_est ?? summary?.context_used_tokens ?? 0;
  const limit = summary?.context_limit_tokens ?? 0;
  const pct = limit > 0 ? Math.min(100, Math.round((used / limit) * 100)) : 0;
  const inFlight = Boolean(summary?.compaction_in_flight);
  const supported = summary?.compaction_supported !== false;

  const radius = 6.5;
  const circumference = 2 * Math.PI * radius;
  const offset = circumference * (1 - pct / 100);
  const strokeColor =
    pct >= 85
      ? "var(--qio-danger)"
      : pct >= 65
        ? "var(--qio-warning)"
        : "var(--qio-accent)";

  return (
    <FloatingPopover
      placement="top"
      align="end"
      widthClass="w-[248px]"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={open}
          aria-label={t("Context usage & compaction", "上下文用量与压缩")}
          title={t("Context window & compaction", "上下文窗口与压缩")}
          className={`h-[var(--qio-control-compact-h)] px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[var(--qio-font-xs)] transition-colors cursor-pointer ${
            open
              ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
              : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)]"
          }`}
        >
          {inFlight ? (
            <Loader2 className="w-3.5 h-3.5 animate-spin text-[var(--qio-accent)]" />
          ) : (
            <svg width="16" height="16" viewBox="0 0 16 16" className="-rotate-90 shrink-0">
              <circle
                cx="8"
                cy="8"
                r={radius}
                fill="none"
                stroke="var(--qio-line)"
                strokeWidth="2"
              />
              {limit > 0 && (
                <circle
                  cx="8"
                  cy="8"
                  r={radius}
                  fill="none"
                  stroke={strokeColor}
                  strokeWidth="2"
                  strokeDasharray={circumference}
                  strokeDashoffset={offset}
                  strokeLinecap="round"
                />
              )}
            </svg>
          )}
          <span className="font-mono text-[11px]">
            {limit > 0 ? `${pct}%` : t("Ctx", "上下文")}
          </span>
        </button>
      )}
    >
      {({ close }) => (
        <div className="p-2 space-y-2 text-[var(--qio-font-xs)]">
          <div className="flex items-center justify-between font-semibold text-[var(--qio-text)]">
            <span>{t("Context Window", "上下文窗口")}</span>
            <span className="font-mono">{limit > 0 ? `${pct}%` : "—"}</span>
          </div>

          <div className="space-y-1 text-[var(--qio-font-micro)] font-mono text-[var(--qio-secondary)]">
            <div className="flex justify-between">
              <span className="font-sans text-[var(--qio-muted)]">
                {t("Active est.", "活跃上下文估算")}
              </span>
              <span>{fmtTokens(used)}</span>
            </div>
            {summary?.last_input_tokens != null && (
              <div className="flex justify-between">
                <span className="font-sans text-[var(--qio-muted)]">
                  {t("Last request", "上次请求输入")}
                </span>
                <span>{fmtTokens(summary.last_input_tokens)}</span>
              </div>
            )}
            <div className="flex justify-between">
              <span className="font-sans text-[var(--qio-muted)]">
                {t("Model limit", "模型窗口上限")}
              </span>
              <span>{limit > 0 ? fmtTokens(limit) : t("Unknown", "未知")}</span>
            </div>
          </div>

          <BubbleDivider />

          <button
            type="button"
            disabled={!canInteract || !supported || inFlight}
            onClick={() => {
              onCompact();
              close();
            }}
            className="w-full h-8 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] hover:bg-[var(--qio-hover)] disabled:opacity-45 text-[var(--qio-font-xs)] font-medium text-[var(--qio-text)] inline-flex items-center justify-center gap-1.5 cursor-pointer"
          >
            <Archive className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
            <span>
              {inFlight
                ? t("Compacting…", "压缩中…")
                : !supported
                  ? t("Compaction Unsupported", "当前会话不支持压缩")
                  : t("Compact Context", "压缩当前上下文")}
            </span>
          </button>
        </div>
      )}
    </FloatingPopover>
  );
}
