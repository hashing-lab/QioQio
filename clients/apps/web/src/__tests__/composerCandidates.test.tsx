import type { ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { DesktopComposer } from "../components/desktop/DesktopComposer";

vi.mock("../adapters/createBrowserClient", () => ({
  DEFAULT_SLASH_COMMANDS: [
    { name: "clear", description: "Clear" },
    { name: "compare", description: "Compare" },
  ],
}));
vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/shared/ContextRingPopover", () => ({ ContextRingPopover: () => null }));
vi.mock("../components/shared/ModelPickerPopover", () => ({ ModelPickerPopover: () => null }));
vi.mock("../components/shared/QueueTray", () => ({ QueueTray: () => null }));
vi.mock("../components/ui/FloatingMenu", () => ({ FloatingSelect: () => null }));

type Props = ComponentProps<typeof DesktopComposer>;
const slash = { kind: "slash", query: "c", startOffset: 0, endOffset: 2 } as const;
const mention = { kind: "mention", query: "notes", startOffset: 3, endOffset: 9 } as const;

function fixture(trigger: Props["composer"]["trigger"] = slash, text = "/c 草稿🙂") {
  const submit = vi.fn();
  const applySlashCommand = vi.fn();
  const applyMention = vi.fn();
  const addChip = vi.fn();
  const navigateHistory = vi.fn();
  const props = {
    threadId: "example",
    role: "operator",
    activeThread: { snapshot: null },
    workspace: {
      catalog: null,
      searchEntries: [{ kind: "file", name: "notes.md", description: "Example document" }],
      searchWorkspaceEntries: vi.fn(),
    },
    composer: {
      trigger, text, chips: [], pills: [], submit, applySlashCommand, applyMention, addChip,
      navigateHistory, setText: vi.fn(), updateCursor: vi.fn(),
    },
  } as unknown as Props;
  const view = render(<DesktopComposer {...props} />);
  const input = screen.getByRole("textbox") as HTMLTextAreaElement;
  input.focus();
  return { props, view, input, submit, applySlashCommand, applyMention, addChip, navigateHistory };
}

describe("desktop Web composer candidates", () => {
  it("chooses the arrow-selected slash candidate once without submitting", () => {
    const { input, submit, applySlashCommand, navigateHistory } = fixture();
    fireEvent.keyDown(input, { key: "ArrowDown" });
    const selected = screen.getByRole("option", { name: /\/compare/ });
    expect(selected).toHaveAttribute("aria-selected", "true");
    expect(input).toHaveAttribute("aria-activedescendant", selected.id);
    fireEvent.keyDown(input, { key: "Enter" });
    fireEvent.keyDown(input, { key: "Enter", repeat: true });
    expect(applySlashCommand).toHaveBeenCalledExactlyOnceWith("compare");
    expect(submit).not.toHaveBeenCalled();
    expect(navigateHistory).not.toHaveBeenCalled();
    expect(input).toHaveFocus();
  });

  it("leaves IME alone, then Escape dismisses without changing the draft", () => {
    const { input, submit, applySlashCommand } = fixture();
    fireEvent.compositionStart(input);
    expect(fireEvent.keyDown(input, { key: "ArrowDown", isComposing: true })).toBe(true);
    expect(fireEvent.keyDown(input, { key: "Enter" })).toBe(true);
    expect(fireEvent.keyDown(input, { key: "Escape", isComposing: true })).toBe(true);
    fireEvent.compositionEnd(input);
    expect(applySlashCommand).not.toHaveBeenCalled();
    expect(submit).not.toHaveBeenCalled();
    expect(screen.getByRole("listbox")).toBeInTheDocument();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(input).toHaveValue("/c 草稿🙂");
    expect(input).toHaveFocus();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(submit).toHaveBeenCalledTimes(1);
  });

  it("accepts a file candidate on Enter without submitting, and pointer selection still works", () => {
    const key = fixture(mention, "看 @notes");
    fireEvent.keyDown(key.input, { key: "Enter" });
    expect(key.applyMention).toHaveBeenCalledExactlyOnceWith("notes.md");
    expect(key.addChip).toHaveBeenCalledTimes(1);
    expect(key.submit).not.toHaveBeenCalled();
    key.view.unmount();
    const pointer = fixture(mention, "看 @notes");
    fireEvent.click(screen.getByText("notes.md"));
    expect(pointer.applyMention).toHaveBeenCalledExactlyOnceWith("notes.md");
    expect(pointer.addChip).toHaveBeenCalledTimes(1);
    expect(pointer.submit).not.toHaveBeenCalled();
  });

  it("preserves the previous send rules when no candidate matches", () => {
    const { input, submit, applySlashCommand } = fixture({ ...slash, query: "zzzz" }, "/zzzz");
    expect(fireEvent.keyDown(input, { key: "Enter", shiftKey: true })).toBe(true);
    expect(submit).not.toHaveBeenCalled();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(submit).toHaveBeenCalledTimes(1);
    expect(applySlashCommand).not.toHaveBeenCalled();
  });
});

it("opens the existing reference workflow at the cursor without replacing the draft or sending", () => {
  const { props, input, submit } = fixture(null, "前文后文🙂");
  input.setSelectionRange(2, 2);
  fireEvent.click(screen.getByRole("button", { name: "Reference a workspace file or skill" }));
  expect(props.composer.setText).toHaveBeenCalledExactlyOnceWith("前文 @ 后文🙂", 4);
  expect(submit).not.toHaveBeenCalled();
});

it("shows shortcut hints only while Ctrl or Meta is held and clears them on blur", () => {
  const { input, submit } = fixture(null, "未发送🙂");
  const placeholder = "Message QioQio…";
  expect(input).toHaveAttribute("placeholder", placeholder);
  fireEvent.keyDown(input, { key: "Control", ctrlKey: true });
  expect(input.getAttribute("placeholder")).toContain("Shift+Enter");
  fireEvent.keyUp(input, { key: "Control", ctrlKey: false });
  expect(input).toHaveAttribute("placeholder", placeholder);
  fireEvent.keyDown(input, { key: "Meta", metaKey: true });
  expect(input.getAttribute("placeholder")).toContain("Shift+Enter");
  fireEvent.blur(window);
  expect(input).toHaveAttribute("placeholder", placeholder);
  expect(input).toHaveValue("未发送🙂");
  expect(submit).not.toHaveBeenCalled();
});

it("keeps workspace information outside the message card", () => {
  const { props, view, input, submit } = fixture(null, "草稿🙂");
  const activeThread = {
    snapshot: { thread: { project_name: "Example", project_branch: "demo", task_total: 3, task_done: 1 }, timeline: [] },
  } as unknown as Props["activeThread"];
  view.rerender(<DesktopComposer {...props} activeThread={activeThread} />);
  const project = screen.getByText("Example");
  const card = input.closest("[data-composer-surface]");
  const workspace = project.closest("[data-composer-workspace]");
  expect(card).not.toContainElement(project);
  expect(workspace).toContainElement(screen.getByText("demo"));
  expect(workspace).toContainElement(screen.getByText("1/3"));
  expect(input).toHaveValue("草稿🙂");
  expect(submit).not.toHaveBeenCalled();
});
