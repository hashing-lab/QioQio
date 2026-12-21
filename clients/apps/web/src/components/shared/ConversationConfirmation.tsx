import { useId, useLayoutEffect, useRef } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

interface ConversationConfirmationProps {
  headline: string;
  subject?: string;
  description: string;
  confirmLabel: string;
  danger?: boolean;
  opener: HTMLButtonElement | null;
  onClose: () => void;
  onConfirm: () => void;
}

export function ConversationConfirmation({
  headline, subject, description, confirmLabel, danger = false, opener, onClose, onConfirm,
}: ConversationConfirmationProps) {
  const { t } = useUiPrefs();
  const titleId = useId();
  const descriptionId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const restoreOpener = useRef(false);
  const confirmed = useRef(false);

  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    dialog.showModal();
    cancelRef.current?.focus({ preventScroll: true });
    return () => {
      dialog.close();
      if (restoreOpener.current && opener?.isConnected) opener.focus({ preventScroll: true });
    };
  }, [opener]);

  function cancel() {
    restoreOpener.current = true;
    onClose();
  }

  return (
    <dialog
      ref={dialogRef}
      role="alertdialog"
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      onCancel={(event) => {
        event.preventDefault();
        cancel();
      }}
      onKeyDown={(event) => {
        if (event.key === "Tab") event.stopPropagation();
        if (event.key === "Escape" && !event.nativeEvent.isComposing && event.keyCode !== 229) {
          event.preventDefault();
          event.stopPropagation();
          cancel();
        }
      }}
      className="m-auto w-[calc(100%_-_2rem)] max-w-sm max-h-[calc(100dvh_-_2rem)] overflow-hidden open:flex flex-col rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] p-4 text-[var(--qio-text)] shadow-[var(--qio-shadow-elevated)] backdrop:bg-black/45"
    >
      <div className="min-h-0 overflow-y-auto overscroll-y-contain qio-scrollbar">
        <h2 id={titleId} className="text-[var(--qio-font-sm)] font-semibold">
          {headline}
        </h2>
        {subject && (
          <p className="mt-2 break-words text-[var(--qio-font-sm)] font-medium">{subject}</p>
        )}
        <p id={descriptionId} className="mt-2 text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
          {description}
        </p>
      </div>
      <div className="mt-4 flex shrink-0 flex-wrap justify-end gap-2">
        <button
          ref={cancelRef}
          type="button"
          onClick={cancel}
          className="min-h-8 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] px-3 text-[var(--qio-font-xs)] hover:bg-[var(--qio-hover)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
        >
          {t("Cancel", "取消")}
        </button>
        <button
          type="button"
          onClick={() => {
            if (confirmed.current) return;
            confirmed.current = true;
            onConfirm();
          }}
          className={`min-h-8 rounded-[var(--qio-radius-md)] px-3 text-[var(--qio-font-xs)] font-medium focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer ${danger
            ? "bg-[var(--qio-danger-soft)] text-[var(--qio-danger)] hover:brightness-95"
            : "bg-[var(--qio-accent)] text-[var(--qio-on-accent)] hover:opacity-90"}`}
        >
          {confirmLabel}
        </button>
      </div>
    </dialog>
  );
}
