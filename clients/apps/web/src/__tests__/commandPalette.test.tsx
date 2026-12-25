import { useState } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { CommandPalette, type CommandPaletteProps } from "../components/desktop/CommandPalette";

const cleanups: Array<() => void> = [];

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  });
  const mockMethod = (target: object, key: string, value: unknown) => {
    const original = Object.getOwnPropertyDescriptor(target, key);
    Object.defineProperty(target, key, { configurable: true, writable: true, value });
    cleanups.push(() => {
      if (original) Object.defineProperty(target, key, original);
      else Reflect.deleteProperty(target, key);
    });
  };
  mockMethod(Element.prototype, "scrollIntoView", () => {});
  mockMethod(HTMLDialogElement.prototype, "showModal", function (this: HTMLDialogElement) {
    this.setAttribute("open", "");
  });
  mockMethod(HTMLDialogElement.prototype, "close", function (this: HTMLDialogElement) {
    this.removeAttribute("open");
  });
});

afterEach(() => {
  cleanup();
  cleanups.splice(0).forEach((restore) => restore());
  vi.unstubAllGlobals();
});

function fixture(threads = [{ id: "thread-1", title: "Product notes" }] as CommandPaletteProps["threads"]) {
  const selectedThread = vi.fn();
  const doNotRun = vi.fn();
  function Harness() {
    const [open, setOpen] = useState(false);
    return <>
      <textarea aria-label="Draft" defaultValue="草稿🙂" onKeyDown={(event) => {
        if (event.key === "F2") setOpen(true);
      }} />
      <button onClick={() => setOpen(true)}>Open search</button>
      <CommandPalette
        open={open} onOpenChange={setOpen}
        threads={threads}
        onSelectThread={selectedThread} onOpenNewThread={doNotRun} onCycleWorkMode={doNotRun}
        onToggleInspector={doNotRun} onToggleToolLogs={doNotRun} onCompactThread={doNotRun}
        onCycleLayout={doNotRun}
      />
    </>;
  }
  render(<Harness />);
  return { selectedThread, doNotRun };
}

it("dismisses a no-results search with Escape, restores the draft selection and clears the query", () => {
  const { selectedThread, doNotRun } = fixture();
  const draft = screen.getByRole("textbox", { name: "Draft" }) as HTMLTextAreaElement;
  draft.focus();
  draft.setSelectionRange(2, 4);
  fireEvent.keyDown(draft, { key: "F2" });
  const search = screen.getByRole("combobox");
  expect(search).toHaveFocus();
  fireEvent.change(search, { target: { value: "no-such-result" } });
  expect(screen.getByText("No matching results")).toBeVisible();
  fireEvent.keyDown(search, { key: "Escape", isComposing: true });
  expect(search).toBeVisible();
  fireEvent.keyDown(search, { key: "Escape" });
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
  expect(draft).toHaveFocus();
  expect(draft).toHaveValue("草稿🙂");
  expect([draft.selectionStart, draft.selectionEnd]).toEqual([2, 4]);
  expect(selectedThread).not.toHaveBeenCalled();
  expect(doNotRun).not.toHaveBeenCalled();
  fireEvent.keyDown(draft, { key: "F2" });
  expect(screen.getByRole("combobox")).toHaveValue("");
});

it("restores the mouse opener when dismissing from outside the card", () => {
  fixture();
  const opener = screen.getByRole("button", { name: "Open search" });
  opener.focus();
  fireEvent.click(opener);
  const search = screen.getByRole("combobox");
  expect(search).toHaveFocus();
  fireEvent.click(screen.getByRole("dialog"));
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
  expect(opener).toHaveFocus();
});

it("contains wheel defaults outside the result list without intercepting list scroll or browser zoom", () => {
  fixture();
  fireEvent.click(screen.getByRole("button", { name: "Open search" }));
  const dialog = screen.getByRole("dialog");
  const results = screen.getByRole("listbox");
  expect(fireEvent.wheel(dialog, { deltaY: 150 })).toBe(false);
  expect(fireEvent.wheel(results, { deltaY: 150 })).toBe(true);
  expect(fireEvent.wheel(dialog, { deltaY: 150, ctrlKey: true })).toBe(true);
});

it("ignores a dialog cancel while the search input is composing", () => {
  const { selectedThread, doNotRun } = fixture();
  fireEvent.click(screen.getByRole("button", { name: "Open search" }));
  const search = screen.getByRole("combobox");
  const dialog = screen.getByRole("dialog");
  fireEvent.compositionStart(search);
  fireEvent.keyDown(search, { key: "Enter", isComposing: true });
  fireEvent(dialog, new Event("cancel", { cancelable: true }));
  expect(search).toBeVisible();
  expect(search).toHaveFocus();
  expect(selectedThread).not.toHaveBeenCalled();
  expect(doNotRun).not.toHaveBeenCalled();
  fireEvent.compositionEnd(search);
  fireEvent(dialog, new Event("cancel", { cancelable: true }));
  expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
});

it("keeps archived threads out of recent results and identifies them when searched", () => {
  const threads = [
    ...Array.from({length: 32}, (_, i) => ({ id: `past-${i}`, title: `Past note ${i}`, project_name: "Alpha", archived: true, last_activity_ms: 100+i })),
    ...Array.from({length: 31}, (_, i) => ({ id: `active-${i}`, title: `Active note ${i}`, project_name: "Beta", last_activity_ms: i })),
  ] as CommandPaletteProps["threads"];
  const { selectedThread } = fixture(threads);
  fireEvent.click(screen.getByRole("button", { name: "Open search" }));
  expect(screen.queryByText("Past note 27")).toBeNull();
  expect(screen.queryByText("Active note 0")).toBeNull();
  const recent = screen.getAllByTitle(/^Active note/);
  expect(recent).toHaveLength(30);
  expect(recent[0]).toHaveTextContent("Active note 30");
  const search = screen.getByRole("combobox");
  fireEvent.change(search, {target:{value:"Past note 27"}});
  const restored = screen.getByTitle("Past note 27").closest('[role="option"]')!;
  expect(restored).toHaveTextContent("Archived");
  expect(restored).toHaveTextContent("Alpha");
  expect(selectedThread).not.toHaveBeenCalled();
  fireEvent.click(restored);
  expect(selectedThread).toHaveBeenCalledExactlyOnceWith("past-27");
});

it("shows an empty result and restores matching threads when the query changes", async () => {
  fixture();
  fireEvent.click(screen.getByRole("button", { name: "Open search" }));
  const input = screen.getByRole("combobox");

  fireEvent.change(input, { target: { value: "zzz_unmatched_1298" } });
  expect(await screen.findByText("No matching results")).toBeVisible();
  expect(screen.queryAllByRole("option")).toHaveLength(0);

  fireEvent.change(input, { target: { value: "Product notes" } });
  expect(await screen.findByTitle("Product notes")).toBeVisible();
  expect(screen.queryByText("No matching results")).not.toBeInTheDocument();
});

it("ignores outer whitespace for matching, without changing the typed query or exposing archived recents", () => {
  const { selectedThread, doNotRun } = fixture([
    { id: "active", title: "Zebra notes", project_name: "Beta", archived: false, last_activity_ms: 3 },
    { id: "old", title: "归档记录", project_name: "Alpha", archived: true, last_activity_ms: 9 },
  ] as CommandPaletteProps["threads"]);
  fireEvent.click(screen.getByRole("button", { name: "Open search" }));
  const input = screen.getByRole("combobox");
  const enter = (value: string) => {
    fireEvent.change(input, { target: { value } });
    expect(input).toHaveValue(value);
  };
  enter("　   ");
  expect(screen.getByTitle("Zebra notes")).toBeVisible();
  expect(screen.queryByTitle("归档记录")).toBeNull();
  expect(screen.getByText("New Thread")).toBeVisible();
  enter("　归档记录   ");
  const hit = screen.getByTitle("归档记录").closest('[role="option"]')!;
  expect(hit).toHaveTextContent("Archived");
  expect(selectedThread).not.toHaveBeenCalled();
  fireEvent.click(hit);
  expect(selectedThread).toHaveBeenCalledExactlyOnceWith("old");
  expect(doNotRun).not.toHaveBeenCalled();
});
