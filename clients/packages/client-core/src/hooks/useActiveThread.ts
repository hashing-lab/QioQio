import type { RemoteApprovalDecision, RemoteThreadSnapshot } from "@qioqio/protocol";
import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";

export interface UseActiveThreadResult {
  activeThreadId: string | null;
  snapshot: RemoteThreadSnapshot | null;
  isLoading: boolean;
  sendPrompt: (prompt: string) => Promise<boolean>;
  setThreadConfig: (config: {
    scenario?: string | null;
    work_mode?: string | null;
    model_id?: string | null;
    agent_backend?: string | null;
  }) => Promise<boolean>;
  resolveApproval: (cardId: string, decision: RemoteApprovalDecision) => Promise<boolean>;
  answerQuestion: (
    cardId: string,
    selectedIds: string[],
    customNote?: string
  ) => Promise<boolean>;
  resolvePlan: (cardId: string, approve: boolean) => Promise<boolean>;
  rewindThread: (targetMessageId: string, revertFiles?: boolean) => Promise<boolean>;
  cancelTurn: () => Promise<boolean>;
  compactThread: () => Promise<boolean>;
  resubscribe: () => Promise<boolean>;
}

export function useActiveThread(
  client: QioClient,
  overrideThreadId?: string | null
): UseActiveThreadResult {
  const threadState = useSyncExternalStore(
    client.thread.subscribe,
    client.thread.getState,
    client.thread.getState
  );

  const targetThreadId =
    overrideThreadId !== undefined ? overrideThreadId : threadState.activeThreadId;
  const snapshot = targetThreadId ? (threadState.snapshots[targetThreadId] ?? null) : null;
  const isLoading = Boolean(targetThreadId && threadState.loadingThreadId === targetThreadId);

  const sendPrompt = useCallback(
    async (prompt: string) =>
      targetThreadId ? client.sendPrompt(targetThreadId, prompt) : false,
    [client, targetThreadId]
  );

  const setThreadConfig = useCallback(
    async (config: {
      scenario?: string | null;
      work_mode?: string | null;
      model_id?: string | null;
      agent_backend?: string | null;
    }) => (targetThreadId ? client.setThreadConfig(targetThreadId, config) : false),
    [client, targetThreadId]
  );

  const resolveApproval = useCallback(
    async (cardId: string, decision: RemoteApprovalDecision) =>
      targetThreadId ? client.resolveApproval(targetThreadId, cardId, decision) : false,
    [client, targetThreadId]
  );

  const answerQuestion = useCallback(
    async (cardId: string, selectedIds: string[], customNote?: string) =>
      targetThreadId
        ? client.answerQuestion(targetThreadId, cardId, selectedIds, customNote)
        : false,
    [client, targetThreadId]
  );

  const resolvePlan = useCallback(
    async (cardId: string, approve: boolean) =>
      targetThreadId ? client.resolvePlan(targetThreadId, cardId, approve) : false,
    [client, targetThreadId]
  );

  const rewindThread = useCallback(
    async (targetMessageId: string, revertFiles = false) =>
      targetThreadId ? client.rewindThread(targetThreadId, targetMessageId, revertFiles) : false,
    [client, targetThreadId]
  );

  const cancelTurn = useCallback(
    async () => (targetThreadId ? client.cancelTurn(targetThreadId) : false),
    [client, targetThreadId]
  );

  const compactThread = useCallback(
    async () => (targetThreadId ? client.compactThread(targetThreadId) : false),
    [client, targetThreadId]
  );

  const resubscribe = useCallback(
    async () => (targetThreadId ? client.subscribeThread(targetThreadId) : false),
    [client, targetThreadId]
  );

  return {
    activeThreadId: targetThreadId,
    snapshot,
    isLoading,
    sendPrompt,
    setThreadConfig,
    resolveApproval,
    answerQuestion,
    resolvePlan,
    rewindThread,
    cancelTurn,
    compactThread,
    resubscribe,
  };
}
