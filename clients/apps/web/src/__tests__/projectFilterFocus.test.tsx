import type { ComponentProps, ReactNode } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { DesktopSidebar } from "../components/desktop/DesktopSidebar";

vi.mock("../hooks/useThemeAndLocale", () => ({
  useUiPrefs: () => ({ t: (en: string) => en, theme: "light", locale: "en", setTheme: vi.fn(), toggleLocale: vi.fn() }),
  WEB_THEME_OPTIONS: [],
}));
vi.mock("../components/shared/ThreadRowMenu", () => ({
  ThreadRowMenu: ({ onStartRename }: { onStartRename: () => void }) => <button type="button" onClick={onStartRename}>Single conversation actions</button>,
}));
vi.mock("../components/ui/BrandMark", () => ({ QioQioWordmark: () => null }));
type Props = ComponentProps<typeof DesktopSidebar>;
const threads = [
  { id: "p", title: "Pinned conversation", project_name: "Example", pinned: true, last_activity_ms: 10 },
  { id: "b", title: "Zeta notes", project_name: "非常长的中文项目名称用于验证项目筛选器", last_activity_ms: 9 },
  { id: "c", title: "Alpha notes", project_name: "Second", last_activity_ms: 8 },
  { id: "d", title: "Middle notes", project_name: "非常长的中文项目名称用于验证项目筛选器", last_activity_ms: 5 },
  { id: "r", title: "Archived notes", project_name: "非常长的中文项目名称用于验证项目筛选器", archived: true, last_activity_ms: 4 },
].map((thread) => ({ ...thread, pending_approval_count: 0, updated_at: "" })) as Props["threads"];

afterEach(cleanup);

function fixture() {
  const onSelectThread = vi.fn();
  render(<DesktopSidebar threads={threads} activeThreadId="p" canInteract
    onSelectThread={onSelectThread} onUpdateThreadMeta={vi.fn()} onDeleteThread={vi.fn()}
    onOpenNewThread={vi.fn()} onOpenSearch={vi.fn()} onCollapse={vi.fn()} />);
}

const row = (name: string) => screen.getByRole("button", { name, exact: true });
it("returns keyboard focus after selecting, clearing or dismissing the project filter", () => {
  fixture();
  const project = "非常长的中文项目名称用于验证项目筛选器";
  const trigger = row("Projects");
  trigger.focus();
  fireEvent.click(trigger);
  const match = screen.getByRole("menuitem", { name: new RegExp(project) });
  match.focus();
  fireEvent.click(match);
  expect(trigger).toHaveFocus();
  expect(row("Zeta notes")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Alpha notes" })).toBeNull();
  fireEvent.click(trigger);
  const clear = screen.getByRole("menuitem", { name: /All Projects/ });
  clear.focus();
  fireEvent.keyDown(clear, { key: "Escape" });
  expect(trigger).toHaveFocus();
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(trigger);
  const reset = screen.getByRole("menuitem", { name: /All Projects/ });
  reset.focus();
  fireEvent.click(reset);
  expect(trigger).toHaveFocus();
  expect(row("Alpha notes")).toBeVisible();
});
