import type { RemoteContextChip } from "@qioqio/protocol";
import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";
import type { PasteOutcome, ThreadComposerDraft } from "../stores/composerStore.js";

export interface UseComposerResult extends ThreadComposerDraft {
  setText: (text: string, cursorPos?: number) => void;
  updateCursor: (cursorPos: number) => void;
  handlePaste: (
    pastedText: string,
    selectionStart?: number,
    selectionEnd?: number
  ) => PasteOutcome;
  removePill: (pillId: string) => void;
  addChip: (chip: Omit<RemoteContextChip, "id"> & { id?: string }) => void;
  removeChip: (chipId: string) => void;
  applyMention: (entryName: string) => void;
  applySlashCommand: (commandName: string) => void;
  navigateHistory: (direction: "up" | "down") => void;
  submit: () => Promise<boolean>;
  clear: () => void;
}

export function useComposer(client: QioClient, threadId: string): UseComposerResult {
  const state = useSyncExternalStore(
    client.composer.subscribe,
    client.composer.getState,
    client.composer.getState
  );
  const draft = state.drafts[threadId] ?? client.composer.getDraft(threadId);

  const setText = useCallback(
    (text: string, cursorPos?: number) => client.composer.setText(threadId, text, cursorPos),
    [client, threadId]
  );
  const updateCursor = useCallback(
    (cursorPos: number) => client.composer.updateCursor(threadId, cursorPos),
    [client, threadId]
  );
  const handlePaste = useCallback(
    (pastedText: string, selectionStart?: number, selectionEnd?: number) =>
      client.composer.handlePaste(threadId, pastedText, selectionStart, selectionEnd),
    [client, threadId]
  );
  const removePill = useCallback(
    (pillId: string) => client.composer.removePill(threadId, pillId),
    [client, threadId]
  );
  const addChip = useCallback(
    (chip: Omit<RemoteContextChip, "id"> & { id?: string }) =>
      client.composer.addChip(threadId, chip),
    [client, threadId]
  );
  const removeChip = useCallback(
    (chipId: string) => client.composer.removeChip(threadId, chipId),
    [client, threadId]
  );
  const applyMention = useCallback(
    (entryName: string) => client.composer.applyMention(threadId, entryName),
    [client, threadId]
  );
  const applySlashCommand = useCallback(
    (commandName: string) => client.composer.applySlashCommand(threadId, commandName),
    [client, threadId]
  );
  const navigateHistory = useCallback(
    (direction: "up" | "down") => client.composer.navigateHistory(threadId, direction),
    [client, threadId]
  );
  const submit = useCallback(() => client.submitComposer(threadId), [client, threadId]);
  const clear = useCallback(() => client.composer.clearDraft(threadId), [client, threadId]);

  return {
    ...draft,
    setText,
    updateCursor,
    handlePaste,
    removePill,
    addChip,
    removeChip,
    applyMention,
    applySlashCommand,
    navigateHistory,
    submit,
    clear,
  };
}
