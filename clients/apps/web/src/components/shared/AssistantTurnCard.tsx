import type { RemoteTimelineItem } from "@qioqio/protocol";
import { Check, ChevronRight, Copy, Sparkles, Wrench } from "lucide-react";
import { memo } from "react";
import { useClipboardFeedback } from "../../dom-widgets/useClipboardFeedback";
import { MarkdownRenderer } from "../../dom-widgets/MarkdownRenderer";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { QioQioCatIcon } from "../ui/BrandMark";

type AssistantTurnItem = Extract<RemoteTimelineItem, { kind: "assistant_turn" }>;

export interface AssistantTurnCardProps {
  item: AssistantTurnItem;
  showToolLogExpanded?: boolean;
}

/**
 * Editorial borderless prose layout mirroring QioQio Desktop's assistant turns:
 * no heavy outer card boxes, calm collapsible thinking/tool disclosures, and subtle hover copy.
 */
export const AssistantTurnCard = memo(function AssistantTurnCard({
  item,
  showToolLogExpanded = false,
}: AssistantTurnCardProps) {
  const { t } = useUiPrefs();
  const { copy, feedback } = useClipboardFeedback();
  const copyKey = item.id;
  const copyResult = feedback?.key === copyKey ? feedback.result : undefined;
  const workLog = item.work_log ?? [];
  const elapsed = item.duration_ms >= 100 ? `${(item.duration_ms / 1000).toFixed(1)}s` : null;

  return (
    <article className="group/answer min-w-0 py-2 space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
        <div className="inline-flex min-w-0 max-w-full items-center gap-2">
          <span className="w-5 h-5 rounded-full bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center shrink-0">
            <QioQioCatIcon className="w-3.5 h-3.5" />
          </span>
          <span className="font-medium text-[var(--qio-text)] truncate">
            {item.model_id || "QioQio"}
          </span>
          {item.agent_backend && item.agent_backend.toLowerCase() !== "qioqio" && (
            <span className="px-1.5 py-0.5 rounded-[5px] bg-[var(--qio-sunken)] text-[11px] font-mono text-[var(--qio-secondary)] min-w-0 max-w-[50%] truncate" title={item.agent_backend}>
              {item.agent_backend}
            </span>
          )}
        </div>

        <div className="flex min-w-0 max-w-full flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[var(--qio-font-micro)] text-[var(--qio-muted)] [overflow-wrap:anywhere]">
          {item.is_streaming && (
            <span className="inline-flex items-center gap-1.5 text-[var(--qio-accent)] font-sans font-medium">
              <span className="w-1.5 h-1.5 rounded-full bg-[var(--qio-accent)] animate-pulse" />
              <span>{t("Streaming…", "生成中…")}</span>
            </span>
          )}
          {(item.tokens_in > 0 || item.tokens_out > 0) && (
            <span>
              {item.tokens_in}→{item.tokens_out} tok
              {(item.cached_tokens ?? 0) > 0 ? ` (${item.cached_tokens} cached)` : ""}
            </span>
          )}
          {(item.cost_usd ?? 0) > 0 && (
            <span>${(item.cost_usd ?? 0).toFixed(4)}</span>
          )}
          {(item.is_streaming || !item.markdown) && elapsed && <span>{elapsed}</span>}
        </div>
      </div>

      <div className="min-w-0 space-y-2.5">
        {item.thinking_text && (
          <details className="group/think text-[var(--qio-font-xs)]">
            <summary className="list-none cursor-pointer select-none inline-flex items-center gap-1.5 text-[var(--qio-muted)] hover:text-[var(--qio-secondary)] transition-colors">
              <ChevronRight className="w-3.5 h-3.5 transition-transform group-open/think:rotate-90" />
              <Sparkles className="w-3.5 h-3.5 text-[var(--qio-accent)]/80" />
              <span className="font-medium">
                {item.thinking_active ? t("Thinking", "思考中") : t("Reasoning", "思考过程")}
                {item.thinking_duration_ms
                  ? ` · ${(item.thinking_duration_ms / 1000).toFixed(1)}s`
                  : ""}
              </span>
            </summary>
            <div className="mt-2 ml-1.5 pl-3 border-l-2 border-[var(--qio-line)]">
              <pre className="whitespace-pre-wrap font-mono text-[var(--qio-font-xs)] text-[var(--qio-secondary)] leading-relaxed">
                {item.thinking_text}
              </pre>
            </div>
          </details>
        )}

        {workLog.length > 0 && (
          <details
            open={showToolLogExpanded || undefined}
            className="group/tools text-[var(--qio-font-xs)]"
          >
            <summary className="list-none cursor-pointer select-none inline-flex items-center gap-1.5 text-[var(--qio-muted)] hover:text-[var(--qio-secondary)] transition-colors">
              <ChevronRight className="w-3.5 h-3.5 transition-transform group-open/tools:rotate-90" />
              <Wrench className="w-3.5 h-3.5" />
              <span className="font-medium">
                {t(`Tools (${workLog.length})`, `工具调用 (${workLog.length})`)}
              </span>
            </summary>
            <div className="mt-2 ml-1.5 pl-3 border-l border-[var(--qio-line)] space-y-1.5">
              {workLog.map((entry) => (
                <div
                  key={entry.id}
                  className="rounded-[var(--qio-radius-md)] bg-[var(--qio-surface)] border border-[var(--qio-line-subtle)] px-2.5 py-1.5 text-[var(--qio-font-xs)]"
                >
                  <div className="flex items-center justify-between gap-2 font-mono">
                    <span className="font-medium text-[var(--qio-text)] truncate">
                      {entry.title || entry.kind}
                    </span>
                    <span className="text-[var(--qio-font-micro)] text-[var(--qio-muted)] shrink-0">
                      {entry.status} · {entry.duration_ms}ms
                    </span>
                  </div>
                  {entry.target && (
                    <div className="font-mono text-[var(--qio-font-micro)] text-[var(--qio-secondary)] truncate mt-0.5">
                      {entry.target}
                    </div>
                  )}
                  {entry.summary && (
                    <div className="text-[var(--qio-secondary)] mt-0.5">{entry.summary}</div>
                  )}
                  {entry.detail_output && (
                    <details className="mt-1">
                      <summary className="cursor-pointer select-none text-[11px] text-[var(--qio-muted)] hover:text-[var(--qio-secondary)]">
                        {t("Output", "输出详情")}
                      </summary>
                      <pre className="mt-1 max-h-48 overflow-auto qio-scrollbar rounded bg-[var(--qio-sunken)] p-2 font-mono text-[11px] text-[var(--qio-text)] whitespace-pre-wrap break-all">
                        {entry.detail_output}
                      </pre>
                    </details>
                  )}
                </div>
              ))}
            </div>
          </details>
        )}

        {item.markdown ? (
          <MarkdownRenderer wrapCodeLines markdown={item.markdown} className="qio-search-prose [overflow-wrap:anywhere]" />
        ) : (
          item.is_streaming && (
            <div className="text-[var(--qio-font-sm)] text-[var(--qio-muted)] italic">
              {t("Generating response…", "正在思考与回复…")}
            </div>
          )
        )}

        {item.markdown && !item.is_streaming && (
          <div className="flex items-center gap-1 pt-0.5 opacity-100 pointer-fine:sm:opacity-0 group-hover/answer:opacity-100 group-focus-within/answer:opacity-100 transition-opacity">
            {elapsed && <span className="px-1 text-[var(--qio-font-xs)] text-[var(--qio-muted)] tabular-nums">{elapsed}</span>}
            <button
              type="button"
              onClick={() => void copy(copyKey, item.markdown)}
              className="h-6 px-2 rounded-[var(--qio-radius-sm)] inline-flex items-center gap-1 text-[var(--qio-font-micro)] text-[var(--qio-muted)] hover:text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)] cursor-pointer transition-colors"
            >
              {copyResult === "copied" ? (
                <Check className="w-3 h-3 text-[var(--qio-success)]" />
              ) : (
                <Copy className="w-3 h-3" />
              )}
              <span>{copyResult === "copied" ? t("Copied", "已复制") : copyResult === "failed" ? t("Retry copy", "重试复制") : t("Copy", "复制")}</span>
            </button>
            <span role="status" className="sr-only">
              {copyResult === "failed" ? t("Copy failed", "复制失败") : copyResult === "copied" ? t("Copied", "已复制") : ""}
            </span>
          </div>
        )}
      </div>
    </article>
  );
});
