import type { UseActiveThreadResult, UseComposerResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  Archive,
  ArrowUp,
  AtSign,
  Compass,
  Cpu,
  Gauge,
  RotateCcw,
  Shield,
  Sparkles,
  Square,
  Terminal,
} from "lucide-react";
import { useRef } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { ContextChipsRow, PastePillsRow } from "../shared/ComposerPillsAndPopovers";
import { QueueTray } from "../shared/QueueTray";

export type MobileQuickDrawerKind =
  | "mention"
  | "slash"
  | "scenario"
  | "mode"
  | "model"
  | "effort"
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
  const { t } = useUiPrefs();
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const canInteract = role === "operator" || role === "admin";
  const hasContent =
    composer.text.trim().length > 0 || composer.pills.length > 0 || composer.chips.length > 0;
  const summary = activeThread.snapshot?.thread;
  const queuedMessages = activeThread.snapshot?.queued_messages ?? [];
  const nextSuggestion = activeThread.snapshot?.next_suggestion ?? null;

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    // A detached paste pill cannot preserve a selection inside existing text.
    if (e.currentTarget.value.length > 0) return;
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

  const chipClass =
    "shrink-0 min-h-[34px] px-2.5 rounded-full border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] text-[length:var(--qio-font-xs)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1.5 disabled:opacity-45 cursor-pointer transition-colors";

  return (
    <div className="shrink-0 bg-[var(--qio-canvas)] px-3 pt-1.5 pb-[calc(10px+env(safe-area-inset-bottom))] space-y-2">
      {nextSuggestion && canInteract && !summary?.is_streaming && (
        <button
          type="button"
          onClick={() => composer.setText(nextSuggestion)}
          className="w-full rounded-xl border border-[var(--qio-line)] bg-[var(--qio-surface)] px-3 py-1.5 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] inline-flex items-center gap-1.5 text-left cursor-pointer"
        >
          <Sparkles className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
          <span className="truncate">{nextSuggestion}</span>
        </button>
      )}

      <QueueTray
        messages={queuedMessages}
        canInteract={canInteract}
        onAction={(action, msgId) => void activeThread.manageQueue(action, msgId)}
      />

      <div className="flex items-center gap-1.5 overflow-x-auto qio-scrollbar pb-0.5">
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("mention")}
          className={chipClass}
        >
          <AtSign className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>{t("File / Skill", "文件 / 技能")}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("slash")}
          className={chipClass}
        >
          <Terminal className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>{t("/ Cmd", "/ 命令")}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("scenario")}
          className={chipClass}
        >
          <Compass className="w-3.5 h-3.5" />
          <span className="max-w-[124px] truncate" title={summary?.scenario ?? "minimal"}>{summary?.scenario ?? "minimal"}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("mode")}
          className={chipClass}
        >
          <Shield className="w-3.5 h-3.5" />
          <span className="font-mono">{summary?.work_mode ?? "act"}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("model")}
          className={chipClass}
        >
          <Cpu className="w-3.5 h-3.5" />
          <span>{t("Model", "模型")}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("effort")}
          className={chipClass}
        >
          <Gauge className="w-3.5 h-3.5" />
          <span className="font-mono">{summary?.reasoning_effort ?? "high"}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract || summary?.compaction_supported === false}
          onClick={() => void activeThread.compactThread()}
          className={chipClass}
        >
          <Archive className="w-3.5 h-3.5" />
          <span>{t("Compact", "压缩")}</span>
        </button>
        <button
          type="button"
          disabled={!canInteract}
          onClick={() => onOpenQuickDrawer("rewind")}
          className={chipClass}
        >
          <RotateCcw className="w-3.5 h-3.5" />
          <span>{t("Rewind", "回退")}</span>
        </button>
      </div>

      {(composer.pills.length > 0 || composer.chips.length > 0) && (
        <div data-composer-references className="flex max-h-[min(8rem,28dvh)] min-w-0 flex-col gap-1.5 overflow-y-auto overscroll-y-contain qio-scrollbar [&>*]:shrink-0">
          <PastePillsRow pills={composer.pills} onRemovePill={(id, restoreFocus) => {
                composer.removePill(id);
                if (restoreFocus) textareaRef.current?.focus({ preventScroll: true });
              }} />
          <ContextChipsRow
            chips={composer.chips}
            insideScrollRegion
            onRemoveChip={(chipId, restoreFocus) => {
              composer.removeChip(chipId);
              if (restoreFocus) textareaRef.current?.focus({ preventScroll: true });
            }}
          />
        </div>
      )}

      <div className="rounded-[16px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] p-2 flex items-end gap-2 focus-within:border-[var(--qio-focus)] transition-colors">
        <textarea
          ref={textareaRef}
          rows={2}
          disabled={!canInteract}
          value={composer.text}
          onChange={(e) => composer.setText(e.target.value, e.target.selectionStart ?? undefined)}
          onPaste={handlePaste}
          placeholder={
            canInteract
              ? t(
                  "Message QioQio… (Enter inserts newline)",
                  "给 QioQio 发消息…（回车换行，点右侧按钮发送）"
                )
              : t("Viewer role is read-only", "只读查看者角色")
          }
          className="flex-1 min-h-[44px] max-h-36 resize-none bg-transparent px-1.5 py-1.5 text-[var(--qio-font-body)] text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none qio-scrollbar"
        />

        {summary?.is_streaming && canInteract && (
          <button
            type="button"
            onClick={() => void activeThread.cancelTurn()}
            aria-label={t("Stop turn", "停止生成")}
            className="min-h-[44px] min-w-[44px] rounded-full bg-[var(--qio-danger)] text-white inline-flex items-center justify-center cursor-pointer shrink-0"
          >
            <Square className="w-4 h-4 fill-current" />
          </button>
        )}

        <button
          type="button"
          disabled={!canInteract || !hasContent}
          onClick={() => void composer.submit()}
          aria-label={t("Send message", "发送消息")}
          className="min-h-[44px] min-w-[44px] rounded-full bg-[var(--qio-accent)] text-[var(--qio-on-accent)] inline-flex items-center justify-center disabled:opacity-45 cursor-pointer shrink-0 transition-opacity"
        >
          <ArrowUp className="w-5 h-5 stroke-[2.25]" />
        </button>
      </div>
    </div>
  );
}
