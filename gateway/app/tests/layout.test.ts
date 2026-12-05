import { describe, expect, test } from "bun:test";
import { layoutFor } from "../src/components/shell/layout";

describe("layoutFor", () => {
  test("keeps sidebar full at compact default window width 1040", () => {
    const layout = layoutFor(1040);
    expect(layout.sidebar).toBe("full");
    expect(layout.inspector).toBe("fixed");
    expect(layout.compactStatus).toBe(false);
    expect(layout.narrow).toBe(false);
  });

  test("keeps sidebar full down to 840px and auto-collapses only below 840px", () => {
    expect(layoutFor(840).sidebar).toBe("full");
    expect(layoutFor(839).sidebar).toBe("hidden");
  });
});
