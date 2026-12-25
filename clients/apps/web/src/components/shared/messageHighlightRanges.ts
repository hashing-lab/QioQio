// Collect literal matches inside explicitly marked prose. Do not rewrite React nodes.
export function messageHighlightRanges(body: Element, query: string): Range[] {
  const needle = query.trim();
  if (!needle) return [];
  const pattern = new RegExp(needle.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'giu');
  const ranges: Range[] = [];
  const walker = body.ownerDocument.createTreeWalker(body, 4);
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    if (n.parentElement?.closest('button, [hidden], [aria-hidden="true"], [data-search-exclude]')) continue;
    for (const match of (n.nodeValue ?? '').matchAll(pattern)) {
      const range = body.ownerDocument.createRange();
      range.setStart(n, match.index!);
      range.setEnd(n, match.index! + match[0].length);
      ranges.push(range);
    }
  }
  return ranges;
}
