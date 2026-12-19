import type { RemoteContextChip } from "@qioqio/protocol";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export const PASTE_FOLD_LINE_THRESHOLD = 5;
export const PASTE_FOLD_CHAR_THRESHOLD = 300;
const MAX_PROMPT_HISTORY = 50;

export interface PastePill {
  id: string;
  label: string;
  content: string;
  lineCount: number;
  charCount: number;
}

export interface ComposerTrigger {
  kind: "mention" | "slash";
  query: string;
  startOffset: number;
  endOffset: number;
}

export interface SlashCommandDef {
  name: string;
  description: string;
}

export interface ThreadComposerDraft {
  text: string;
  pills: PastePill[];
  chips: RemoteContextChip[];
  history: string[];
  historyIndex: number;
  draftStash: string | null;
  trigger: ComposerTrigger | null;
}

export interface ComposerState {
  drafts: Record<string, ThreadComposerDraft>;
}

const EMPTY_DRAFT: ThreadComposerDraft = {
  text: "",
  pills: [],
  chips: [],
  history: [],
  historyIndex: -1,
  draftStash: null,
  trigger: null,
};

export function countLines(text: string): number {
  if (text.length === 0) return 0;
  return text.split(/\r\n|\r|\n/).length;
}

export function shouldFoldPaste(text: string): boolean {
  return countLines(text) >= PASTE_FOLD_LINE_THRESHOLD || text.length >= PASTE_FOLD_CHAR_THRESHOLD;
}

export function detectComposerTrigger(
  text: string,
  cursorPos: number = text.length
): ComposerTrigger | null {
  const clamped = Math.max(0, Math.min(cursorPos, text.length));
  const beforeCursor = text.slice(0, clamped);

  const mentionMatch = beforeCursor.match(/(?:^|\s)(@([^\s@]*))$/);
  if (mentionMatch && mentionMatch[1] !== undefined) {
    const token = mentionMatch[1];
    const query = mentionMatch[2] ?? "";
    const startOffset = clamped - token.length;
    return { kind: "mention", query, startOffset, endOffset: clamped };
  }

  const slashMatch = beforeCursor.match(/(?:^|\n)(\/([^\s/]*))$/);
  if (slashMatch && slashMatch[1] !== undefined) {
    const token = slashMatch[1];
    const query = slashMatch[2] ?? "";
    const startOffset = clamped - token.length;
    return { kind: "slash", query, startOffset, endOffset: clamped };
  }

  return null;
}

export function filterSlashCommands<T extends SlashCommandDef>(
  commands: readonly T[],
  query: string
): T[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...commands];
  return commands.filter(
    (cmd) =>
      cmd.name.toLowerCase().includes(q) ||
      cmd.description.toLowerCase().includes(q)
  );
}

export function expandDraftText(draft: Pick<ThreadComposerDraft, "text" | "pills">): string {
  const pillContents = draft.pills.map((p) => p.content);
  if (pillContents.length === 0) {
    return draft.text;
  }
  if (draft.text.trim().length === 0) {
    return pillContents.join("\n\n");
  }
  return [...pillContents, draft.text].join("\n\n");
}

export interface PasteOutcome {
  folded: boolean;
  pill?: PastePill;
}

export interface ComposerStore extends ExternalStore<ComposerState> {
  getDraft(threadId: string): ThreadComposerDraft;
  setText(threadId: string, text: string, cursorPos?: number): void;
  updateCursor(threadId: string, cursorPos: number): void;
  handlePaste(
    threadId: string,
    pastedText: string,
    selectionStart?: number,
    selectionEnd?: number
  ): PasteOutcome;
  removePill(threadId: string, pillId: string): void;
  addChip(threadId: string, chip: Omit<RemoteContextChip, "id"> & { id?: string }): void;
  removeChip(threadId: string, chipId: string): void;
  applyMention(threadId: string, entryName: string): void;
  applySlashCommand(threadId: string, commandName: string): void;
  navigateHistory(threadId: string, direction: "up" | "down"): void;
  submitDraft(threadId: string): string | null;
  submitDraftWithChips(threadId: string): { text: string; chips: RemoteContextChip[] } | null;
  clearDraft(threadId: string): void;
  reset(): void;
}

export function createComposerStore(): ComposerStore {
  const store = createExternalStore<ComposerState>({ drafts: {} });
  let nextPillSeq = 1;

  const getDraft = (threadId: string): ThreadComposerDraft =>
    store.getState().drafts[threadId] ?? EMPTY_DRAFT;

  const updateDraft = (
    threadId: string,
    fn: (current: ThreadComposerDraft) => ThreadComposerDraft
  ): void => {
    store.setState((prev) => {
      const current = prev.drafts[threadId] ?? EMPTY_DRAFT;
      const updated = fn(current);
      if (updated === current) return prev;
      return {
        drafts: {
          ...prev.drafts,
          [threadId]: updated,
        },
      };
    });
  };

  return {
    ...store,
    getDraft,
    setText(threadId, text, cursorPos): void {
      updateDraft(threadId, (cur) => ({
        ...cur,
        text,
        historyIndex: -1,
        draftStash: null,
        trigger: detectComposerTrigger(text, cursorPos ?? text.length),
      }));
    },
    updateCursor(threadId, cursorPos): void {
      updateDraft(threadId, (cur) => {
        const trigger = detectComposerTrigger(cur.text, cursorPos);
        return { ...cur, trigger };
      });
    },
    handlePaste(threadId, pastedText, selectionStart, selectionEnd): PasteOutcome {
      if (shouldFoldPaste(pastedText)) {
        const lineCount = countLines(pastedText);
        const pill: PastePill = {
          id: `pill-${nextPillSeq++}`,
          label: `[Pasted ${lineCount} lines]`,
          content: pastedText,
          lineCount,
          charCount: pastedText.length,
        };
        updateDraft(threadId, (cur) => ({
          ...cur,
          pills: [...cur.pills, pill],
        }));
        return { folded: true, pill };
      }

      updateDraft(threadId, (cur) => {
        const start = selectionStart ?? cur.text.length;
        const end = selectionEnd ?? start;
        const nextText = cur.text.slice(0, start) + pastedText + cur.text.slice(end);
        const nextCursor = start + pastedText.length;
        return {
          ...cur,
          text: nextText,
          historyIndex: -1,
          draftStash: null,
          trigger: detectComposerTrigger(nextText, nextCursor),
        };
      });
      return { folded: false };
    },
    removePill(threadId, pillId): void {
      updateDraft(threadId, (cur) => ({
        ...cur,
        pills: cur.pills.filter((p) => p.id !== pillId),
      }));
    },
    addChip(threadId, chip): void {
      updateDraft(threadId, (cur) => {
        if (cur.chips.some((c) => c.kind === chip.kind && c.label === chip.label)) {
          return cur;
        }
        const nextChip: RemoteContextChip = {
          id: chip.id ?? `chip-${nextPillSeq++}`,
          kind: chip.kind,
          label: chip.label,
          detail: chip.detail ?? "",
        };
        return {
          ...cur,
          chips: [...cur.chips, nextChip],
        };
      });
    },
    removeChip(threadId, chipId): void {
      updateDraft(threadId, (cur) => ({
        ...cur,
        chips: cur.chips.filter((c) => c.id !== chipId),
      }));
    },
    applyMention(threadId, entryName): void {
      updateDraft(threadId, (cur) => {
        if (!cur.trigger || cur.trigger.kind !== "mention") return cur;
        const replacement = `@${entryName} `;
        const nextText =
          cur.text.slice(0, cur.trigger.startOffset) +
          replacement +
          cur.text.slice(cur.trigger.endOffset);
        return {
          ...cur,
          text: nextText,
          trigger: null,
        };
      });
    },
    applySlashCommand(threadId, commandName): void {
      updateDraft(threadId, (cur) => {
        if (!cur.trigger || cur.trigger.kind !== "slash") return cur;
        const clean = commandName.startsWith("/") ? commandName.slice(1) : commandName;
        const replacement = `/${clean} `;
        const nextText =
          cur.text.slice(0, cur.trigger.startOffset) +
          replacement +
          cur.text.slice(cur.trigger.endOffset);
        return {
          ...cur,
          text: nextText,
          trigger: null,
        };
      });
    },
    navigateHistory(threadId, direction): void {
      updateDraft(threadId, (cur) => {
        if (cur.history.length === 0) return cur;
        if (direction === "up") {
          if (cur.historyIndex === -1) {
            const idx = cur.history.length - 1;
            const nextText = cur.history[idx]!;
            return {
              ...cur,
              draftStash: cur.text,
              historyIndex: idx,
              text: nextText,
              trigger: detectComposerTrigger(nextText, nextText.length),
            };
          }
          if (cur.historyIndex > 0) {
            const idx = cur.historyIndex - 1;
            const nextText = cur.history[idx]!;
            return {
              ...cur,
              historyIndex: idx,
              text: nextText,
              trigger: detectComposerTrigger(nextText, nextText.length),
            };
          }
          return cur;
        }

        if (cur.historyIndex === -1) return cur;
        if (cur.historyIndex < cur.history.length - 1) {
          const idx = cur.historyIndex + 1;
          const nextText = cur.history[idx]!;
          return {
            ...cur,
            historyIndex: idx,
            text: nextText,
            trigger: detectComposerTrigger(nextText, nextText.length),
          };
        }
        const restored = cur.draftStash ?? "";
        return {
          ...cur,
          historyIndex: -1,
          draftStash: null,
          text: restored,
          trigger: detectComposerTrigger(restored, restored.length),
        };
      });
    },
    submitDraft(threadId): string | null {
      const payload = this.submitDraftWithChips(threadId);
      return payload ? payload.text : null;
    },
    submitDraftWithChips(threadId): { text: string; chips: RemoteContextChip[] } | null {
      const current = getDraft(threadId);
      const expanded = expandDraftText(current);
      if (expanded.trim().length === 0) {
        return null;
      }
      const chips = [...current.chips];
      updateDraft(threadId, (cur) => {
        const last = cur.history[cur.history.length - 1];
        const nextHistory =
          last === expanded
            ? cur.history
            : [...cur.history, expanded].slice(-MAX_PROMPT_HISTORY);
        return {
          text: "",
          pills: [],
          chips: [],
          history: nextHistory,
          historyIndex: -1,
          draftStash: null,
          trigger: null,
        };
      });
      return { text: expanded, chips };
    },
    clearDraft(threadId): void {
      updateDraft(threadId, (cur) => ({
        ...cur,
        text: "",
        pills: [],
        chips: [],
        historyIndex: -1,
        draftStash: null,
        trigger: null,
      }));
    },
    reset(): void {
      store.setState({ drafts: {} });
    },
  };
}
