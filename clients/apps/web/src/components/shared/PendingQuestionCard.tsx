import type { DeviceRole, RemoteTimelineItem } from "@qioqio/protocol";
import { ChevronDown, HelpCircle } from "lucide-react";
import { useId, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { TimelineActionCard } from "./TimelineActionCard";

export type PendingQuestion = Extract<RemoteTimelineItem, { kind: "ask_user_card" }>;

interface Props {
  item: PendingQuestion;
  role: DeviceRole | null;
  queuedCount: number;
  onAnswer: (cardId: string, selectedIds: string[], customNote: string) => void | Promise<boolean>;
}

export function PendingQuestionCard({ item, role, queuedCount, onAnswer }: Props) {
  const { t } = useUiPrefs();
  const bodyId = useId();
  const [expanded, setExpanded] = useState(true);
  const [selected, setSelected] = useState(item.selected_ids);
  const [note, setNote] = useState(item.custom_note);
  const [status, setStatus] = useState<"idle" | "sending" | "sent" | "failed">("idle");
  const locked = useRef(false);
  const canAnswer = role === "operator" || role === "admin";
  const disabled = !canAnswer || status === "sending" || status === "sent";

  async function submit() {
    if (!canAnswer || locked.current || (!selected.length && !note.trim())) return;
    locked.current = true;
    setStatus("sending");
    try {
      if ((await onAnswer(item.id, selected, note)) === false) throw new Error("Answer not sent");
      // Transport accepted the answer. The queue advances only after a submitted snapshot.
      setStatus("sent");
    } catch {
      locked.current = false;
      setStatus("failed");
    }
  }

  return (
    <TimelineActionCard
      header={<button type="button" aria-expanded={expanded} aria-controls={bodyId}
        onClick={() => setExpanded((value) => !value)}
        className="flex w-full min-w-0 items-center gap-2 rounded-lg px-2 py-1 text-left text-sm font-medium text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)]"
      >
        <HelpCircle aria-hidden="true" className="size-4 shrink-0 text-[var(--qio-accent)]" />
        <span className={expanded ? "min-w-0 flex-1 wrap-anywhere" : "min-w-0 flex-1 truncate"}>{item.question}</span>
        {queuedCount > 1 && <span className="shrink-0 text-xs text-[var(--qio-muted)]">{t(`+${queuedCount - 1} queued`, `另有 ${queuedCount - 1} 题`)}</span>}
        <ChevronDown aria-hidden="true" className={expanded ? "size-4 shrink-0" : "size-4 shrink-0 -rotate-90"} />
      </button>}
    >
      <div id={bodyId} hidden={!expanded} className="space-y-2">
        {item.options.map((opt, index) => {
          const active = selected.includes(opt.id);
          return (
            <button key={opt.id} type="button" disabled={disabled} aria-pressed={active}
              onClick={() => setSelected((prev) => !item.multi_select ? [opt.id] : prev.includes(opt.id) ? prev.filter((id) => id !== opt.id) : [...prev, opt.id])}
              className={`flex w-full min-w-0 items-start gap-2 rounded-lg px-2 py-1.5 text-left text-xs text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] ${active ? "bg-[var(--qio-selection)]" : "hover:bg-[var(--qio-hover)]"}`}
            >
              <span aria-hidden="true" className="w-4 shrink-0 text-[var(--qio-muted)]">{index + 1}</span>
              <span className="min-w-0 wrap-anywhere">
                <span className="block font-medium">{opt.label}</span>
                {opt.description && <span className="block text-[var(--qio-secondary)]">{opt.description}</span>}
              </span>
            </button>
          );
        })}
        {canAnswer && (
          <div className="flex flex-wrap items-end gap-2">
            <textarea rows={2} value={note} disabled={disabled} onChange={(event) => setNote(event.target.value)}
              aria-label={t("Optional note", "补充内容")} placeholder={t("Add a note (optional)…", "补充内容（可选）…")}
              className="min-w-28 flex-1 resize-y rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-1.5 text-xs text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)]"
            />
            <button type="button" disabled={disabled || (!selected.length && !note.trim())}
              onClick={() => void submit()}
              className="min-h-9 rounded-lg bg-[var(--qio-accent)] px-3 py-1.5 text-xs font-medium text-[var(--qio-on-accent)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] disabled:opacity-50"
            >
              {status === "sending" ? t("Sending…", "正在提交…") : status === "sent" ? t("Sent", "已发出") : t("Submit", "提交")}
            </button>
          </div>
        )}
        {status === "failed" && <div role="alert" className="text-xs text-[var(--qio-danger)]">{t("Could not send. Try again.", "未能提交，请重试。")}</div>}
        {status === "sent" && <div role="status" className="text-xs text-[var(--qio-muted)]">{t("Waiting for the question to update.", "等待问题状态更新。")}</div>}
      </div>
    </TimelineActionCard>
  );
}
