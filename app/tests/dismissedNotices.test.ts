import { describe, expect, test } from "bun:test";
import {
  DISMISSED_NOTICES_STORAGE_KEY,
  dismissIdsInState,
  dismissProvidersInState,
  dismissUpdatesInState,
  emptyDismissedNotices,
  isCapabilityUpdateDismissed,
  isErrorRequestDismissed,
  isIncidentDismissed,
  isProviderAlertDismissed,
  loadDismissedNotices,
  restoreIdsInState,
  restoreProvidersInState,
  restoreUpdatesInState,
  saveDismissedNotices,
} from "@/core/dismissedNotices";

describe("dismissedNotices", () => {
  test("tracks skill and plugin updates by remote fingerprint and re-alerts on newer release", () => {
    const s1 = {
      targetKind: "skill",
      targetId: "skill-1",
      remoteHash: "hash-v1",
      remoteVersion: "1.0.0",
    };
    const p1 = {
      targetKind: "plugin",
      targetId: "plug-1",
      remoteHash: "hash-p1",
      remoteVersion: "2.0.0",
    };

    let state = emptyDismissedNotices();
    expect(isCapabilityUpdateDismissed(state, s1)).toBe(false);

    state = dismissUpdatesInState(state, [s1, p1]);
    expect(isCapabilityUpdateDismissed(state, s1)).toBe(true);
    expect(isCapabilityUpdateDismissed(state, p1)).toBe(true);

    // 上游推出更新的 hash 后自动重新提醒
    expect(
      isCapabilityUpdateDismissed(state, {
        ...s1,
        remoteHash: "hash-v2",
        remoteVersion: "1.0.1",
      }),
    ).toBe(false);

    state = restoreUpdatesInState(state, [s1]);
    expect(isCapabilityUpdateDismissed(state, s1)).toBe(false);
    expect(isCapabilityUpdateDismissed(state, p1)).toBe(true);
  });

  test("tracks dismissed error requests, incidents, and provider outages cleanly", () => {
    let state = emptyDismissedNotices();
    state = dismissIdsInState(state, "errors", ["req-1", "req-2"], 1000);
    state = dismissIdsInState(state, "incidents", ["ev-1"], 1000);
    state = dismissProvidersInState(state, [
      { id: "anthropic", lastCheckAt: 100, lastError: "timeout" },
    ]);

    expect(isErrorRequestDismissed(state, "req-1")).toBe(true);
    expect(isErrorRequestDismissed(state, "req-3")).toBe(false);
    expect(isIncidentDismissed(state, "ev-1")).toBe(true);
    expect(
      isProviderAlertDismissed(state, {
        id: "anthropic",
        lastCheckAt: 100,
        lastError: "timeout",
      }),
    ).toBe(true);
    // 新的检查周期出错后重新提示
    expect(
      isProviderAlertDismissed(state, {
        id: "anthropic",
        lastCheckAt: 200,
        lastError: "timeout",
      }),
    ).toBe(false);

    state = restoreIdsInState(state, "errors", ["req-1"]);
    state = restoreIdsInState(state, "incidents", ["ev-1"]);
    state = restoreProvidersInState(state, ["anthropic"]);
    expect(isErrorRequestDismissed(state, "req-1")).toBe(false);
    expect(isErrorRequestDismissed(state, "req-2")).toBe(true);
    expect(isIncidentDismissed(state, "ev-1")).toBe(false);
    expect(
      isProviderAlertDismissed(state, {
        id: "anthropic",
        lastCheckAt: 100,
        lastError: "timeout",
      }),
    ).toBe(false);
  });

  test("roundtrips persisted state via localStorage", () => {
    const store = new Map<string, string>();
    const g = globalThis as unknown as {
      window?: {
        location?: { search?: string };
        localStorage?: {
          getItem: (k: string) => string | null;
          setItem: (k: string, v: string) => void;
        };
      };
    };
    const prevWindow = g.window;
    g.window = {
      location: { search: "" },
      localStorage: {
        getItem: (k) => store.get(k) ?? null,
        setItem: (k, v) => {
          store.set(k, v);
        },
      },
    };
    try {
      const state = dismissUpdatesInState(
        dismissIdsInState(emptyDismissedNotices(), "errors", ["req-9"], 1234),
        [{ targetKind: "skill", targetId: "s-a", remoteHash: "h-a", remoteVersion: "1.2.0" }],
      );
      saveDismissedNotices(state);
      expect(store.has(DISMISSED_NOTICES_STORAGE_KEY)).toBe(true);
      const loaded = loadDismissedNotices();
      expect(loaded).toEqual(state);
    } finally {
      g.window = prevWindow;
    }
  });
});
