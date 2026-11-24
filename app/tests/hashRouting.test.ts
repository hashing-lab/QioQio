import { describe, expect, test } from "bun:test";
import { buildAppHash, parseAppHash } from "../src/core/hashRouting";

describe("hashRouting", () => {
  test("parses canonical top-level pages and default subtabs", () => {
    expect(parseAppHash("#home")).toEqual({ page: "home" });
    expect(parseAppHash("#settings")).toEqual({ page: "settings" });
    expect(parseAppHash("#agents")).toEqual({ page: "agents", subTab: "agents" });
    expect(parseAppHash("#capabilities")).toEqual({ page: "capabilities", subTab: "overview" });
    expect(parseAppHash("#routing")).toEqual({ page: "routing", subTab: "rules" });
    expect(parseAppHash("#diagnostics")).toEqual({ page: "diagnostics", subTab: "overview" });
  });

  test("resolves legacy page aliases and capability subtab aliases", () => {
    expect(parseAppHash("#overview")).toEqual({ page: "home" });
    expect(parseAppHash("#requests/usage")).toEqual({ page: "traffic", subTab: "usage" });
    expect(parseAppHash("#network/config")).toEqual({ page: "diagnostics", subTab: "config" });
    expect(parseAppHash("#capabilities/extensions")).toEqual({
      page: "capabilities",
      subTab: "plugins",
    });
  });

  test("parses deep subtabs and falls back on unknown subtabs", () => {
    expect(parseAppHash("#/capabilities/conflicts")).toEqual({
      page: "capabilities",
      subTab: "conflicts",
    });
    expect(parseAppHash("#routing/extensions")).toEqual({
      page: "routing",
      subTab: "extensions",
    });
    expect(parseAppHash("#capabilities/nonexistent")).toEqual({
      page: "capabilities",
      subTab: "overview",
    });
  });

  test("returns null on empty or unknown top-level hash", () => {
    expect(parseAppHash("")).toBeNull();
    expect(parseAppHash("#")).toBeNull();
    expect(parseAppHash("#does-not-exist")).toBeNull();
  });

  test("builds minimal canonical hashes cleanly for roundtrips", () => {
    expect(buildAppHash("home")).toBe("#home");
    expect(buildAppHash("capabilities", "overview")).toBe("#capabilities");
    expect(buildAppHash("capabilities", "conflicts")).toBe("#capabilities/conflicts");
    expect(buildAppHash("routing", "extensions")).toBe("#routing/extensions");
    expect(buildAppHash("diagnostics", "config")).toBe("#diagnostics/config");
    expect(buildAppHash("settings", "ignored")).toBe("#settings");
  });
});
