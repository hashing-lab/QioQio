import { Check, Copy } from "lucide-react";
import { useEffect, useState } from "react";
import type { ThemedToken } from "shiki/core";
import { normalizeShikiLanguage, tokenizeWithShiki } from "./shikiHighlighter";

export interface ShikiCodeBlockProps {
  code: string;
  language?: string;
  showLineNumbers?: boolean;
  maxHeightPx?: number;
}

function usePrefersDark(): boolean {
  const [dark, setDark] = useState<boolean>(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
    return window.matchMedia("(prefers-color-scheme: dark)").matches;
  });

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => setDark(mq.matches);
    mq.addEventListener?.("change", onChange);
    return () => mq.removeEventListener?.("change", onChange);
  }, []);

  return dark;
}

export function ShikiCodeBlock({
  code,
  language,
  showLineNumbers = true,
  maxHeightPx,
}: ShikiCodeBlockProps) {
  const isDark = usePrefersDark();
  const [tokens, setTokens] = useState<ThemedToken[][] | null>(null);
  const [copied, setCopied] = useState(false);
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

  const handleCopy = async () => {
    try {
      await navigator.clipboard?.writeText(code);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  };

  const lines = code.split(/\r?\n/);

  return (
    <div className="rounded-lg border border-[var(--qio-line)] bg-[var(--qio-surface)] overflow-hidden my-2">
      <div className="flex items-center justify-between px-3 py-1.5 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)] text-xs text-[var(--qio-secondary)]">
        <span className="font-mono uppercase tracking-wide text-[11px]">
          {language?.trim() || "text"}
        </span>
        <button
          type="button"
          onClick={() => void handleCopy()}
          className="inline-flex items-center gap-1 px-2 py-0.5 rounded hover:bg-[var(--qio-hover)] text-[var(--qio-text)] transition-colors cursor-pointer"
          aria-label="Copy code"
        >
          {copied ? <Check className="w-3.5 h-3.5 text-[var(--qio-success)]" /> : <Copy className="w-3.5 h-3.5" />}
          <span>{copied ? "Copied" : "Copy"}</span>
        </button>
      </div>
      <div
        className="overflow-auto qio-scrollbar p-3 font-mono text-xs leading-relaxed"
        style={maxHeightPx ? { maxHeight: `${maxHeightPx}px` } : undefined}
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
                  <td className="whitespace-pre text-[var(--qio-text)]">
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
