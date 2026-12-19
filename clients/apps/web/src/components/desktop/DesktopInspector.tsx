import type { RemoteThreadSnapshot } from "@qioqio/protocol";
import { FileDiff, Terminal, X } from "lucide-react";
import { useState } from "react";
import { DiffViewer } from "../../dom-widgets/DiffViewer";

export interface DesktopInspectorProps {
  snapshot: RemoteThreadSnapshot | null;
  onClose: () => void;
}

export function DesktopInspector({ snapshot, onClose }: DesktopInspectorProps) {
  const [tab, setTab] = useState<"diff" | "logs">("diff");

  const assistantTurns = (snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "assistant_turn" }> =>
      item.kind === "assistant_turn"
  );

  return (
    <aside className="w-[380px] xl:w-[440px] shrink-0 border-l border-[var(--qio-line)] bg-[var(--qio-surface)] flex flex-col min-h-0">
      <div className="flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)]/60">
        <div className="inline-flex rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] p-0.5 text-xs">
          <button
            type="button"
            onClick={() => setTab("diff")}
            className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md cursor-pointer ${
              tab === "diff"
                ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                : "text-[var(--qio-secondary)]"
            }`}
          >
            <FileDiff className="w-3.5 h-3.5" />
            <span>Diff ({snapshot?.diffs.length ?? 0})</span>
          </button>
          <button
            type="button"
            onClick={() => setTab("logs")}
            className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md cursor-pointer ${
              tab === "logs"
                ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                : "text-[var(--qio-secondary)]"
            }`}
          >
            <Terminal className="w-3.5 h-3.5" />
            <span>Thinking & Tools</span>
          </button>
        </div>

        <button
          type="button"
          onClick={onClose}
          className="p-1 rounded-lg hover:bg-[var(--qio-hover)] text-[var(--qio-secondary)] cursor-pointer"
          aria-label="Close inspector"
        >
          <X className="w-4 h-4" />
        </button>
      </div>

      <div className="flex-1 overflow-y-auto qio-scrollbar p-3">
        {!snapshot ? (
          <div className="text-xs text-[var(--qio-muted)] text-center py-8">
            Select a thread to inspect diffs and tool logs.
          </div>
        ) : tab === "diff" ? (
          <DiffViewer files={snapshot.diffs} defaultViewMode="side-by-side" allowSideBySide />
        ) : (
          <div className="space-y-3">
            {assistantTurns.length === 0 ? (
              <div className="text-xs text-[var(--qio-muted)] text-center py-8">
                No assistant reasoning or tool logs yet.
              </div>
            ) : (
              assistantTurns.map((turn, idx) => (
                <div
                  key={turn.id}
                  className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-canvas)] p-3 space-y-2"
                >
                  <div className="text-[11px] font-mono text-[var(--qio-secondary)] flex justify-between">
                    <span>Turn #{idx + 1} · {turn.model_id}</span>
                    <span>{turn.work_log?.length ?? 0} tools</span>
                  </div>
                  {turn.thinking_text && (
                    <pre className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)]/70 p-2 text-[11px] font-mono text-[var(--qio-secondary)] whitespace-pre-wrap max-h-40 overflow-y-auto qio-scrollbar">
                      {turn.thinking_text}
                    </pre>
                  )}
                  {(turn.work_log ?? []).map((w) => (
                    <div
                      key={w.id}
                      className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-surface)] p-2 text-[11px] space-y-1"
                    >
                      <div className="flex justify-between font-mono font-medium">
                        <span>{w.title || w.kind}</span>
                        <span className="text-[var(--qio-muted)]">{w.status}</span>
                      </div>
                      {w.target && (
                        <div className="font-mono text-[var(--qio-secondary)] truncate">
                          {w.target}
                        </div>
                      )}
                      {w.detail_output && (
                        <pre className="font-mono text-[10px] text-[var(--qio-secondary)] whitespace-pre-wrap max-h-28 overflow-y-auto qio-scrollbar">
                          {w.detail_output}
                        </pre>
                      )}
                    </div>
                  ))}
                </div>
              ))
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
