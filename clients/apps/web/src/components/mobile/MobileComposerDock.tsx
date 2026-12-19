import type { UseActiveThreadResult, UseComposerResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import { AtSign, Compass, Cpu, RotateCcw, Send, Sliders, Square, Terminal } from "lucide-react";
import { PastePillsRow } from "../shared/ComposerPillsAndPopovers";

export type MobileQuickDrawerKind =
  | "mention"
  | "slash"
  | "scenario"
  | "mode"
  | "model"
  | "rewind";

export interface MobileComposerDockProps {
  role: DeviceRole | null;
  activeThread: UseActiveThreadResult;
  composer: UseComposerResult;
  onOpenQuickDrawer: (kind: MobileQuickDrawerKind) => void;
}

export function MobileComposerDock({
  role,
  activeThread,
  composer,
  onOpenQuickDrawer,
}: MobileComposerDockProps) {
  const canInteract = role === "operator" || role === "admin";
  const summary = activeThread.snapshot?.thread;

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const pasted = e.clipboardData.getData("text/plain");
    if (!pasted) return;
    const outcome = composer.handlePaste(
      pasted,
      e.currentTarget.selectionStart ?? undefined,
      e.currentTarget.selectionEnd ?? undefined
    );
    if (outcome.folded) {
      e.preventDefault();
    }
  };

  return (
    <div className="shrink-0 border-t border-[var(--qio-line)] bg-[var(--qio-surface)] px-3 pt-2 pb-[calc(10px+env(safe-area-inset-bottom))] space-y-2">
      <div className="flex items-center gap-1.5 overflow-x-auto qio-scrollbar pb-0.5">
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("mention")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <AtSign className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>File / Skill</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("slash")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <Terminal className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>/ Cmd</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("scenario")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <Compass className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
          <span>{summary?.scenario ?? "minimal"}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("mode")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs font-mono text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <Sliders className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
          <span>{summary?.work_mode ?? "act"}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("model")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <Cpu className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
          <span>Model</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("rewind")}
          className="shrink-0 min-h-[32px] px-2.5 rounded-full border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] inline-flex items-center gap-1 disabled:opacity-45 cursor-pointer"
        >
          <RotateCcw className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
          <span>Rewind</span>
        </button>
      </div>

      <PastePillsRow pills={composer.pills} onRemovePill={composer.removePill} />

      <div className="flex items-end gap-2">
        <textarea
          rows={2}
          disabled={!canInteract}
          value={composer.text}
          onChange={(e) => composer.setText(e.target.value, e.target.selectionStart ?? undefined)}
          onPaste={handlePaste}
          placeholder={
            canInteract
              ? "Message QioQio… (Enter inserts newline)"
              : "Viewer role is read-only"
          }
          className="flex-1 min-h-[44px] max-h-36 resize-none rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none focus:border-[var(--qio-focus)] qio-scrollbar"
        />

        {summary?.is_streaming && canInteract && (
          <button
            type="button"
            onClick={() => void activeThread.cancelTurn()}
            aria-label="Stop turn"
            className="min-h-[44px] min-w-[44px] rounded-xl bg-[var(--qio-danger)] text-white inline-flex items-center justify-center cursor-pointer shrink-0"
          >
            <Square className="w-4 h-4 fill-current" />
          </button>
        )}

        <button
          type="button"
          disabled={!canInteract}
          onClick={() => void composer.submit()}
          aria-label="Send message"
          className="min-h-[44px] min-w-[44px] px-3.5 rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] inline-flex items-center justify-center gap-1 text-xs font-medium disabled:opacity-45 cursor-pointer shrink-0"
        >
          <Send className="w-4 h-4" />
          <span>Send</span>
        </button>
      </div>
    </div>
  );
}
