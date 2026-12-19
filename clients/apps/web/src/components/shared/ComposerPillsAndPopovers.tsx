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
  onRemoveChip: (chipId: string) => void;
}

export function ContextChipsRow({ chips, onRemoveChip }: ContextChipsRowProps) {
  if (chips.length === 0) return null;
  return (
    <div className="flex flex-wrap gap-1.5 pb-1.5">
      {chips.map((chip) => (
        <span
          key={chip.id}
          title={chip.detail || chip.label}
          className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2 py-0.5 text-xs font-mono text-[var(--qio-text)]"
        >
          {chip.kind === "skill" ? (
            <Sparkles className="w-3 h-3 text-[var(--qio-accent)] shrink-0" />
          ) : (
            <FileText className="w-3 h-3 text-[var(--qio-secondary)] shrink-0" />
          )}
          <span className="truncate max-w-[200px]">{chip.label}</span>
          <button
            type="button"
            onClick={() => onRemoveChip(chip.id)}
            className="p-0.5 rounded hover:bg-black/10 cursor-pointer"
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
  onRemovePill: (pillId: string) => void;
}

export function PastePillsRow({ pills, onRemovePill }: PastePillsRowProps) {
  if (pills.length === 0) return null;

  return (
    <div className="flex flex-wrap gap-1.5 pb-1.5">
      {pills.map((pill) => (
        <span
          key={pill.id}
          title={pill.content.slice(0, 400)}
          className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--qio-accent)] bg-[var(--qio-selection)] px-2.5 py-1 text-xs font-mono text-[var(--qio-text)]"
        >
          <span>{pill.label}</span>
          <button
            type="button"
            onClick={() => onRemovePill(pill.id)}
            className="p-0.5 rounded hover:bg-black/10 cursor-pointer"
            aria-label={`Remove ${pill.label}`}
          >
            <X className="w-3 h-3" />
          </button>
        </span>
      ))}
    </div>
  );
}

export interface TriggerPopoverProps {
  trigger: ComposerTrigger | null;
  searchEntries: RemoteWorkspaceEntry[];
  slashCommands: readonly SlashCommandDef[];
  onSelectMention: (name: string, entry?: RemoteWorkspaceEntry) => void;
  onSelectSlash: (commandName: string) => void;
}

export function TriggerPopover({
  trigger,
  searchEntries,
  slashCommands,
  onSelectMention,
  onSelectSlash,
}: TriggerPopoverProps) {
  if (!trigger) return null;

  if (trigger.kind === "mention") {
    const q = trigger.query.trim().toLowerCase();
    const filtered = q
      ? searchEntries.filter(
          (e) =>
            e.name.toLowerCase().includes(q) || (e.description ?? "").toLowerCase().includes(q)
        )
      : searchEntries.slice(0, 20);

    return (
      <div className="absolute bottom-full left-0 right-0 mb-2 max-h-56 overflow-y-auto qio-scrollbar rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] shadow-lg p-1.5 z-30">
        <div className="px-2 py-1 text-[11px] font-medium text-[var(--qio-muted)]">
          Files & Skills ({filtered.length})
        </div>
        {filtered.length === 0 ? (
          <div className="px-2 py-2 text-xs text-[var(--qio-muted)]">No matching entries</div>
        ) : (
          filtered.slice(0, 20).map((entry) => (
            <button
              key={`${entry.kind}:${entry.name}`}
              type="button"
              onClick={() => onSelectMention(entry.name, entry)}
              className="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-lg text-left text-xs hover:bg-[var(--qio-hover)] cursor-pointer"
            >
              <span className="inline-flex items-center gap-1.5 min-w-0">
                {entry.kind === "skill" ? (
                  <Sparkles className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                ) : (
                  <FileText className="w-3.5 h-3.5 text-[var(--qio-secondary)] shrink-0" />
                )}
                <span className="font-mono text-[var(--qio-text)] truncate">{entry.name}</span>
              </span>
              {entry.source && (
                <span className="text-[10px] font-mono text-[var(--qio-muted)] shrink-0">
                  {entry.source}
                </span>
              )}
            </button>
          ))
        )}
      </div>
    );
  }

  const matchedSlash = filterSlashCommands(slashCommands, trigger.query);
  return (
    <div className="absolute bottom-full left-0 right-0 mb-2 max-h-56 overflow-y-auto qio-scrollbar rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] shadow-lg p-1.5 z-30">
      <div className="px-2 py-1 text-[11px] font-medium text-[var(--qio-muted)]">
        Slash Commands
      </div>
      {matchedSlash.length === 0 ? (
        <div className="px-2 py-2 text-xs text-[var(--qio-muted)]">No matching commands</div>
      ) : (
        matchedSlash.map((cmd) => (
          <button
            key={cmd.name}
            type="button"
            onClick={() => onSelectSlash(cmd.name)}
            className="w-full flex items-center justify-between gap-3 px-2.5 py-1.5 rounded-lg text-left text-xs hover:bg-[var(--qio-hover)] cursor-pointer"
          >
            <span className="inline-flex items-center gap-1.5 font-mono font-medium text-[var(--qio-text)]">
              <Terminal className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
              <span>/{cmd.name}</span>
            </span>
            <span className="text-[var(--qio-secondary)] truncate">{cmd.description}</span>
          </button>
        ))
      )}
    </div>
  );
}
