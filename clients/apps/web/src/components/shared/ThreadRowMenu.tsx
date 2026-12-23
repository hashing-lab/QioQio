import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Archive, ArchiveRestore, Copy, MoreHorizontal, Pencil, Pin, PinOff, Trash2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { ConversationConfirmation } from "./ConversationConfirmation";
import { BubbleDivider, BubbleMenuRow, FloatingPopover } from "../ui/FloatingMenu";

export interface ThreadRowMenuProps {
  thread: RemoteThreadSummary;
  canInteract: boolean;
  onStartRename: () => void;
  onTogglePin: () => void;
  onToggleArchive: () => void;
  onDelete: () => void;
}

export function ThreadRowMenu({
  thread,
  canInteract,
  onStartRename,
  onTogglePin,
  onToggleArchive,
  onDelete,
}: ThreadRowMenuProps) {
  const { t } = useUiPrefs();
  const [pending, setPending] = useState<{ action: "archive" | "delete"; threadId: string } | null>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const confirmation = canInteract && pending?.threadId === thread.id &&
    (pending.action === "delete" || !thread.archived) ? pending.action : null;

  useEffect(() => {
    setPending((current) =>
      current && canInteract && current.threadId === thread.id &&
      (current.action === "delete" || !thread.archived) ? current : null,
    );
  }, [canInteract, thread.archived, thread.id]);

  const menu = (
    <FloatingPopover
      placement="bottom"
      fitVertical
      onEscapeInside={() => triggerRef.current?.focus({ preventScroll: true })}
      align="end"
      widthClass="w-[188px] [@media(pointer:coarse)]:[&_[role=menuitem]]:min-h-11"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          ref={triggerRef}
          onClick={(e) => {
            e.stopPropagation();
            toggle();
          }}
          aria-label={t("Thread actions", "会话操作")}
          aria-expanded={open}
          className={`w-6 h-6 [@media(pointer:coarse)]:size-11 [@media(pointer:coarse)]:text-[var(--qio-secondary)] active:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)] cursor-pointer transition-opacity ${
            open ? "opacity-100 bg-[var(--qio-action-hover)]" : "[@media(hover:hover)_and_(pointer:fine)]:opacity-0 group-hover/row:opacity-100! focus:opacity-100!"
          }`}
        >
          <MoreHorizontal className="w-3.5 h-3.5" />
        </button>
      )}
    >
      {({ close }) => (
        <>
          {canInteract && (
            <>
              <BubbleMenuRow
                label={thread.pinned ? t("Unpin", "取消置顶") : t("Pin to top", "置顶会话")}
                leading={
                  thread.pinned ? (
                    <PinOff className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
                  ) : (
                    <Pin className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
                  )
                }
                onClick={() => {
                  onTogglePin();
                  close();
                }}
              />
              <BubbleMenuRow
                label={t("Rename", "重命名")}
                leading={<Pencil className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                onClick={() => {
                  onStartRename();
                  close();
                }}
              />
              <BubbleMenuRow
                label={thread.archived ? t("Restore", "取消归档") : t("Archive", "归档会话")}
                leading={
                  thread.archived ? (
                    <ArchiveRestore className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
                  ) : (
                    <Archive className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />
                  )
                }
                onClick={() => {
                  if (thread.archived) onToggleArchive();
                  else setPending({ action: "archive", threadId: thread.id });
                  close();
                }}
              />
            </>
          )}
          <BubbleMenuRow
            label={t("Copy Thread ID", "复制会话 ID")}
            leading={<Copy className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
            onClick={() => {
              void navigator.clipboard?.writeText(thread.id);
              close();
            }}
          />
          {canInteract && (
            <>
              <BubbleDivider />
              <BubbleMenuRow
                label={t("Delete", "删除会话")}
                leading={<Trash2 className="w-3.5 h-3.5" />}
                danger
                onClick={() => {
                  setPending({ action: "delete", threadId: thread.id });
                  close();
                }}
              />
            </>
          )}
        </>
      )}
    </FloatingPopover>
  );

  return (
    <>
      {menu}
      {confirmation && (
        <ConversationConfirmation
          headline={confirmation === "delete" ? t("Delete conversation?", "删除会话？") : t("Archive conversation?", "归档会话？")}
          subject={thread.title || t("Untitled thread", "未命名对话")}
          description={confirmation === "delete"
            ? t("This conversation will be deleted permanently. This cannot be undone.", "此会话将被永久删除，无法撤销。")
            : t("This conversation will move to Archived. You can restore it later.", "此会话将移到「已归档」，之后可恢复。")}
          confirmLabel={confirmation === "delete" ? t("Delete permanently", "永久删除") : t("Archive", "归档")}
          danger={confirmation === "delete"}
          opener={triggerRef.current}
          onClose={() => setPending(null)}
          onConfirm={() => {
            setPending(null);
            if (confirmation === "delete") onDelete();
            else onToggleArchive();
          }}
        />
      )}
    </>
  );
}
