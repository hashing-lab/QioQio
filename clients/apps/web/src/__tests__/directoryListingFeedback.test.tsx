import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { FilesDockTab } from "../components/dock/FilesDockTab";

vi.mock("../hooks/useThemeAndLocale", () => ({useUiPrefs: () => ({t: (en: string) => en})}));

test("reports listing send failures without applying stale feedback", async () => {
  let finish!: (sent: boolean) => void;
  const pending = () => new Promise<boolean>(resolve => { finish = resolve; });
  const listFiles = vi.fn().mockResolvedValue(true);
  const dock: any = {files: [{name: "docs", rel_path: "docs", is_dir: true}], currentDir: "", openFile: null, listFiles};
  const view = render(<FilesDockTab key="a" dock={dock}/>);
  const click = (name: string) => fireEvent.click(screen.getByRole("button", {name}));
  listFiles.mockResolvedValueOnce(false);
  click("Refresh files");
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not send the directory listing request.");
  listFiles.mockRejectedValueOnce(new Error("unknown")); click("Refresh files");
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not confirm the directory listing request.");
  await act(async () => click("Refresh files"));
  expect(screen.queryByRole("alert")).toBeNull();
  listFiles.mockImplementationOnce(pending); click("Refresh files"); click("docs");
  await act(async () => finish(false));
  expect(listFiles).toHaveBeenLastCalledWith("docs");
  expect(screen.queryByRole("alert")).toBeNull();
  listFiles.mockImplementationOnce(pending); click("docs");
  view.rerender(<FilesDockTab key="b" dock={dock}/>);
  await act(async () => finish(false));
  expect(screen.queryByRole("alert")).toBeNull();
});
