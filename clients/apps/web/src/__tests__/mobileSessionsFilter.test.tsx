import { fireEvent, render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import { expect, it, vi } from "vitest";
import { MobileSessionsDrawer } from "../components/mobile/MobileSessionsDrawers";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));

it("filters local sessions without losing groups, actions, or selection", () => {
  const selectThread = vi.fn(), updateThreadMeta = vi.fn(), onOpenChange = vi.fn();
  const workspace = {
    threads: [
      { id: "p", title: "Alpha pinned", pinned: true },
      { id: "n", title: "Alpha recent" },
      { id: "a", title: "Past", project_name: "Archive Project", archived: true },
    ],
    selectThread, updateThreadMeta,
  } as unknown as ComponentProps<typeof MobileSessionsDrawer>["workspace"];
  const view = (open: boolean) => <MobileSessionsDrawer open={open} onOpenChange={onOpenChange}
    workspace={workspace} activeThreadId="n" canInteract onOpenNewThread={() => {}} />;
  const { rerender } = render(view(true));
  const filter = (value: string) => fireEvent.change(screen.getByRole("searchbox"), { target: { value } });
  filter(" ALPHA ");
  expect(screen.getByText("Pinned")).toBeVisible();
  expect(screen.getByText("Alpha pinned")).toBeVisible();
  expect(screen.getByText("Alpha recent")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Unpin" }));
  expect(updateThreadMeta).toHaveBeenCalledWith("p", { pinned: false });
  filter("zzz");
  expect(screen.getByRole("status")).toHaveTextContent("No matching sessions");
  filter("");
  expect(screen.getByText("Alpha recent")).toBeVisible();
  filter("archive project");
  expect(screen.getByText("Matches (1)")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: /Archived/ }));
  fireEvent.click(screen.getByText("Past"));
  expect(selectThread).toHaveBeenCalledWith("a");
  expect(onOpenChange).toHaveBeenCalledWith(false);
  rerender(view(false)); rerender(view(true));
  expect(screen.getByRole("searchbox")).toHaveValue("");
  expect(screen.getByText("Alpha pinned")).toBeVisible();
});
