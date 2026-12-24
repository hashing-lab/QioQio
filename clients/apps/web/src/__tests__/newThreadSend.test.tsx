import { useState } from "react";
import { render, screen, fireEvent, act } from "@testing-library/react";
import { test, vi, expect } from "vitest";
import { NewThreadDialog } from "../components/desktop/NewThreadDialog";

function mount(createThread: () => Promise<boolean>) {
  function Shell() {
    const [open, setOpen] = useState(true);
    return <><button onClick={() => setOpen(true)}>Reopen</button><NewThreadDialog open={open} onClose={() => setOpen(false)} workspace={{ projects: [{id:"alpha",name:"Alpha"}], createThread } as never}/></>;
  }
  render(<Shell/>);
}
const submit = () => screen.getByRole("button", {name:"Create Thread"});
test.each(["false", "reject"])("preserves draft when send returns %s, allows explicit retry", async mode => {
  const send = vi.fn().mockImplementationOnce(() => mode === "reject" ? Promise.reject(new Error("offline")) : Promise.resolve(false)).mockResolvedValueOnce(true);
  mount(send);
  fireEvent.change(screen.getByPlaceholderText("Thread title"), {target:{value:"Title"}});
  fireEvent.change(screen.getByPlaceholderText("Start immediately with a prompt…"), {target:{value:"Draft"}});
  fireEvent.click(submit());
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.getByPlaceholderText("Thread title")).toHaveValue("Title");
  expect(screen.getByPlaceholderText("Start immediately with a prompt…")).toHaveValue("Draft");
  expect(send).toHaveBeenCalledTimes(1);
  await act(async () => fireEvent.click(submit()));
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(send).toHaveBeenCalledTimes(2);
});
test("blocks duplicate submissions and ignores a late result after reopen", async () => {
  let resolve!: (ok:boolean)=>void;
  const send = vi.fn(() => new Promise<boolean>(r => { resolve = r; }));
  mount(send);
  fireEvent.click(submit());
  expect(submit()).toBeDisabled();
  fireEvent.submit(submit().closest("form")!);
  expect(send).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole("button",{name:"Close"}));
  fireEvent.click(screen.getByText("Reopen"));
  await act(async () => resolve(true));
  expect(submit()).toBeEnabled();
  expect(screen.queryByRole("alert")).toBeNull();
});
