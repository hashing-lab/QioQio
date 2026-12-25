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
it("joins visible inline text, but never crosses controls or list boundaries", () => {
  const body = document.createElement("ul");
  body.innerHTML = '<li>😀İ中<strong>NE</strong><a>EDLE</a></li><li>x<button></button>y</li>';
  expect(messageHighlightRanges(body,"中needle").map(r => r.toString())).toEqual(["中NEEDLE"]);
  expect(messageHighlightRanges(body,"ex")).toHaveLength(0);
  expect(messageHighlightRanges(body,"xy")).toHaveLength(0);
});
it("separates block and hidden boundaries, preserving original Unicode offsets", () => {
  const root = document.createElement("div");
  root.innerHTML = '<p>😀İΟΣ</p><p>Ne<strong>ed</strong>le Needle</p>';
  const hits = (s:string) => messageHighlightRanges(root,s).map(r=>r.toString());
  expect(hits("i\u0307ος")).toEqual(["İΟΣ"]);
  expect(hits("i")).toEqual([]);
  expect(hits("needle")).toEqual(["Needle","Needle"]);
  expect(hits("ςne")).toEqual([]);
  for (const barrier of ['<br>', '<span hidden>x</span>', '<i aria-hidden="true">x</i>', '<b data-search-exclude>x</b>']) {
    root.innerHTML = 'a'+barrier+'b';
    expect(hits("ab")).toEqual([]);
  }
});

it("respects case across inline formatting", () => {
  const p = document.createElement("p");
  p.innerHTML = "Nee<strong>dle</strong> needle";
  expect(messageHighlightRanges(p, "Needle", true).map(r => r.toString())).toEqual(["Needle"]);
  expect(messageHighlightRanges(p, "Needle")).toHaveLength(2);
});
