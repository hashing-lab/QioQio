import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { DiffViewer, type DiffViewerProps } from "../dom-widgets/DiffViewer";

it("shows the semantic file glyph independently of change status and keeps copying scoped to that file", async () => {
  const files = [
    { id: "doc", path: "docs/README.md", status: "modified", added: 1, removed: 0, hunks: [] },
    { id: "image", path: "assets/example.png", status: "added", added: 0, removed: 0, hunks: [] },
  ] as DiffViewerProps["files"];
  const writeText = vi.fn().mockResolvedValue(undefined);
  const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: {writeText} });
  try {
    render(<DiffViewer files={files}/>);
    for (const [path, icon, status] of [["docs/README.md","file-text","Modified"],["assets/example.png","file-image","Added"]]) {
      const row = screen.getByTitle(path).parentElement!;
      expect(row.querySelector(`svg.lucide-${icon}`)?.getAttribute("aria-hidden")).toBe("true");
      expect(row.querySelector(`[title="${status}"]`)).toBeTruthy();
    }
    fireEvent.click(screen.getByRole("button", {name:"Copy diff for assets/example.png"}));
    await waitFor(() => expect(screen.getByText("Diff copied.")).toBeTruthy());
    expect(writeText).toHaveBeenCalledExactlyOnceWith("--- a/assets/example.png\n+++ b/assets/example.png");
  } finally {
    if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});
