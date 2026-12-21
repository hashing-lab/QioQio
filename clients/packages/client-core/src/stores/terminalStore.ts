import { type ExternalStore, createExternalStore } from "./createStore.js";

const MAX_OUTPUT_CHARS = 160_000;

export type RemoteTerminalStatus = "closed" | "opening" | "open" | "exited";

export interface ThreadTerminalSessionState {
  threadId: string;
  terminalId: string | null;
  cwd: string;
  shell: string;
  status: RemoteTerminalStatus;
  output: string;
  exitCode: number | null;
  exitReason: string | null;
  error: string | null;
  errorCode?: string | null;
}

export interface TerminalState {
  byThread: Record<string, ThreadTerminalSessionState>;
  terminalToThread: Record<string, string>;
}

export const EMPTY_THREAD_TERMINAL: ThreadTerminalSessionState = {
  threadId: "",
  terminalId: null,
  cwd: "",
  shell: "",
  status: "closed",
  output: "",
  exitCode: null,
  exitReason: null,
  error: null,
  errorCode: null,
};

function initialState(): TerminalState {
  return { byThread: {}, terminalToThread: {} };
}

function getOrEmpty(state: TerminalState, threadId: string): ThreadTerminalSessionState {
  return state.byThread[threadId] ?? { ...EMPTY_THREAD_TERMINAL, threadId };
}

export interface TerminalStore extends ExternalStore<TerminalState> {
  markOpening(threadId: string): void;
  setOpened(threadId: string, terminalId: string, cwd: string, shell: string): void;
  appendOutput(terminalId: string, chunk: string): void;
  markExited(terminalId: string, exitCode: number | null, reason: string | null): void;
  markClosed(threadId: string): void;
  setError(threadId: string, message: string, code?: string): void;
  clearOutput(threadId: string): void;
  markAllDisconnected(): void;
  reset(): void;
}

export function createTerminalStore(): TerminalStore {
  const base = createExternalStore<TerminalState>(initialState());
  return {
    ...base,
    markOpening(threadId) {
      base.setState((prev) => {
        const cur = getOrEmpty(prev, threadId);
        return {
          ...prev,
          byThread: {
            ...prev.byThread,
            [threadId]: {
              ...cur,
              status: "opening",
              exitCode: null,
              exitReason: null,
              error: null,
              errorCode: null,
            },
          },
        };
      });
    },
    setOpened(threadId, terminalId, cwd, shell) {
      base.setState((prev) => {
        const cur = getOrEmpty(prev, threadId);
        const nextMap = { ...prev.terminalToThread };
        if (cur.terminalId && cur.terminalId !== terminalId) {
          delete nextMap[cur.terminalId];
        }
        nextMap[terminalId] = threadId;
        return {
          byThread: {
            ...prev.byThread,
            [threadId]: {
              ...cur,
              terminalId,
              cwd,
              shell,
              status: "open",
              exitCode: null,
              exitReason: null,
              error: null,
              errorCode: null,
            },
          },
          terminalToThread: nextMap,
        };
      });
    },
    appendOutput(terminalId, chunk) {
      if (!chunk) return;
      base.setState((prev) => {
        const threadId = prev.terminalToThread[terminalId];
        if (!threadId) return prev;
        const cur = getOrEmpty(prev, threadId);
        let nextOut = cur.output + chunk;
        if (nextOut.length > MAX_OUTPUT_CHARS) {
          nextOut = nextOut.slice(nextOut.length - MAX_OUTPUT_CHARS);
        }
        return {
          ...prev,
          byThread: {
            ...prev.byThread,
            [threadId]: { ...cur, output: nextOut },
          },
        };
      });
    },
    markExited(terminalId, exitCode, reason) {
      base.setState((prev) => {
        const threadId = prev.terminalToThread[terminalId];
        if (!threadId) return prev;
        const cur = getOrEmpty(prev, threadId);
        const nextMap = { ...prev.terminalToThread };
        delete nextMap[terminalId];
        return {
          byThread: {
            ...prev.byThread,
            [threadId]: {
              ...cur,
              terminalId: cur.terminalId === terminalId ? null : cur.terminalId,
              status: "exited",
              exitCode,
              exitReason: reason,
            },
          },
          terminalToThread: nextMap,
        };
      });
    },
    markClosed(threadId) {
      base.setState((prev) => {
        const cur = prev.byThread[threadId];
        if (!cur) return prev;
        const nextMap = { ...prev.terminalToThread };
        if (cur.terminalId) delete nextMap[cur.terminalId];
        return {
          byThread: {
            ...prev.byThread,
            [threadId]: {
              ...cur,
              terminalId: null,
              status: "closed",
              error: null,
              errorCode: null,
            },
          },
          terminalToThread: nextMap,
        };
      });
    },
    setError(threadId, message, code) {
      base.setState((prev) => {
        const cur = getOrEmpty(prev, threadId);
        return {
          ...prev,
          byThread: {
            ...prev.byThread,
            [threadId]: {
              ...cur,
              status: cur.terminalId ? cur.status : "closed",
              error: message,
              errorCode: code ?? null,
            },
          },
        };
      });
    },
    clearOutput(threadId) {
      base.setState((prev) => {
        const cur = prev.byThread[threadId];
        if (!cur) return prev;
        return {
          ...prev,
          byThread: {
            ...prev.byThread,
            [threadId]: { ...cur, output: "" },
          },
        };
      });
    },
    markAllDisconnected() {
      base.setState((prev) => {
        const nextByThread: Record<string, ThreadTerminalSessionState> = {};
        for (const [tid, cur] of Object.entries(prev.byThread)) {
          nextByThread[tid] = {
            ...cur,
            terminalId: null,
            status: cur.status === "open" || cur.status === "opening" ? "exited" : cur.status,
            exitReason:
              cur.status === "open" || cur.status === "opening"
                ? "connection closed"
                : cur.exitReason,
          };
        }
        return { byThread: nextByThread, terminalToThread: {} };
      });
    },
    reset() {
      base.setState(initialState());
    },
  };
}
