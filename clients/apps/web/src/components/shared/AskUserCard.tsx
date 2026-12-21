import type { DeviceRole, RemoteTimelineItem } from "@qioqio/protocol";
import { HelpCircle } from "lucide-react";
import { useState } from "react";
import { TimelineActionCard } from "./TimelineActionCard";

type AskUserItem = Extract<RemoteTimelineItem, { kind: "ask_user_card" }>;

export interface AskUserCardProps {
  item: AskUserItem;
  role: DeviceRole | null;
  onAnswer: (cardId: string, selectedIds: string[], customNote: string) => void;
}

export function AskUserCard({ item, role, onAnswer }: AskUserCardProps) {
  const [selected, setSelected] = useState<string[]>(item.selected_ids);
  const [note, setNote] = useState(item.custom_note);
  const canInteract = role === "operator" || role === "admin";
  const disabled = item.submitted || !canInteract;

  const toggleOption = (id: string) => {
    if (disabled) return;
    if (item.multi_select) {
      setSelected((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
    } else {
      setSelected([id]);
    }
  };

  return (
    <TimelineActionCard
      header={<>
          <div className="flex items-center gap-1.5 text-xs font-semibold text-[var(--qio-accent)]">
            <HelpCircle className="w-4 h-4 shrink-0" />
            <span>Input Requested</span>
          </div>
      </>}
      footer={<>
          {!item.submitted && canInteract && (
            <div className="flex items-center gap-2">
              <input
                type="text"
                value={note}
                onChange={(e) => setNote(e.target.value)}
                placeholder="Optional custom note…"
                className="flex-1 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-1.5 text-xs text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              />
              <button
                type="button"
                onClick={() => onAnswer(item.id, selected, note)}
                className="min-h-[36px] px-3 py-1.5 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium cursor-pointer"
              >
                Submit
              </button>
            </div>
          )}

          {item.submitted && (
            <div className="text-xs text-[var(--qio-success)] font-medium">Answer submitted</div>
          )}
      </>}
    >
      <div className="text-sm font-medium text-[var(--qio-text)]">{item.question}</div>

      {item.options.length > 0 && (
        <div className="space-y-1.5">
          {item.options.map((opt) => {
            const active = selected.includes(opt.id);
            return (
              <button
                key={opt.id}
                type="button"
                disabled={disabled}
                onClick={() => toggleOption(opt.id)}
                className={`w-full text-left rounded-xl border px-3 py-2 text-xs transition-colors cursor-pointer disabled:cursor-default ${
                  active
                    ? "border-[var(--qio-accent)] bg-[var(--qio-selection)] text-[var(--qio-text)]"
                    : "border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-text)] hover:bg-[var(--qio-hover)]"
                }`}
              >
                <div className="font-medium">{opt.label}</div>
                {opt.description && (
                  <div className="text-[var(--qio-secondary)] mt-0.5">{opt.description}</div>
                )}
              </button>
            );
          })}
        </div>
      )}
    </TimelineActionCard>
  );
}
