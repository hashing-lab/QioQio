import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { resolveDeviceLayout, useDeviceLayout } from "../hooks/useDeviceLayout";

describe("useDeviceLayout", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("resolves mobile when viewport < 768px or pointer is coarse or hover is none", () => {
    expect(resolveDeviceLayout(1280, false, false, "auto")).toBe("desktop");
    expect(resolveDeviceLayout(767, false, false, "auto")).toBe("mobile");
    expect(resolveDeviceLayout(1024, true, false, "auto")).toBe("mobile");
    expect(resolveDeviceLayout(1024, false, true, "auto")).toBe("mobile");
  });

  it("honors explicit manual overrides over viewport & pointer heuristics", () => {
    expect(resolveDeviceLayout(390, true, true, "desktop")).toBe("desktop");
    expect(resolveDeviceLayout(1440, false, false, "mobile")).toBe("mobile");
  });

  it("persists manual override to localStorage", () => {
    Object.defineProperty(window, "innerWidth", { writable: true, configurable: true, value: 1200 });
    const { result } = renderHook(() => useDeviceLayout());
    expect(result.current.layout).toBe("desktop");

    act(() => {
      result.current.setOverride("mobile");
    });

    expect(result.current.layout).toBe("mobile");
    expect(window.localStorage.getItem("qioqio_layout_override_v1")).toBe("mobile");
  });
});
