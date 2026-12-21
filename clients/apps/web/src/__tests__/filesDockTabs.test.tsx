import { useState, type ComponentProps } from "react";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { ThreadDockPanel } from "../components/dock/ThreadDockPanel";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/dock/GitDiffDockTab", () => ({ GitDiffDockTab: () => null }));
vi.mock("../components/dock/BlackboardDockTab", () => ({ BlackboardDockTab: () => null }));
vi.mock("../components/dock/TasksDockTab", () => ({ TasksDockTab: () => null }));
vi.mock("../components/dock/SessionTreeDockTab", () => ({ SessionTreeDockTab: () => null }));

type Props = ComponentProps<typeof ThreadDockPanel>;
type File = NonNullable<Props["dock"]["openFile"]>;
const files: Record<string, File> = {
  "guide.md": { rel_path: "guide.md", content: "# Guide in A", language: "markdown" },
  "faq.md": { rel_path: "faq.md", content: "# FAQ in A", language: "markdown" },
  "tour.md": { rel_path: "tour.md", content: "# Tour in A", language: "markdown" },
};
const other: Record<string, File> = {
  "guide.md": { rel_path: "guide.md", content: "# Guide in B", language: "markdown" },
};
const noop = async () => true;

function fixture(deferredPath?: string) {
  const read = vi.fn();
  let finishRead: (() => void) | undefined;
  function Harness() {
    const [thread, setThread] = useState("A");
    const [data, setData] = useState<{ A?: File; B?: File }>({});
    const entries = thread === "A" ? files : other;
    const dock = {
      openFile: thread === "A" ? data.A ?? null : data.B ?? null,
      currentDir: "",
      files: Object.keys(entries).map(name => ({ name, rel_path: name, is_dir: false })),
      blackboard: [], tasks: [],
      listFiles: noop, refreshGitStatus: noop, refreshBlackboard: noop,
      readFile: async (path: string) => {
        read(thread, path);
        const commit = () => setData(previous => ({ ...previous, [thread]: entries[path] }));
        if (path === deferredPath) finishRead = commit;
        else commit();
        return true;
      },
      closeFile: () => setData(previous => ({ ...previous, [thread]: undefined })),
    } as unknown as Props["dock"];
    const snapshot = { thread: { id: thread }, diffs: [], timeline: [] } as Props["snapshot"];
    return <>
      <button onClick={() => setThread(thread === "A" ? "B" : "A")}>Switch chat</button>
      <ThreadDockPanel snapshot={snapshot} role="operator" dock={dock} />
    </>;
  }
  render(<Harness />);
  click("Files");
  return { read, finishRead: () => act(() => finishRead?.()) };
}

function click(name: string) {
  fireEvent.click(screen.getByRole("button", { name, exact: true }));
}
function open(name: string) {
  click("Browse files");
  fireEvent.click(within(screen.getByRole("group", { name: "File browser" })).getByRole("button", { name, exact: true }));
}
function tabs() {
  return within(screen.getByRole("group", { name: "Open files" }));
}

it("keeps independent file tabs and Markdown mode, reuses a file and selects the next tab on close", () => {
  const { read } = fixture();
  click("guide.md");
  click("Source");
  open("faq.md");
  open("tour.md");
  expect(screen.getByText("Tour in A")).toBeVisible();
  fireEvent.click(tabs().getByRole("button", { name: "faq.md", exact: true }));
  click("Close faq.md");
  expect(screen.getByText("Tour in A")).toBeVisible();
  click("Close tour.md");
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("# Guide in A")).toBeVisible();

  click("Diff");
  click("Files");
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  open("guide.md");
  expect(read.mock.calls).toEqual([["A", "guide.md"], ["A", "faq.md"], ["A", "tour.md"]]);
  expect(tabs().getAllByRole("button", { name: "guide.md", exact: true })).toHaveLength(1);
  click("Close guide.md");
  expect(screen.queryByRole("group", { name: "Open files" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "guide.md", exact: true })).toBeVisible();
});

it("does not carry a same-path tab or its mode to another conversation", () => {
  fixture();
  click("guide.md");
  click("Source");
  click("Switch chat");
  expect(screen.queryByRole("group", { name: "Open files" })).not.toBeInTheDocument();
  click("guide.md");
  expect(screen.getByRole("button", { name: "Preview" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("Guide in B")).toBeVisible();
  expect(screen.queryByText("# Guide in A")).not.toBeInTheDocument();
});

it("does not steal the current tab when an earlier file read completes late", () => {
  const { finishRead } = fixture("faq.md");
  click("guide.md");
  open("faq.md");
  fireEvent.click(tabs().getByRole("button", { name: "guide.md", exact: true }));
  finishRead();
  expect(screen.getByText("Guide in A")).toBeVisible();
  expect(tabs().getByRole("button", { name: "faq.md", exact: true })).toHaveAttribute("aria-pressed", "false");
  fireEvent(
    tabs().getByRole("button", { name: "faq.md", exact: true }),
    new MouseEvent("auxclick", { button: 1, bubbles: true, cancelable: true }),
  );
  expect(tabs().queryByRole("button", { name: "faq.md", exact: true })).not.toBeInTheDocument();
  expect(screen.getByText("Guide in A")).toBeVisible();
});

it("restores each conversation's file tabs, selected file and source mode across A → B → A", () => {
  const { read, finishRead } = fixture("tour.md");
  click("guide.md");
  click("Source");
  open("faq.md");
  fireEvent.click(tabs().getByRole("button", { name: "guide.md", exact: true }));
  open("tour.md");
  fireEvent.click(tabs().getByRole("button", { name: "guide.md", exact: true }));

  click("Switch chat");
  click("guide.md");
  expect(screen.getByText("Guide in B")).toBeVisible();
  finishRead();
  expect(screen.getByText("Guide in B")).toBeVisible();

  click("Switch chat");
  expect(tabs().getByRole("button", { name: "guide.md", exact: true })).toHaveAttribute("aria-pressed", "true");
  expect(tabs().getByRole("button", { name: "faq.md", exact: true })).toHaveAttribute("aria-pressed", "false");
  expect(tabs().getByRole("button", { name: "tour.md", exact: true })).toHaveAttribute("aria-pressed", "false");
  expect(screen.getByRole("button", { name: "Source" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByText("# Guide in A")).toBeVisible();

  click("Switch chat");
  expect(screen.getByText("Guide in B")).toBeVisible();
  expect(screen.getByRole("button", { name: "Preview" })).toHaveAttribute("aria-pressed", "true");
  expect(tabs().queryByRole("button", { name: "tour.md", exact: true })).not.toBeInTheDocument();
  expect(read.mock.calls).toEqual([["A", "guide.md"], ["A", "faq.md"], ["A", "tour.md"], ["B", "guide.md"]]);
});

it("does not revive a closed file tab when returning to a conversation", () => {
  fixture();
  click("guide.md");
  open("faq.md");
  click("Close faq.md");
  click("Switch chat");
  click("Switch chat");
  expect(tabs().queryByRole("button", { name: "faq.md", exact: true })).not.toBeInTheDocument();
  expect(tabs().getByRole("button", { name: "guide.md", exact: true })).toHaveAttribute("aria-pressed", "true");
});

it("remembers horizontal source position per open tab and discards it on close", () => {
  fixture();
  const sourceViewport = () => screen.getByRole("region", { name: "markdown code" });
  const scrollTo = (left: number) => {
    const source = sourceViewport();
    source.scrollLeft = left;
    fireEvent.scroll(source);
  };
  click("guide.md");
  click("Source");
  scrollTo(280);
  open("faq.md");
  click("Source");
  expect(sourceViewport().scrollLeft).toBe(0);
  scrollTo(90);
  fireEvent.click(tabs().getByRole("button", { name: "guide.md", exact: true }));
  expect(sourceViewport().scrollLeft).toBe(280);
  click("Preview");
  click("Source");
  expect(sourceViewport().scrollLeft).toBe(280);
  fireEvent.click(tabs().getByRole("button", { name: "faq.md", exact: true }));
  expect(sourceViewport().scrollLeft).toBe(90);
  click("Close faq.md");
  open("faq.md");
  click("Source");
  expect(sourceViewport().scrollLeft).toBe(0);
});

it("restores focus after a keyboard close to the neighboring tab and then to Refresh files", () => {
  fixture();
  click("guide.md");
  open("faq.md");
  const closeFaq = screen.getByRole("button", { name: "Close faq.md" });
  closeFaq.focus();
  fireEvent.click(closeFaq, { detail: 0 });
  expect(tabs().getByRole("button", { name: "guide.md", exact: true })).toHaveFocus();
  const closeGuide = screen.getByRole("button", { name: "Close guide.md" });
  closeGuide.focus();
  fireEvent.click(closeGuide, { detail: 0 });
  expect(screen.getByRole("button", { name: "Refresh files" })).toHaveFocus();
});

it("identifies the current inspector section without losing the open file view", () => {
  fixture();
  const sections = within(screen.getByRole("group", { name: "Inspector sections" }));
  expect(sections.getAllByRole("button", { pressed: true })).toEqual([
    sections.getByRole("button", { name: "Files" }),
  ]);
  click("guide.md");
  click("Source");
  click("Diff");
  expect(sections.getAllByRole("button", { pressed: true })).toEqual([
    sections.getByRole("button", { name: "Diff" }),
  ]);
  click("Files");
  expect(screen.getByRole("button", { name: "Source", pressed: true })).toBeVisible();
});

it("moves keyboard focus into a file tab when a delayed preview replaces the file list", () => {
  const { finishRead } = fixture("guide.md");
  const row = screen.getByRole("button", { name: "guide.md", exact: true });
  row.focus();
  fireEvent.click(row, { detail: 0 });
  expect(row).toHaveFocus();
  finishRead();
  expect(tabs().getByRole("button", { name: "guide.md", exact: true })).toHaveFocus();
});

it("does not steal focus from another control while the preview loads", () => {
  const { finishRead } = fixture("guide.md");
  const row = screen.getByRole("button", { name: "guide.md", exact: true });
  const other = screen.getByRole("button", { name: "Switch chat" });
  row.focus();
  fireEvent.click(row, { detail: 0 });
  other.focus();
  finishRead();
  expect(other).toHaveFocus();
});
