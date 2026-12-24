import type { ComponentProps } from "react";
import { render, screen, fireEvent } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MobileNewThreadDrawer } from "../components/mobile/MobileSessionsDrawers";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
vi.mock("../components/shared/BrowseHostDirPanel", () => ({
  BrowseHostDirPanel: ({ onSelectPath }: { onSelectPath(path: string): void }) =>
    <button onClick={() => onSelectPath("/demo")}>Choose directory</button>,
}));

function fixture(ids: string[]) {
  const create = vi.fn();
  const draw = (names: string[]) => <MobileNewThreadDrawer open onOpenChange={() => {}} workspace={{
    projects: names.map(id => ({ id, name: id })), createThread: create,
  } as unknown as ComponentProps<typeof MobileNewThreadDrawer>["workspace"]} />;
  const view = render(draw(ids));
  return { create, refresh: (names: string[]) => view.rerender(draw(names)) };
}
const submit = () => screen.getByRole("button", { name: "Create Thread" });

it("requires a fresh choice when the selected project disappears", () => {
  const { create, refresh } = fixture(["Alpha", "Beta"]);
  fireEvent.click(screen.getByText("Beta"));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "draft" } });
  refresh(["Alpha"]);
  expect(submit()).toBeDisabled();
  fireEvent.click(submit());
  expect(create).not.toHaveBeenCalled();
  refresh(["Beta", "Alpha"]);
  expect(submit()).toBeDisabled();
  fireEvent.click(screen.getByText("Alpha"));
  expect(screen.getByText("Alpha")).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(submit());
  expect(create.mock.calls[0][0]).toMatchObject({project_id:"Alpha",initial_prompt:"draft"});
});

it("supports an initially empty workspace, late loading and an explicit directory", () => {
  const { create, refresh } = fixture([]);
  fireEvent.click(submit());
  expect(create.mock.calls[0][0].project_id).toBeNull();
  refresh(["First"]);
  expect(screen.getByText("First")).toHaveAttribute("aria-pressed","true");
  refresh([]);
  expect(submit()).toBeDisabled();
  fireEvent.click(screen.getByText("Choose directory"));
  fireEvent.click(submit());
  expect(create.mock.calls[1][0]).toMatchObject({project_id:null,workdir_override:"/demo"});
});
