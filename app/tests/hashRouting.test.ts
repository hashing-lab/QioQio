import { describe, expect, test } from "bun:test";
import { buildAppHash, parseAppHash } from "../src/core/hashRouting";

describe("hashRouting", () => {
  test("parses canonical top-level pages and default subtabs", () => {
    expect(parseAppHash("#home")).toEqual({ page: "home" });
    expect(parseAppHash("#settings")).toEqual({ page: "settings" });
    expect(parseAppHash("#agents")).toEqual({ page: "agents", subTab: "agents" });
    expect(parseAppHash("#capabilities")).toEqual({ page: "capabilities", subTab: "skills" });
    expect(parseAppHash("#routing")).toEqual({ page: "routing", subTab: "rules" });
    expect(parseAppHash("#diagnostics")).toEqual({ page: "diagnostics", subTab: "access" });
  });

  test("resolves legacy page aliases and subtab aliases", () => {
    expect(parseAppHash("#overview")).toEqual({ page: "home" });
    expect(parseAppHash("#requests/usage")).toEqual({ page: "traffic", subTab: "usage" });
    expect(parseAppHash("#network/config")).toEqual({ page: "diagnostics", subTab: "access" });
    expect(parseAppHash("#network/overview")).toEqual({ page: "diagnostics", subTab: "access" });
    expect(parseAppHash("#capabilities/overview")).toEqual({
      page: "capabilities",
      subTab: "skills",
    });
    expect(parseAppHash("#capabilities/extensions")).toEqual({
      page: "capabilities",
      subTab: "plugins",
    });
  });

  test("parses deep subtabs and falls back on unknown subtabs", () => {
    expect(parseAppHash("#diagnostics/diagnostics")).toEqual({
      page: "diagnostics",
      subTab: "diagnostics",
    });
    expect(parseAppHash("#capabilities/activity")).toEqual({
      page: "capabilities",
      subTab: "activity",
    });
    expect(parseAppHash("#/capabilities/conflicts")).toEqual({
      page: "capabilities",
      subTab: "conflicts",
    });
    expect(parseAppHash("#routing/extensions")).toEqual({
      page: "routing",
      subTab: "advanced",
      routingAdvancedTab: "extensions",
    });
    expect(parseAppHash("#routing/intent")).toEqual({
      page: "routing",
      subTab: "advanced",
      routingAdvancedTab: "intent",
    });
    expect(parseAppHash("#routing/explain")).toEqual({
      page: "routing",
      subTab: "advanced",
      routingAdvancedTab: "test",
    });
    expect(parseAppHash("#capabilities/nonexistent")).toEqual({
      page: "capabilities",
      subTab: "skills",
    });
  });

  test("returns null on empty or unknown top-level hash", () => {
    expect(parseAppHash("")).toBeNull();
    expect(parseAppHash("#")).toBeNull();
    expect(parseAppHash("#does-not-exist")).toBeNull();
  });

  test("builds minimal canonical hashes cleanly for roundtrips", () => {
    expect(buildAppHash("home")).toBe("#home");
    expect(buildAppHash("capabilities", "skills")).toBe("#capabilities");
    expect(buildAppHash("capabilities", "conflicts")).toBe("#capabilities/conflicts");
    expect(buildAppHash("routing", "advanced")).toBe("#routing/advanced");
    expect(buildAppHash("diagnostics", "access")).toBe("#diagnostics");
    expect(buildAppHash("diagnostics", "diagnostics")).toBe("#diagnostics/diagnostics");
    expect(buildAppHash("settings", "ignored")).toBe("#settings");
  });
});
