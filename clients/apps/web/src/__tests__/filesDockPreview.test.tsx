import type { ComponentProps } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { FilesDockTab } from "../components/dock/FilesDockTab";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));

type Dock = ComponentProps<typeof FilesDockTab>["dock"];

function fixture(openFile: Dock["openFile"] = null) {
  return {
    openFile,
    files: [{ rel_path: "docs/Guide.MD", name: "Guide.MD", is_dir: false }],
    currentDir: "docs",
    closeFile: vi.fn(),
    readFile: vi.fn(),
    listFiles: vi.fn(),
  } as unknown as Dock;
}

const guide = {
  rel_path: "docs/Guide.MD",
  language: "text",
  content: "# Quick start\n\n**Local instructions**\n\n[Project site](https://example.invalid/guide)\n\n<img src=\"https://example.invalid/logo.png\">",
  truncated: true,
};

it("previews Markdown without active remote content and can show its exact source", async () => {
  const dock = fixture(guide);
  const { container } = render(<FilesDockTab dock={dock} />);
  const preview = screen.getByRole("button", { name: "Preview" });
  const source = screen.getByRole("button", { name: "Source" });
  expect(preview).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("Quick start")).toBeVisible();
  expect(screen.getByText("Local instructions").tagName).toBe("STRONG");
  expect(screen.getByText("Project site")).toBeVisible();
  expect(container.querySelector("a[href], img, iframe, script")).toBeNull();
  expect(screen.getByText("File preview truncated to 128 KB.")).toBeVisible();

  fireEvent.click(source);
  expect(source).toHaveAttribute("aria-pressed", "true");
  expect(container).toHaveTextContent("# Quick start");
  expect(screen.getByRole("button", { name: "Copy code" })).toBeVisible();
  fireEvent.click(preview);
  expect(screen.getByText("Quick start")).toBeVisible();
  expect(preview).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  expect(dock.closeFile).toHaveBeenCalledTimes(1);
  expect(dock.readFile).not.toHaveBeenCalled();
});

it("resets the view for a different file and leaves HTML in source only", () => {
  const { container, rerender } = render(<FilesDockTab dock={fixture(guide)} />);
  fireEvent.click(screen.getByRole("button", { name: "Source" }));
  rerender(<FilesDockTab dock={fixture({ ...guide, rel_path: "faq.markdown", content: "# FAQ" })} />);
  expect(screen.getByRole("button", { name: "Preview" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("FAQ")).toBeVisible();
  rerender(<FilesDockTab dock={fixture({
    rel_path: "page.html", language: "html", content: "<h1>Source only</h1>",
  })} />);
  expect(screen.queryByRole("button", { name: "Preview" })).not.toBeInTheDocument();
  expect(container).toHaveTextContent("<h1>Source only</h1>");
});

it("keeps the existing directory listing and file-open callback", () => {
  const dock = fixture();
  render(<FilesDockTab dock={dock} />);
  fireEvent.click(screen.getByRole("button", { name: "Guide.MD" }));
  expect(dock.readFile).toHaveBeenCalledExactlyOnceWith("docs/Guide.MD");
});

it("continues reading after a code fence with extra info text", () => {
  render(<FilesDockTab dock={fixture({
    ...guide, content: "```js title=sample\nconst demo = true;\n```\n\n# Next chapter",
  })} />);
  expect(screen.getByText("Next chapter")).toBeVisible();
});

it.each(["Notes.HTML", "Notes.htm"])("highlights %s as source without language metadata", (rel_path) => {
  const { container } = render(<FilesDockTab dock={fixture({
    rel_path, content: "<h1>Project notes</h1>", language: "", truncated: false,
  })} />);
  expect(container.querySelector('[aria-label="html code"]')).toHaveTextContent("<h1>Project notes</h1>");
  expect(container.querySelector("h1")).toBeNull();
  expect(screen.queryByRole("button", { name: "Preview" })).not.toBeInTheDocument();
});

it("copies the exact displayed file content from rendered Markdown without changing views", async () => {
  const writeText = vi.fn().mockRejectedValueOnce(new Error("not available")).mockResolvedValueOnce(undefined);
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(<FilesDockTab dock={fixture(guide)} />);
    fireEvent.click(screen.getByRole("button", { name: "Copy preview source" }));
    expect(await screen.findByRole("button", { name: "Retry copying preview source" })).toBeVisible();
    expect(screen.getByRole("status")).toHaveTextContent("Copy failed.");
    fireEvent.click(screen.getByRole("button", { name: "Retry copying preview source" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Preview source copied."));
    expect(writeText.mock.calls).toEqual([[guide.content], [guide.content]]);
    expect(screen.getByRole("button", { name: "Preview" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "Source" }));
    expect(screen.queryByRole("button", { name: "Copy preview source" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy code" })).toBeVisible();
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

it("preserves a Markdown document's six-level heading outline across source/preview switches", () => {
  const content = ["# One", "## Two", "### Three", "#### Four", "Paragraph", "  ##### **Five** ###", "###### Six", "####### literal", "", "```txt", "###### inside code", "```"].join("\n");
  render(<FilesDockTab dock={fixture({...guide, content})} />);
  const expected = ["One","Two","Three","Four","Five","Six"];
  const verify = () => {
    expect(screen.getAllByRole("heading")).toHaveLength(6);
    expected.forEach((name, i) => expect(screen.getByRole("heading", {level:i+1, name})).toBeVisible());
    expect(screen.getByText("####### literal")).toBeVisible();
  };
  verify();
  fireEvent.click(screen.getByRole("button",{name:"Source"}));
  expect(screen.queryByRole("heading")).toBeNull();
  fireEvent.click(screen.getByRole("button",{name:"Preview"}));
  verify();
});

it("adds the shortest distinguishing directory suffix only while same-name tabs are open", () => {
  const paths = ["apps/docs/index.md", "libs/docs/index.md", "tests/index.md", "other/myindex.md", "index.md"];
  const restoredTabs = {
    selectedPath: paths[0],
    openTabs: paths.map(rel_path => ({ file: { ...guide, rel_path }, source: false, sourceScroll: { left: 0 } })),
  };
  render(<FilesDockTab dock={fixture()} restoredTabs={restoredTabs} />);
  const tab = (path: string) => screen.getByRole("button", { name: path, exact: true });
  expect(paths.map(path => tab(path).textContent)).toEqual([
    "apps/docs/index.md", "libs/docs/index.md", "tests/index.md", "myindex.md", "index.md",
  ]);
  for (const path of paths.slice(1)) fireEvent.click(tab("Close " + path));
  expect(tab(paths[0])).toHaveTextContent(/^index\.md$/);
  expect(tab(paths[0])).toHaveAttribute("title", paths[0]);
  expect(tab(paths[0])).toHaveAttribute("aria-pressed", "true");
});
