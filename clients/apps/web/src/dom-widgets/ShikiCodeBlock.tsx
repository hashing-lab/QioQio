import { Check, CircleAlert, Copy } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ThemedToken } from "shiki/core";
import { normalizeShikiLanguage, tokenizeWithShiki } from "./shikiHighlighter";
import { useClipboardFeedback } from "./useClipboardFeedback";

export interface ShikiCodeBlockProps {
  code: string;
  language?: string;
  showLineNumbers?: boolean;
  wrapLines?: boolean;
  maxHeightPx?: number;
  viewportMaxHeight?: string;
  horizontalScroll?: { left: number };
}

function readResolvedDark(): boolean {
  if (typeof document !== "undefined") {
    const resolved = document.documentElement.dataset.resolvedDark;
    if (resolved === "true") return true;
    if (resolved === "false") return false;
    const explicit = document.documentElement.dataset.theme;
    if (explicit === "midnight" || explicit === "night") return true;
    if (explicit === "cream" || explicit === "light") return false;
  }
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia("(prefers-color-scheme: dark)").matches;
}

function usePrefersDark(): boolean {
  const [dark, setDark] = useState<boolean>(readResolvedDark);

  useEffect(() => {
    const sync = () => setDark(readResolvedDark());
    const mq =
      typeof window !== "undefined" && typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-color-scheme: dark)")
        : null;
    mq?.addEventListener?.("change", sync);
    const observer =
      typeof MutationObserver !== "undefined" && typeof document !== "undefined"
        ? new MutationObserver(sync)
        : null;
    if (observer && typeof document !== "undefined") {
      observer.observe(document.documentElement, {
        attributes: true,
        attributeFilter: ["data-theme", "data-resolved-dark"],
      });
    }
    return () => {
      mq?.removeEventListener?.("change", sync);
      observer?.disconnect();
    };
  }, []);

  return dark;
}

export function ShikiCodeBlock({
  code,
  language,
  showLineNumbers = true,
  wrapLines = false,
  maxHeightPx,
  viewportMaxHeight,
  horizontalScroll,
}: ShikiCodeBlockProps) {
  const isDark = usePrefersDark();
  const [tokens, setTokens] = useState<ThemedToken[][] | null>(null);
  const { feedback, copy } = useClipboardFeedback();
  const result = feedback?.result;
  const viewport = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (horizontalScroll && viewport.current) viewport.current.scrollLeft = horizontalScroll.left;
  }, [horizontalScroll]);
  const normalizedLang = normalizeShikiLanguage(language);

  useEffect(() => {
    let active = true;
    setTokens(null);
    if (!normalizedLang) return;
    void tokenizeWithShiki(code, normalizedLang, isDark).then((result) => {
      if (active) setTokens(result);
    });
    return () => {
      active = false;
    };
  }, [code, normalizedLang, isDark]);

  const lines = code.split(/\r?\n/);

  return (
    <div className="min-w-0 rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] overflow-hidden my-3">
      <div className="flex items-center justify-between gap-2 px-3 py-1.5 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-sidebar)] text-xs text-[var(--qio-secondary)]">
        <span title={language?.trim() || "text"} className="min-w-0 flex-1 truncate font-mono uppercase tracking-wide text-[11px]">
          {language?.trim() || "text"}
        </span>
        <button
          type="button"
          onClick={() => void copy("code", code)}
          className="inline-flex shrink-0 items-center gap-1 px-2 py-0.5 rounded-[var(--qio-radius-sm)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] hover:bg-[var(--qio-hover)] text-[var(--qio-text)] transition-colors cursor-pointer"
          aria-label={result === "failed" ? "Retry copying code" : "Copy code"}
        >
          {result === "copied" ? (
            <Check className="w-3.5 h-3.5 text-[var(--qio-success)]" />
          ) : result === "failed" ? (
            <CircleAlert className="w-3.5 h-3.5 text-[var(--qio-danger)]" />
          ) : (
            <Copy className="w-3.5 h-3.5" />
          )}
          <span>{result === "copied" ? "Copied" : result === "failed" ? "Retry" : "Copy"}</span>
        </button>
        <span role="status" className="sr-only">
          {result === "copied" ? "Code copied." : result === "failed" ? "Copy failed. Try again." : ""}
        </span>
      </div>
      <div
        ref={viewport}
        onScroll={horizontalScroll ? (event) => {
          horizontalScroll.left = event.currentTarget.scrollLeft;
        } : undefined}
        role="region"
        aria-label={language?.trim() ? `${language.trim()} code` : "Code excerpt"}
        tabIndex={0}
        className="min-w-0 overflow-auto qio-scrollbar p-3 font-mono text-xs leading-relaxed focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)]"
        style={viewportMaxHeight ? { maxHeight: viewportMaxHeight } : maxHeightPx ? { maxHeight: `${maxHeightPx}px` } : undefined}
      >
        <table className="w-full border-collapse">
          <tbody>
            {lines.map((rawLine, idx) => {
              const lineTokens = tokens?.[idx];
              return (
                <tr key={idx} className="align-top">
                  {showLineNumbers && (
                    <td className="select-none pr-3 text-right text-[var(--qio-muted)] w-8 align-top">
                      {idx + 1}
                    </td>
                  )}
                  <td className={`text-[var(--qio-text)] ${wrapLines ? "whitespace-pre-wrap [overflow-wrap:anywhere]" : "whitespace-pre"}`}>
                    {lineTokens
                      ? lineTokens.map((tok, tIdx) => (
                          <span key={tIdx} style={tok.color ? { color: tok.color } : undefined}>
                            {tok.content}
                          </span>
                        ))
                      : rawLine || " "}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
