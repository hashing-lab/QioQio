import { describe, expect, test } from "bun:test";
import {
  canHideColumn,
  computeColumnWidths,
  defaultTablePrefs,
  loadTablePrefs,
  resizeAdjacentColumns,
  resolveVisibleColumns,
  saveTablePrefs,
  toggleColumnVisibility,
  type TableColumnSpec,
} from "../src/core/tableColumns";

const SAMPLE_SPECS: TableColumnSpec[] = [
  { id: "name", label: "Agent", hideable: false, defaultWeight: 40, minPx: 100 },
  { id: "strategy", label: "当前策略", defaultVisible: true, defaultWeight: 40, minPx: 80 },
  { id: "kind", label: "类型", defaultVisible: false, defaultWeight: 20, minPx: 56 },
  { id: "takeover", label: "接管", defaultVisible: true, resizable: false, fixedPx: 64 },
  { id: "actions", label: "操作", hideable: false, resizable: false, fixedPx: 40 },
];

describe("tableColumns", () => {
  test("defaultTablePrefs & resolveVisibleColumns respect defaults and hideable:false", () => {
    const prefs = defaultTablePrefs(SAMPLE_SPECS);
    expect(prefs.visibility).toEqual({
      name: true,
      strategy: true,
      kind: false,
      takeover: true,
      actions: true,
    });

    const visible = resolveVisibleColumns(SAMPLE_SPECS, prefs.visibility);
    expect(visible.map((c) => c.id)).toEqual(["name", "strategy", "takeover", "actions"]);

    // Even if someone forces name=false in storage, hideable:false keeps it visible
    const forced = resolveVisibleColumns(SAMPLE_SPECS, {
      name: false,
      strategy: true,
      kind: false,
      takeover: false,
      actions: false,
    });
    expect(forced.map((c) => c.id)).toEqual(["name", "strategy", "actions"]);
  });

  test("never hides the last remaining resizable column or non-hideable column", () => {
    const onlyOneResizableSpecs: TableColumnSpec[] = [
      { id: "main", label: "Main", defaultVisible: true, defaultWeight: 100 },
      { id: "fixed", label: "Fixed", resizable: false, fixedPx: 48 },
    ];
    expect(canHideColumn(onlyOneResizableSpecs, { main: true, fixed: true }, "main")).toBe(false);
    const unchanged = toggleColumnVisibility(onlyOneResizableSpecs, { main: true, fixed: true }, "main");
    expect(unchanged.main).toBe(true);

    // Sample specs: name is hideable:false so strategy can still be hidden because name remains resizable
    expect(canHideColumn(SAMPLE_SPECS, { name: true, strategy: true }, "name")).toBe(false);
    expect(canHideColumn(SAMPLE_SPECS, { name: true, strategy: true }, "strategy")).toBe(true);
    const afterToggle = toggleColumnVisibility(SAMPLE_SPECS, { name: true, strategy: true, kind: false }, "kind");
    expect(afterToggle.kind).toBe(true);
  });

  test("computeColumnWidths combines fixed px and proportional calc expressions", () => {
    const prefs = defaultTablePrefs(SAMPLE_SPECS);
    const visible = resolveVisibleColumns(SAMPLE_SPECS, prefs.visibility);
    const widths = computeColumnWidths(visible, prefs.weights);
    expect(widths.takeover).toBe("64px");
    expect(widths.actions).toBe("40px");
    expect(widths.name).toBe("calc((100% - 104px) * 0.500000)");
    expect(widths.strategy).toBe("calc((100% - 104px) * 0.500000)");

    const noFixedWidths = computeColumnWidths(
      [
        { id: "a", label: "A", defaultWeight: 25 },
        { id: "b", label: "B", defaultWeight: 75 },
      ],
      { a: 25, b: 75 },
    );
    expect(noFixedWidths.a).toBe("25.0000%");
    expect(noFixedWidths.b).toBe("75.0000%");
  });

  test("resizeAdjacentColumns updates adjacent weights proportionally and clamps minPx", () => {
    const visible = resolveVisibleColumns(SAMPLE_SPECS, {
      name: true,
      strategy: true,
      kind: false,
      takeover: true,
      actions: true,
    });
    const next = resizeAdjacentColumns({
      visibleCols: visible,
      weights: { name: 40, strategy: 40 },
      leftId: "name",
      rightId: "strategy",
      deltaPx: 50,
      totalResizablePx: 400,
    });
    expect(next.name + next.strategy).toBeCloseTo(80, 6);
    expect(next.name).toBeCloseTo(50, 4);
    expect(next.strategy).toBeCloseTo(30, 4);

    // Extreme positive drag clamps right column to minPx=80 out of 400px
    const clamped = resizeAdjacentColumns({
      visibleCols: visible,
      weights: { name: 40, strategy: 40 },
      leftId: "name",
      rightId: "strategy",
      deltaPx: 300,
      totalResizablePx: 400,
    });
    expect(clamped.strategy).toBeCloseTo(16, 4); // 80 / 400 * 80 = 16
    expect(clamped.name).toBeCloseTo(64, 4);
  });

  test("loadTablePrefs and saveTablePrefs roundtrip and respect menubar window isolation", () => {
    const store = new Map<string, string>();
    const prevWindow = (globalThis as { window?: unknown }).window;
    try {
      (globalThis as { window: unknown }).window = {
        location: { search: "" },
        localStorage: {
          getItem: (k: string) => store.get(k) ?? null,
          setItem: (k: string, v: string) => {
            store.set(k, v);
          },
        },
      };

      saveTablePrefs("test-table", {
        visibility: { name: true, strategy: false, kind: true },
        weights: { name: 60, kind: 30 },
      });
      const loaded = loadTablePrefs("test-table", SAMPLE_SPECS);
      expect(loaded.visibility.kind).toBe(true);
      expect(loaded.visibility.strategy).toBe(false);
      expect(loaded.visibility.name).toBe(true);
      expect(loaded.weights.name).toBe(60);

      // Menubar window should not overwrite persisted preferences
      (globalThis as { window: { location: { search: string } } }).window.location.search =
        "?window=menubar";
      saveTablePrefs("test-table", {
        visibility: { name: true, strategy: true, kind: false },
        weights: { name: 40, strategy: 40 },
      });
      expect(loadTablePrefs("test-table", SAMPLE_SPECS).visibility.kind).toBe(true);
    } finally {
      (globalThis as { window?: unknown }).window = prevWindow;
    }
  });
});
