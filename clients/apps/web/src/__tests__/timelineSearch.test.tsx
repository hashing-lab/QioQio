import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TimelineList, type TimelineListProps } from "../components/shared/TimelineList";

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: () => ({ getVirtualItems: () => [], getTotalSize: () => 0, scrollToIndex: () => {} }),
}));
vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("finds message bodies, excludes link destinations and restores keyboard focus", () => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  const noop = () => {};
  const items = [
    { id: "1", kind: "user_message", text: "label label" },
    { id: "2", kind: "assistant_turn", markdown: "[label](https://hidden.invalid)" },
  ] as TimelineListProps["items"];
  render(<TimelineList items={items} isLoading={false} isMobile={false} role="viewer"
    onResolveApproval={noop} onAnswerQuestion={noop} onResolvePlan={noop} />);
  const region = screen.getByRole("region");
  region.focus();
  fireEvent.keyDown(region, { key: "f", ctrlKey: true });
  const box = screen.getByRole("searchbox");
  const count = within(screen.getByRole("search")).getByRole("status");
  fireEvent.change(box, { target: { value: "label" } });
  expect(count.textContent).toBe("1/2 messages");
  fireEvent.keyDown(box, { key: "Enter" });
  expect(count.textContent).toBe("2/2 messages");
  fireEvent.change(box, { target: { value: "hidden.invalid" } });
  expect(count.textContent).toBe("0/0 messages");
  fireEvent.keyDown(box, { key: "Escape" });
  expect(document.activeElement).toBe(region);
  fireEvent.click(screen.getByRole("button", { name: "Find messages" }));
  fireEvent.click(screen.getByRole("button", { name: "Close search" }));
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Find messages" }));
});
