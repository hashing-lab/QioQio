import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { QueueTray } from "../components/shared/QueueTray";

it("preserves queue text scale, action targets and read-only presentation", () => {
  const messages = ["one", "two"].map((id) => ({ id, text: id, chip_count: 0 }));
  const onAction = vi.fn();
  const view = render(<QueueTray messages={messages} canInteract onAction={onAction} />);
  const rows = screen.getByRole("region").children;
  expect(Array.from(rows, r => r.querySelector("[title]")?.textContent)).toEqual(["one", "two"]);
  for (const row of rows) expect(row.classList.contains("text-[length:var(--qio-font-xs)]")).toBe(true);
  const buttons = within(rows[1] as HTMLElement).getAllByRole("button");
  buttons.forEach(b => fireEvent.click(b));
  fireEvent.click(screen.getByRole("button", { name: /Clear|清空/ }));
  expect(onAction.mock.calls).toEqual([["send_now", "two"], ["remove", "two"], ["clear", null]]);
  view.rerender(<QueueTray messages={messages} canInteract={false} onAction={onAction} />);
  expect(screen.queryAllByRole("button")).toHaveLength(0);
  expect(screen.getByRole("region").children).toHaveLength(2);
});
