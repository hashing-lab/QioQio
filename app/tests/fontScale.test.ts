import { describe, expect, it } from "bun:test";
import {
  DEFAULT_FONT_SIZE_PRESET,
  FONT_SIZE_PRESETS,
  FONT_SCALE_STORAGE_KEY,
  applyFontSizePresetToDom,
  getFontSizeOption,
  isFontSizePreset,
  readFontSizePreset,
} from "../src/core/fontScale";
import {
  DEFAULT_FONT_SCALE_NUMBER,
  scalePxFontSizesInCss,
} from "../src/core/fontScaleCss";

describe("fontScale", () => {
  it("defaults to standard preset with 1.04x scale and 13.5px body size", () => {
    expect(DEFAULT_FONT_SIZE_PRESET).toBe("standard");
    expect(DEFAULT_FONT_SCALE_NUMBER).toBe(1.04);
    const std = getFontSizeOption("standard");
    expect(std.scale).toBe(1.04);
    expect(std.bodyPx).toBe(13.5);
  });

  it("orders presets with strictly increasing scale factors", () => {
    expect(FONT_SIZE_PRESETS.map((p) => p.id)).toEqual([
      "compact",
      "standard",
      "large",
      "xlarge",
    ]);
    for (let i = 1; i < FONT_SIZE_PRESETS.length; i += 1) {
      expect(FONT_SIZE_PRESETS[i].scale).toBeGreaterThan(FONT_SIZE_PRESETS[i - 1].scale);
      expect(FONT_SIZE_PRESETS[i].bodyPx).toBeGreaterThan(FONT_SIZE_PRESETS[i - 1].bodyPx);
    }
  });

  it("reads valid stored presets and falls back safely for invalid values", () => {
    expect(isFontSizePreset("large")).toBe(true);
    expect(isFontSizePreset("huge")).toBe(false);

    expect(readFontSizePreset(null)).toBe("standard");
    expect(readFontSizePreset({ getItem: () => null })).toBe("standard");
    expect(readFontSizePreset({ getItem: () => "invalid-value" })).toBe("standard");
    expect(
      readFontSizePreset({
        getItem: (key) => (key === FONT_SCALE_STORAGE_KEY ? "xlarge" : null),
      }),
    ).toBe("xlarge");
  });

  it("applies --qq-font-scale and dataset.fontSize to target root element", () => {
    const props = new Map<string, string>();
    const fakeRoot = {
      dataset: {} as DOMStringMap,
      style: {
        setProperty: (k: string, v: string) => {
          props.set(k, v);
        },
      },
    } as unknown as HTMLElement;

    applyFontSizePresetToDom("large", fakeRoot);
    expect(props.get("--qq-font-scale")).toBe("1.16");
    expect(fakeRoot.dataset.fontSize).toBe("large");
  });
});

describe("scalePxFontSizesInCss", () => {
  it("rewrites bare px font-size declarations to scale via --qq-font-scale", () => {
    const input = [
      ".a{font-size:11px;line-height:1.4}",
      ".b{font-size: 11.5px}",
      ".c{font-size:12px!important}",
    ].join("\n");
    const output = scalePxFontSizesInCss(input);
    expect(output).toContain("font-size:calc(11px * var(--qq-font-scale, 1.04));");
    expect(output).toContain("font-size:calc(11.5px * var(--qq-font-scale, 1.04))");
    expect(output).toContain("font-size:calc(12px * var(--qq-font-scale, 1.04))!important");
  });

  it("preserves calc(), var(), relative units, and custom properties idempotently", () => {
    const input = [
      ":root{--qq-font-scale:1.04;--foo-font-size:12px}",
      "body{font-size:calc(13px * var(--qq-font-scale))}",
      ".xs{font-size:var(--text-xs)}",
      ".em{font-size:1em}",
      ".pct{font-size:80%}",
    ].join("\n");
    const once = scalePxFontSizesInCss(input);
    expect(once).toBe(input);

    const mixed = ".x{font-size:12.5px}";
    const transformedOnce = scalePxFontSizesInCss(mixed);
    const transformedTwice = scalePxFontSizesInCss(transformedOnce);
    expect(transformedTwice).toBe(transformedOnce);
  });
});
