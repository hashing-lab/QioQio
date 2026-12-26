import {
  type ComposerTrigger,
  type PastePill,
  type SlashCommandDef,
  filterSlashCommands,
} from "@qioqio/client-core";
import type { RemoteContextChip, RemoteWorkspaceEntry } from "@qioqio/protocol";
import { FileText, Sparkles, Terminal, X } from "lucide-react";

export interface ContextChipsRowProps {
  chips: RemoteContextChip[];
  insideScrollRegion?: boolean;
  onRemoveChip: (chipId: string, restoreFocus: boolean) => void;
}

export function ContextChipsRow({ chips, insideScrollRegion, onRemoveChip }: ContextChipsRowProps) {
  if (chips.length === 0) return null;
  return (
    <div className={`flex min-w-0 flex-wrap content-start gap-1.5 ${insideScrollRegion ? "" : "max-h-[min(8rem,28dvh)] overflow-y-auto overscroll-y-contain qio-scrollbar"}`}>
      {chips.map((chip) => (
        <span
          key={chip.id}
          title={chip.detail && chip.detail !== chip.label ? `${chip.label}\n${chip.detail}` : chip.label}
          className="inline-flex min-w-0 max-w-full items-center gap-1.5 rounded-[var(--qio-radius-sm)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] px-2 py-0.5 text-xs text-[var(--qio-text)]"
        >
          {chip.kind === "skill" ? (
            <Sparkles className="w-3 h-3 text-[var(--qio-accent)] shrink-0" />
          ) : (
            <FileText className="w-3 h-3 text-[var(--qio-secondary)] shrink-0" />
          )}
          <span className="min-w-0 max-w-[200px] truncate">{chip.label}</span>
          <button
            type="button"
            onClick={(event) => onRemoveChip(
              chip.id,
              event.detail === 0 && document.activeElement === event.currentTarget,
            )}
            className="inline-flex size-5 shrink-0 [@media(pointer:coarse)]:size-11 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            aria-label={`Remove ${chip.label}`}
          >
            <X className="w-3 h-3" />
          </button>
        </span>
      ))}
    </div>
  );
}

export interface PastePillsRowProps {
  pills: PastePill[];
  onRemovePill: (pillId: string, restoreFocus: boolean) => void;
}

export function PastePillsRow({ pills, onRemovePill }: PastePillsRowProps) {
  if (pills.length === 0) return null;

  return (
    <div className="flex min-w-0 flex-wrap gap-1.5">
      {pills.map((pill) => (
        <span
          key={pill.id}
          title={pill.content.length <= 400 ? pill.content : pill.content.slice(0, 399).replace(/[\uD800-\uDBFF]$/, "") + "…"}
          className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--qio-accent)] bg-[var(--qio-selection)] px-2.5 py-1 text-xs font-mono text-[var(--qio-text)]"
        >
          <span>{pill.label}</span>
          <button
            type="button"
            onClick={(event) => onRemovePill(pill.id, event.detail === 0 && document.activeElement === event.currentTarget)}
            className="inline-flex size-5 shrink-0 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            aria-label={`Remove ${pill.label}`}
          >
            <X className="w-3 h-3" />
          </button>
        </span>
      ))}
    </div>
  );
}

export type ComposerCandidate =
  | { key: string; kind: "mention"; entry: RemoteWorkspaceEntry }
  | { key: string; kind: "slash"; command: SlashCommandDef };

export function getComposerCandidates(
  trigger: ComposerTrigger,
  entries: readonly RemoteWorkspaceEntry[],
  commands: readonly SlashCommandDef[],
): ComposerCandidate[] {
  if (trigger.kind === "slash") {
    return filterSlashCommands(commands, trigger.query).map((command) => ({
      key: command.name, kind: "slash", command,
    }));
  }
  const query = trigger.query.trim().toLowerCase();
  return entries
    .filter((entry) =>
      !query || entry.name.toLowerCase().includes(query) ||
      (entry.description ?? "").toLowerCase().includes(query),
    )
    .slice(0, 20)
    .map((entry, i) => ({ key: `${entry.kind}:${entry.name}:${i}`, kind: "mention", entry }));
}

interface TriggerPopoverProps {
  kind: ComposerTrigger["kind"];
  listId: string;
  candidates: readonly ComposerCandidate[];
  activeIndex: number;
  onChoose: (candidate: ComposerCandidate) => void;
  emptyMessage: string;
  label: string;
}

export function TriggerPopover({
  kind, listId, candidates, activeIndex, onChoose, emptyMessage, label,
}: TriggerPopoverProps) {
  return (
    <div className="absolute bottom-full left-0 right-0 z-30 mb-2 max-h-[min(14rem,40dvh)] overflow-y-auto qio-scrollbar rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-raised)] shadow-lg p-1.5">
      <div className="px-2 py-1 text-[11px] font-medium text-[var(--qio-muted)]">
        {label}{kind === "mention" ? ` (${candidates.length})` : ""}
      </div>
      <div id={listId} role="listbox" aria-label={label}>
        {candidates.map((candidate, index) => {
          const entry = candidate.kind === "mention" ? candidate.entry : undefined;
          const active = index === activeIndex;
          return (
            <button
              key={candidate.key}
              id={`${listId}-${index}`}
              role="option"
              aria-selected={active}
              type="button"
              tabIndex={-1}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => onChoose(candidate)}
              className={`w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-[var(--qio-radius-md)] text-left text-xs cursor-pointer ${active ? "bg-[var(--qio-selection)]" : "hover:bg-[var(--qio-hover)]"}`}
            >
              <span className="inline-flex items-center gap-1.5 min-w-0 font-mono text-[var(--qio-text)]">
                {candidate.kind === "slash" ? (
                  <Terminal className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                ) : entry?.kind === "skill" ? (
                  <Sparkles className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                ) : (
                  <FileText className="w-3.5 h-3.5 text-[var(--qio-secondary)] shrink-0" />
                )}
                <span className={`truncate ${active ? "font-semibold" : "font-medium"}`}>
                  {candidate.kind === "slash" ? `/${candidate.command.name}` : candidate.entry.name}
                </span>
              </span>
              {candidate.kind === "slash" ? (
                <span className="text-[var(--qio-secondary)] truncate">{candidate.command.description}</span>
              ) : entry?.source ? (
                <span title={entry.source} className="max-w-[38%] shrink-0 truncate font-mono text-[10px] text-[var(--qio-muted)]">{entry.source}</span>
              ) : null}
            </button>
          );
        })}
      </div>
      {candidates.length === 0 && (
        <div role="status" className="px-2 py-2 text-xs text-[var(--qio-muted)]">{emptyMessage}</div>
      )}
    </div>
  );
}
