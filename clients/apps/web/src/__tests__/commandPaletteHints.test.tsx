import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { CommandPalette } from "../components/desktop/CommandPalette";

it("reveals only matching shortcut hints while their modifier is held", () => {
  vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperties(HTMLDialogElement.prototype, {
    showModal: { configurable: true, value() { this.open = true; } },
    close: { configurable: true, value() { this.open = false; } },
  });
  Element.prototype.scrollIntoView = vi.fn();
  const noop = vi.fn();
  render(<CommandPalette open threads={[]} onOpenChange={noop} onSelectThread={noop} onOpenNewThread={noop}
    onCycleWorkMode={noop} onToggleInspector={noop} onToggleToolLogs={noop} onCompactThread={noop} onCycleLayout={noop} />);
  const ctrl = screen.getByText("Ctrl+O");
  const shift = screen.getByText("Shift+Tab");
  expect(ctrl).toHaveAttribute("aria-hidden", "true");
  expect(shift).toHaveAttribute("aria-hidden", "true");
  fireEvent.keyDown(window, { key: "Control", ctrlKey: true });
  expect(ctrl).toHaveAttribute("aria-hidden", "false");
  expect(shift).toHaveAttribute("aria-hidden", "true");
  fireEvent.keyUp(window, { key: "Control" });
  expect(ctrl).toHaveAttribute("aria-hidden", "true");
  fireEvent.keyDown(window, { key: "Shift", shiftKey: true });
  expect(shift).toHaveAttribute("aria-hidden", "false");
  fireEvent.blur(window);
  expect(shift).toHaveAttribute("aria-hidden", "true");
});
