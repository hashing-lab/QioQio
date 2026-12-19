import type { RemoteDiffFile } from "@qioqio/protocol";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { DiffViewer } from "../dom-widgets/DiffViewer";
import { MarkdownRenderer } from "../dom-widgets/MarkdownRenderer";

const SAMPLE_DIFF: RemoteDiffFile[] = [
  {
    id: "diff-1",
    path: "src/main.rs",
    status: "modified",
    added: 1,
    removed: 1,
    hunks: [
      {
        header: "@@ -1,2 +1,2 @@",
        lines: [
          { kind: "del", old_line: 1, new_line: null, content: "let x = 1;" },
          { kind: "add", old_line: null, new_line: 1, content: "let x = 2;" },
        ],
      },
    ],
  },
];

describe("dom-widgets pure serializable components", () => {
  it("renders DiffViewer and toggles Unified vs Side-by-Side", () => {
    render(<DiffViewer files={SAMPLE_DIFF} defaultViewMode="unified" allowSideBySide />);
    expect(screen.getByText("src/main.rs")).toBeInTheDocument();
    expect(screen.getByText("let x = 2;")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Side-by-Side" }));
    expect(screen.getByText("let x = 1;")).toBeInTheDocument();
    expect(screen.getByText("let x = 2;")).toBeInTheDocument();
  });

  it("renders MarkdownRenderer headings, links, and fenced code blocks", () => {
    render(
      <MarkdownRenderer markdown={"# Title\n\nCheck `foo` and [docs](https://qioqio.dev)\n\n```rust\nfn main() {}\n```"} />
    );
    expect(screen.getByText("Title")).toBeInTheDocument();
    expect(screen.getByText("foo")).toBeInTheDocument();
    const link = screen.getByRole("link", { name: "docs" });
    expect(link).toHaveAttribute("href", "https://qioqio.dev");
    expect(screen.getByText("fn main() {}")).toBeInTheDocument();
  });
});
