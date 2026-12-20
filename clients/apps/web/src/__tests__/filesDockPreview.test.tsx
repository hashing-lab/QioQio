import type { ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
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
