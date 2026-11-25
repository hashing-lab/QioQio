import { describe, expect, it } from "bun:test";
import {
  applyNoAutoCapitalizeInTree,
  applyNoAutoCapitalizeToElement,
} from "../src/core/inputDefaults";

function createFakeElement(tag: string, attrs: Record<string, string> = {}, children: Element[] = []) {
  const map = new Map<string, string>(
    Object.entries(attrs).map(([k, v]) => [k.toLowerCase(), v]),
  );
  const el: Record<string, unknown> = {
    tagName: tag.toUpperCase(),
    getAttribute(name: string) {
      return map.get(name.toLowerCase()) ?? null;
    },
    setAttribute(name: string, val: string) {
      map.set(name.toLowerCase(), String(val));
    },
    querySelectorAll() {
      return children;
    },
  };
  return el as unknown as Element;
}

describe("inputDefaults", () => {
  it("disables autocapitalize, autocorrect, and spellcheck on text inputs, textareas, and contenteditables", () => {
    const textInput = createFakeElement("input", { type: "text" });
    const searchInput = createFakeElement("input");
    const textarea = createFakeElement("textarea");
    const editable = createFakeElement("div", { contenteditable: "true" });

    for (const el of [textInput, searchInput, textarea, editable]) {
      applyNoAutoCapitalizeToElement(el);
      expect(el.getAttribute("autocapitalize")).toBe("none");
      expect(el.getAttribute("autocorrect")).toBe("off");
      expect(el.getAttribute("spellcheck")).toBe("false");
    }
  });

  it("skips non-text inputs and elements opting out with data-allow-autocapitalize", () => {
    const fileInput = createFakeElement("input", { type: "file" });
    const checkbox = createFakeElement("input", { type: "checkbox" });
    const optOut = createFakeElement("input", {
      type: "text",
      "data-allow-autocapitalize": "true",
    });

    const container = createFakeElement("div", {}, [fileInput, checkbox, optOut]);
    applyNoAutoCapitalizeInTree(container);

    expect(fileInput.getAttribute("autocapitalize")).toBeNull();
    expect(checkbox.getAttribute("autocapitalize")).toBeNull();
    expect(optOut.getAttribute("autocapitalize")).toBeNull();
  });
});
