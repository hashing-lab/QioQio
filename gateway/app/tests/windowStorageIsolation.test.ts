import { describe, expect, test } from "bun:test";
import { createWindowScopedStorage } from "../src/core/windowStorage";

function createMemoryStorage(initial: Record<string, string> = {}) {
  const map = new Map<string, string>(Object.entries(initial));
  let setCalls = 0;
  const storage: Storage = {
    get length() {
      return map.size;
    },
    clear: () => {
      map.clear();
    },
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => Array.from(map.keys())[index] ?? null,
    removeItem: (key: string) => {
      map.delete(key);
    },
    setItem: (key: string, value: string) => {
      setCalls += 1;
      map.set(key, value);
    },
  };
  return {
    storage,
    getSetCalls: () => setCalls,
  };
}

describe("windowStorageIsolation", () => {
  test("main window reads, deduplicates writes, and removes persisted UI state", () => {
    const { storage, getSetCalls } = createMemoryStorage();
    const scoped = createWindowScopedStorage(() => false, () => storage);

    expect(scoped.getItem("qioqio-ui-v2")).toBeNull();

    const payload = JSON.stringify({ state: { page: "settings" }, version: 0 });
    scoped.setItem("qioqio-ui-v2", payload);
    expect(scoped.getItem("qioqio-ui-v2")).toBe(payload);
    expect(getSetCalls()).toBe(1);

    // Identical write is deduplicated
    scoped.setItem("qioqio-ui-v2", payload);
    expect(getSetCalls()).toBe(1);

    scoped.removeItem("qioqio-ui-v2");
    expect(scoped.getItem("qioqio-ui-v2")).toBeNull();
  });

  test("secondary/menubar window never reads or overwrites main window persisted state", () => {
    const mainPayload = JSON.stringify({ state: { page: "settings", networkTab: "access" }, version: 0 });
    const staleMenubarPayload = JSON.stringify({
      state: { page: "diagnostics", networkTab: "diagnostics" },
      version: 0,
    });
    const { storage, getSetCalls } = createMemoryStorage({
      "qioqio-ui-v2": mainPayload,
    });
    const menubarStorage = createWindowScopedStorage(() => true, () => storage);

    expect(menubarStorage.getItem("qioqio-ui-v2")).toBeNull();

    menubarStorage.setItem("qioqio-ui-v2", staleMenubarPayload);
    menubarStorage.removeItem("qioqio-ui-v2");

    expect(getSetCalls()).toBe(0);
    expect(storage.getItem("qioqio-ui-v2")).toBe(mainPayload);
  });
});
