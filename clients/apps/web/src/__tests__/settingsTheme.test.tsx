import type { ComponentProps } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { SettingsView } from "../components/settings/SettingsView";

vi.mock("../hooks/useThemeAndLocale", async () => {
  const { useState } = await import("react");
  return {
    useUiPrefs: () => {
      const [theme, setTheme] = useState("system");
      return { theme, setTheme, locale: "zh-CN", t: (_en: string, zh: string) => zh };
    },
    WEB_THEME_OPTIONS: [
      { id: "system", labelEn: "Follow System", labelZh: "跟随系统", swatch: "#111111" },
      { id: "cream", labelEn: "QioQio Cream", labelZh: "QioQio 暖白", swatch: "#FAF7F2" },
      { id: "night", labelEn: "Classic Night", labelZh: "经典深色", swatch: "#08090A" },
    ],
  };
});
vi.mock("../components/settings/SettingsSections", () => ({
  ExtensionsSettingsSection: () => null, ModelsSettingsSection: () => null,
  ModulesSettingsSection: () => null, SystemDevicesSection: () => null,
}));

it("announces exactly one selected theme while retaining the keyboard target", () => {
  type Props = ComponentProps<typeof SettingsView>;
  render(<SettingsView role="operator" currentDeviceId={null}
    state={{ refreshSettings: vi.fn() } as unknown as Props["state"]} onBack={vi.fn()} onCycleLayout={vi.fn()} />);
  const options = within(screen.getByRole("group", { name: "主题配色" }));
  expect(options.getByRole("button", { name: "跟随系统", pressed: true })).toBeVisible();
  for (const name of ["QioQio 暖白", "经典深色", "跟随系统"]) {
    const button = options.getByRole("button", { name });
    button.focus();
    fireEvent.click(button);
    expect(button).toHaveFocus();
    expect(options.getAllByRole("button", { pressed: true })).toEqual([button]);
  }
});

it("names compact navigation and refresh, and exposes the current section", () => {
  type Props = ComponentProps<typeof SettingsView>;
  const refreshSettings = vi.fn();
  render(<SettingsView compact role="operator" currentDeviceId={null}
    state={{ refreshSettings } as unknown as Props["state"]} onBack={vi.fn()} onCycleLayout={vi.fn()} />);
  const nav = within(screen.getByRole("navigation", { name: "设置分类" }));
  expect(nav.getByRole("button", { name: "偏好设置", current: "page" })).toBeVisible();
  const models = nav.getByRole("button", { name: "模型" });
  models.focus();
  fireEvent.click(models);
  expect(models).toHaveFocus();
  expect(nav.getAllByRole("button", { current: "page" })).toEqual([models]);
  fireEvent.click(screen.getByRole("button", { name: "刷新配置" }));
  expect(refreshSettings).toHaveBeenCalledTimes(2);
});
