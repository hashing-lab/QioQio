import type {
  UseRemoteTerminalResult,
  UseSchedulesAndSettingsResult,
  UseWorkspaceResult,
} from "@qioqio/client-core";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { SchedulesView } from "../components/schedules/SchedulesView";
import { SettingsView } from "../components/settings/SettingsView";
import { parseAnsiSpans } from "../components/terminal/ansiParser";
import { WebTerminalDrawer } from "../components/terminal/WebTerminalDrawer";
import { UiPrefsProvider } from "../hooks/useThemeAndLocale";

function makeTerminalMock(
  overrides?: Partial<UseRemoteTerminalResult["session"]>
): UseRemoteTerminalResult {
  return {
    session: {
      threadId: "t-1",
      terminalId: null,
      cwd: "/tmp/repo",
      shell: "bash",
      status: "closed",
      output: "",
      exitCode: null,
      exitReason: null,
      error: null,
      ...overrides,
    },
    open: vi.fn(async () => true),
    sendInput: vi.fn(async () => true),
    resize: vi.fn(async () => true),
    close: vi.fn(async () => true),
    clear: vi.fn(),
  };
}

function makeSchedSettingsMock(): UseSchedulesAndSettingsResult {
  return {
    schedules: [
      {
        id: "sched-1",
        title: "Nightly Audit",
        prompt: "Run checks",
        enabled: true,
        trigger_kind: "cron",
        trigger_expr: "0 2 * * *",
        work_mode: "plan",
        last_status: "ok",
      },
    ],
    recentRuns: [],
    overview: {
      providers: [{ id: "anthropic", name: "Anthropic", enabled: true, key_stored: true, model_count: 3 }],
      agents: [],
      skills: [],
      modules: [
        {
          id: "M04",
          label: "Blackboard",
          description: "Shared KV store",
          enabled: true,
          overridden: false,
        },
      ],
      env_checks: [{ id: "git", category: "runtime", title: "git", severity: "ok", detail: "git 2.45" }],
      paired_devices: [],
      pending_pairings: [],
    },
    refreshSchedules: vi.fn(async () => true),
    upsertSchedule: vi.fn(async () => true),
    scheduleAction: vi.fn(async () => true),
    refreshSettings: vi.fn(async () => true),
    toggleModule: vi.fn(async () => true),
    managePairedDevice: vi.fn(async () => true),
  };
}

describe("Wave 3 & Wave 4 parity invariants", () => {
  it("parses ANSI SGR colors and strips OSC/non-SGR CSI control sequences", () => {
    const spans = parseAnsiSpans("\x1b]0;title\x07\x1b[1;32mPASS\x1b[0m \x1b[2Kplain");
    expect(spans).toEqual([
      { text: "PASS", color: "#57AB5A", bold: true, dim: false },
      { text: " plain", color: undefined, bold: false, dim: false },
    ]);
  });

  it("blocks Host Terminal for operator and viewer roles without calling terminal.open", () => {
    const term = makeTerminalMock();
    render(
      <UiPrefsProvider>
        <WebTerminalDrawer
          open
          role="operator"
          threadId="t-1"
          terminal={term}
          onClose={() => {}}
        />
      </UiPrefsProvider>
    );
    expect(screen.getByText(/Host Terminal requires Admin/i)).toBeTruthy();
    expect(term.open).not.toHaveBeenCalled();
  });

  it("opens Host Terminal for admin and dispatches Ctrl+C and command line input", () => {
    const term = makeTerminalMock({
      terminalId: "pty-1",
      status: "open",
      output: "\x1b[32mready\x1b[0m\n",
    });
    render(
      <UiPrefsProvider>
        <WebTerminalDrawer
          open
          role="admin"
          threadId="t-1"
          terminal={term}
          onClose={() => {}}
        />
      </UiPrefsProvider>
    );
    expect(screen.getByText("ready")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Ctrl+C" }));
    expect(term.sendInput).toHaveBeenCalledWith("\x03");

    const input = screen.getByPlaceholderText(/Type command|输入命令/);
    fireEvent.change(input, { target: { value: "git status" } });
    fireEvent.submit(input.closest("form")!);
    expect(term.sendInput).toHaveBeenCalledWith("git status\r");
  });

  it("enforces Admin-only controls on SchedulesView and SettingsView Modules", () => {
    const state = makeSchedSettingsMock();
    const workspace = {
      projects: [],
      threads: [],
      catalog: null,
    } as unknown as UseWorkspaceResult;

    const { unmount } = render(
      <UiPrefsProvider>
        <SchedulesView
          role="operator"
          state={state}
          workspace={workspace}
          activeThreadId="t-1"
          onBack={() => {}}
        />
      </UiPrefsProvider>
    );
    expect(screen.getByText("Nightly Audit")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /New Schedule|新建计划/ })).toBeNull();
    unmount();

    render(
      <UiPrefsProvider>
        <SettingsView
          role="operator"
          currentDeviceId="dev-1"
          state={state}
          onBack={() => {}}
          onCycleLayout={() => {}}
        />
      </UiPrefsProvider>
    );
    fireEvent.click(screen.getByRole("button", { name: /Modules|功能模块/ }));
    const toggleBtn = screen.getByRole("button", { name: /^(On|Off|Enabled|Disabled|已启用|已停用)$/i });
    expect((toggleBtn as HTMLButtonElement).disabled).toBe(true);
  });
});
