import type { ComponentProps } from "react";
import { render, fireEvent } from "@testing-library/react";
import { it, expect, vi } from "vitest";
import { WebTerminalDrawer } from "../components/terminal/WebTerminalDrawer";
vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
it("keeps the reading position until the viewport returns to its tail", () => {
  const draw = (output: string, threadId = "A", open = true) =>
    <WebTerminalDrawer open={open} threadId={threadId} role="admin" onClose={() => {}}
      terminal={{session: {status: "open", output}} as ComponentProps<typeof WebTerminalDrawer>["terminal"]} />;
  const r = render(draw("first"));
  const el = r.container.querySelector<HTMLDivElement>("div[tabindex='0']")!;
  let height = 80, content = 500, top = 0;
  const geometry = (node: HTMLElement) => Object.defineProperties(node, {
    clientHeight: {get: () => height}, scrollHeight: {get: () => content},
    scrollTop: {get: () => top, set: (n: number) => { top = Math.max(0, Math.min(n, content - height)); }},
  });
  geometry(el);
  r.rerender(draw("first measured"));
  el.scrollTop = 100;
  fireEvent.scroll(el);
  content += 100; height = 120;
  r.rerender(draw("first\nsecond"));
  expect(el.scrollTop).toBe(100);
  el.scrollTop = content - height;
  fireEvent.scroll(el);
  content += 80; height = 60;
  r.rerender(draw("first\nsecond\nthird"));
  expect(el.scrollTop).toBe(content - height);
  el.scrollTop = 100;
  fireEvent.scroll(el);
  height = 40; content += 70;
  r.rerender(draw("more"));
  expect(el.scrollTop).toBe(100);
  r.rerender(draw("new", "B"));
  expect(el.scrollTop).toBe(content - height);
  height += 100;
  el.scrollTop = content - height;
  fireEvent.scroll(el);
  content += 30;
  r.rerender(draw("appended after standalone resize", "B"));
  expect(el.scrollTop).toBe(content - height);
  const between = el.scrollTop + 5;
  height -= 35;
  el.scrollTop = between;
  fireEvent.scroll(el);
  content += 14;
  r.rerender(draw("appended while reading between old and new tail", "B"));
  expect(el.scrollTop).toBe(between);
  el.scrollTop = 100;
  r.rerender(draw("new", "B", false));
  const scroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollTop");
  let reopened = false;
  Object.defineProperty(HTMLElement.prototype, "scrollTop", {
    configurable: true, get: () => 0, set: () => { reopened = true; },
  });
  try {
    r.rerender(draw("new", "B"));
    expect(reopened).toBe(true);
  } finally {
    if (scroll) Object.defineProperty(HTMLElement.prototype, "scrollTop", scroll);
    else Reflect.deleteProperty(HTMLElement.prototype, "scrollTop");
  }
});
