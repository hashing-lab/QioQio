# Embedded Syntax Highlighting Themes Attribution

QioQio Desktop bundles 14 TextMate color themes from the open-source `tm-themes` distribution for independent syntax highlighting in pure Rust (`crates/desktop/src/theme/code_theme.rs`), with zero JavaScript runtime, Node.js, or WebView dependencies.

- **Upstream Repository**: https://github.com/shikijs/textmate-grammars-themes
- **Package**: `tm-themes` `v1.12.12`
- **Wrapper / Distribution License**: MIT License (© Anthony Fu & Pine Wu)
- **Individual Theme Licenses**: Preserved verbatim in [`NOTICE`](./NOTICE) (MIT / Apache-2.0 / upstream permissive licenses per theme).

## Bundled Themes & Default App Theme Mapping

| App UI Theme | Default Code Theme (`Auto`) | Source File |
|---|---|---|
| White (`Light`) | GitHub Light | `github-light.json` |
| Black (`Night`) | GitHub Dark | `github-dark.json` |
| QioQio Cream | Rosé Pine Dawn | `rose-pine-dawn.json` |
| QioQio Midnight | One Dark Pro | `one-dark-pro.json` |

Additional curated themes included: `catppuccin-latte.json`, `catppuccin-mocha.json`, `dracula.json`, `nord.json`, `tokyo-night.json`, `gruvbox-dark-medium.json`, `gruvbox-light-medium.json`, `monokai.json`, `material-theme-darker.json`, `material-theme-lighter.json`.
