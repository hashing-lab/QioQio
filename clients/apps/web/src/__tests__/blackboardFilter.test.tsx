import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { BlackboardDockTab, type BlackboardDockTabProps } from "../components/dock/BlackboardDockTab";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));
it("distinguishes no matching rows from an empty thread and clears the local filter without a refresh", () => {
  const refreshBlackboard = vi.fn();
  const dock = { refreshBlackboard, blackboard: [{key:"theme",preview:"Warm cream",owner:"design"}] } as unknown as BlackboardDockTabProps["dock"];
  const {rerender} = render(<BlackboardDockTab dock={dock} />);
  const input = screen.getByRole("searchbox", {name:"Filter blackboard entries"});
  fireEvent.change(input, {target:{value:" WARM "}});
  expect(screen.getByText("theme")).toBeInTheDocument();
  fireEvent.change(input, {target:{value:"violet"}});
  expect(screen.getByRole("status")).toHaveTextContent("No matching entries.");
  const clear = screen.getByRole("button", {name:"Clear filter"});
  clear.focus();
  fireEvent.click(clear);
  expect(input).toHaveFocus();
  expect(input).toHaveValue("");
  expect(screen.getByText("theme")).toBeVisible();
  expect(refreshBlackboard).not.toHaveBeenCalled();
  rerender(<BlackboardDockTab dock={{...dock, blackboard:[]}} />);
  expect(screen.getByRole("status")).toHaveTextContent("No blackboard entries yet.");
  expect(screen.queryByRole("button", {name:"Clear filter"})).toBeNull();
});
