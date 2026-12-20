import type { ComponentProps } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ThreadDockPanel } from "../components/dock/ThreadDockPanel";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/dock/GitDiffDockTab", () => ({ GitDiffDockTab: () => null }));
type Props = ComponentProps<typeof ThreadDockPanel>;
const button = (name: string) => screen.getByRole("button", { name });

it("opens, focuses and closes real inspector sections without losing a file tab or source mode", () => {
  const snapshot = { thread: { id: "mock" }, diffs: [], timeline: [] } as unknown as Props["snapshot"];
  const dock = {
    openFile: { rel_path: "guide.md", content: "# Test guide", language: "markdown" },
    files: [], blackboard: [], tasks: [],
    listFiles: vi.fn(), refreshGitStatus: vi.fn(), closeFile: vi.fn(),
  } as unknown as Props["dock"];
  render(<ThreadDockPanel snapshot={snapshot} dock={dock} role="operator"/>);
  fireEvent.click(button("Files"));
  fireEvent.click(button("Source"));
  const fileTab = button("guide.md");
  const add = button("Open inspector section");
  fireEvent.click(add);
  const menu = within(screen.getByRole("group", { name: "Inspector options" }));
  expect(menu.getByRole("button", { name: "Diff" })).toHaveFocus();
  fireEvent.keyDown(menu.getByRole("button", { name: "Diff" }), { key: "Escape" });
  expect(add).toHaveFocus();
  fireEvent.click(add);
  fireEvent.click(within(screen.getByRole("group", { name: "Inspector options" })).getByRole("button", { name: "Logs" }));
  expect(button("Logs")).toHaveFocus();
  fireEvent.click(button("Close Logs section"), { detail: 0 });
  expect(button("Files")).toHaveFocus();
  expect(button("guide.md")).toBe(fileTab);
  expect(button("Source")).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(button("Close Files section"), { detail: 0 });
  expect(button("Diff")).toHaveFocus();
  fireEvent.click(button("Close Diff section"), { detail: 0 });
  expect(add).toHaveFocus();
  expect(screen.getByText("Use + to open an inspector section.")).toBeVisible();
  fireEvent.click(add);
  fireEvent.click(within(screen.getByRole("group", { name: "Inspector options" })).getByRole("button", { name: "Files" }));
  expect(button("guide.md")).toBe(fileTab);
  expect(button("Source")).toHaveAttribute("aria-pressed", "true");
  expect(dock.closeFile).not.toHaveBeenCalled();
});
