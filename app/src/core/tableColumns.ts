import { isMenubarWindow } from "@/lib/api/bridge";

export type TableColumnSpec = {
  id: string;
  label: string;
  defaultVisible?: boolean;
  hideable?: boolean;
  resizable?: boolean;
  fixedPx?: number;
  defaultWeight?: number;
  minPx?: number;
};

export type TableColumnPrefs = {
  visibility: Record<string, boolean>;
  weights: Record<string, number>;
};

const STORAGE_PREFIX = "qioqio-table-prefs-v1:";

export function isResizableColumn(col: TableColumnSpec): boolean {
  return col.resizable !== false && col.fixedPx == null;
}

export function defaultTablePrefs(specs: readonly TableColumnSpec[]): TableColumnPrefs {
  const visibility: Record<string, boolean> = {};
  const weights: Record<string, number> = {};
  for (const col of specs) {
    visibility[col.id] = col.hideable === false ? true : col.defaultVisible !== false;
    weights[col.id] = Math.max(1, col.defaultWeight ?? 100);
  }
  return { visibility, weights };
}

export function resolveVisibleColumns<T extends TableColumnSpec>(
  specs: readonly T[],
  visibility: Record<string, boolean>,
): T[] {
  const visible = specs.filter((c) => {
    if (c.hideable === false) return true;
    const explicit = visibility[c.id];
    return explicit !== undefined ? explicit : c.defaultVisible !== false;
  });

  const hasResizableSpec = specs.some(isResizableColumn);
  const hasVisibleResizable = visible.some(isResizableColumn);
  if (hasResizableSpec && !hasVisibleResizable) {
    const firstResizable = specs.find(isResizableColumn);
    if (firstResizable && !visible.some((c) => c.id === firstResizable.id)) {
      const result: T[] = [];
      for (const spec of specs) {
        if (spec.id === firstResizable.id || visible.some((v) => v.id === spec.id)) {
          result.push(spec);
        }
      }
      return result;
    }
  }
  return visible;
}

export function canHideColumn(
  specs: readonly TableColumnSpec[],
  visibility: Record<string, boolean>,
  colId: string,
): boolean {
  const target = specs.find((c) => c.id === colId);
  if (!target || target.hideable === false) return false;
  const current = resolveVisibleColumns(specs, visibility);
  const isCurrentlyVisible = current.some((c) => c.id === colId);
  if (!isCurrentlyVisible) return true;
  if (!isResizableColumn(target)) return true;
  const visibleResizableCount = current.filter(isResizableColumn).length;
  return visibleResizableCount > 1;
}

export function toggleColumnVisibility(
  specs: readonly TableColumnSpec[],
  visibility: Record<string, boolean>,
  colId: string,
): Record<string, boolean> {
  const target = specs.find((c) => c.id === colId);
  if (!target || target.hideable === false) return visibility;
  const current = resolveVisibleColumns(specs, visibility);
  const isCurrentlyVisible = current.some((c) => c.id === colId);
  if (isCurrentlyVisible && !canHideColumn(specs, visibility, colId)) {
    return visibility;
  }
  return {
    ...defaultTablePrefs(specs).visibility,
    ...visibility,
    [colId]: !isCurrentlyVisible,
  };
}

export function computeColumnWidths(
  visibleCols: readonly TableColumnSpec[],
  weights: Record<string, number>,
): Record<string, string> {
  const out: Record<string, string> = {};
  let totalFixedPx = 0;
  let totalWeight = 0;

  for (const col of visibleCols) {
    if (!isResizableColumn(col) && col.fixedPx != null) {
      totalFixedPx += Math.max(0, col.fixedPx);
    } else {
      totalWeight += Math.max(1, weights[col.id] ?? col.defaultWeight ?? 100);
    }
  }

  const safeWeightSum = Math.max(1, totalWeight);
  for (const col of visibleCols) {
    if (!isResizableColumn(col) && col.fixedPx != null) {
      out[col.id] = `${Math.max(0, col.fixedPx)}px`;
    } else {
      const w = Math.max(1, weights[col.id] ?? col.defaultWeight ?? 100);
      const ratio = w / safeWeightSum;
      out[col.id] =
        totalFixedPx > 0
          ? `calc((100% - ${totalFixedPx}px) * ${ratio.toFixed(6)})`
          : `${(ratio * 100).toFixed(4)}%`;
    }
  }
  return out;
}

export function resizeAdjacentColumns(params: {
  visibleCols: readonly TableColumnSpec[];
  weights: Record<string, number>;
  leftId: string;
  rightId: string;
  deltaPx: number;
  totalResizablePx: number;
}): Record<string, number> {
  const { visibleCols, weights, leftId, rightId, deltaPx, totalResizablePx } = params;
  const leftCol = visibleCols.find((c) => c.id === leftId);
  const rightCol = visibleCols.find((c) => c.id === rightId);
  if (!leftCol || !rightCol || !isResizableColumn(leftCol) || !isResizableColumn(rightCol)) {
    return weights;
  }

  const resizableCols = visibleCols.filter(isResizableColumn);
  const weightSum = resizableCols.reduce(
    (acc, col) => acc + Math.max(1, weights[col.id] ?? col.defaultWeight ?? 100),
    0,
  );
  const safeTotalPx = Math.max(40, totalResizablePx);
  const safeWeightSum = Math.max(1, weightSum);

  const leftWeight = Math.max(1, weights[leftId] ?? leftCol.defaultWeight ?? 100);
  const rightWeight = Math.max(1, weights[rightId] ?? rightCol.defaultWeight ?? 100);
  const pairWeight = leftWeight + rightWeight;

  const leftPx = (leftWeight / safeWeightSum) * safeTotalPx;
  const rightPx = (rightWeight / safeWeightSum) * safeTotalPx;
  const pairPx = leftPx + rightPx;
  if (pairPx <= 0) return weights;

  let minLeft = Math.max(24, leftCol.minPx ?? 48);
  let minRight = Math.max(24, rightCol.minPx ?? 48);
  if (minLeft + minRight > pairPx) {
    const scale = pairPx / (minLeft + minRight);
    minLeft *= scale;
    minRight *= scale;
  }

  const clampedDelta = Math.max(minLeft - leftPx, Math.min(rightPx - minRight, deltaPx));
  const nextLeftPx = leftPx + clampedDelta;
  const nextRightPx = rightPx - clampedDelta;

  return {
    ...weights,
    [leftId]: Math.max(0.5, pairWeight * (nextLeftPx / pairPx)),
    [rightId]: Math.max(0.5, pairWeight * (nextRightPx / pairPx)),
  };
}

export function loadTablePrefs(tableId: string, specs: readonly TableColumnSpec[]): TableColumnPrefs {
  const defaults = defaultTablePrefs(specs);
  if (typeof window === "undefined") return defaults;
  try {
    const raw = window.localStorage?.getItem(`${STORAGE_PREFIX}${tableId}`);
    if (!raw) return defaults;
    const parsed = JSON.parse(raw) as Partial<TableColumnPrefs> | null;
    if (!parsed || typeof parsed !== "object") return defaults;

    const visibility = { ...defaults.visibility };
    if (parsed.visibility && typeof parsed.visibility === "object") {
      for (const spec of specs) {
        if (spec.hideable === false) {
          visibility[spec.id] = true;
          continue;
        }
        const v = parsed.visibility[spec.id];
        if (typeof v === "boolean") visibility[spec.id] = v;
      }
    }

    const weights = { ...defaults.weights };
    if (parsed.weights && typeof parsed.weights === "object") {
      for (const spec of specs) {
        const w = parsed.weights[spec.id];
        if (typeof w === "number" && Number.isFinite(w) && w > 0) {
          weights[spec.id] = w;
        }
      }
    }

    return { visibility, weights };
  } catch {
    return defaults;
  }
}

export function saveTablePrefs(tableId: string, prefs: TableColumnPrefs): void {
  if (typeof window === "undefined") return;
  if (isMenubarWindow()) return;
  try {
    window.localStorage?.setItem(`${STORAGE_PREFIX}${tableId}`, JSON.stringify(prefs));
  } catch {
    /* ignore storage write failures */
  }
}
