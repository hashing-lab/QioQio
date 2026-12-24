import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ModelPickerPopover } from "../components/shared/ModelPickerPopover";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
afterEach(cleanup);

it("navigates visible rows including duplicate favorites, without hijacking composition", () => {
  const selected = vi.fn();
  const bubbled = vi.fn();
  const scrolled: Element[] = [];
  const old = Object.getOwnPropertyDescriptor(Element.prototype, "scrollIntoView");
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    configurable: true, value(this: Element) { scrolled.push(this); },
  });
  try {
    render(<div onKeyDown={bubbled}><ModelPickerPopover value="b" onChange={selected}
      models={[{ id: "a", label: "Alpha", provider: "Demo" }, { id: "b", label: "Beta", provider: "Demo" }]} /></div>);
    const trigger = screen.getByRole("button", { name: "Model" });
    trigger.focus();
    fireEvent.click(trigger);
    const input = screen.getByRole("searchbox");
    expect(input.tabIndex).toBe(0);
    expect(trigger.compareDocumentPosition(input) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Toggle favorite Beta" }));
    input.focus();
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229 });
    fireEvent.keyDown(input, { key: "ArrowDown", isComposing: true });
    expect(selected).not.toHaveBeenCalled();
    expect(scrolled).toHaveLength(0);
    for (const key of ["ArrowDown", "ArrowDown", "ArrowDown", "ArrowDown", "ArrowUp"])
      fireEvent.keyDown(input, { key });
    const beta = screen.getAllByRole("button", { name: "Beta" });
    const alpha = screen.getByRole("button", { name: "Alpha" });
    expect(scrolled).toEqual([beta[0], alpha, beta[1], beta[1], alpha]);
    fireEvent.keyDown(input, { key: "Enter" });
    expect(selected.mock.calls).toEqual([["a"]]);
    expect(document.activeElement).toBe(trigger);
    fireEvent.click(trigger);
    fireEvent.click(screen.getAllByRole("button", { name: "Beta" })[1]);
    expect(selected.mock.calls).toEqual([["a"], ["b"]]);
    fireEvent.click(trigger);
    const empty = screen.getByRole("searchbox");
    empty.focus();
    fireEvent.change(empty, { target: { value: "missing" } });
    bubbled.mockClear();
    fireEvent.keyDown(empty, { key: "Enter" });
    expect(bubbled).not.toHaveBeenCalled();
    expect(selected).toHaveBeenCalledTimes(2);
    fireEvent.keyDown(empty, { key: "Escape" });
    expect(document.activeElement).toBe(trigger);
  } finally {
    if (old) Object.defineProperty(Element.prototype, "scrollIntoView", old);
    else Reflect.deleteProperty(Element.prototype, "scrollIntoView");
  }
});
