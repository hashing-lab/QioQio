import { describe, expect, it } from "bun:test";
import {
  APPEARANCE_STORAGE_KEY,
  applyThemeToDom,
  isAppearance,
  readCachedAppearance,
  resolveTheme,
  writeCachedAppearance,
} from "../src/core/appearance";

function makeMemoryStorage(initial: Record<string, string> = {}) {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    getItem(key: string) {
      return map.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      map.set(key, value);
    },
  };
}

function makeFakeRoot() {
  const classes = new Set<string>();
  const dataset: Record<string, string> = {};
  return {
    classes,
    dataset,
    classList: {
      toggle(name: string, force?: boolean) {
        if (force === undefined) {
          if (classes.has(name)) {
            classes.delete(name);
            return false;
          }
          classes.add(name);
          return true;
        }
        if (force) classes.add(name);
        else classes.delete(name);
        return force;
      },
    },
  } as unknown as HTMLElement & { classes: Set<string>; dataset: Record<string, string> };
}

describe("appearance theme core", () => {
  it("validates supported appearance values including cream", () => {
    expect(isAppearance("system")).toBe(true);
    expect(isAppearance("light")).toBe(true);
    expect(isAppearance("dark")).toBe(true);
    expect(isAppearance("cream")).toBe(true);
    expect(isAppearance("sepia")).toBe(false);
    expect(isAppearance(null)).toBe(false);
  });

  it("resolves system, light, dark, and cream deterministically", () => {
    expect(resolveTheme("system", false)).toBe("light");
    expect(resolveTheme("system", true)).toBe("dark");
    expect(resolveTheme("light", true)).toBe("light");
    expect(resolveTheme("dark", false)).toBe("dark");
    expect(resolveTheme("cream", false)).toBe("cream");
    expect(resolveTheme("cream", true)).toBe("cream");
  });

  it("toggles .dark and .cream mutually exclusively with dataset.theme", () => {
    const root = makeFakeRoot();

    applyThemeToDom("cream", root);
    expect(root.classes.has("cream")).toBe(true);
    expect(root.classes.has("dark")).toBe(false);
    expect(root.dataset.theme).toBe("cream");

    applyThemeToDom("dark", root);
    expect(root.classes.has("dark")).toBe(true);
    expect(root.classes.has("cream")).toBe(false);
    expect(root.dataset.theme).toBe("dark");

    applyThemeToDom("light", root);
    expect(root.classes.has("dark")).toBe(false);
    expect(root.classes.has("cream")).toBe(false);
    expect(root.dataset.theme).toBe("light");
  });

  it("roundtrips cached appearance and ignores invalid stored values", () => {
    const storage = makeMemoryStorage();
    expect(readCachedAppearance(storage)).toBeNull();

    writeCachedAppearance("cream", storage, { skipMenubarGuard: true });
    expect(storage.getItem(APPEARANCE_STORAGE_KEY)).toBe("cream");
    expect(readCachedAppearance(storage)).toBe("cream");

    const invalidStorage = makeMemoryStorage({ [APPEARANCE_STORAGE_KEY]: "invalid-theme" });
    expect(readCachedAppearance(invalidStorage)).toBeNull();
  });
});
