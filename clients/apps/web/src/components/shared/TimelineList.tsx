import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteTimelineItem,
} from "@qioqio/protocol";
import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { PendingQuestionCard, type PendingQuestion } from "./PendingQuestionCard";
import { TimelineItemView } from "./TimelineItemView";

const SESSION_GAP_MS = 15 * 60 * 1000;
const RFC3339 = /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i;

const pad = (value: number) => String(value).padStart(2, "0");
const day = (value: Date) =>
  `${String(value.getFullYear()).padStart(4, "0")}-${pad(value.getMonth() + 1)}-${pad(value.getDate())}`;
const clock = (value: Date) => `${pad(value.getHours())}:${pad(value.getMinutes())}`;

function parseMessageTimestamp(value: string): Date | undefined {
  if (!RFC3339.test(value)) return;
  // Date.parse normalizes impossible calendar days instead of rejecting them.
  // Check the written date before applying its timezone offset.
  const date = value.slice(0, 10);
  const calendarDay = new Date(date + "T00:00:00Z");
  if (!Number.isFinite(calendarDay.getTime()) || calendarDay.toISOString().slice(0, 10) !== date) return;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? new Date(ms) : undefined;
}

function messageBoundaries(items: RemoteTimelineItem[]) {
  const boundaries = new Map<number, Date>();
  let previous: Date | undefined;
  for (const [index, item] of items.entries()) {
    if (item.kind !== "user_message") continue;
    const current = parseMessageTimestamp(item.timestamp);
    if (current && previous && current > previous &&
        (day(current) !== day(previous) || current.getTime() - previous.getTime() >= SESSION_GAP_MS)) {
      boundaries.set(index, current);
    }
    // Historical time-only messages must not be assigned a guessed date.
    previous = current;
  }
  return boundaries;
}

export interface TimelineListProps {
  items: RemoteTimelineItem[];
  isLoading: boolean;
  role: DeviceRole | null;
  isMobile: boolean;
  showToolLogsExpanded?: boolean;
  onResolveApproval: (cardId: string, decision: RemoteApprovalDecision) => void;
  onAnswerQuestion: (cardId: string, selectedIds: string[], customNote: string) => void | Promise<boolean>;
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
  const [scrolledUp, setScrolledUp] = useState(false);
  const { questions, history } = useMemo(() => {
    const questions: PendingQuestion[] = [];
    const history = items.filter((item) => {
      if (item.kind !== "ask_user_card" || item.submitted || item.id.startsWith("local-hitl-")) return true;
      questions.push(item);
      return false;
    });
    return { questions, history };
  }, [items]);
  const boundaries = useMemo(() => messageBoundaries(history), [history]);
  const now = new Date();
  const today = day(now);
  now.setDate(now.getDate() - 1);
  const yesterday = day(now);
  const jumpLabel = t("Jump to latest", "回到底部");

  const virtualizer = useVirtualizer({
    count: history.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => boundaries.has(index) ? 168 : 136,
    overscan: 6,
    getItemKey: (idx) => history[idx]?.id ?? idx,
  });

  useEffect(() => {
    if (history.length > 0 && nearBottomRef.current) {
      virtualizer.scrollToIndex(history.length - 1, { align: "end" });
    }
  }, [history, virtualizer]);

  const hasItems = history.length > 0;
  useEffect(() => {
    const timeline = scrollRef.current;
    if (!hasItems || !timeline) return;
    const observer = new ResizeObserver(() => {
      if (nearBottomRef.current) timeline.scrollTop = timeline.scrollHeight;
    });
    observer.observe(timeline);
    return () => observer.disconnect();
  }, [hasItems]);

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
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="relative flex min-h-0 min-w-0 flex-1">
        <div
          ref={scrollRef}
          tabIndex={hasItems ? 0 : -1}
          role="region"
          aria-label={t("Conversation history", "会话记录")}
          onScroll={({ currentTarget: el }) => {
            const next = el.scrollHeight - el.scrollTop - el.clientHeight < 120;
            nearBottomRef.current = next;
            setScrolledUp(!next);
          }}
          className="min-h-0 min-w-0 flex-1 overflow-y-auto qio-scrollbar px-4 pr-[42px] sm:pl-[42px] pt-4 pb-9 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)]"
        >
          <div
            className="relative w-full max-w-[var(--qio-chat-max-width)] mx-auto"
            style={{ height: `${virtualizer.getTotalSize()}px` }}
          >
            {virtualItems.map((vRow) => {
              const item = history[vRow.index]!;
              const boundary = boundaries.get(vRow.index);
              const date = boundary && day(boundary);
              return (
                <div
                  key={vRow.key}
                  data-index={vRow.index}
                  ref={virtualizer.measureElement}
                  className="absolute top-0 left-0 w-full pb-5"
                  style={{ transform: `translateY(${vRow.start}px)` }}
                >
                  {boundary && (
                    <div className="w-full pb-4 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
                      <time dateTime={boundary.toISOString()}>
                        {date === today ? t("Today", "今天") : date === yesterday ? t("Yesterday", "昨天") : date} {clock(boundary)}
                      </time>
                    </div>
                  )}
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
        <div
          aria-hidden="true"
          className="pointer-events-none absolute inset-x-0 bottom-0 h-9 bg-linear-to-b from-transparent to-[var(--qio-canvas)]"
        />
        {scrolledUp && history.length > 0 && (
          <button
            type="button"
            title={jumpLabel}
            aria-label={jumpLabel}
            className="absolute bottom-2 right-2 z-10 inline-flex size-8 items-center justify-center rounded-full border border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--qio-accent)] sm:bottom-3 sm:right-4 sm:size-6 cursor-pointer"
            onClick={() => {
              virtualizer.scrollToIndex(history.length - 1, { align: "end" });
              scrollRef.current?.focus({ preventScroll: true });
            }}
          >
            <ArrowDown aria-hidden="true" className="size-3.5" />
          </button>
        )}
      </div>
      {questions.length > 0 && (
        <section aria-label={t("Pending questions", "待处理问题")}
          className="mx-auto mb-2 max-h-[min(45dvh,28rem)] w-full max-w-[var(--qio-chat-max-width)] shrink-0 overflow-y-auto overscroll-contain px-4"
        >
          {questions.map((question, index) => (
            <div key={question.id} hidden={index !== 0}>
              <PendingQuestionCard item={question} role={role} queuedCount={questions.length} onAnswer={onAnswerQuestion} />
            </div>
          ))}
        </section>
      )}
    </div>
  );
}
