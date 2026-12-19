import type { RemoteTimelineItem } from "@qioqio/protocol";
import { Bot, Brain, Wrench } from "lucide-react";
import { memo } from "react";
import { MarkdownRenderer } from "../../dom-widgets/MarkdownRenderer";

type AssistantTurnItem = Extract<RemoteTimelineItem, { kind: "assistant_turn" }>;

export interface AssistantTurnCardProps {
  item: AssistantTurnItem;
  showToolLogExpanded?: boolean;
}

export const AssistantTurnCard = memo(function AssistantTurnCard({
  item,
  showToolLogExpanded = false,
}: AssistantTurnCardProps) {
  const workLog = item.work_log ?? [];

  return (
    <div className="rounded-2xl border border-[var(--qio-line)] bg-[var(--qio-surface)] p-3.5 space-y-2.5">
      <div className="flex items-center justify-between gap-2 text-xs text-[var(--qio-secondary)]">
        <div className="inline-flex items-center gap-1.5 font-medium text-[var(--qio-text)]">
          <Bot className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>{item.model_id || "Assistant"}</span>
          {item.agent_backend && (
            <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] text-[10px] font-mono text-[var(--qio-secondary)]">
              {item.agent_backend}
            </span>
          )}
        </div>
        <div className="flex items-center gap-2 font-mono text-[11px] text-[var(--qio-muted)]">
          {item.is_streaming && (
            <span className="text-[var(--qio-accent)] font-sans font-medium animate-pulse">
              Streaming…
            </span>
          )}
          {(item.tokens_in > 0 || item.tokens_out > 0) && (
            <span>
              {item.tokens_in}→{item.tokens_out} tok
            </span>
          )}
          {item.duration_ms > 0 && <span>{(item.duration_ms / 1000).toFixed(1)}s</span>}
        </div>
      </div>

      {item.thinking_text && (
        <details className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)]/60 px-3 py-2 text-xs">
          <summary className="cursor-pointer select-none font-medium text-[var(--qio-secondary)] inline-flex items-center gap-1.5">
            <Brain className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
            <span>
              Thinking{" "}
              {item.thinking_duration_ms
                ? `(${(item.thinking_duration_ms / 1000).toFixed(1)}s)`
                : item.thinking_active
                  ? "(active)"
                  : ""}
            </span>
          </summary>
          <pre className="mt-2 whitespace-pre-wrap font-mono text-[11px] text-[var(--qio-secondary)] leading-relaxed">
            {item.thinking_text}
          </pre>
        </details>
      )}

      {workLog.length > 0 && (
        <details
          open={showToolLogExpanded || undefined}
          className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)]/60 px-3 py-2 text-xs"
        >
          <summary className="cursor-pointer select-none font-medium text-[var(--qio-secondary)] inline-flex items-center gap-1.5">
            <Wrench className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
            <span>Tools ({workLog.length})</span>
          </summary>
          <div className="mt-2 space-y-1.5">
            {workLog.map((entry) => (
              <div
                key={entry.id}
                className="rounded-md border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2.5 py-1.5 text-[11px]"
              >
                <div className="flex items-center justify-between gap-2 font-mono">
                  <span className="font-semibold text-[var(--qio-text)] truncate">
                    {entry.title || entry.kind}
                  </span>
                  <span className="text-[var(--qio-muted)] shrink-0">
                    {entry.status} · {entry.duration_ms}ms
                  </span>
                </div>
                {entry.target && (
                  <div className="font-mono text-[var(--qio-secondary)] truncate mt-0.5">
                    {entry.target}
                  </div>
                )}
                {entry.summary && (
                  <div className="text-[var(--qio-secondary)] mt-0.5">{entry.summary}</div>
                )}
              </div>
            ))}
          </div>
        </details>
      )}

      {item.markdown ? (
        <MarkdownRenderer markdown={item.markdown} />
      ) : (
        item.is_streaming && (
          <div className="text-xs text-[var(--qio-muted)] italic">Generating response…</div>
        )
      )}
    </div>
  );
});
