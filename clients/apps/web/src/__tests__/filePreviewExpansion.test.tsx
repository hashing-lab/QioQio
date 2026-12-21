import { useState, type ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { DesktopInspector } from "../components/desktop/DesktopInspector";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/dock/GitDiffDockTab", () => ({ GitDiffDockTab: () => null }));
type Props = ComponentProps<typeof DesktopInspector>;

it("keeps the same file editor and draft on expand and Escape, and collapses on browse", () => {
  const snapshot = { thread: { id: "mock" }, diffs: [], timeline: [] } as unknown as Props["snapshot"];
  const dock = {
    openFile: { rel_path: "guide.md", content: "# Test guide", language: "markdown" },
    files: [], blackboard: [], tasks: [],
    listFiles: vi.fn(), refreshGitStatus: vi.fn(), closeFile: vi.fn(),
  } as unknown as Props["dock"];
  const cite = vi.fn();
  function Fixture() {
    const [expanded, setExpanded] = useState(false);
    return <>
      <main hidden={expanded}><textarea aria-label="Draft" defaultValue="未发送" /></main>
      <DesktopInspector snapshot={snapshot} dock={dock} role="operator" fileExpanded={expanded} onFileExpandedChange={setExpanded} onClose={() => {}} onReferenceFile={(path) => { cite(path); setExpanded(false); }} />
    </>;
  }
  render(<Fixture />);
  const draft = screen.getByRole("textbox", { name: "Draft" });
  fireEvent.click(screen.getByRole("button", { name: "Files" }));
  fireEvent.click(screen.getByRole("button", { name: "Source" }));
  const selected = screen.getByRole("button", { name: "guide.md" });
  const toggle = screen.getByRole("button", { name: "Open preview in main area" });
  toggle.focus();
  fireEvent.click(toggle);
  expect(draft).not.toBeVisible();
  expect(toggle).toHaveAccessibleName("Return to split view");
  expect(toggle).toHaveFocus();
  fireEvent.keyDown(toggle, { key: "Escape" });
  expect(screen.getByRole("textbox", { name: "Draft" })).toBe(draft);
  expect(draft).toHaveValue("未发送");
  expect(selected).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(toggle);
  fireEvent.click(screen.getByRole("button", { name: "Reference file in draft" }));
  expect(cite).toHaveBeenCalledExactlyOnceWith("guide.md");
  expect(draft).toBeVisible();
  expect(draft).toHaveValue("未发送");
  expect(selected).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(toggle);
  fireEvent.click(screen.getByRole("button", { name: "Browse files" }));
  expect(draft).toBeVisible();
  expect(screen.queryByRole("button", { name: "Return to split view" })).toBeNull();
});
