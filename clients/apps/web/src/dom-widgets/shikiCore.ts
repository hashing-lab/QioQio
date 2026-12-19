import { createHighlighterCore, type HighlighterCore, type ThemedToken } from "shiki/core";
import { createJavaScriptRegexEngine } from "shiki/engine/javascript";
import langBash from "shiki/langs/bash.mjs";
import langCss from "shiki/langs/css.mjs";
import langDiff from "shiki/langs/diff.mjs";
import langHtml from "shiki/langs/html.mjs";
import langJavascript from "shiki/langs/javascript.mjs";
import langJson from "shiki/langs/json.mjs";
import langMarkdown from "shiki/langs/markdown.mjs";
import langPython from "shiki/langs/python.mjs";
import langRust from "shiki/langs/rust.mjs";
import langSql from "shiki/langs/sql.mjs";
import langToml from "shiki/langs/toml.mjs";
import langTsx from "shiki/langs/tsx.mjs";
import langTypescript from "shiki/langs/typescript.mjs";
import langYaml from "shiki/langs/yaml.mjs";
import themeGithubDark from "shiki/themes/github-dark.mjs";
import themeGithubLight from "shiki/themes/github-light.mjs";

let highlighterPromise: Promise<HighlighterCore> | null = null;

export function getSharedHighlighter(): Promise<HighlighterCore> {
  if (!highlighterPromise) {
    highlighterPromise = createHighlighterCore({
      themes: [themeGithubLight, themeGithubDark],
      langs: [
        langTypescript,
        langJavascript,
        langTsx,
        langRust,
        langPython,
        langBash,
        langJson,
        langToml,
        langMarkdown,
        langDiff,
        langCss,
        langHtml,
        langSql,
        langYaml,
      ],
      engine: createJavaScriptRegexEngine({ forgiving: true }),
    });
  }
  return highlighterPromise;
}

export async function highlightCodeLines(
  code: string,
  lang: string,
  isDark: boolean
): Promise<ThemedToken[][]> {
  const highlighter = await getSharedHighlighter();
  const res = highlighter.codeToTokens(code, {
    lang,
    theme: isDark ? "github-dark" : "github-light",
  });
  return res.tokens;
}
