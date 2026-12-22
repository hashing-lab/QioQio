import {fireEvent, render, screen} from "@testing-library/react";
import {expect, it, vi} from "vitest";
import {TasksDockTab, type TasksDockTabProps} from "../components/dock/TasksDockTab";
vi.mock("../hooks/useThemeAndLocale", () => ({useUiPrefs:() => ({t:(en:string)=>en})}));
function setup(role: TasksDockTabProps["role"]) {
  const mutateTask = vi.fn();
  const dock = {tasks:[],milestones:[],mutateTask} as unknown as TasksDockTabProps["dock"];
  render(<TasksDockTab role={role} dock={dock}/>);
  return mutateTask;
}
it("opens a single field, preserves separate drafts and never submits an IME candidate", () => {
  const mutate = setup("operator");
  const task = screen.getByRole("button",{name:"Add task"}), ms = screen.getByRole("button",{name:"Add milestone"});
  expect(screen.queryAllByRole("textbox")).toHaveLength(0);
  fireEvent.click(task);
  let field = screen.getByRole("textbox");
  expect(field).toHaveFocus();
  fireEvent.change(field,{target:{value:" 草稿 "}});
  fireEvent.compositionStart(field);
  fireEvent.keyDown(field,{key:"Enter"});
  expect(mutate).not.toHaveBeenCalled();
  fireEvent.compositionEnd(field);
  fireEvent.keyDown(field,{key:"Enter",keyCode:229});
  fireEvent.click(ms);
  expect(screen.getAllByRole("textbox")).toHaveLength(1);
  field = screen.getByRole("textbox");
  expect(field).toHaveValue("");
  fireEvent.change(field,{target:{value:"阶段"}});
  fireEvent.keyDown(field,{key:"Escape"});
  expect(ms).toHaveFocus();
  fireEvent.click(task);
  expect(screen.getByRole("textbox")).toHaveValue(" 草稿 ");
  fireEvent.keyDown(screen.getByRole("textbox"),{key:"Enter"});
  expect(mutate).toHaveBeenCalledExactlyOnceWith("add_task",{title:"草稿"});
  expect(task).toHaveFocus();
  fireEvent.click(ms);
  expect(screen.getByRole("textbox")).toHaveValue("阶段");
  fireEvent.click(screen.getByRole("button",{name:"Confirm milestone"}));
  expect(mutate).toHaveBeenLastCalledWith("add_milestone",{title:"阶段"});
  expect(ms).toHaveFocus();
});
it("keeps viewers read only", () => {
  setup("viewer");
  expect(screen.queryByRole("button",{name:"Add task"})).toBeNull();
  expect(screen.queryByRole("button",{name:"Add milestone"})).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});
