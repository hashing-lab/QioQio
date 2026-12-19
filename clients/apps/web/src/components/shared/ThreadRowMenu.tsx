import type { RemoteThreadSummary } from "@qioqio/protocol";
import { Archive, ArchiveRestore, Copy, MoreHorizontal, Pencil, Pin, PinOff, Trash2 } from "lucide-react";
import { useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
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
  const [confirmDelete, setConfirmDelete] = useState(false);

  return (
    <FloatingPopover
      placement="bottom"
      align="end"
      widthClass="w-[188px]"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            setConfirmDelete(false);
            toggle();
          }}
          aria-label={t("Thread actions", "会话操作")}
          aria-expanded={open}
          className={`w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-text)] hover:bg-[var(--qio-action-hover)] cursor-pointer transition-opacity ${
            open ? "opacity-100 bg-[var(--qio-action-hover)]" : "opacity-0 group-hover/row:opacity-100 focus:opacity-100"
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
                  onToggleArchive();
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
              {!confirmDelete ? (
                <BubbleMenuRow
                  label={t("Delete", "删除会话")}
                  leading={<Trash2 className="w-3.5 h-3.5" />}
                  danger
                  onClick={() => setConfirmDelete(true)}
                />
              ) : (
                <BubbleMenuRow
                  label={t("Confirm Delete", "确认彻底删除")}
                  leading={<Trash2 className="w-3.5 h-3.5" />}
                  danger
                  onClick={() => {
                    onDelete();
                    close();
                  }}
                />
              )}
            </>
          )}
        </>
      )}
    </FloatingPopover>
  );
}
