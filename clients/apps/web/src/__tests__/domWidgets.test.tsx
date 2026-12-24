import type { RemoteDiffFile } from "@qioqio/protocol";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { DiffViewer } from "../dom-widgets/DiffViewer";
import { MarkdownRenderer } from "../dom-widgets/MarkdownRenderer";
import { ShikiCodeBlock } from "../dom-widgets/ShikiCodeBlock";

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

    const unified = screen.getByRole("button", { name: "Unified" });
    const split = screen.getByRole("button", { name: "Side-by-Side" });
    expect(unified).toHaveAttribute("aria-pressed", "true");
    expect(split).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(split);
    expect(unified).toHaveAttribute("aria-pressed", "false");
    expect(split).toHaveAttribute("aria-pressed", "true");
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

describe("clipboard feedback for preview widgets", () => {
  it.each(["diff", "code"] as const)("reports a failed %s copy and lets the user retry", async (kind) => {
    const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    const setClipboard = (clipboard: Pick<Clipboard, "writeText"> | undefined) =>
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: clipboard });
    try {
      setClipboard(undefined);
      const code = "let label = '样例';";
      if (kind === "diff") render(<DiffViewer files={SAMPLE_DIFF} />);
      else render(<ShikiCodeBlock code={code} />);
      const copy = screen.getByRole("button", { name: /^Copy (code|diff for)/ });

      await act(async () => { fireEvent.click(copy); });
      expect(await screen.findByText("Copy failed. Try again.")).toBeInTheDocument();
      expect(screen.queryByText("Copied")).not.toBeInTheDocument();

      const writeText = vi.fn()
        .mockRejectedValueOnce(new Error("clipboard denied"))
        .mockResolvedValueOnce(undefined);
      setClipboard({ writeText });
      await act(async () => { fireEvent.click(copy); });
      expect(writeText).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("status")).toHaveTextContent("Copy failed. Try again.");
      expect(screen.queryByText("Copied")).not.toBeInTheDocument();
      await act(async () => { fireEvent.click(copy); });
      expect(screen.getByText("Copied")).toBeInTheDocument();
      expect(writeText).toHaveBeenLastCalledWith(kind === "diff"
        ? "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,2 @@\n-let x = 1;\n+let x = 2;"
        : code);
    } finally {
      if (original) Object.defineProperty(navigator, "clipboard", original);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });
});

it("exposes named, keyboard-reachable code and diff viewports", () => {
  render(<>
    <DiffViewer files={SAMPLE_DIFF} defaultViewMode="side-by-side" />
    <ShikiCodeBlock code={"let column = 'end';"} language="rust" />
  </>);
  const diff = screen.getByRole("region", { name: "Diff for src/main.rs" });
  const code = screen.getByRole("region", { name: "rust code" });
  for (const viewport of [diff, code]) {
    expect(viewport).toHaveAttribute("tabindex", "0");
    viewport.focus();
    expect(viewport).toHaveFocus();
  }
});

it("keeps a diff file status and exposes the exact path when its title is truncated", () => {
  const path = "many/segments/" + "nested/".repeat(20) + "src/main.rs";
  render(<DiffViewer files={[{ ...SAMPLE_DIFF[0]!, path }]} compact />);
  expect(screen.getByTitle("Modified")).toHaveTextContent("M");
  expect(screen.getByText(path)).toHaveAttribute("title", path);
  expect(screen.getByText("+1")).toBeVisible();
  expect(screen.getByText("-1")).toBeVisible();
  expect(screen.getByRole("region", { name: `Diff for ${path}` })).toBeVisible();
});

it("wraps fenced code only when the caller opts in", () => {
  const markdown = "```\n" + "abcdef".repeat(80) + "\n下一行\n```";
  const view = render(<MarkdownRenderer markdown={markdown} wrapCodeLines />);
  const cell = () => screen.getByText("abcdef".repeat(80));
  expect(cell()).toHaveClass("whitespace-pre-wrap");
  expect(screen.getAllByRole("row")).toHaveLength(2);
  view.rerender(<MarkdownRenderer markdown={markdown} />);
  expect(cell()).toHaveClass("whitespace-pre");
});


it.each(["***", "___", "* * *", "_ _ _"])("separates %s immediately after prose", marker => {
  render(<MarkdownRenderer markdown={["before", marker, "after"].join("\n")} />);
  expect(screen.getByRole("separator")).toBeVisible();
  expect(screen.getByText("before")).toBeVisible();
  expect(screen.getByText("after")).toBeVisible();
});

it("preserves fenced separator text", () => {
  render(<MarkdownRenderer markdown={["```", "***", "```"].join("\n")} />);
  expect(screen.queryByRole("separator")).toBeNull();
  expect(screen.getByText("***")).toBeVisible();
});

it("distinguishes standalone dashes from a possible Setext underline", () => {
  const view = render(<MarkdownRenderer markdown="---" />);
  expect(screen.getByRole("separator")).toBeVisible();
  view.rerender(<MarkdownRenderer markdown={"before\n---\nafter"} />);
  expect(screen.queryByRole("separator")).toBeNull();
});

it("renders paragraph underlines without promoting list or fenced content", () => {
  render(<MarkdownRenderer markdown={"First\nsecond\n===\n\nOther\n---\n\n- item\n\n---\n\n```\nDemo\n---\n```"} />);
  expect(screen.getByRole("heading", {level:1})).toHaveTextContent("First second");
  expect(screen.getByRole("heading", {level:2})).toHaveTextContent("Other");
  expect(screen.getAllByRole("heading")).toHaveLength(2);
  expect(screen.getByRole("separator")).toBeVisible();
  expect(screen.getByRole("listitem")).toHaveTextContent("item");
});

it.each(["-", "-  ", "  -  "])("prioritizes the Setext underline %j", marker => {
  render(<MarkdownRenderer markdown={`Title\n${marker}`} />);
  expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Title");
});

it.each([["Title\n- item","li"],["Title\n- - -","hr"],["Title\n    ---","p"],["===","p"]])(
  "does not promote %j to a heading", (markdown, tag) => {
    const { container } = render(<MarkdownRenderer markdown={markdown} />);
    expect(container.querySelector(tag)).not.toBeNull();
    expect(screen.queryByRole("heading")).toBeNull();
  },
);
