export interface DropdownOptionItem {
  value: string;
  label: string;
  disabled?: boolean;
  group?: string;
}

export interface TriggerRect {
  top: number;
  bottom: number;
  left: number;
  right: number;
  width: number;
  height: number;
}

export interface DropdownPlacement {
  top: number;
  left: number;
  minWidth: number;
  maxHeight: number;
  placement: "bottom" | "top";
}

const VIEWPORT_PADDING = 8;
const MENU_GAP = 6;
const MAX_MENU_HEIGHT = 272;

export function computeDropdownPlacement(params: {
  triggerRect: TriggerRect;
  viewportWidth: number;
  viewportHeight: number;
  optionCount: number;
  hasGroups?: boolean;
}): DropdownPlacement {
  const { triggerRect, viewportWidth, viewportHeight, optionCount, hasGroups = false } = params;
  const estimatedHeight = Math.min(
    MAX_MENU_HEIGHT,
    Math.max(44, optionCount * 32 + (hasGroups ? 26 : 0) + 12),
  );

  const spaceBelow = viewportHeight - triggerRect.bottom - VIEWPORT_PADDING - MENU_GAP;
  const spaceAbove = triggerRect.top - VIEWPORT_PADDING - MENU_GAP;

  const openUpward = spaceBelow < estimatedHeight && spaceAbove > spaceBelow;
  const placement: "bottom" | "top" = openUpward ? "top" : "bottom";

  const availableVertical = Math.max(120, openUpward ? spaceAbove : spaceBelow);
  const maxHeight = Math.min(MAX_MENU_HEIGHT, availableVertical);
  const resolvedHeight = Math.min(estimatedHeight, maxHeight);

  const rawMinWidth = Math.max(triggerRect.width, 168);
  const maxAllowedWidth = Math.max(140, viewportWidth - VIEWPORT_PADDING * 2);
  const minWidth = Math.min(rawMinWidth, maxAllowedWidth);

  let left = triggerRect.left;
  if (left + minWidth > viewportWidth - VIEWPORT_PADDING) {
    left = Math.max(VIEWPORT_PADDING, triggerRect.right - minWidth);
  }
  if (left < VIEWPORT_PADDING) {
    left = VIEWPORT_PADDING;
  }

  const top =
    placement === "bottom"
      ? Math.min(viewportHeight - VIEWPORT_PADDING - resolvedHeight, triggerRect.bottom + MENU_GAP)
      : Math.max(VIEWPORT_PADDING, triggerRect.top - MENU_GAP - resolvedHeight);

  return {
    top: Math.round(top),
    left: Math.round(left),
    minWidth: Math.round(minWidth),
    maxHeight: Math.round(maxHeight),
    placement,
  };
}

export function getNextOptionIndex(
  items: DropdownOptionItem[],
  currentIndex: number,
  direction: "next" | "prev" | "first" | "last",
): number {
  const enabledIndices: number[] = [];
  for (let i = 0; i < items.length; i++) {
    if (!items[i].disabled) enabledIndices.push(i);
  }
  if (enabledIndices.length === 0) return -1;

  if (direction === "first") return enabledIndices[0];
  if (direction === "last") return enabledIndices[enabledIndices.length - 1];

  const pos = enabledIndices.indexOf(currentIndex);
  if (pos === -1) {
    return direction === "next" ? enabledIndices[0] : enabledIndices[enabledIndices.length - 1];
  }

  if (direction === "next") {
    return enabledIndices[(pos + 1) % enabledIndices.length];
  }
  return enabledIndices[(pos - 1 + enabledIndices.length) % enabledIndices.length];
}

export function findTypeaheadOptionIndex(
  items: DropdownOptionItem[],
  query: string,
  startIndex: number,
): number {
  const normalized = query.trim().toLowerCase();
  if (!normalized || items.length === 0) return -1;

  const total = items.length;
  const offset = startIndex >= 0 ? startIndex : 0;

  for (let step = 0; step < total; step++) {
    const idx = (offset + step) % total;
    const item = items[idx];
    if (!item.disabled && item.label.toLowerCase().startsWith(normalized)) {
      return idx;
    }
  }
  for (let step = 0; step < total; step++) {
    const idx = (offset + step) % total;
    const item = items[idx];
    if (!item.disabled && item.label.toLowerCase().includes(normalized)) {
      return idx;
    }
  }
  return -1;
}

export type OptionSemanticTone = "success" | "warning" | "error" | "muted" | null;

export function inferOptionSemanticTone(value: string, label: string): OptionSemanticTone {
  const v = value.trim().toLowerCase();
  const l = label.trim().toLowerCase();

  if (v === "all" || v === "" || l.startsWith("all ") || l.startsWith("全部")) {
    return null;
  }

  if (
    v === "5xx" ||
    v === "error" ||
    v === "failed" ||
    v === "disconnected" ||
    l.includes("5xx") ||
    l.includes("错误") ||
    l.includes("异常")
  ) {
    return "error";
  }

  if (
    v === "429" ||
    v === "conflict" ||
    v === "degraded" ||
    v === "recovering" ||
    v === "warning" ||
    l.includes("429") ||
    l.includes("限流") ||
    l.includes("冲突") ||
    l.includes("降级")
  ) {
    return "warning";
  }

  if (
    v === "200" ||
    v === "ok" ||
    v === "enabled" ||
    v === "connected" ||
    v === "active" ||
    v === "healthy" ||
    l.includes("200") ||
    l.includes("成功") ||
    l.includes("已启用") ||
    l.includes("已连接")
  ) {
    return "success";
  }

  if (
    v === "disabled" ||
    v === "bypassed" ||
    v === "stopped" ||
    v === "offline" ||
    l.includes("已禁用") ||
    l.includes("已绕过") ||
    l.includes("已停止")
  ) {
    return "muted";
  }

  return null;
}
