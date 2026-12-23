import type { ComponentProps, ReactNode } from "react";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DesktopSidebar } from "../components/desktop/DesktopSidebar";

vi.mock("../hooks/useThemeAndLocale", () => ({
  useUiPrefs: () => ({ t: (en: string) => en, theme: "light", locale: "en", setTheme: vi.fn(), toggleLocale: vi.fn() }),
  WEB_THEME_OPTIONS: [],
}));
vi.mock("../components/shared/ThreadRowMenu", () => ({
  ThreadRowMenu: ({ onStartRename }: { onStartRename: () => void }) => <button type="button" onClick={onStartRename}>Single conversation actions</button>,
}));
vi.mock("../components/ui/BrandMark", () => ({ QioQioWordmark: () => null }));
vi.mock("../components/ui/FloatingMenu", () => ({
  FloatingPopover: ({ trigger }: { trigger: (props: { open: boolean; toggle: () => void }) => ReactNode }) =>
    trigger({ open: false, toggle: () => {} }),
  BubbleDivider: () => null,
  BubbleMenuRow: () => null,
  BubbleSectionLabel: () => null,
}));

type Props = ComponentProps<typeof DesktopSidebar>;
const threads = [
  { id: "p", title: "Pinned conversation", project_name: "Example", pinned: true, last_activity_ms: 10 },
  { id: "b", title: "Zeta notes", project_name: "First", last_activity_ms: 9 },
  { id: "c", title: "Alpha notes", project_name: "Second", last_activity_ms: 8 },
  { id: "d", title: "Middle notes", project_name: "First", last_activity_ms: 5 },
  { id: "r", title: "Archived notes", project_name: "First", archived: true, last_activity_ms: 4 },
].map((thread) => ({ ...thread, pending_approval_count: 0, updated_at: "" })) as Props["threads"];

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

function fixture(items = threads) {
  const onSelectThread = vi.fn();
  const onUpdateThreadMeta = vi.fn<NonNullable<Props["onUpdateThreadMeta"]>>();
  const onDeleteThread = vi.fn();
  render(<DesktopSidebar threads={items} activeThreadId="p" canInteract
    onSelectThread={onSelectThread} onUpdateThreadMeta={onUpdateThreadMeta} onDeleteThread={onDeleteThread}
    onOpenNewThread={vi.fn()} onOpenSearch={vi.fn()} onCollapse={vi.fn()} />);
  return { onSelectThread, onUpdateThreadMeta, onDeleteThread };
}

const row = (name: string) => screen.getByRole("button", { name, exact: true });
function selectThrough(name: string) {
  fireEvent.click(row(name), { shiftKey: true });
}

it("selects the contiguous visible range across project grouping without opening or mutating conversations", () => {
  const { onSelectThread, onUpdateThreadMeta, onDeleteThread } = fixture();
  fireEvent.click(screen.getByRole("button", { name: /Archived/ }));
  expect(screen.getAllByRole("button", { name: "Single conversation actions" })).toHaveLength(5);
  selectThrough("Alpha notes");
  expect(onSelectThread).not.toHaveBeenCalled();
  expect(screen.getByRole("status")).toHaveTextContent("4 selected");
  for (const title of ["Pinned conversation", "Zeta notes", "Middle notes", "Alpha notes"]) {
    expect(row(title)).toHaveAttribute("aria-pressed", "true");
  }
  expect(row("Archived notes")).not.toHaveAttribute("aria-pressed", "true");
  expect(row("Pinned conversation")).toHaveAttribute("aria-current", "true");
  expect(row("Alpha notes")).not.toHaveAttribute("aria-current", "true");
  expect(screen.queryByRole("button", { name: "Single conversation actions" })).not.toBeInTheDocument();
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
  expect(onDeleteThread).not.toHaveBeenCalled();
});

it("clears with Escape or the visible clear button, and ordinary clicks still open one thread", () => {
  const { onSelectThread } = fixture();
  row("Middle notes").focus();
  fireEvent.keyDown(row("Middle notes"), { key: "Enter", shiftKey: true });
  expect(screen.getByRole("status")).toHaveTextContent("3 selected");
  fireEvent.keyDown(row("Middle notes"), { key: "Escape" });
  expect(screen.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
  expect(row("Middle notes")).toHaveFocus();
  expect(screen.getAllByRole("button", { name: "Single conversation actions" })).toHaveLength(4);

  selectThrough("Alpha notes");
  const clear = row("Clear selection");
  clear.focus();
  fireEvent.click(clear);
  expect(screen.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
  expect(row("Alpha notes")).toHaveFocus();

  selectThrough("Middle notes");
  fireEvent.click(row("Zeta notes"));
  expect(onSelectThread).toHaveBeenCalledExactlyOnceWith("b");
  expect(screen.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
});

it("does not retain the old range when visible order changes", () => {
  fixture();
  selectThrough("Alpha notes");
  expect(screen.getByRole("status")).toHaveTextContent("4 selected");
  const sort = row("Sort by title A-Z");
  expect(sort).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(sort);
  expect(sort).toHaveAttribute("aria-pressed", "true");
  expect(screen.queryByRole("button", { name: "Clear selection" })).not.toBeInTheDocument();
  selectThrough("Alpha notes");
  expect(screen.getByRole("status")).toHaveTextContent("2 selected");
  expect(row("Middle notes")).toHaveAttribute("aria-pressed", "false");
});

it("asks before batch archive, defaults to Cancel, and sends nothing on cancel or Escape", () => {
  const { onUpdateThreadMeta, onDeleteThread } = fixture();
  selectThrough("Alpha notes");
  const archive = row("Archive selected");
  fireEvent.click(archive);
  let dialog = screen.getByRole("alertdialog", { name: "Archive 4 conversations?" });
  expect(dialog).toHaveTextContent(/can restore/i);
  let cancel = within(dialog).getByRole("button", { name: "Cancel" });
  expect(cancel).toHaveFocus();
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
  fireEvent.keyDown(cancel, { key: "Escape" });
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(archive).toHaveFocus();
  expect(screen.getByText("4 selected")).toBeVisible();

  fireEvent.click(archive);
  dialog = screen.getByRole("alertdialog");
  cancel = within(dialog).getByRole("button", { name: "Cancel" });
  fireEvent.click(cancel);
  expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
  expect(onDeleteThread).not.toHaveBeenCalled();
});

it("archives only the confirmed range and reports sent and failed requests accurately", async () => {
  const { onUpdateThreadMeta, onDeleteThread } = fixture();
  onUpdateThreadMeta
    .mockResolvedValueOnce(true)
    .mockResolvedValueOnce(false)
    .mockRejectedValueOnce(new Error("synthetic connection loss"))
    .mockResolvedValueOnce(true);
  selectThrough("Alpha notes");
  fireEvent.click(row("Archive selected"));
  const confirm = within(screen.getByRole("alertdialog")).getByRole("button", { name: "Archive 4 conversations" });
  fireEvent.click(confirm);
  fireEvent.click(confirm);
  expect(await screen.findByText("Archive requests sent: 2. Archiving is not yet confirmed.")).toBeVisible();
  expect(screen.getByText("Could not send 2 archive requests.")).toBeVisible();
  expect(onUpdateThreadMeta.mock.calls).toEqual([
    ["p", { archived: true }],
    ["b", { archived: true }],
    ["d", { archived: true }],
    ["c", { archived: true }],
  ]);
  expect(onDeleteThread).not.toHaveBeenCalled();
});

it("opens the same confirmation from a selected row context menu and restores the row on Escape", () => {
  const { onUpdateThreadMeta, onDeleteThread } = fixture();
  selectThrough("Alpha notes");
  const selected = row("Middle notes");
  selected.focus();
  fireEvent.contextMenu(selected, { clientX: 100, clientY: 170 });
  const action = screen.getByRole("menuitem", { name: "Archive selected" });
  expect(action).toHaveFocus();
  fireEvent.keyDown(action, { key: "Escape" });
  expect(screen.queryByRole("menuitem", { name: "Archive selected" })).not.toBeInTheDocument();
  expect(selected).toHaveFocus();
  expect(screen.getByText("4 selected")).toBeVisible();

  fireEvent.keyDown(selected, { key: "F10", shiftKey: true });
  fireEvent.click(screen.getByRole("menuitem", { name: "Archive selected" }));
  const dialog = screen.getByRole("alertdialog", { name: "Archive 4 conversations?" });
  fireEvent.keyDown(within(dialog).getByRole("button", { name: "Cancel" }), { key: "Escape" });
  expect(selected).toHaveFocus();
  expect(screen.getByText("4 selected")).toBeVisible();
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
  expect(onDeleteThread).not.toHaveBeenCalled();
});

it("keeps approval and running states on their own conversation as selection changes", () => {
  const waiting = {...threads[0]!, pending_approval_count: 2, is_streaming: true};
  const running = {...threads[1]!, is_streaming: true};
  const idle = threads[2]!;
  const props = {threads:[waiting, running, idle], canInteract: true, onSelectThread:vi.fn(), onOpenNewThread:vi.fn(), onOpenSearch:vi.fn(), onCollapse:vi.fn()};
  const view = render(<DesktopSidebar {...props} activeThreadId={waiting.id} />);
  expect(row(waiting.title!)).toHaveAccessibleDescription("Pending approval");
  expect(row(waiting.title!).parentElement?.querySelector(".lucide-circle-help")).not.toBeNull();
  expect(row(running.title!)).toHaveAccessibleDescription("Running");
  expect(row(running.title!).parentElement?.querySelector('[title="Running"] .rounded-full')).not.toBeNull();
  expect(row(running.title!).querySelector('[title="Running"]')).toBeNull();
  expect(row(idle.title!)).not.toHaveAttribute("aria-describedby");
  view.rerender(<DesktopSidebar {...props} activeThreadId={idle.id} />);
  expect(row(idle.title!)).toHaveAttribute("aria-current", "true");
  expect(row(idle.title!)).not.toHaveAttribute("aria-describedby");
  expect(row(waiting.title!)).toHaveAccessibleDescription("Pending approval");
});

it("advertises the quick search shortcut on Search, not New Thread", () => {
  const onOpenSearch = vi.fn();
  const onOpenNewThread = vi.fn();
  render(<DesktopSidebar threads={threads} activeThreadId="p" canInteract
    onSelectThread={vi.fn()} onOpenSearch={onOpenSearch} onOpenNewThread={onOpenNewThread}
    onCollapse={vi.fn()} />);
  const search = screen.getByRole("button", { name: "Search", exact: true });
  const create = screen.getByRole("button", { name: "New Thread", exact: true });
  expect(search).toHaveAttribute("aria-keyshortcuts", "Control+K Meta+K");
  expect(create).not.toHaveAttribute("aria-keyshortcuts");
  fireEvent.click(search);
  expect(onOpenSearch).toHaveBeenCalledTimes(1);
  expect(onOpenNewThread).not.toHaveBeenCalled();
  fireEvent.click(create);
  expect(onOpenNewThread).toHaveBeenCalledTimes(1);
});

it("resizes the wide sidebar within the native range by keyboard", () => {
  const onWidthChange = vi.fn();
  render(<DesktopSidebar threads={threads} activeThreadId="p" canInteract width={264}
    onWidthChange={onWidthChange} onSelectThread={vi.fn()}
    onOpenNewThread={vi.fn()} onOpenSearch={vi.fn()} onCollapse={vi.fn()} />);
  const handle = screen.getByRole("separator", { name: "Resize session sidebar" });
  expect(handle.getAttribute("aria-valuenow")).toBe("264");
  fireEvent.keyDown(handle, { key: "ArrowRight" });
  fireEvent.keyDown(handle, { key: "Home" });
  fireEvent.keyDown(handle, { key: "End" });
  expect(onWidthChange.mock.calls).toEqual([[274], [210], [380]]);
});

it("folds individual project groups and excludes hidden rows from Shift selection", () => {
  const { onSelectThread, onUpdateThreadMeta } = fixture();
  const first = screen.getByRole("button", { name: "First" });
  first.focus();
  fireEvent.click(first);
  expect(first).toHaveFocus();
  expect(first).toHaveAttribute("aria-expanded", "false");
  expect(row("Alpha notes")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Zeta notes" })).toBeNull();
  selectThrough("Alpha notes");
  expect(screen.getByRole("status")).toHaveTextContent("2 selected");
  fireEvent.click(first);
  expect(first).toHaveAttribute("aria-expanded", "true");
  expect(row("Zeta notes")).toBeVisible();
  expect(screen.queryByRole("status")).toBeNull();
  expect(onSelectThread).not.toHaveBeenCalled();
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
});

it("does not submit or cancel an inline rename during Chinese IME preedit", () => {
  const { onUpdateThreadMeta } = fixture();
  fireEvent.click(screen.getAllByRole("button", { name: "Single conversation actions" })[0]!);
  const field = screen.getByRole("textbox", { name: "Conversation title" });
  expect(field).toHaveAttribute("placeholder", "Conversation title…");
  fireEvent.change(field, { target: { value: "新的会话名称" } });
  fireEvent.keyDown(field, { key: "Enter", isComposing: true });
  expect(onUpdateThreadMeta).not.toHaveBeenCalled();
  expect(field).toHaveFocus();
  fireEvent.keyDown(field, { key: "Escape", keyCode: 229 });
  expect(field).toHaveValue("新的会话名称");
  fireEvent.keyDown(field, { key: "Enter" });
  expect(onUpdateThreadMeta).toHaveBeenCalledExactlyOnceWith("p", { title: "新的会话名称" });
});

it("folds pinned conversations without including them in a visible Shift range", () => {
  const { onSelectThread } = fixture();
  const pinned = screen.getByRole("button", { name: "Pinned" });
  pinned.focus();
  fireEvent.click(pinned);
  expect(pinned).toHaveFocus();
  expect(pinned).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("button", { name: "Pinned conversation" })).toBeNull();
  // With the current pinned conversation hidden, the first visible Shift click anchors the range.
  selectThrough("Zeta notes");
  selectThrough("Alpha notes");
  expect(screen.getByRole("status")).toHaveTextContent("3 selected");
  expect(onSelectThread).not.toHaveBeenCalled();
  fireEvent.click(pinned);
  expect(pinned).toHaveAttribute("aria-expanded", "true");
  expect(row("Pinned conversation")).toBeVisible();
  expect(screen.queryByRole("status")).toBeNull();
});

it("orders archived conversations by latest activity rather than snapshot position", () => {
  const archived = threads.find((thread) => thread.archived)!;
  fixture([
    { ...archived, id: "old", title: "Older archived", last_activity_ms: 10 },
    { ...archived, id: "new", title: "Newer archived", last_activity_ms: 30 },
    { ...archived, id: "middle", title: "Middle archived", last_activity_ms: 20 },
  ]);
  fireEvent.click(screen.getByRole("button", { name: /Archived/ }));
  const labels = screen.getAllByRole("button", { name: /^(Older|Newer|Middle) archived$/ })
    .map((button) => button.textContent?.match(/(Older|Newer|Middle) archived/)?.[0]);
  expect(labels).toEqual(["Newer archived", "Middle archived", "Older archived"]);
});
