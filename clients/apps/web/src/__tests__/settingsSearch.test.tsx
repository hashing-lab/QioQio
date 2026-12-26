import type { ComponentProps } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { SettingsView } from "../components/settings/SettingsView";

vi.mock("../hooks/useThemeAndLocale", () => ({
  useUiPrefs: () => ({
    t: (_en: string, zh: string) => zh, theme: "light", locale: "zh-CN",
    setTheme: vi.fn(), toggleLocale: vi.fn(),
  }),
  WEB_THEME_OPTIONS: [],
}));
vi.mock("../components/settings/SettingsSections", () => ({
  ExtensionsSettingsSection: () => null,
  ModelsSettingsSection: () => null,
  ModulesSettingsSection: () => null,
  SystemDevicesSection: () => null,
}));

type Props = ComponentProps<typeof SettingsView>;
function fixture(compact = false) {
  const onBack = vi.fn();
  const refreshSettings = vi.fn();
  render(<SettingsView compact={compact} role="operator" currentDeviceId={null}
    state={{ refreshSettings } as unknown as Props["state"]} onBack={onBack} onCycleLayout={vi.fn()} />);
  return { onBack, refreshSettings };
}

it("shows empty localized feedback and restores search focus after explicitly clearing it", () => {
  const { onBack, refreshSettings } = fixture();
  const search = screen.getByRole("searchbox", { name: "搜索设置项" });
  search.focus();
  fireEvent.change(search, { target: { value: "不存在的设置🙂" } });
  expect(screen.getByRole("status")).toHaveTextContent("没有匹配的设置项");
  expect(screen.queryByRole("button", { name: "模型" })).not.toBeInTheDocument();
  const clear = screen.getByRole("button", { name: "清除搜索" });
  clear.focus();
  fireEvent.click(clear);
  expect(search).toHaveFocus();
  expect(search).toHaveValue("");
  expect(screen.queryByText("没有匹配的设置项")).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "模型" })).toBeVisible();
  fireEvent.change(search, { target: { value: "模型" } });
  expect(screen.queryByRole("button", { name: "扩展" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "模型" }));
  expect(screen.getByRole("heading", { name: "模型" })).toBeVisible();
  expect(onBack).not.toHaveBeenCalled();
  expect(refreshSettings).toHaveBeenCalledTimes(1);
});

it("clears a query with Escape without taking over IME or handling an empty Escape", () => {
  const { onBack } = fixture();
  const search = screen.getByRole("searchbox", { name: "搜索设置项" });
  search.focus();
  fireEvent.change(search, { target: { value: "输入中🙂" } });
  expect(fireEvent.keyDown(search, { key: "Escape", isComposing: true })).toBe(true);
  expect(search).toHaveValue("输入中🙂");
  fireEvent.keyDown(search, { key: "Escape" });
  expect(search).toHaveValue("");
  expect(search).toHaveFocus();
  expect(fireEvent.keyDown(search, { key: "Escape" })).toBe(true);
  expect(onBack).not.toHaveBeenCalled();
});

it("keeps the existing compact tab navigation and back button", () => {
  const { onBack } = fixture(true);
  expect(screen.queryByRole("searchbox")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "返回" }));
  expect(onBack).toHaveBeenCalledTimes(1);
});

it("groups existing desktop settings and hides groups without matching entries", () => {
  fixture();
  const prefs = screen.getByRole("region", { name: "偏好" });
  expect(within(prefs).getByRole("button", { name: "通用" })).toBeVisible();
  const caps = screen.getByRole("region", { name: "能力" });
  expect(within(caps).getAllByRole("button")).toHaveLength(3);
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "环境" } });
  expect(screen.queryByRole("region", { name: "偏好" })).not.toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "能力" })).not.toBeInTheDocument();
  expect(within(screen.getByRole("region", { name: "运行" }))
    .getByRole("button", { name: "系统与设备" })).toBeVisible();
});

it("finds general settings using preference and appearance names across languages", () => {
  fixture();
  const search = screen.getByRole("searchbox");
  for (const value of ["Preferences", "偏好设置", "Appearance", "外观"]) {
    fireEvent.change(search, { target: { value } });
    expect(screen.getByRole("button", { name: "通用" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "模型" })).not.toBeInTheDocument();
  }
});

it("finds Extensions when searching for the agents or skills shown inside it", () => {
  fixture();
  const search = screen.getByRole("searchbox");
  for (const value of ["Agents", "智能体", "Skills", "技能"]) {
    fireEvent.change(search, { target: { value } });
    expect(screen.getByRole("button", { name: "扩展" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "模型" })).not.toBeInTheDocument();
  }
  fireEvent.click(screen.getByRole("button", { name: "扩展" }));
  expect(screen.getByRole("heading", { name: "扩展" })).toBeVisible();
});

it("reveals a clipped compact category only for keyboard focus", () => {
  fixture(true);
  const nav = screen.getByRole("navigation");
  const button = within(nav).getAllByRole("button").at(-1)!;
  vi.spyOn(nav, "getBoundingClientRect").mockReturnValue(new DOMRect(12, 0, 296, 32));
  vi.spyOn(button, "getBoundingClientRect").mockReturnValue(new DOMRect(248, 0, 80, 32));
  const modality = vi.spyOn(button, "matches").mockReturnValue(false);
  fireEvent.focus(button);
  expect(nav.scrollLeft).toBe(0);
  modality.mockReturnValue(true);
  fireEvent.focus(button);
  expect(nav.scrollLeft).toBe(20);
});

it("uses the theme's small preference text scale for general settings", () => {
  fixture();
  expect(screen.getByText("语言").closest("section")?.parentElement).toHaveClass("text-[length:var(--qio-font-xs)]");
});
