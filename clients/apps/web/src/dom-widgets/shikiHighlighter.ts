import type { ThemedToken } from "shiki/core";

export const SUPPORTED_SHIKI_LANGS = [
  "typescript",
  "javascript",
  "tsx",
  "rust",
  "python",
  "bash",
  "json",
  "toml",
  "markdown",
  "diff",
  "css",
  "html",
  "sql",
  "yaml",
] as const;

export type SupportedShikiLang = (typeof SUPPORTED_SHIKI_LANGS)[number];

const LANG_ALIASES: Record<string, SupportedShikiLang> = {
  ts: "typescript",
  typescript: "typescript",
  mts: "typescript",
  cts: "typescript",
  js: "javascript",
  javascript: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "tsx",
  tsx: "tsx",
  rs: "rust",
  rust: "rust",
  py: "python",
  python: "python",
  sh: "bash",
  shell: "bash",
  zsh: "bash",
  bash: "bash",
  json: "json",
  jsonc: "json",
  toml: "toml",
  md: "markdown",
  markdown: "markdown",
  diff: "diff",
  patch: "diff",
  css: "css",
  html: "html",
  htm: "html",
  sql: "sql",
  yml: "yaml",
  yaml: "yaml",
};

export function normalizeShikiLanguage(raw?: string): SupportedShikiLang | null {
  if (!raw) return null;
  const cleaned = raw.trim().toLowerCase();
  return LANG_ALIASES[cleaned] ?? null;
}

export async function tokenizeWithShiki(
  code: string,
  language: string | undefined,
  isDark: boolean
): Promise<ThemedToken[][] | null> {
  const lang = normalizeShikiLanguage(language);
  if (!lang) return null;
  try {
    const { highlightCodeLines } = await import("./shikiCore");
    return await highlightCodeLines(code, lang, isDark);
  } catch {
    return null;
  }
}
