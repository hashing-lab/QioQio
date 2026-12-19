import type { RemoteThreadSnapshot } from "@qioqio/protocol";
import { describe, expect, it } from "vitest";
import {
  createComposerStore,
  expandDraftText,
  filterSlashCommands,
  shouldFoldPaste,
} from "../stores/composerStore.js";
import { createThreadStore } from "../stores/threadStore.js";
import { computeBackoffDelayMs } from "../transport/backoff.js";

function makeSnapshot(revision: number, assistantMarkdown: string): RemoteThreadSnapshot {
  return {
    thread: {
      id: "t-1",
      project_id: "p-1",
      project_name: "qioqio",
      title: "Fix E2EE",
      status: "streaming",
      model_id: "claude-sonnet-4-5",
      agent_backend: "native",
      work_mode: "act",
      updated_at: "12:00",
      last_activity_ms: 1700000000000 + revision,
      pending_approval_count: 0,
      diff_added: 1,
      diff_removed: 0,
      is_streaming: true,
      revision,
      scenario: "minimal",
    },
    timeline: [
      { kind: "user_message", id: "u-1", text: "Explain", timestamp: "12:00" },
      {
        kind: "assistant_turn",
        id: "a-1",
        model_id: "claude-sonnet-4-5",
        work_log: [
          {
            id: "w-1",
            kind: "tool",
            title: "read",
            target: "src/lib.rs",
            status: "ok",
            duration_ms: 10,
            summary: "ok",
            detail_output: "fn main() {}",
          },
        ],
        markdown: assistantMarkdown,
        is_streaming: true,
        duration_ms: 100,
        tokens_in: 50,
        tokens_out: 10 + revision,
      },
    ],
    diffs: [
      {
        id: "d-1",
        path: "src/lib.rs",
        status: "modified",
        added: 1,
        removed: 0,
        hunks: [],
      },
    ],
  };
}

describe("threadStore structural sharing & revision dedup", () => {
  it("preserves identical references for unchanged timeline items and diffs during streaming", () => {
    const store = createThreadStore();
    const snap1 = makeSnapshot(1, "Hel");
    store.applySnapshot(snap1);

    const before = store.getSnapshot("t-1")!;
    const snap2 = makeSnapshot(2, "Hello world");
    store.applySnapshot(snap2);

    const after = store.getSnapshot("t-1")!;
    expect(after).not.toBe(before);
    // Unchanged user message keeps exact object reference
    expect(after.timeline[0]).toBe(before.timeline[0]);
    // Streaming assistant turn gets new reference, while unchanged work_log entry keeps reference
    expect(after.timeline[1]).not.toBe(before.timeline[1]);
    if (
      before.timeline[1]?.kind === "assistant_turn" &&
      after.timeline[1]?.kind === "assistant_turn"
    ) {
      expect(after.timeline[1].work_log?.[0]).toBe(before.timeline[1].work_log?.[0]);
    }
    // Unchanged diff file keeps exact object reference
    expect(after.diffs[0]).toBe(before.diffs[0]);
    expect(store.getLastRevision("t-1")).toBe(2);

    // Stale revision must be ignored
    store.applySnapshot(makeSnapshot(1, "Stale"));
    expect(store.getLastRevision("t-1")).toBe(2);
    expect((store.getSnapshot("t-1")?.timeline[1] as { markdown: string }).markdown).toBe(
      "Hello world"
    );
  });

  it("clears loading indicator on subscription Ack", () => {
    const store = createThreadStore();
    store.setActiveThread("t-2");
    expect(store.getState().loadingThreadId).toBe("t-2");
    store.applyAckForSubscription("t-2");
    expect(store.getState().loadingThreadId).toBeNull();
  });
});

describe("composerStore Paste Pills, triggers, and per-thread history", () => {
  it("folds >= 5 lines or >= 300 chars into Paste Pills and expands losslessly on submit", () => {
    const store = createComposerStore();
    expect(shouldFoldPaste("a\nb\nc\nd")).toBe(false);
    expect(shouldFoldPaste("a\nb\nc\nd\ne")).toBe(true);
    expect(shouldFoldPaste("x".repeat(299))).toBe(false);
    expect(shouldFoldPaste("x".repeat(300))).toBe(true);

    // Short paste stays inline
    const shortRes = store.handlePaste("t-1", "hello inline");
    expect(shortRes.folded).toBe(false);
    expect(store.getDraft("t-1").text).toBe("hello inline");
    expect(store.getDraft("t-1").pills).toHaveLength(0);

    // Clear and paste 6 lines -> folded into Paste Pill
    store.clearDraft("t-1");
    const bigBlock = ["line1", "line2", "line3", "line4", "line5", "line6"].join("\n");
    const bigRes = store.handlePaste("t-1", bigBlock);
    expect(bigRes.folded).toBe(true);
    expect(bigRes.pill?.label).toBe("[Pasted 6 lines]");
    expect(store.getDraft("t-1").pills).toHaveLength(1);
    expect(store.getDraft("t-1").text).toBe("");

    // Lossless expansion without extra text
    expect(expandDraftText(store.getDraft("t-1"))).toBe(bigBlock);

    // Lossless expansion with follow-up text
    store.setText("t-1", "Please review this log");
    const submitted = store.submitDraft("t-1");
    expect(submitted).toBe(`${bigBlock}\n\nPlease review this log`);
    expect(store.getDraft("t-1").pills).toHaveLength(0);
    expect(store.getDraft("t-1").text).toBe("");
  });

  it("handles @mention, /slash command filters, and per-thread ArrowUp/ArrowDown history", () => {
    const store = createComposerStore();
    store.setText("t-1", "first prompt");
    store.submitDraft("t-1");
    store.setText("t-1", "second prompt");
    store.submitDraft("t-1");
    store.setText("t-1", "unsent draft");

    // ArrowUp stashes unsent draft and steps backward
    store.navigateHistory("t-1", "up");
    expect(store.getDraft("t-1").text).toBe("second prompt");
    store.navigateHistory("t-1", "up");
    expect(store.getDraft("t-1").text).toBe("first prompt");

    // Thread t-2 history is isolated
    expect(store.getDraft("t-2").history).toHaveLength(0);

    // ArrowDown returns to second prompt then restores unsent draft
    store.navigateHistory("t-1", "down");
    expect(store.getDraft("t-1").text).toBe("second prompt");
    store.navigateHistory("t-1", "down");
    expect(store.getDraft("t-1").text).toBe("unsent draft");

    // @mention detection and replacement
    store.setText("t-1", "Inspect @crates/dae");
    expect(store.getDraft("t-1").trigger).toEqual({
      kind: "mention",
      query: "crates/dae",
      startOffset: 8,
      endOffset: 19,
    });
    store.applyMention("t-1", "crates/daemon/src/e2ee.rs");
    expect(store.getDraft("t-1").text).toBe("Inspect @crates/daemon/src/e2ee.rs ");

    // /slash detection and filtering
    store.setText("t-1", "/comp");
    expect(store.getDraft("t-1").trigger?.kind).toBe("slash");
    const matches = filterSlashCommands(
      [
        { name: "compact", description: "Compact thread context" },
        { name: "rewind", description: "Rewind to message" },
      ],
      store.getDraft("t-1").trigger!.query
    );
    expect(matches.map((m) => m.name)).toEqual(["compact"]);
    store.applySlashCommand("t-1", "compact");
    expect(store.getDraft("t-1").text).toBe("/compact ");
  });
});

describe("computeBackoffDelayMs", () => {
  it("caps exponential backoff at 30s with bounded jitter", () => {
    expect(computeBackoffDelayMs(0, { jitterRatio: 0 })).toBe(1000);
    expect(computeBackoffDelayMs(1, { jitterRatio: 0 })).toBe(2000);
    expect(computeBackoffDelayMs(4, { jitterRatio: 0 })).toBe(16000);
    expect(computeBackoffDelayMs(10, { jitterRatio: 0 })).toBe(30000);
    const jittered = computeBackoffDelayMs(2, { jitterRatio: 0.25, random: () => 1 });
    expect(jittered).toBe(5000);
  });
});
