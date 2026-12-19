import type {
  RemoteDiffFile,
  RemoteThreadSnapshot,
  RemoteThreadSummary,
  RemoteTimelineItem,
  RemoteWorkLogEntry,
} from "@qioqio/protocol";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export interface ThreadState {
  activeThreadId: string | null;
  snapshots: Record<string, RemoteThreadSnapshot>;
  loadingThreadId: string | null;
}

export const INITIAL_THREAD_STATE: ThreadState = {
  activeThreadId: null,
  snapshots: {},
  loadingThreadId: null,
};

function shallowEqualValue(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (typeof a !== "object") return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!shallowEqualValue(a[i], b[i])) return false;
    }
    return true;
  }
  const objA = a as Record<string, unknown>;
  const objB = b as Record<string, unknown>;
  const keysA = Object.keys(objA);
  const keysB = Object.keys(objB);
  if (keysA.length !== keysB.length) return false;
  for (const key of keysA) {
    if (!Object.prototype.hasOwnProperty.call(objB, key)) return false;
    if (!shallowEqualValue(objA[key], objB[key])) return false;
  }
  return true;
}

function reconcileWorkLog(
  prevLog: RemoteWorkLogEntry[] | undefined,
  nextLog: RemoteWorkLogEntry[] | undefined
): RemoteWorkLogEntry[] | undefined {
  if (!nextLog) return undefined;
  if (!prevLog || prevLog.length === 0) return nextLog;
  const prevMap = new Map(prevLog.map((entry) => [entry.id, entry]));
  let allSame = prevLog.length === nextLog.length;
  const merged = nextLog.map((nextEntry, idx) => {
    const prevEntry = prevMap.get(nextEntry.id);
    if (prevEntry && shallowEqualValue(prevEntry, nextEntry)) {
      if (prevLog[idx] !== prevEntry) allSame = false;
      return prevEntry;
    }
    allSame = false;
    return nextEntry;
  });
  return allSame ? prevLog : merged;
}

function reconcileTimeline(
  prevItems: RemoteTimelineItem[],
  nextItems: RemoteTimelineItem[]
): RemoteTimelineItem[] {
  if (prevItems.length === 0) return nextItems;
  const prevById = new Map(prevItems.map((item) => [item.id, item]));
  let allSame = prevItems.length === nextItems.length;

  const merged = nextItems.map((nextItem, idx) => {
    const prevItem = prevById.get(nextItem.id);
    if (!prevItem || prevItem.kind !== nextItem.kind) {
      allSame = false;
      return nextItem;
    }
    if (shallowEqualValue(prevItem, nextItem)) {
      if (prevItems[idx] !== prevItem) allSame = false;
      return prevItem;
    }
    allSame = false;
    if (prevItem.kind === "assistant_turn" && nextItem.kind === "assistant_turn") {
      const workLog = reconcileWorkLog(prevItem.work_log, nextItem.work_log);
      if (workLog !== nextItem.work_log) {
        return { ...nextItem, work_log: workLog };
      }
    }
    return nextItem;
  });

  return allSame ? prevItems : merged;
}

function reconcileDiffs(
  prevDiffs: RemoteDiffFile[],
  nextDiffs: RemoteDiffFile[]
): RemoteDiffFile[] {
  if (prevDiffs.length === 0) return nextDiffs;
  const prevById = new Map(prevDiffs.map((d) => [d.id, d]));
  let allSame = prevDiffs.length === nextDiffs.length;

  const merged = nextDiffs.map((nextFile, idx) => {
    const prevFile = prevById.get(nextFile.id);
    if (prevFile && shallowEqualValue(prevFile, nextFile)) {
      if (prevDiffs[idx] !== prevFile) allSame = false;
      return prevFile;
    }
    allSame = false;
    return nextFile;
  });

  return allSame ? prevDiffs : merged;
}

export function reconcileSnapshot(
  prev: RemoteThreadSnapshot | undefined,
  next: RemoteThreadSnapshot
): RemoteThreadSnapshot {
  if (!prev) return next;
  if (
    next.thread.revision > 0 &&
    prev.thread.revision > 0 &&
    next.thread.revision < prev.thread.revision
  ) {
    return prev;
  }
  const thread: RemoteThreadSummary = shallowEqualValue(prev.thread, next.thread)
    ? prev.thread
    : next.thread;
  const timeline = reconcileTimeline(prev.timeline, next.timeline);
  const diffs = reconcileDiffs(prev.diffs, next.diffs);

  if (thread === prev.thread && timeline === prev.timeline && diffs === prev.diffs) {
    return prev;
  }
  return { thread, timeline, diffs };
}

export interface ThreadStore extends ExternalStore<ThreadState> {
  reset(): void;
  setActiveThread(threadId: string | null): void;
  setLoadingThread(threadId: string | null): void;
  applySnapshot(snapshot: RemoteThreadSnapshot): void;
  applyAckForSubscription(threadId: string): void;
  getLastRevision(threadId: string): number;
  getSnapshot(threadId: string): RemoteThreadSnapshot | null;
}

export function createThreadStore(): ThreadStore {
  const store = createExternalStore<ThreadState>(INITIAL_THREAD_STATE);

  return {
    ...store,
    reset(): void {
      store.setState(INITIAL_THREAD_STATE);
    },
    setActiveThread(activeThreadId): void {
      store.setState((prev) => ({
        ...prev,
        activeThreadId,
        loadingThreadId:
          activeThreadId && !prev.snapshots[activeThreadId] ? activeThreadId : null,
      }));
    },
    setLoadingThread(loadingThreadId): void {
      store.setState((prev) => ({ ...prev, loadingThreadId }));
    },
    applySnapshot(snapshot): void {
      const tid = snapshot.thread.id;
      store.setState((prev) => {
        const existing = prev.snapshots[tid];
        const merged = reconcileSnapshot(existing, snapshot);
        if (merged === existing && prev.loadingThreadId !== tid) {
          return prev;
        }
        return {
          ...prev,
          loadingThreadId: prev.loadingThreadId === tid ? null : prev.loadingThreadId,
          snapshots:
            merged === existing ? prev.snapshots : { ...prev.snapshots, [tid]: merged },
        };
      });
    },
    applyAckForSubscription(threadId): void {
      store.setState((prev) =>
        prev.loadingThreadId === threadId ? { ...prev, loadingThreadId: null } : prev
      );
    },
    getLastRevision(threadId): number {
      return store.getState().snapshots[threadId]?.thread.revision ?? 0;
    },
    getSnapshot(threadId): RemoteThreadSnapshot | null {
      return store.getState().snapshots[threadId] ?? null;
    },
  };
}
