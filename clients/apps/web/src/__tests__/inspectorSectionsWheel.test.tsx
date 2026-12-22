import type { ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ThreadDockPanel } from "../components/dock/ThreadDockPanel";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));

it("scrolls overflowing inspector tabs with a wheel without stealing zoom, horizontal gestures or edge events", () => {
  const dock = { blackboard: [], tasks: [] } as unknown as ComponentProps<typeof ThreadDockPanel>["dock"];
  render(<ThreadDockPanel snapshot={null} dock={dock} role={null} />);
  const strip = screen.getByRole("group", { name: "Inspector sections" });
  Object.defineProperties(strip, {clientWidth: {value: 100}, scrollWidth: {value: 350, configurable: true}});
  const wheel = (init: WheelEventInit) => {
    const event = new WheelEvent("wheel", {cancelable: true, bubbles: true, ...init});
    fireEvent(strip, event);
    return event.defaultPrevented;
  };
  expect(wheel({deltaY: 2, deltaMode: 1})).toBe(true);
  expect(strip.scrollLeft).toBe(32);
  expect(wheel({deltaY: 1, deltaMode: 2})).toBe(true);
  expect(strip.scrollLeft).toBe(132);
  for (const init of [{ctrlKey:true}, {shiftKey:true}, {altKey:true}, {metaKey:true}, {deltaX:30}])
    expect(wheel({deltaY:15, ...init})).toBe(false);
  expect(strip.scrollLeft).toBe(132);
  expect(wheel({deltaY:300})).toBe(true);
  expect(strip.scrollLeft).toBe(250);
  expect(wheel({deltaY:5})).toBe(false);
  expect(wheel({deltaY:-400})).toBe(true);
  expect(wheel({deltaY:-4})).toBe(false);
  Object.defineProperty(strip, "scrollWidth", {value: 100});
  expect(wheel({deltaY:30})).toBe(false);
});
