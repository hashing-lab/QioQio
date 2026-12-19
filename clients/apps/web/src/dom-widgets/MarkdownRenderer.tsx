import type { ReactNode } from "react";
import { ShikiCodeBlock } from "./ShikiCodeBlock";

export interface MarkdownRendererProps {
  markdown: string;
  className?: string;
  interactiveLinks?: boolean;
}

type Block =
  | { type: "code"; language: string; code: string }
  | { type: "heading"; level: number; text: string }
  | { type: "blockquote"; lines: string[] }
  | { type: "list"; ordered: boolean; items: string[] }
  | { type: "hr" }
  | { type: "paragraph"; text: string };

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

    if (/^(\*\s*\*\s*\*|-\s*-\s*-|_\s*_\s*_)\s*$/.test(line.trim())) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
    if (headingMatch) {
      blocks.push({
        type: "heading",
        level: headingMatch[1]!.length,
        text: headingMatch[2]!.trim(),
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
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i]!)) {
        items.push(lines[i]!.replace(/^\s*\d+\.\s+/, ""));
        i += 1;
      }
      blocks.push({ type: "list", ordered: true, items });
      continue;
    }

    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i]!.trim() !== "" &&
      !/^```/.test(lines[i]!) &&
      !/^(#{1,4})\s+/.test(lines[i]!) &&
      !lines[i]!.startsWith(">") &&
      !/^\s*[-*+]\s+/.test(lines[i]!) &&
      !/^\s*\d+\.\s+/.test(lines[i]!)
    ) {
      paraLines.push(lines[i]!);
      i += 1;
    }
    // A fence with unsupported info text is still literal content.
    if (paraLines.length === 0) {
      paraLines.push(line);
      i += 1;
    }
    blocks.push({ type: "paragraph", text: paraLines.join("\n") });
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
  markdown, className = "", interactiveLinks = true,
}: MarkdownRendererProps) {
  const blocks = parseBlocks(markdown);

  return (
    <div
      className={`text-[var(--qio-font-body)] leading-[1.68] text-[var(--qio-text)] space-y-3 ${className}`}
    >
      {blocks.map((block, idx) => {
        switch (block.type) {
          case "code":
            return <ShikiCodeBlock key={idx} code={block.code} language={block.language} />;
          case "heading": {
            const cls =
              block.level === 1
                ? "text-[var(--qio-font-lg)] font-semibold tracking-tight mt-3"
                : block.level === 2
                  ? "text-[16px] font-semibold tracking-tight mt-2.5"
                  : "text-[var(--qio-font-body)] font-semibold mt-2";
            return (
              <div key={idx} className={cls}>
                {renderInline(block.text, interactiveLinks)}
              </div>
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
              <ol key={idx} className="list-decimal pl-5 space-y-1">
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
