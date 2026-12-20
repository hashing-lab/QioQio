import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteTimelineItem,
} from "@qioqio/protocol";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useEffect, useRef } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { TimelineItemView } from "./TimelineItemView";

export interface TimelineListProps {
  items: RemoteTimelineItem[];
  isLoading: boolean;
  role: DeviceRole | null;
  isMobile: boolean;
  showToolLogsExpanded?: boolean;
  onResolveApproval: (cardId: string, decision: RemoteApprovalDecision) => void;
  onAnswerQuestion: (cardId: string, selectedIds: string[], customNote: string) => void;
  onResolvePlan: (cardId: string, approve: boolean) => void;
  onRewind?: (messageId: string, revertFiles: boolean) => void;
  onOpenRewindDialog?: (targetMessageId?: string) => void;
  onDismissErrorBanner?: (bannerId: string) => void;
}

export function TimelineList({
  items,
  isLoading,
  role,
  isMobile,
  showToolLogsExpanded = false,
  onResolveApproval,
  onAnswerQuestion,
  onResolvePlan,
  onRewind,
  onOpenRewindDialog,
  onDismissErrorBanner,
}: TimelineListProps) {
  const { t } = useUiPrefs();
  const scrollRef = useRef<HTMLDivElement>(null);
  const nearBottomRef = useRef(true);

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 136,
    overscan: 6,
    getItemKey: (idx) => items[idx]?.id ?? idx,
  });

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const onScroll = () => {
      const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
      nearBottomRef.current = distanceFromBottom < 120;
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);

  useEffect(() => {
    if (items.length > 0 && nearBottomRef.current) {
      virtualizer.scrollToIndex(items.length - 1, { align: "end" });
    }
  }, [items, virtualizer]);

  if (isLoading && items.length === 0) {
    return (
      <div className="flex-1 flex items-center justify-center text-[var(--qio-font-sm)] text-[var(--qio-muted)] p-6">
        {t("Loading thread history…", "正在加载对话记录…")}
      </div>
    );
  }

  if (items.length === 0) {
    return (
      <div className="flex-1 flex items-center justify-center text-[var(--qio-font-sm)] text-[var(--qio-muted)] p-6 text-center">
        {t("Empty thread. Send a prompt below to start.", "空白对话，发送消息开始。")}
      </div>
    );
  }

  const virtualItems = virtualizer.getVirtualItems();

  return (
    <div
      ref={scrollRef}
      className="flex-1 min-h-0 overflow-y-auto qio-scrollbar px-4 sm:px-8 pt-4 pb-6"
    >
      <div
        className="relative w-full max-w-[var(--qio-chat-max-width)] mx-auto"
        style={{ height: `${virtualizer.getTotalSize()}px` }}
      >
        {virtualItems.map((vRow) => {
          const item = items[vRow.index]!;
          return (
            <div
              key={vRow.key}
              data-index={vRow.index}
              ref={virtualizer.measureElement}
              className="absolute top-0 left-0 w-full pb-3"
              style={{ transform: `translateY(${vRow.start}px)` }}
            >
              <TimelineItemView
                item={item}
                role={role}
                isMobile={isMobile}
                showToolLogsExpanded={showToolLogsExpanded}
                onResolveApproval={onResolveApproval}
                onAnswerQuestion={onAnswerQuestion}
                onResolvePlan={onResolvePlan}
                onRewind={onRewind}
                onOpenRewindDialog={onOpenRewindDialog}
                onDismissErrorBanner={onDismissErrorBanner}
              />
            </div>
          );
        })}
      </div>
    </div>
  );
}
