import type {
  RemoteApprovalDecision,
  RemoteCreateThreadRequest,
  RemoteSearchKind,
} from "@qioqio/protocol";
import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";
import type { WorkspaceState } from "../stores/workspaceStore.js";

export interface UseWorkspaceResult extends WorkspaceState {
  refreshWorkspace: () => Promise<void>;
  browseHostDir: (path?: string | null) => Promise<boolean>;
  searchWorkspaceEntries: (
    threadId: string,
    query: string,
    kind?: RemoteSearchKind,
    limit?: number
  ) => Promise<boolean>;
  createThread: (req: RemoteCreateThreadRequest) => Promise<boolean>;
  selectThread: (threadId: string | null) => Promise<void>;
  updateThreadMeta: (
    threadId: string,
    update: { title?: string | null; pinned?: boolean | null; archived?: boolean | null }
  ) => Promise<boolean>;
  deleteThread: (threadId: string) => Promise<boolean>;
  refreshPendingApprovals: () => Promise<boolean>;
  resolveApprovalForThread: (
    threadId: string,
    cardId: string,
    decision: RemoteApprovalDecision
  ) => Promise<boolean>;
}

export function useWorkspace(client: QioClient): UseWorkspaceResult {
  const state = useSyncExternalStore(
    client.workspace.subscribe,
    client.workspace.getState,
    client.workspace.getState
  );

  const refreshWorkspace = useCallback(() => client.refreshWorkspace(), [client]);
  const browseHostDir = useCallback(
    (path?: string | null) => client.browseHostDir(path),
    [client]
  );
  const searchWorkspaceEntries = useCallback(
    (threadId: string, query: string, kind?: RemoteSearchKind, limit?: number) =>
      client.searchWorkspaceEntries(threadId, query, kind, limit),
    [client]
  );
  const createThread = useCallback(
    (req: RemoteCreateThreadRequest) => client.createThread(req),
    [client]
  );
  const selectThread = useCallback(
    (threadId: string | null) => client.selectThread(threadId),
    [client]
  );
  const updateThreadMeta = useCallback(
    (
      threadId: string,
      update: { title?: string | null; pinned?: boolean | null; archived?: boolean | null }
    ) => client.updateThreadMeta(threadId, update),
    [client]
  );
  const deleteThread = useCallback(
    (threadId: string) => client.deleteThread(threadId),
    [client]
  );
  const refreshPendingApprovals = useCallback(
    () => client.refreshPendingApprovals(),
    [client]
  );
  const resolveApprovalForThread = useCallback(
    (threadId: string, cardId: string, decision: RemoteApprovalDecision) =>
      client.resolveApproval(threadId, cardId, decision),
    [client]
  );

  return {
    ...state,
    refreshWorkspace,
    browseHostDir,
    searchWorkspaceEntries,
    createThread,
    selectThread,
    updateThreadMeta,
    deleteThread,
    refreshPendingApprovals,
    resolveApprovalForThread,
  };
}
