import { describe, expect, test } from "bun:test";
import {
  hasMacOverlayTitlebar,
  isDesktopTauriEnv,
  MACOS_TRAFFIC_LIGHT_INSET_PX,
  shouldReserveTrafficLightSpace,
} from "../src/components/shell/windowChrome";

describe("windowChrome", () => {
  test("detects macOS overlay titlebar only when host bridge enables it", () => {
    expect(MACOS_TRAFFIC_LIGHT_INSET_PX).toBe(84);
    expect(hasMacOverlayTitlebar({ platform: "macos", overlayTitlebar: true })).toBe(true);
    expect(hasMacOverlayTitlebar({ platform: "windows", overlayTitlebar: false })).toBe(false);
    expect(hasMacOverlayTitlebar({ platform: "linux", overlayTitlebar: false })).toBe(false);
    expect(hasMacOverlayTitlebar({})).toBe(false);
    expect(hasMacOverlayTitlebar(undefined)).toBe(false);
  });

  test("reserves traffic light inset only on macOS overlay windowed mode and collapses in fullscreen", () => {
    expect(shouldReserveTrafficLightSpace(true, false)).toBe(true);
    expect(shouldReserveTrafficLightSpace(true, true)).toBe(false);
    expect(shouldReserveTrafficLightSpace(false, false)).toBe(false);
    expect(shouldReserveTrafficLightSpace(false, true)).toBe(false);
  });

  test("distinguishes Tauri desktop host from plain browser preview", () => {
    expect(isDesktopTauriEnv({ platform: "macos", overlayTitlebar: true })).toBe(true);
    expect(isDesktopTauriEnv({ platform: "windows", overlayTitlebar: false })).toBe(true);
    expect(isDesktopTauriEnv({})).toBe(false);
    expect(isDesktopTauriEnv(undefined)).toBe(false);
  });
});
