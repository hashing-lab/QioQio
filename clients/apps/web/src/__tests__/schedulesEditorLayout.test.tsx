import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { SchedulesView, type SchedulesViewProps } from "../components/schedules/SchedulesView";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ locale: "zh-CN", t: (en: string) => en }) }));
function setup(role: SchedulesViewProps["role"], schedules: unknown[] = [], recentRuns: unknown[] = []) {
  const upsertSchedule = vi.fn();
  const state = { recentRuns, schedules, refreshSchedules: vi.fn(), upsertSchedule } as unknown as SchedulesViewProps["state"];
  render(<SchedulesView role={role} state={state} workspace={{ projects: [] } as unknown as SchedulesViewProps["workspace"]} activeThreadId={null} />);
  return upsertSchedule;
}
it("keeps the primary editor short, preserves hidden values and saves only on explicit creation", () => {
  const save = setup("admin");
  fireEvent.click(screen.getByRole("button", {name: "New Schedule"}));
  expect(screen.getByRole("heading", {name:"New schedule"})).toBeTruthy();
  expect(screen.queryByText("No scheduled tasks configured yet.")).toBeNull();
  expect((screen.getByRole("button", {name:"Create"}) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.change(screen.getByRole("textbox", {name:"Task"}), {target:{value:"Sample task"}});
  const disclosure = screen.getByText("More options");
  expect(disclosure.closest("details")?.open).toBe(false);
  fireEvent.click(disclosure);
  fireEvent.change(screen.getByLabelText("Schedule title"), {target:{value:"Example"}});
  fireEvent.change(screen.getByLabelText("Max runs"), {target:{value:"3"}});
  fireEvent.click(disclosure);
  expect(save).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", {name:"Create"}));
  expect(save).toHaveBeenCalledExactlyOnceWith({id:null,title:"Example",prompt:"Sample task",trigger_kind:"interval",trigger_expr:"30m",project_id:null,thread_id:null,work_mode:"act",enabled:true,max_runs:3});
  fireEvent.click(screen.getByRole("button", {name:"New Schedule"}));
  fireEvent.click(screen.getByRole("button", {name:"Schedules"}));
  expect(screen.queryByRole("button", {name:"Create"})).toBeNull();
  expect(save).toHaveBeenCalledTimes(1);
});
it("keeps the read-only view and never presents creation", () => {
  const save=setup("viewer");
  expect(screen.queryByRole("button",{name:"New Schedule"})).toBeNull();
  expect(screen.getByText("Read only. Only admin devices can manage schedules.")).toBeTruthy();
  expect(save).not.toHaveBeenCalled();
});

it("exposes paused status and non-default settings when editing without expanding or saving", () => {
  const save = setup("admin", [{id:"example",title:"Example",prompt:"Review",trigger_kind:"interval",trigger_expr:"30m",work_mode:"plan",enabled:false,max_runs:3}]);
  fireEvent.click(screen.getByTitle("Edit"));
  expect(screen.getByRole("heading", {name:"Edit schedule"})).toBeTruthy();
  expect(screen.getByText("Paused")).toBeTruthy();
  expect(screen.getByText("Plan only · 3 runs max")).toBeTruthy();
  expect(screen.getByText("More options").closest("details")?.open).toBe(false);
  expect(save).not.toHaveBeenCalled();
});

it("labels known history states and preserves unknown status for viewers", () => {
  const statuses = ["running", "succeeded", "failed", "missed", "queued", "idle", "future-state"];
  const save = setup("viewer", [], statuses.map(status => ({ run_id: status, schedule_id: "demo", status })));
  expect(screen.getByText("Failed", { exact: true }).getAttribute("data-run-status")).toBe("failed");
  for (const label of ["Running", "Succeeded", "Failed", "Missed", "Queued", "Ready", "future-state"]) {
    expect(screen.getByText(label, {exact: true})).toBeTruthy();
  }
  expect(save).not.toHaveBeenCalled();
});
it("does not advertise a cached next time for a paused plan", () => {
  const plan = {id:"p",title:"Example",prompt:"Review",trigger_kind:"interval",trigger_expr:"30m",work_mode:"plan"};
  const save = setup("viewer", [{...plan,enabled:false,next_run_at_ms:123456789}, {...plan,id:"e",enabled:true,next_run_at_ms:null}]);
  expect(screen.getByText("Next: Paused")).toBeTruthy();
  expect(screen.getByText("Next: No upcoming run")).toBeTruthy();
  expect(save).not.toHaveBeenCalled();
});

it("formats the next run timestamp in the selected UI locale", () => {
  const at = 123456789;
  setup("viewer", [{ id: "p", title: "Example", prompt: "Review", trigger_kind: "interval",
    trigger_expr: "30m", work_mode: "plan", enabled: true, next_run_at_ms: at }], [{run_id:"r",schedule_id:"p",status:"succeeded",started_at_ms:222222222}]);
  const local = new Date(at).toLocaleString("zh-CN", {month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit"});
  expect(screen.getByText("Next: " + local)).toBeTruthy();
  expect(screen.getByText(new Date(222222222).toLocaleString("zh-CN", {month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit"}))).toBeTruthy();
});
