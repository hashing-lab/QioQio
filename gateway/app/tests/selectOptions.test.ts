import { describe, expect, test } from "bun:test";
import {
  computeDropdownPlacement,
  findTypeaheadOptionIndex,
  getNextOptionIndex,
  inferOptionSemanticTone,
  type DropdownOptionItem,
} from "../src/core/selectOptions";

describe("selectOptions", () => {
  test("computeDropdownPlacement opens downward with sufficient space and clamps horizontally", () => {
    const placement = computeDropdownPlacement({
      triggerRect: { top: 100, bottom: 132, left: 1320, right: 1420, width: 100, height: 32 },
      viewportWidth: 1440,
      viewportHeight: 900,
      optionCount: 4,
    });

    expect(placement.placement).toBe("bottom");
    expect(placement.top).toBe(138);
    expect(placement.left + placement.minWidth).toBeLessThanOrEqual(1432);
    expect(placement.minWidth).toBeGreaterThanOrEqual(168);
  });

  test("computeDropdownPlacement flips upward when near bottom of viewport", () => {
    const placement = computeDropdownPlacement({
      triggerRect: { top: 820, bottom: 852, left: 200, right: 380, width: 180, height: 32 },
      viewportWidth: 1440,
      viewportHeight: 900,
      optionCount: 6,
    });

    expect(placement.placement).toBe("top");
    expect(placement.top).toBeLessThan(820);
  });

  test("getNextOptionIndex skips disabled options and wraps cleanly", () => {
    const items: DropdownOptionItem[] = [
      { value: "a", label: "Alpha" },
      { value: "b", label: "Beta", disabled: true },
      { value: "c", label: "Gamma" },
    ];

    expect(getNextOptionIndex(items, 0, "next")).toBe(2);
    expect(getNextOptionIndex(items, 2, "next")).toBe(0);
    expect(getNextOptionIndex(items, 0, "prev")).toBe(2);
    expect(getNextOptionIndex(items, -1, "first")).toBe(0);
    expect(getNextOptionIndex(items, -1, "last")).toBe(2);
  });

  test("findTypeaheadOptionIndex matches prefix first then substring while skipping disabled items", () => {
    const items: DropdownOptionItem[] = [
      { value: "all", label: "All Status" },
      { value: "ok", label: "200 OK" },
      { value: "err", label: "502 Error", disabled: true },
      { value: "conflict", label: "Conflicted" },
    ];

    expect(findTypeaheadOptionIndex(items, "con", 0)).toBe(3);
    expect(findTypeaheadOptionIndex(items, "ok", 0)).toBe(1);
    expect(findTypeaheadOptionIndex(items, "502", 0)).toBe(-1);
  });

  test("inferOptionSemanticTone classifies status options cleanly without tinting all-filter", () => {
    expect(inferOptionSemanticTone("all", "全部状态")).toBeNull();
    expect(inferOptionSemanticTone("200", "成功 (200)")).toBe("success");
    expect(inferOptionSemanticTone("429", "限流 (429)")).toBe("warning");
    expect(inferOptionSemanticTone("5xx", "错误 (5xx)")).toBe("error");
    expect(inferOptionSemanticTone("bypassed", "已绕过")).toBe("muted");
    expect(inferOptionSemanticTone("openai", "OpenAI")).toBeNull();
  });
});
