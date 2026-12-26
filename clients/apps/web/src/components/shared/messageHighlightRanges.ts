// Keep React-owned text intact; never bridge controls, line breaks or block boundaries.
export function messageHighlightRanges(body: Element, query: string, caseSensitive = false): Range[] {
  const needle = caseSensitive ? query.trim() : query.trim().toLowerCase();
  if (!needle) return [];
  const ranges: Range[] = [];
  let nodes: Text[] = [];
  function flush() {
    const group = nodes;
    nodes = [];
    const raw = group.map(n => n.data).join("");
    const folded = caseSensitive ? raw : raw.toLowerCase();
    let at = folded.indexOf(needle);
    if (at < 0) return;
    // Map expanded lowercase code points (e.g. İ) back to original UTF-16 offsets.
    const offsets = new Map<number, number>([[0, 0]]);
    if (folded.length !== raw.length) {
      let src = 0, dst = 0;
      for (const ch of raw) { src += ch.length; dst += ch.toLowerCase().length; offsets.set(dst, src); }
    }
    let first = 0, base = 0;
    while (at !== -1) {
      const end = at + needle.length;
      const a = folded.length === raw.length ? at : offsets.get(at);
      const b = folded.length === raw.length ? end : offsets.get(end);
      if (a !== undefined && b !== undefined) {
        while (first < group.length && base + group[first].length <= a) base += group[first++].length;
        let last = first, pos = base;
        while (pos + group[last].length < b) pos += group[last++].length;
        const range = body.ownerDocument.createRange();
        range.setStart(group[first], a-base);
        range.setEnd(group[last], b-pos);
        ranges.push(range);
      }
      at = folded.indexOf(needle, end);
    }
  }
  function visit(n: Node) {
    if (n.nodeType === 3) { if (n.nodeValue) nodes.push(n as Text); return; }
    if (n.nodeType !== 1) return;
    const el = n as Element;
    if (el.matches('br,button,[hidden],[aria-hidden="true"],[data-search-exclude]')) { flush(); return; }
    const block = el !== body && el.matches("p,div,li,ul,ol,blockquote,pre,h1,h2,h3,h4,h5,h6");
    if (block) flush();
    for (const child of el.childNodes) visit(child);
    if (block) flush();
  }
  visit(body);
  flush();
  return ranges;
}
