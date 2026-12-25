import { expect, it } from "vitest";
import { messageHighlightRanges } from "../components/shared/messageHighlightRanges";
it("matches visible literal text inside nested prose once without rewriting it", () => {
  const body = document.createElement("blockquote");
  body.innerHTML = '<p><a href="hidden.invalid">中.Needle 中.NEEDLE</a><button>中.Needle</button></p>';
  const original = body.innerHTML;
  expect(messageHighlightRanges(body, "中.Needle").map(r => r.toString())).toEqual(["中.Needle","中.NEEDLE"]);
  expect(messageHighlightRanges(body, "hidden.invalid")).toHaveLength(0);
  expect(body.innerHTML).toBe(original);
});
