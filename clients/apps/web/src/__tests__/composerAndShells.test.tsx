import { PastePillsRow } from "../components/shared/ComposerPillsAndPopovers";
import {
  MemoryStorageAdapter,
  QioClient,
  type TransportAdapter,
  noopNotificationAdapter,
} from "@qioqio/client-core";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { DesktopComposer } from "../components/desktop/DesktopComposer";
import { MobileComposerDock } from "../components/mobile/MobileComposerDock";
import { useActiveThread, useComposer, useWorkspace } from "@qioqio/client-core";

function makeTestClient() {
  const sendMock = vi.fn();
  const transport: TransportAdapter = {
    connectSocket: () => ({
      readyState: 1,
      send: sendMock,
      close: () => {},
      onopen: null,
      onmessage: null,
      onerror: null,
      onclose: null,
    }),
    fetchHttp: async () => ({
      status: 200,
      ok: true,
      json: async () => ({}),
      text: async () => "",
    }),
  };
  const client = new QioClient({
    transport,
    crypto: {
      getRandomValues: (t) => t,
      sha256: async (d) => d,
      hkdfSha256: async (_i, _s, _n, l) => new Uint8Array(l),
      aesGcmEncrypt: async (_k, _iv, _a, p) => p,
      aesGcmDecrypt: async (_k, _iv, _a, c) => c,
    },
    storage: new MemoryStorageAdapter(),
    notifications: noopNotificationAdapter,
  });
  return client;
}

function DesktopHarness({ client }: { client: QioClient }) {
  const workspace = useWorkspace(client);
  const activeThread = useActiveThread(client, "t-1");
  const composer = useComposer(client, "t-1");
  return (
    <DesktopComposer
      threadId="t-1"
      role="operator"
      activeThread={activeThread}
      workspace={workspace}
      composer={composer}
    />
  );
}

function MobileHarness({ client }: { client: QioClient }) {
  const activeThread = useActiveThread(client, "t-1");
  const composer = useComposer(client, "t-1");
  return (
    <MobileComposerDock
      role="operator"
      activeThread={activeThread}
      composer={composer}
      onOpenQuickDrawer={() => {}}
    />
  );
}

describe("Desktop vs Mobile Composer Enter behavior & Paste Pill", () => {
  it("Desktop submits on Enter, keeps newline on Shift+Enter, and folds >=5-line paste", () => {
    const client = makeTestClient();
    const sendSpy = vi.spyOn(client, "sendPrompt").mockResolvedValue(true);

    render(<DesktopHarness client={client} />);
    const textarea = screen.getByRole("textbox", { name: "Message" });

    fireEvent.change(textarea, { target: { value: "hello world" } });
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(sendSpy).not.toHaveBeenCalled();

    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false });
    expect(sendSpy).toHaveBeenCalledWith("t-1", "hello world");

    const bigPaste = "line1\nline2\nline3\nline4\nline5";
    fireEvent.paste(textarea, {
      clipboardData: {
        getData: () => bigPaste,
      },
    });
    expect(screen.getByText("[Pasted 5 lines]")).toBeInTheDocument();

    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false });
    expect(sendSpy).toHaveBeenLastCalledWith("t-1", bigPaste);
  });

  it("Mobile inserts newline on Enter and requires clicking explicit Send button", () => {
    const client = makeTestClient();
    const sendSpy = vi.spyOn(client, "sendPrompt").mockResolvedValue(true);

    render(<MobileHarness client={client} />);
    const textarea = screen.getByPlaceholderText(/Enter inserts newline/i);

    fireEvent.change(textarea, { target: { value: "mobile prompt" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(sendSpy).not.toHaveBeenCalled();

    const sendBtn = screen.getByRole("button", { name: "Send message" });
    expect(sendBtn.className).toContain("min-h-[44px]");
    fireEvent.click(sendBtn);
    expect(sendSpy).toHaveBeenCalledWith("t-1", "mobile prompt");
  });

  it("DesktopComposer renders Desktop-style FloatingSelect bubbles with zero native <select>", () => {
    const client = makeTestClient();
    const setConfigSpy = vi.spyOn(client, "setThreadConfig").mockResolvedValue(true);
    const { container } = render(<DesktopHarness client={client} />);

    expect(container.querySelectorAll("select").length).toBe(0);

    const modeTrigger = screen.getByRole("button", { name: "Work Mode" });
    fireEvent.click(modeTrigger);
    const planItem = screen.getByRole("menuitem", { name: "Plan" });
    fireEvent.click(planItem);
    expect(setConfigSpy).toHaveBeenCalledWith("t-1", { work_mode: "plan" });
  });
});

it.each(["desktop", "mobile"] as const)("preserves native paste into an existing %s draft", (mode) => {
  const handlePaste = vi.fn(() => ({ folded: true }));
  const submit = vi.fn();
  const props = (text: string) => ({
    role: "operator" as const,
    activeThread: { snapshot: null } as ReturnType<typeof useActiveThread>,
    composer: { text, chips: [], pills: [], handlePaste, submit } as unknown as ReturnType<typeof useComposer>,
  });
  const view = (text: string) => mode === "desktop"
    ? <DesktopComposer {...props(text)} threadId="t-1" workspace={{ catalog: null, searchEntries: [] } as unknown as ReturnType<typeof useWorkspace>} />
    : <MobileComposerDock {...props(text)} onOpenQuickDrawer={() => {}} />;
  const { rerender } = render(view(""));
  const field = screen.getByRole("textbox") as HTMLTextAreaElement;
  const paste = () => fireEvent.paste(field, { clipboardData: { getData: () => "一\n二\n三🙂\n四\n五" } });
  expect(paste()).toBe(false);
  expect(handlePaste).toHaveBeenCalledTimes(1);
  rerender(view("前中后"));
  field.setSelectionRange(1, 2);
  expect(paste()).toBe(true);
  expect(handlePaste).toHaveBeenCalledTimes(1);
  expect(submit).not.toHaveBeenCalled();
});


it.each(["desktop", "mobile"] as const)("restores the %s text field after keyboard paste pill removal", (mode) => {
  const removePill = vi.fn();
  const props = {
    role: "operator" as const,
    activeThread: { snapshot: null } as ReturnType<typeof useActiveThread>,
    composer: { text: "草稿", chips: [], pills: [{ id: "p", label: "paste", content: "example" }], removePill } as unknown as ReturnType<typeof useComposer>,
  };
  render(mode === "desktop"
    ? <DesktopComposer {...props} threadId="t-1" workspace={{ catalog: null, searchEntries: [] } as unknown as ReturnType<typeof useWorkspace>} />
    : <MobileComposerDock {...props} onOpenQuickDrawer={() => {}} />);
  const button = screen.getByRole("button", { name: "Remove paste" });
  button.focus();
  fireEvent.click(button, { detail: 0 });
  expect(removePill).toHaveBeenCalledWith("p");
  expect(document.activeElement).toBe(screen.getByRole("textbox"));
});

it("bounds the paste preview without splitting an emoji", () => {
  const cases = ["短🙂", "中".repeat(399), "中".repeat(398) + "🙂", "中".repeat(398) + "🙂尾", "a".repeat(399) + "🙂"];
  for (const content of cases) {
    const { container, unmount } = render(<PastePillsRow pills={[{ id: "p", label: "p", content, lineCount: 1, charCount: content.length }]} onRemovePill={() => {}} />);
    const title = container.querySelector("[title]")?.getAttribute("title");
    expect(title).toBe(content.length <= 400 ? content : content.slice(0, content.startsWith("中") ? 398 : 399) + "…");
    unmount();
  }
});

it("uses the compact font token for mobile shortcuts without changing their actions", () => {
  const open = vi.fn(), compactThread = vi.fn();
  render(<MobileComposerDock role="operator"
    activeThread={{ snapshot: null, compactThread } as unknown as ReturnType<typeof useActiveThread>}
    composer={{ text: "", chips: [], pills: [] } as unknown as ReturnType<typeof useComposer>}
    onOpenQuickDrawer={open} />);
  const actions = screen.getByRole("button", { name: /File \/ Skill|文件 \/ 技能/ }).parentElement!.querySelectorAll("button");
  expect(actions).toHaveLength(8);
  for (const button of actions) {
    expect(button.className).toContain("text-[length:var(--qio-font-xs)]");
    fireEvent.click(button);
  }
  expect(open.mock.calls.map(([action]) => action)).toEqual(["mention", "slash", "scenario", "mode", "model", "effort", "rewind"]);
  expect(compactThread).toHaveBeenCalledTimes(1);
});
