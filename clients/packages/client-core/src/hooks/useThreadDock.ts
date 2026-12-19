import type { RemoteGitAction, RemoteTaskAction } from "@qioqio/protocol";
import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";
import { EMPTY_DOCK_DATA, type ThreadDockData } from "../stores/dockStore.js";

export interface UseThreadDockResult extends ThreadDockData {
  listFiles: (relDir?: string | null) => Promise<boolean>;
  readFile: (relPath: string) => Promise<boolean>;
  closeFile: () => void;
  refreshGitStatus: () => Promise<boolean>;
  gitAction: (
    action: RemoteGitAction,
    opts?: {
      path?: string | null;
      message?: string | null;
      branch?: string | null;
      stageAllIfNone?: boolean;
    }
  ) => Promise<boolean>;
  refreshBlackboard: () => Promise<boolean>;
  refreshTasks: () => Promise<boolean>;
  mutateTask: (
    action: RemoteTaskAction,
    opts?: { itemId?: string | null; title?: string | null }
  ) => Promise<boolean>;
  refreshSessionTree: () => Promise<boolean>;
  rewindSessionEvent: (eventId: string) => Promise<boolean>;
}

export function useThreadDock(client: QioClient, threadId: string | null): UseThreadDockResult {
  const dockState = useSyncExternalStore(
    client.dock.subscribe,
    client.dock.getState,
    client.dock.getState
  );
  const data = threadId ? (dockState.byThread[threadId] ?? EMPTY_DOCK_DATA) : EMPTY_DOCK_DATA;

  const listFiles = useCallback(
    async (relDir?: string | null) => (threadId ? client.listThreadFiles(threadId, relDir) : false),
    [client, threadId]
  );
  const readFile = useCallback(
    async (relPath: string) => (threadId ? client.readThreadFile(threadId, relPath) : false),
    [client, threadId]
  );
  const closeFile = useCallback(() => {
    if (threadId) client.dock.setOpenFile(threadId, null);
  }, [client, threadId]);

  const refreshGitStatus = useCallback(
    async () => (threadId ? client.getThreadGitStatus(threadId) : false),
    [client, threadId]
  );
  const gitAction = useCallback(
    async (
      action: RemoteGitAction,
      opts?: {
        path?: string | null;
        message?: string | null;
        branch?: string | null;
        stageAllIfNone?: boolean;
      }
    ) => (threadId ? client.gitThreadAction(threadId, action, opts) : false),
    [client, threadId]
  );
  const refreshBlackboard = useCallback(
    async () => (threadId ? client.getThreadBlackboard(threadId) : false),
    [client, threadId]
  );
  const refreshTasks = useCallback(
    async () => (threadId ? client.getThreadTasks(threadId) : false),
    [client, threadId]
  );
  const mutateTask = useCallback(
    async (action: RemoteTaskAction, opts?: { itemId?: string | null; title?: string | null }) =>
      threadId ? client.mutateThreadTask(threadId, action, opts) : false,
    [client, threadId]
  );
  const refreshSessionTree = useCallback(
    async () => (threadId ? client.getThreadSessionTree(threadId) : false),
    [client, threadId]
  );
  const rewindSessionEvent = useCallback(
    async (eventId: string) =>
      threadId ? client.rewindSessionEvent(threadId, eventId) : false,
    [client, threadId]
  );

  return {
    ...data,
    listFiles,
    readFile,
    closeFile,
    refreshGitStatus,
    gitAction,
    refreshBlackboard,
    refreshTasks,
    mutateTask,
    refreshSessionTree,
    rewindSessionEvent,
  };
}
