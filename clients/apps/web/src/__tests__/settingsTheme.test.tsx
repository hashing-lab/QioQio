import type { ComponentProps } from "react";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { UiPrefsProvider } from "../hooks/useThemeAndLocale";
import { SettingsView } from "../components/settings/SettingsView";

vi.mock("../components/settings/SettingsSections", () => ({
  ExtensionsSettingsSection: () => null, ModelsSettingsSection: () => null,
  ModulesSettingsSection: () => null, SystemDevicesSection: () => null,
}));

it("maps the three theme families and brand variants without changing saved modes", () => {
  const stored = new Map([["qioqio.web.locale", "zh-CN"]]);
  const media = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal("localStorage", { getItem: (k: string) => stored.get(k) ?? null, setItem: (k: string, v: string) => stored.set(k,v) });
  vi.stubGlobal("matchMedia", () => media);
  const changeSystem = (dark: boolean) => act(() => { media.matches = dark; media.dispatchEvent(new Event("change")); });
  const renderView = () => render(<UiPrefsProvider><SettingsView role="operator" currentDeviceId={null}
    state={{ refreshSettings: vi.fn() } as unknown as ComponentProps<typeof SettingsView>["state"]} onBack={vi.fn()} onCycleLayout={vi.fn()} /></UiPrefsProvider>);
  const group = (name: string) => within(screen.getByRole("group", { name }));
  const families = () => group("主题配色");
  const variants = () => group("品牌外观");
  const pick = (button: HTMLElement) => { button.focus(); fireEvent.click(button); expect(button).toHaveFocus(); };
  try {
    let view = renderView();
    expect(screen.getByText("主题配色")).toHaveClass("text-[length:var(--qio-font-sm)]");
    expect(families().getAllByRole("button")).toHaveLength(3);
    expect(families().getByRole("button", { pressed: true })).toHaveAccessibleName("QioQio");
    expect(variants().getByRole("button", { pressed: true })).toHaveAccessibleName("跟随系统");
    changeSystem(true); expect(document.documentElement.dataset.resolvedDark).toBe("true");
    for (const [name, id, variant] of [["经典浅色", "light", "暖白"], ["经典深色", "night", "午夜"]]) {
      pick(families().getByRole("button", { name }));
      expect(screen.queryByRole("group", { name: "品牌外观" })).toBeNull();
      expect(stored.get("qioqio.web.theme")).toBe(id);
      view.unmount(); view = renderView();
      expect(families().getByRole("button", { pressed: true })).toHaveAccessibleName(name);
      pick(families().getByRole("button", { name: "QioQio" }));
      expect(variants().getByRole("button", { pressed: true })).toHaveAccessibleName(variant);
    }
    pick(variants().getByRole("button", { name: "午夜" }));
    changeSystem(false); expect(document.documentElement.dataset.resolvedDark).toBe("true");
    view.unmount(); view = renderView();
    expect(variants().getByRole("button", { pressed: true })).toHaveAccessibleName("午夜");
    pick(variants().getByRole("button", { name: "跟随系统" }));
    expect(document.documentElement.dataset.resolvedDark).toBe("false");
    expect(stored.get("qioqio.web.theme")).toBe("system");
  } finally { vi.unstubAllGlobals(); }
});

it("names compact navigation and refresh, and exposes the current section", () => {
  type Props = ComponentProps<typeof SettingsView>;
  const refreshSettings = vi.fn();
  vi.stubGlobal("localStorage", { getItem: (key: string) => key.endsWith(".locale") ? "zh-CN" : null });
  render(<UiPrefsProvider><SettingsView compact role="operator" currentDeviceId={null}
    state={{ refreshSettings } as unknown as Props["state"]} onBack={vi.fn()} onCycleLayout={vi.fn()} /></UiPrefsProvider>);
  vi.unstubAllGlobals();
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
