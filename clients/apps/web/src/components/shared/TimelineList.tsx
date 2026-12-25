import { messageHighlightRanges } from "./messageHighlightRanges";
import { markdownBodyText } from "../../dom-widgets/MarkdownRenderer";
import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteTimelineItem,
} from "@qioqio/protocol";
import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown, Search } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { PendingQuestionCard, type PendingQuestion } from "./PendingQuestionCard";
import { TimelineItemView } from "./TimelineItemView";

import { parseMessageTimestamp } from "./messageTime";

const SESSION_GAP_MS = 15 * 60 * 1000;

const pad = (value: number) => String(value).padStart(2, "0");
const day = (value: Date) =>
  `${String(value.getFullYear()).padStart(4, "0")}-${pad(value.getMonth() + 1)}-${pad(value.getDate())}`;
const clock = (value: Date) => `${pad(value.getHours())}:${pad(value.getMinutes())}`;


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

  const [finding, setFinding] = useState(false);
  const [query, setQuery] = useState("");
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [ordinal, setOrdinal] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const origin = useRef<HTMLElement | null>(null);
  const restore = useRef(false);
  const searchable = history.some(item => item.kind === "user_message" || (item.kind === "assistant_turn" && item.markdown));
  const matches = useMemo(() => {
    const needle = caseSensitive ? query.trim() : query.trim().toLowerCase();
    if (!finding || !needle) return [];
    return history.flatMap((item, index) => {
      const text = item.kind === "user_message" ? item.text
        : item.kind === "assistant_turn" && item.markdown ? markdownBodyText(item.markdown) : "";
      return (caseSensitive ? text : text.toLowerCase()).includes(needle) ? [index] : [];
    });
  }, [finding, history, query, caseSensitive]);
  const listMounted = items.length !== 0;
  const current = Math.min(ordinal, matches.length - 1);
  const index = matches[current];
  useEffect(() => {
    if (finding && index !== undefined) virtualizer.scrollToIndex(index, { align: "center" });
  }, [finding, index, virtualizer]);
  useLayoutEffect(() => {
    if (!finding && restore.current) {
      restore.current = false;
      (origin.current?.isConnected ? origin.current : trigger.current ?? scrollRef.current)?.focus({ preventScroll: true });
    }
  }, [finding]);
  useEffect(() => {
    const root = scrollRef.current;
    if (!finding || !query.trim() || !root || !globalThis.CSS?.highlights || typeof Highlight === "undefined") return;
    const registry = CSS.highlights;
    const name = "qio-thread-search";
    let layer = registry.get(name) ?? new Highlight();
    const matchingRows = new Set(matches);
    const owned: Range[] = [];
    function refresh() {
      for (const r of owned) layer.delete(r);
      owned.length = 0;
      layer = registry.get(name) ?? layer;
      for (const el of root!.querySelectorAll("[data-search-body], .qio-search-prose > :is(p,h1,h2,h3,h4,h5,h6,blockquote,ul,ol), .qio-search-prose [role=region] tr > td:last-child")) {
        const row = el.closest("[data-index]");
        if (!row || !matchingRows.has(Number(row.getAttribute("data-index")))) continue;
        for (const r of messageHighlightRanges(el, query, caseSensitive)) { owned.push(r); layer.add(r); }
      }
      registry.set(name, layer);
    }
    refresh();
    const observer = new MutationObserver(refresh);
    observer.observe(root, {subtree:true, childList:true, characterData:true});
    return () => {
      observer.disconnect();
      for (const r of owned) layer.delete(r);
      if (!layer.size && registry.get(name) === layer) registry.delete(name);
    };
  }, [finding, query, matches, listMounted, caseSensitive]);

  function step(delta: number) {
    if (matches.length) setOrdinal((current + delta + matches.length) % matches.length);
  }
  function closeFind() {
    restore.current = true;
    setFinding(false);
    setQuery("");
    setOrdinal(0);
  }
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
    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col" onKeyDown={e=>{
        if (!searchable || e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
        if((e.ctrlKey||e.metaKey)&&!e.altKey&&!e.shiftKey&&e.key.toLowerCase()==="f"){
          e.preventDefault();if(!finding)origin.current=document.activeElement as HTMLElement;
          setFinding(true);input.current?.focus();input.current?.select();
        }
      }}>
      {searchable && !finding && <button type="button" ref={trigger} aria-label={t("Find messages","查找消息")} title={t("Find messages","查找消息")} className="absolute right-1 top-1 z-10 inline-flex h-8 w-8 items-center justify-center rounded-md bg-[var(--qio-raised)] text-[length:var(--qio-font-xs)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)]" onClick={()=>{origin.current=null;setFinding(true);}}><Search aria-hidden="true" size={16} /></button>}
      {finding && <div role="search" className="relative z-10 ml-auto flex h-[38px] w-[376px] max-w-full shrink-0 items-center gap-1 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-2 text-[length:var(--qio-font-sm)] text-[var(--qio-text)] shadow-sm" onKeyDown={e=>{
        if(e.nativeEvent.isComposing||e.nativeEvent.keyCode===229)return;
        if(e.key==="Escape"){e.preventDefault();e.stopPropagation();closeFind();}
        if(e.target===input.current&&e.key==="Enter"){e.preventDefault();step(e.shiftKey?-1:1);}
      }}>
        <input ref={input} autoFocus type="search" className="min-w-0 flex-1 rounded px-1 focus-visible:outline-[var(--qio-focus)]" value={query} placeholder={t("Find in loaded messages","查找已加载的消息")} aria-label={t("Find in loaded messages","查找已加载的消息")} onChange={e=>{setQuery(e.target.value);setOrdinal(0);}}/>
        <span role="status" className="shrink-0 tabular-nums text-[length:var(--qio-font-micro)] text-[var(--qio-secondary)]">{current+1}/{matches.length} {t("messages","条消息")}</span>
        <button type="button" aria-pressed={caseSensitive} title={t("Match case", "区分大小写")} aria-label={t("Match case", "区分大小写")}
          className="h-8 w-8 shrink-0 rounded-md text-[length:var(--qio-font-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] aria-pressed:bg-[var(--qio-action-hover)] aria-pressed:text-[var(--qio-accent)] focus-visible:outline-[var(--qio-focus)]"
          onClick={() => { setCaseSensitive(value => !value); setOrdinal(0); }}>Aa</button>
        <button className="h-8 w-8 shrink-0 rounded-md hover:bg-[var(--qio-action-hover)] focus-visible:outline-[var(--qio-focus)] disabled:opacity-50" type="button" disabled={!matches.length} aria-label={t("Previous message","上一条消息")} onClick={()=>step(-1)}>↑</button>
        <button className="h-8 w-8 shrink-0 rounded-md hover:bg-[var(--qio-action-hover)] focus-visible:outline-[var(--qio-focus)] disabled:opacity-50" type="button" disabled={!matches.length} aria-label={t("Next message","下一条消息")} onClick={()=>step(1)}>↓</button>
        <button className="h-8 w-8 shrink-0 rounded-md hover:bg-[var(--qio-action-hover)] focus-visible:outline-[var(--qio-focus)] disabled:opacity-50" type="button" aria-label={t("Close search","关闭搜索")} onClick={closeFind}>×</button>
      </div>}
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
                  className={`absolute top-0 left-0 w-full pb-5 ${finding && vRow.index===index ? "outline outline-[var(--qio-focus)]" : ""}`}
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
