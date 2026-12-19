import type { ComponentProps } from "react";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ThreadRowMenu } from "../components/shared/ThreadRowMenu";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));

const cleanups: Array<() => void> = [];
beforeEach(() => {
  for (const method of ["showModal", "close"] as const) {
    const original = Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, method);
    Object.defineProperty(HTMLDialogElement.prototype, method, {
      configurable: true,
      value(this: HTMLDialogElement) {
        if (method === "showModal") this.setAttribute("open", "");
        else this.removeAttribute("open");
      },
    });
    cleanups.push(() => {
      if (original) Object.defineProperty(HTMLDialogElement.prototype, method, original);
      else Reflect.deleteProperty(HTMLDialogElement.prototype, method);
    });
  }
});
afterEach(() => {
  cleanup();
  cleanups.splice(0).forEach((restore) => restore());
});

type Props = ComponentProps<typeof ThreadRowMenu>;
function fixture(archived = false) {
  const props = {
    thread: { id: "synthetic-1", title: "设计笔记🙂", archived } as Props["thread"],
    canInteract: true,
    onToggleArchive: vi.fn(),
    onDelete: vi.fn(),
    onTogglePin: vi.fn(),
    onStartRename: vi.fn(),
  };
  const view = render(<ThreadRowMenu {...props} />);
  const trigger = screen.getByRole("button", { name: "Thread actions" });
  function choose(name: string) {
    trigger.focus();
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole("menuitem", { name, exact: true }));
  }
  return { ...props, props, view, trigger, choose };
}

it("requires explicit confirmation for archive and makes Escape a no-op", () => {
  const { choose, trigger, onToggleArchive, onDelete } = fixture();
  choose("Archive");
  expect(onToggleArchive).not.toHaveBeenCalled();
  const dialog = screen.getByRole("alertdialog", { name: "Archive conversation?" });
  expect(dialog).toHaveTextContent("设计笔记🙂");
  expect(dialog).toHaveTextContent(/restore it/i);
  const cancel = within(dialog).getByRole("button", { name: "Cancel" });
  expect(cancel).toHaveFocus();
  fireEvent.keyDown(cancel, { key: "Escape" });
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(trigger).toHaveFocus();
  expect(onToggleArchive).not.toHaveBeenCalled();
  expect(onDelete).not.toHaveBeenCalled();

  choose("Archive");
  fireEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Archive" }));
  expect(onToggleArchive).toHaveBeenCalledTimes(1);
  expect(onDelete).not.toHaveBeenCalled();
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
});

it("deletes only after a named permanent confirmation, with a dedicated Cancel", () => {
  const { choose, trigger, onDelete, onToggleArchive } = fixture();
  choose("Delete");
  const dialog = screen.getByRole("alertdialog", { name: "Delete conversation?" });
  expect(dialog).toHaveTextContent("设计笔记🙂");
  expect(dialog).toHaveTextContent(/cannot be undone/i);
  expect(onDelete).not.toHaveBeenCalled();
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
  expect(trigger).toHaveFocus();
  expect(onDelete).not.toHaveBeenCalled();
  choose("Delete");
  fireEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Delete permanently" }));
  expect(onDelete).toHaveBeenCalledTimes(1);
  expect(onToggleArchive).not.toHaveBeenCalled();
});

it("restores an archived conversation without destructive confirmation", () => {
  const { choose, onToggleArchive, onDelete } = fixture(true);
  choose("Restore");
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(onToggleArchive).toHaveBeenCalledTimes(1);
  expect(onDelete).not.toHaveBeenCalled();
});

it("discards an archive prompt if the conversation is already archived before confirmation", () => {
  const { view, choose, thread, props, onToggleArchive } = fixture();
  choose("Archive");
  expect(screen.getByRole("alertdialog")).toBeVisible();
  view.rerender(<ThreadRowMenu {...props} thread={{ ...thread, archived: true }} />);
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  view.rerender(<ThreadRowMenu {...props} thread={thread} />);
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(onToggleArchive).not.toHaveBeenCalled();
});
