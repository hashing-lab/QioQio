import type {
  RemoteBlackboardEntry,
  RemoteMilestoneItem,
  RemoteSessionEventNode,
  RemoteTaskItem,
  RemoteThreadFileContent,
  RemoteThreadFileEntry,
  RemoteThreadGitStatus,
} from "@qioqio/protocol";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export interface ThreadDockData {
  currentDir: string;
  files: RemoteThreadFileEntry[];
  openFile: RemoteThreadFileContent | null;
  gitStatus: RemoteThreadGitStatus | null;
  blackboard: RemoteBlackboardEntry[];
  tasks: RemoteTaskItem[];
  milestones: RemoteMilestoneItem[];
  sessionEvents: RemoteSessionEventNode[];
}

export const EMPTY_DOCK_DATA: ThreadDockData = {
  currentDir: "",
  files: [],
  openFile: null,
  gitStatus: null,
  blackboard: [],
  tasks: [],
  milestones: [],
  sessionEvents: [],
};

export interface DockState {
  byThread: Record<string, ThreadDockData>;
}

export interface DockStore extends ExternalStore<DockState> {
  reset(): void;
  getForThread(threadId: string): ThreadDockData;
  setFiles(threadId: string, currentDir: string, files: RemoteThreadFileEntry[]): void;
  setOpenFile(threadId: string, file: RemoteThreadFileContent | null): void;
  setGitStatus(threadId: string, status: RemoteThreadGitStatus): void;
  setBlackboard(threadId: string, entries: RemoteBlackboardEntry[]): void;
  setTasks(threadId: string, tasks: RemoteTaskItem[], milestones: RemoteMilestoneItem[]): void;
  setSessionEvents(threadId: string, events: RemoteSessionEventNode[]): void;
}

export function createDockStore(): DockStore {
  const store = createExternalStore<DockState>({ byThread: {} });

  const patch = (threadId: string, fn: (cur: ThreadDockData) => ThreadDockData) => {
    store.setState((prev) => {
      const cur = prev.byThread[threadId] ?? EMPTY_DOCK_DATA;
      return {
        byThread: {
          ...prev.byThread,
          [threadId]: fn(cur),
        },
      };
    });
  };

  return {
    ...store,
    reset(): void {
      store.setState({ byThread: {} });
    },
    getForThread(threadId): ThreadDockData {
      return store.getState().byThread[threadId] ?? EMPTY_DOCK_DATA;
    },
    setFiles(threadId, currentDir, files): void {
      patch(threadId, (cur) => ({ ...cur, currentDir, files }));
    },
    setOpenFile(threadId, openFile): void {
      patch(threadId, (cur) => ({ ...cur, openFile }));
    },
    setGitStatus(threadId, gitStatus): void {
      patch(threadId, (cur) => ({ ...cur, gitStatus }));
    },
    setBlackboard(threadId, blackboard): void {
      patch(threadId, (cur) => ({ ...cur, blackboard }));
    },
    setTasks(threadId, tasks, milestones): void {
      patch(threadId, (cur) => ({ ...cur, tasks, milestones }));
    },
    setSessionEvents(threadId, sessionEvents): void {
      patch(threadId, (cur) => ({ ...cur, sessionEvents }));
    },
  };
}
