import type { ReactNode } from "react";
import { ShikiCodeBlock } from "./ShikiCodeBlock";

export interface MarkdownRendererProps {
  markdown: string;
  className?: string;
  interactiveLinks?: boolean;
  wrapCodeLines?: boolean;
}

type Block =
  | { type: "code"; language: string; code: string }
  | { type: "heading"; tag: (typeof headingTags)[number]; text: string }
  | { type: "blockquote"; lines: string[] }
  | { type: "list"; ordered: boolean; start?: number; items: string[] }
  | { type: "hr" }
  | { type: "paragraph"; text: string };

const headingTags = ["h1", "h2", "h3", "h4", "h5", "h6"] as const;
// ATX headings may be indented up to three spaces. A seventh hash is literal.
const atxHeading = /^ {0,3}(#{1,6})(?:[ \t]+(.*))?$/;

const setextUnderline = /^ {0,3}(=+|-+)[ \t]*$/;
const thematicBreak = /^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$/;

function parseBlocks(markdown: string): Block[] {
  const lines = markdown.split(/\r?\n/);
  const blocks: Block[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i]!;
    if (line.trim() === "") {
      i += 1;
      continue;
    }

    const fenceMatch = line.match(/^```([A-Za-z0-9_+-]*)(?:[ \t]+.*)?$/);
    if (fenceMatch) {
      const lang = fenceMatch[1] ?? "";
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !/^```\s*$/.test(lines[i]!)) {
        codeLines.push(lines[i]!);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({ type: "code", language: lang, code: codeLines.join("\n") });
      continue;
    }

    if (thematicBreak.test(line)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    const headingMatch = line.match(atxHeading);
    if (headingMatch) {
      blocks.push({
        type: "heading",
        tag: headingTags[headingMatch[1]!.length - 1]!,
        text: (headingMatch[2] ?? "").replace(/(?:^|[ \t]+)#+[ \t]*$/, "").trim(),
      });
      i += 1;
      continue;
    }

    if (line.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i]!.startsWith(">")) {
        quoteLines.push(lines[i]!.replace(/^>\s?/, ""));
        i += 1;
      }
      blocks.push({ type: "blockquote", lines: quoteLines });
      continue;
    }

    if (/^\s*[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i]!)) {
        items.push(lines[i]!.replace(/^\s*[-*+]\s+/, ""));
        i += 1;
      }
      blocks.push({ type: "list", ordered: false, items });
      continue;
    }

    if (/^\s*\d+\.\s+/.test(line)) {
      const start = Number.parseInt(line.trimStart(), 10);
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i]!)) {
        items.push(lines[i]!.replace(/^\s*\d+\.\s+/, ""));
        i += 1;
      }
      blocks.push({ type: "list", ordered: true, start: Number.isSafeInteger(start) && start <= 999999999 ? start : undefined, items });
      continue;
    }

    const paraLines: string[] = [];
    let setext: "h1" | "h2" | undefined;
    while (i < lines.length && lines[i]!.trim() !== "") {
      const next = lines[i]!;
      // A Setext underline takes precedence over a separator or empty list marker.
      const underline = paraLines.length && !/^(?: {4}| {0,3}\t)/.test(paraLines[0]!)
        ? setextUnderline.exec(next) : null;
      if (underline) {
        setext = underline[1]![0] === "=" ? "h1" : "h2";
        i += 1;
        break;
      }
      if (
        /^```/.test(next) || atxHeading.test(next) || thematicBreak.test(next) ||
        next.startsWith(">") || /^\s*[-*+]\s+/.test(next) || /^\s*\d+\.\s+/.test(next)
      ) break;
      paraLines.push(lines[i]!);
      i += 1;
    }
    // A fence with unsupported info text is still literal content.
    if (paraLines.length === 0) {
      paraLines.push(line);
      i += 1;
    }
    const text = paraLines.join("\n");
    blocks.push(setext ? { type: "heading", tag: setext, text } : { type: "paragraph", text });
  }

  return blocks;
}

function isSafeHref(url: string): boolean {
  const trimmed = url.trim().toLowerCase();
  return (
    trimmed.startsWith("https://") ||
    trimmed.startsWith("http://") ||
    trimmed.startsWith("mailto:")
  );
}

function renderInline(text: string, interactiveLinks: boolean): ReactNode[] {
  const pattern = /(`[^`]+`|\*\*[^*]+\*\*|\[[^\]]+\]\([^)]+\))/g;
  const parts: ReactNode[] = [];
  let lastIdx = 0;
  let match: RegExpExecArray | null;
  let key = 0;

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIdx) {
      parts.push(text.slice(lastIdx, match.index));
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      parts.push(
        <code
          key={key++}
          className="px-1.5 py-[1px] rounded-[5px] bg-[var(--qio-code-inline)] font-mono text-[0.88em] text-[var(--qio-text)]"
        >
          {token.slice(1, -1)}
        </code>
      );
    } else if (token.startsWith("**") && token.endsWith("**")) {
      parts.push(
        <strong key={key++} className="font-semibold text-[var(--qio-text)]">
          {token.slice(2, -2)}
        </strong>
      );
    } else {
      const linkMatch = token.match(/^\[([^\]]+)\]\(([^)]+)\)$/);
      if (linkMatch) {
        const [, label, href] = linkMatch;
        if (interactiveLinks && href && isSafeHref(href)) {
          parts.push(
            <a
              key={key++}
              href={href}
              target="_blank"
              rel="noopener noreferrer"
              className="text-[var(--qio-accent)] underline underline-offset-2"
            >
              {label}
            </a>
          );
        } else {
          parts.push(label);
        }
      } else {
        parts.push(token);
      }
    }
    lastIdx = match.index + token.length;
  }

  if (lastIdx < text.length) {
    parts.push(text.slice(lastIdx));
  }
  return parts;
}

export function MarkdownRenderer({
  markdown, className = "", interactiveLinks = true, wrapCodeLines = false,
}: MarkdownRendererProps) {
  const blocks = parseBlocks(markdown);

  return (
    <div
      className={`text-[var(--qio-font-body)] leading-[1.68] text-[var(--qio-text)] space-y-3 ${className}`}
    >
      {blocks.map((block, idx) => {
        switch (block.type) {
          case "code":
            return <ShikiCodeBlock key={idx} code={block.code} language={block.language} wrapLines={wrapCodeLines} />;
          case "heading": {
            const Heading = block.tag;
            const cls =
              Heading === "h1"
                ? "text-[var(--qio-font-lg)] font-semibold tracking-tight mt-3"
                : Heading === "h2"
                  ? "text-[16px] font-semibold tracking-tight mt-2.5"
                  : "text-[var(--qio-font-body)] font-semibold mt-2";
            return (
              <Heading key={idx} className={`[overflow-wrap:anywhere] ${cls}`}>
                {renderInline(block.text, interactiveLinks)}
              </Heading>
            );
          }
          case "blockquote":
            return (
              <blockquote
                key={idx}
                className="border-l-2 border-[var(--qio-accent)] pl-3 text-[var(--qio-secondary)] italic"
              >
                {block.lines.map((l, i) => (
                  <div key={i}>{renderInline(l, interactiveLinks)}</div>
                ))}
              </blockquote>
            );
          case "list":
            return block.ordered ? (
              <ol key={idx} start={block.start === 1 ? undefined : block.start} style={String((block.start ?? 1) + block.items.length - 1).length > 1 ? { paddingInlineStart: `calc(${String((block.start ?? 1) + block.items.length - 1).length}ch + 0.85em)` } : undefined} className="list-decimal pl-5 space-y-1">
                {block.items.map((item, i) => (
                  <li key={i}>{renderInline(item, interactiveLinks)}</li>
                ))}
              </ol>
            ) : (
              <ul key={idx} className="list-disc pl-5 space-y-1">
                {block.items.map((item, i) => (
                  <li key={i}>{renderInline(item, interactiveLinks)}</li>
                ))}
              </ul>
            );
          case "hr":
            return <hr key={idx} className="border-t border-[var(--qio-line)] my-2" />;
          case "paragraph":
            return (
              <p key={idx} className="whitespace-pre-wrap break-words">
                {renderInline(block.text, interactiveLinks)}
              </p>
            );
        }
      })}
    </div>
  );
}

/** Searchable document body only, excluding controls and link destinations. */
export function markdownBodyText(markdown: string): string {
  const inline = (s: string) => renderInline(s, false).map(n =>
    typeof n === "string" ? n :
      n && typeof n === "object" && "props" in n &&
      typeof (n.props as {children?:unknown}).children === "string"
        ? (n.props as {children:string}).children : ""
  ).join("");
  return parseBlocks(markdown).map(b => {
    switch (b.type) {
      case "code": return b.code;
      case "heading": case "paragraph": return inline(b.text);
      case "blockquote": return b.lines.map(inline).join("\n");
      case "list": return b.items.map(inline).join("\n");
      case "hr": return "";
    }
  }).join("\n");
}
