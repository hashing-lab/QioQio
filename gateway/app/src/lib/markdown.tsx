import * as React from "react";

/** Minimal Markdown renderer for DESIGN.md: headings, paragraphs, nested lists, tables, code fences, **bold**, `code`. */
type Block =
  | { t: "h"; level: number; text: string }
  | { t: "p"; text: string }
  | { t: "list"; ordered: boolean; items: Block[][] }
  | { t: "table"; rows: string[][] }
  | { t: "code"; text: string };

const LIST_RE = /^(\s*)([-*]|\d+\.)\s+(.*)$/;
const indentOf = (l: string) => l.length - l.trimStart().length;

function parse(lines: string[]): Block[] {
  const out: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    if (line.trimStart().startsWith("```")) {
      const buf: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trimStart().startsWith("```")) buf.push(lines[i++]);
      i++;
      out.push({ t: "code", text: buf.join("\n") });
      continue;
    }
    const h = /^(#{1,6})\s+(.*)$/.exec(line);
    if (h) {
      out.push({ t: "h", level: h[1].length, text: h[2] });
      i++;
      continue;
    }
    if (line.trimStart().startsWith("|")) {
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trimStart().startsWith("|")) {
        const l = lines[i++].trim();
        if (/^\|[\s:|-]+\|$/.test(l)) continue;
        rows.push(
          l
            .slice(1, -1)
            .split("|")
            .map((c) => c.trim()),
        );
      }
      out.push({ t: "table", rows });
      continue;
    }
    const m = LIST_RE.exec(line);
    if (m && indentOf(line) === 0) {
      const ordered = /\d/.test(m[2]);
      const items: string[][] = [];
      while (i < lines.length) {
        const l = lines[i];
        const lm = LIST_RE.exec(l);
        if (lm && indentOf(l) === 0 && /\d/.test(lm[2]) === ordered) {
          items.push([lm[3]]);
          i++;
          continue;
        }
        if (!l.trim()) {
          let j = i + 1;
          while (j < lines.length && !lines[j].trim()) j++;
          const next = lines[j];
          if (
            next !== undefined &&
            (indentOf(next) > 0 ||
              (LIST_RE.test(next) && /\d/.test(LIST_RE.exec(next)![2]) === ordered))
          ) {
            items[items.length - 1].push("");
            i++;
            continue;
          }
          break;
        }
        if (indentOf(l) > 0 && items.length) {
          const strip = Math.min(indentOf(l), ordered ? 3 : 2);
          items[items.length - 1].push(l.slice(strip));
          i++;
          continue;
        }
        break;
      }
      out.push({ t: "list", ordered, items: items.map((it) => parse(it)) });
      continue;
    }
    const buf: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^(#{1,6})\s/.test(lines[i]) &&
      !lines[i].trimStart().startsWith("|") &&
      !lines[i].trimStart().startsWith("```") &&
      !(LIST_RE.test(lines[i]) && indentOf(lines[i]) === 0)
    )
      buf.push(lines[i++].trim());
    out.push({ t: "p", text: buf.join(" ") });
  }
  return out;
}

function inline(text: string): React.ReactNode[] {
  return text.split(/(\*\*[^*]+\*\*|`[^`]+`)/g).map((part, i) => {
    if (part.startsWith("**") && part.endsWith("**"))
      return (
        <strong key={i} className="font-semibold text-fg">
          {part.slice(2, -2)}
        </strong>
      );
    if (part.startsWith("`") && part.endsWith("`"))
      return (
        <code
          key={i}
          className="rounded-[4px] bg-black/[0.05] px-1 py-px font-mono text-[0.88em] dark:bg-white/10"
        >
          {part.slice(1, -1)}
        </code>
      );
    return <React.Fragment key={i}>{part}</React.Fragment>;
  });
}

export const slug = (s: string) =>
  s
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-|-$/g, "")
    .toLowerCase();

function render(blocks: Block[], tight = false): React.ReactNode[] {
  return blocks.map((b, i) => {
    switch (b.t) {
      case "h":
        if (b.level === 1)
          return (
            <h1 key={i} className="mb-3 text-[24px] font-bold tracking-tight">
              {inline(b.text)}
            </h1>
          );
        if (b.level === 2)
          return (
            <h2
              key={i}
              id={slug(b.text)}
              className="mt-9 mb-3 scroll-mt-4 border-b border-line pb-2 text-[18px] font-semibold tracking-tight"
            >
              {inline(b.text)}
            </h2>
          );
        return (
          <h3
            key={i}
            id={slug(b.text)}
            className="mt-6 mb-2 scroll-mt-4 text-[14.5px] font-semibold"
          >
            {inline(b.text)}
          </h3>
        );
      case "p":
        return (
          <p key={i} className={tight ? "my-0" : "my-2.5"}>
            {inline(b.text)}
          </p>
        );
      case "code":
        return (
          <pre
            key={i}
            className="thin-scroll my-3 overflow-x-auto rounded-[9px] bg-black/[0.04] p-3.5 font-mono text-[11.5px] leading-relaxed text-fg dark:bg-white/[0.05]"
          >
            {b.text}
          </pre>
        );
      case "table":
        return (
          <div
            key={i}
            className="my-3 overflow-x-auto rounded-[9px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]"
          >
            <table className="w-full text-[12.5px]">
              <thead>
                <tr className="border-b border-line bg-black/[0.025] text-left dark:bg-white/[0.03]">
                  {b.rows[0].map((c, j) => (
                    <th key={j} className="px-3 py-1.5 font-semibold">
                      {inline(c)}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {b.rows.slice(1).map((r, k) => (
                  <tr key={k} className="border-b border-line align-top last:border-0">
                    {r.map((c, j) => (
                      <td key={j} className="px-3 py-1.5 text-fg-2">
                        {inline(c)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
      case "list": {
        const Tag = b.ordered ? "ol" : "ul";
        return (
          <Tag
            key={i}
            className={`${tight ? "my-1" : "my-2.5"} flex flex-col gap-1 pl-5 ${b.ordered ? "list-decimal" : "list-disc"} marker:text-fg-3`}
          >
            {b.items.map((it, k) => (
              <li key={k}>{render(it, true)}</li>
            ))}
          </Tag>
        );
      }
    }
  });
}

export function Markdown({ source }: { source: string }) {
  const blocks = React.useMemo(() => parse(source.split("\n")), [source]);
  return <div className="text-[13px] leading-relaxed text-fg-2">{render(blocks)}</div>;
}

export function headings(source: string) {
  return source
    .split("\n")
    .filter((l) => /^##\s/.test(l))
    .map((l) => l.replace(/^##\s+/, ""));
}
