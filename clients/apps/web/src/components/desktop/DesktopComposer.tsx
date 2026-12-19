import {
  type UseActiveThreadResult,
  type UseComposerResult,
  type UseWorkspaceResult,
} from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import { Archive, RotateCcw, Send, Square } from "lucide-react";
import { useEffect, useRef } from "react";
import { DEFAULT_SLASH_COMMANDS } from "../../adapters/createBrowserClient";
import { PastePillsRow, TriggerPopover } from "../shared/ComposerPillsAndPopovers";

export interface DesktopComposerProps {
  threadId: string;
  role: DeviceRole | null;
  activeThread: UseActiveThreadResult;
  workspace: UseWorkspaceResult;
  composer: UseComposerResult;
}

export function DesktopComposer({
  threadId,
  role,
  activeThread,
  workspace,
  composer,
}: DesktopComposerProps) {
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const canInteract = role === "operator" || role === "admin";
  const summary = activeThread.snapshot?.thread;
  const catalog = workspace.catalog;

  useEffect(() => {
    if (composer.trigger?.kind === "mention") {
      void workspace.searchWorkspaceEntries(threadId, composer.trigger.query, "all", 30);
    }
  }, [composer.trigger?.kind, composer.trigger?.query, threadId, workspace]);

  const userMessages = (activeThread.snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "user_message" }> =>
      item.kind === "user_message"
  );
  const lastUserMsg = userMessages[userMessages.length - 1];

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      if (canInteract) {
        void composer.submit();
      }
      return;
    }
    if (e.key === "ArrowUp" && e.currentTarget.selectionStart === 0 && !composer.trigger) {
      e.preventDefault();
      composer.navigateHistory("up");
    } else if (
      e.key === "ArrowDown" &&
      e.currentTarget.selectionStart === composer.text.length &&
      !composer.trigger
    ) {
      e.preventDefault();
      composer.navigateHistory("down");
    }
  };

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

  const workModes = catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"];

  return (
    <div className="border-t border-[var(--qio-line)] bg-[var(--qio-surface)] px-4 py-3">
      <div className="max-w-3xl mx-auto relative">
        <TriggerPopover
          trigger={composer.trigger}
          searchEntries={workspace.searchEntries}
          slashCommands={DEFAULT_SLASH_COMMANDS}
          onSelectMention={(name) => composer.applyMention(name)}
          onSelectSlash={(cmd) => composer.applySlashCommand(cmd)}
        />

        <PastePillsRow pills={composer.pills} onRemovePill={composer.removePill} />

        <div className="rounded-2xl border border-[var(--qio-line)] bg-[var(--qio-raised)] p-2.5 focus-within:border-[var(--qio-focus)] transition-colors">
          <textarea
            ref={textareaRef}
            rows={2}
            disabled={!canInteract}
            value={composer.text}
            onChange={(e) => composer.setText(e.target.value, e.target.selectionStart ?? undefined)}
            onSelect={(e) => composer.updateCursor(e.currentTarget.selectionStart ?? 0)}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            placeholder={
              canInteract
                ? "Message QioQio… (Enter sends, Shift+Enter newline, @ file/skill, / command)"
                : "Read-only viewer role cannot send prompts"
            }
            className="w-full resize-none bg-transparent text-sm text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none max-h-48 qio-scrollbar"
          />

          <div className="flex items-center justify-between gap-2 pt-2 border-t border-[var(--qio-line)]/60 flex-wrap">
            <div className="flex items-center gap-1.5 flex-wrap text-xs">
              <select
                aria-label="Scenario"
                disabled={!canInteract}
                value={summary?.scenario ?? catalog?.default_scenario ?? "minimal"}
                onChange={(e) => void activeThread.setThreadConfig({ scenario: e.target.value })}
                className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] px-2 py-1 text-xs text-[var(--qio-text)]"
              >
                {(catalog?.scenarios?.length
                  ? catalog.scenarios
                  : [{ id: "minimal", label: "minimal" }]
                ).map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.label}
                  </option>
                ))}
              </select>

              <select
                aria-label="Work Mode"
                disabled={!canInteract}
                value={summary?.work_mode ?? "act"}
                onChange={(e) => void activeThread.setThreadConfig({ work_mode: e.target.value })}
                className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] px-2 py-1 text-xs text-[var(--qio-text)] font-mono"
              >
                {workModes.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>

              {catalog && catalog.models.length > 0 && (
                <select
                  aria-label="Model"
                  disabled={!canInteract}
                  value={summary?.model_id ?? ""}
                  onChange={(e) => void activeThread.setThreadConfig({ model_id: e.target.value })}
                  className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] px-2 py-1 text-xs text-[var(--qio-text)] max-w-[160px]"
                >
                  {catalog.models.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.label}
                    </option>
                  ))}
                </select>
              )}

              {catalog && catalog.agents.length > 0 && (
                <select
                  aria-label="Agent"
                  disabled={!canInteract}
                  value={summary?.agent_backend ?? "native"}
                  onChange={(e) =>
                    void activeThread.setThreadConfig({ agent_backend: e.target.value })
                  }
                  className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] px-2 py-1 text-xs text-[var(--qio-text)]"
                >
                  {catalog.agents.map((a) => (
                    <option key={a.id} value={a.id} disabled={!a.available}>
                      {a.label}
                    </option>
                  ))}
                </select>
              )}
            </div>

            <div className="flex items-center gap-1.5">
              {canInteract && lastUserMsg && (
                <button
                  type="button"
                  onClick={() => void activeThread.rewindThread(lastUserMsg.id, false)}
                  title="Rewind to last user message"
                  className="px-2 py-1 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] text-xs text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1 cursor-pointer"
                >
                  <RotateCcw className="w-3.5 h-3.5" />
                  <span>Rewind</span>
                </button>
              )}
              {canInteract && (
                <button
                  type="button"
                  onClick={() => void activeThread.compactThread()}
                  className="px-2 py-1 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] text-xs text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1 cursor-pointer"
                >
                  <Archive className="w-3.5 h-3.5" />
                  <span>Compact</span>
                </button>
              )}
              {summary?.is_streaming && canInteract && (
                <button
                  type="button"
                  onClick={() => void activeThread.cancelTurn()}
                  className="px-2.5 py-1 rounded-lg bg-[var(--qio-danger)] text-white text-xs font-medium inline-flex items-center gap-1 cursor-pointer"
                >
                  <Square className="w-3 h-3 fill-current" />
                  <span>Stop</span>
                </button>
              )}
              <button
                type="button"
                disabled={!canInteract}
                onClick={() => void composer.submit()}
                className="px-3 py-1 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium inline-flex items-center gap-1 hover:opacity-90 disabled:opacity-45 cursor-pointer"
              >
                <Send className="w-3.5 h-3.5" />
                <span>Send</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
