import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";
import { EMPTY_THREAD_TERMINAL, type ThreadTerminalSessionState } from "../stores/terminalStore.js";

export interface UseRemoteTerminalResult {
  session: ThreadTerminalSessionState;
  open: (cols?: number, rows?: number) => Promise<boolean>;
  sendInput: (data: string) => Promise<boolean>;
  resize: (cols: number, rows: number) => Promise<boolean>;
  close: () => Promise<boolean>;
  clear: () => void;
}

export function useRemoteTerminal(
  client: QioClient,
  threadId: string | null
): UseRemoteTerminalResult {
  const state = useSyncExternalStore(
    client.terminal.subscribe,
    client.terminal.getState,
    client.terminal.getState
  );
  const session =
    (threadId && state.byThread[threadId]) || {
      ...EMPTY_THREAD_TERMINAL,
      threadId: threadId ?? "",
    };

  const open = useCallback(
    async (cols = 100, rows = 28) => {
      if (!threadId) return false;
      return client.terminalOpen(threadId, cols, rows);
    },
    [client, threadId]
  );

  const sendInput = useCallback(
    async (data: string) => {
      if (!session.terminalId) return false;
      return client.terminalInput(session.terminalId, data);
    },
    [client, session.terminalId]
  );

  const resize = useCallback(
    async (cols: number, rows: number) => {
      if (!session.terminalId) return false;
      return client.terminalResize(session.terminalId, cols, rows);
    },
    [client, session.terminalId]
  );

  const close = useCallback(async () => {
    if (!threadId) return false;
    const tid = session.terminalId;
    client.terminal.markClosed(threadId);
    if (!tid) return true;
    return client.terminalClose(tid);
  }, [client, threadId, session.terminalId]);

  const clear = useCallback(() => {
    if (threadId) client.terminal.clearOutput(threadId);
  }, [client, threadId]);

  return { session, open, sendInput, resize, close, clear };
}
