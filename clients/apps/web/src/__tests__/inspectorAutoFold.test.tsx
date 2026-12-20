import { useRef, useState, type ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { DesktopInspector } from "../components/desktop/DesktopInspector";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/dock/GitDiffDockTab", () => ({ GitDiffDockTab: () => null }));

it("folds the last desktop inspector section, returns focus and reopens the same file in Source", () => {
  type Props = ComponentProps<typeof DesktopInspector>;
  const snapshot = { thread: { id: "mock" }, diffs: [], timeline: [] } as unknown as Props["snapshot"];
  const dock = {
    openFile: { rel_path: "guide.md", content: "# Test guide", language: "markdown" },
    files: [], blackboard: [], tasks: [],
    listFiles: vi.fn(), refreshGitStatus: vi.fn(), closeFile: vi.fn(),
  } as unknown as Props["dock"];
  function Fixture() {
    const [visible, setVisible] = useState(false);
    const toggle = useRef<HTMLButtonElement>(null);
    return <>
      <button ref={toggle} onClick={() => setVisible(!visible)}>Toggle Right Sidebar</button>
      <DesktopInspector snapshot={snapshot} dock={dock} role="operator" visible={visible}
        onClose={() => { setVisible(false); toggle.current?.focus(); }} />
    </>;
  }
  render(<Fixture />);
  const toggle = screen.getByRole("button", { name: "Toggle Right Sidebar" });
  expect(dock.refreshGitStatus).not.toHaveBeenCalled();
  fireEvent.click(toggle);
  fireEvent.click(screen.getByRole("button", { name: "Files" }));
  fireEvent.click(screen.getByRole("button", { name: "Source" }));
  const fileTab = screen.getByRole("button", { name: "guide.md" });
  fireEvent.click(screen.getByRole("button", { name: "Close Diff section" }));
  const closeLast = screen.getByRole("button", { name: "Close Files section" });
  closeLast.focus();
  fireEvent.click(closeLast, { detail: 0 });
  expect(toggle).toHaveFocus();
  expect(fileTab).not.toBeVisible();
  expect(dock.closeFile).not.toHaveBeenCalled();
  fireEvent.click(toggle);
  expect(screen.getByRole("button", { name: "guide.md" })).toBe(fileTab);
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.queryByRole("button", { name: "Close Diff section" })).toBeNull();
});
