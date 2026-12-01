//! Streaming-friendly Markdown renderer with `syntect` syntax highlighting for
//! fenced code blocks.
//!
//! Copy-safety guarantee: fenced code lines NEVER prepend box borders or `▎`
//! characters at column 0, so dragging the mouse over rendered code yields 100%
//! pure, compilable source text.

use std::sync::OnceLock;

use iocraft::prelude::*;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Style as SyntectStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PRIMARY, CODE_BLOCK_BG, COLOR_DIM, COLOR_MUTED, COLOR_TEXT,
    LEFT_ACCENT_BAR, hairline, sanitize_terminal_text,
};

struct HighlightAssets {
    syntax_set: SyntaxSet,
    theme: Theme,
}

/// Pre-warms `syntect`'s bundled syntax and theme tables off the UI thread.
pub fn warmup_syntect() {
    let _ = highlight_assets();
}

fn highlight_assets() -> &'static HighlightAssets {
    static ASSETS: OnceLock<HighlightAssets> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = ThemeSet::load_defaults();
        let theme = theme_set
            .themes
            .get("base16-ocean.dark")
            .or_else(|| theme_set.themes.get("Solarized (dark)"))
            .or_else(|| theme_set.themes.values().next())
            .cloned()
            .unwrap_or_default();
        HighlightAssets { syntax_set, theme }
    })
}

fn resolve_syntax<'a>(ss: &'a SyntaxSet, lang: &str) -> &'a SyntaxReference {
    let token = lang.trim().to_ascii_lowercase();
    if token.is_empty() {
        return ss.find_syntax_plain_text();
    }
    if let Some(s) = ss.find_syntax_by_token(&token) {
        return s;
    }
    // Common aliases not in Sublime's default token table (e.g. solidity -> C++/JS).
    let mapped = match token.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "jsx" => "js",
        "sol" | "solidity" => "c++",
        "toml" | "ini" => "ini",
        "zsh" | "fish" | "shell" => "bash",
        "yml" => "yaml",
        "py" => "python",
        "md" => "markdown",
        _ => "",
    };
    if !mapped.is_empty()
        && let Some(s) = ss.find_syntax_by_token(mapped)
    {
        return s;
    }
    ss.find_syntax_plain_text()
}

fn syntect_to_mixed(text: &str, style: SyntectStyle) -> MixedTextContent {
    let fg = style.foreground;
    let mut seg = MixedTextContent::new(text).color(Color::Rgb {
        r: fg.r,
        g: fg.g,
        b: fg.b,
    });
    if style.font_style.contains(FontStyle::BOLD) {
        seg = seg.weight(Weight::Bold);
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        seg = seg.italic();
    }
    if style.font_style.contains(FontStyle::UNDERLINE) {
        seg = seg.decoration(TextDecoration::Underline);
    }
    seg
}

/// Highlights a fenced code block into styled `iocraft` rows without any
/// left-side border characters, keeping drag-select copy 100% pure source.
fn render_code_block_element(lang: &str, code: &str) -> AnyElement<'static> {
    let assets = highlight_assets();
    let syntax = resolve_syntax(&assets.syntax_set, lang);
    let mut highlighter = HighlightLines::new(syntax, &assets.theme);

    let mut code_rows: Vec<AnyElement<'static>> = Vec::new();
    let clean = sanitize_terminal_text(code);
    for raw_line in clean.split('\n') {
        let with_nl = format!("{raw_line}\n");
        let spans: Vec<MixedTextContent> = match highlighter.highlight_line(&with_nl, &assets.syntax_set)
        {
            Ok(ranges) => {
                let mut out = Vec::with_capacity(ranges.len());
                for (style, piece) in ranges {
                    let trimmed = piece.strip_suffix('\n').unwrap_or(piece);
                    if !trimmed.is_empty() {
                        out.push(syntect_to_mixed(trimmed, style));
                    }
                }
                if out.is_empty() {
                    vec![MixedTextContent::new(" ")]
                } else {
                    out
                }
            }
            Err(_) => vec![MixedTextContent::new(raw_line).color(COLOR_TEXT)],
        };
        code_rows.push(
            element! {
                MixedText(contents: spans, wrap: TextWrap::Wrap)
            }
            .into_any(),
        );
    }

    let badge = if lang.trim().is_empty() {
        "code".to_owned()
    } else {
        sanitize_terminal_text(lang.trim())
    };

    element! {
        View(
            flex_direction: FlexDirection::Column,
            margin_top: 1,
            margin_bottom: 1,
            padding_left: 2,
            padding_right: 1,
            background_color: CODE_BLOCK_BG,
        ) {
            Text(
                content: badge,
                color: ACCENT_CODE,
                weight: Weight::Light,
            )
            #(code_rows)
        }
    }
    .into_any()
}

/// Parses inline markdown constructs (`` `code` ``, `**bold**`, `*italic*`,
/// `[label](https://...)`) into `MixedTextContent` segments.
pub fn parse_inline_markdown(line: &str, base_color: Color) -> Vec<MixedTextContent> {
    let clean = sanitize_terminal_text(line);
    let mut out = Vec::new();
    let mut rest = clean.as_str();
    let mut plain = String::new();

    let flush_plain = |buf: &mut String, dest: &mut Vec<MixedTextContent>| {
        if !buf.is_empty() {
            dest.push(MixedTextContent::new(std::mem::take(buf)).color(base_color));
        }
    };

    while !rest.is_empty() {
        if let Some(after_tick) = rest.strip_prefix('`')
            && let Some(end) = after_tick.find('`')
            && end > 0
        {
            flush_plain(&mut plain, &mut out);
            let code_seg = &after_tick[..end];
            out.push(
                MixedTextContent::new(format!(" {code_seg} "))
                    .color(ACCENT_CODE)
                    .weight(Weight::Normal),
            );
            rest = &after_tick[end + 1..];
            continue;
        }
        if let Some(after_bold) = rest.strip_prefix("**")
            && let Some(end) = after_bold.find("**")
            && end > 0
        {
            flush_plain(&mut plain, &mut out);
            out.push(
                MixedTextContent::new(&after_bold[..end])
                    .color(COLOR_TEXT)
                    .weight(Weight::Bold),
            );
            rest = &after_bold[end + 2..];
            continue;
        }
        if let Some(after_star) = rest.strip_prefix('*')
            && !after_star.starts_with('*')
            && !after_star.starts_with(' ')
            && let Some(end) = after_star.find('*')
            && end > 0
        {
            flush_plain(&mut plain, &mut out);
            out.push(
                MixedTextContent::new(&after_star[..end])
                    .color(base_color)
                    .italic(),
            );
            rest = &after_star[end + 1..];
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('[')
            && let Some(close_br) = after_open.find("](")
            && let Some(close_par) = after_open[close_br + 2..].find(')')
        {
            let label = &after_open[..close_br];
            let url = &after_open[close_br + 2..close_br + 2 + close_par];
            if !label.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
                flush_plain(&mut plain, &mut out);
                out.push(
                    MixedTextContent::new(label)
                        .color(ACCENT_CODE)
                        .decoration(TextDecoration::Underline)
                        .hyperlink(url),
                );
                rest = &after_open[close_br + 2 + close_par + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().expect("non-empty rest");
        plain.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    flush_plain(&mut plain, &mut out);
    if out.is_empty() {
        out.push(MixedTextContent::new(""));
    }
    out
}

enum MdBlock {
    Heading { level: usize, text: String },
    Paragraph(String),
    ListItem { marker: String, text: String, indent: usize },
    BlockQuote(String),
    Rule,
    CodeFence { lang: String, code: String },
}

fn parse_markdown_blocks(raw: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut in_fence: Option<(String, Vec<String>)> = None;
    let mut para_lines: Vec<String> = Vec::new();

    let flush_para = |lines: &mut Vec<String>, dest: &mut Vec<MdBlock>| {
        if !lines.is_empty() {
            dest.push(MdBlock::Paragraph(lines.join("\n")));
            lines.clear();
        }
    };

    for raw_line in raw.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed_start = line.trim_start();

        if let Some((lang, buf)) = in_fence.as_mut() {
            if trimmed_start.starts_with("```") {
                let code = buf.join("\n");
                blocks.push(MdBlock::CodeFence {
                    lang: std::mem::take(lang),
                    code,
                });
                in_fence = None;
            } else {
                buf.push(line.to_owned());
            }
            continue;
        }

        if let Some(after_fence) = trimmed_start.strip_prefix("```") {
            flush_para(&mut para_lines, &mut blocks);
            let lang = after_fence.split_whitespace().next().unwrap_or("").to_owned();
            in_fence = Some((lang, Vec::new()));
            continue;
        }

        if trimmed_start.is_empty() {
            flush_para(&mut para_lines, &mut blocks);
            continue;
        }

        if is_horizontal_rule(trimmed_start) {
            flush_para(&mut para_lines, &mut blocks);
            blocks.push(MdBlock::Rule);
            continue;
        }

        if let Some((level, heading_text)) = parse_heading(trimmed_start) {
            flush_para(&mut para_lines, &mut blocks);
            blocks.push(MdBlock::Heading {
                level,
                text: heading_text.to_owned(),
            });
            continue;
        }

        if let Some(quoted) = trimmed_start.strip_prefix('>') {
            flush_para(&mut para_lines, &mut blocks);
            let body = quoted.strip_prefix(' ').unwrap_or(quoted);
            blocks.push(MdBlock::BlockQuote(body.to_owned()));
            continue;
        }

        if let Some((marker, text, indent)) = parse_list_item(line) {
            flush_para(&mut para_lines, &mut blocks);
            blocks.push(MdBlock::ListItem { marker, text, indent });
            continue;
        }

        para_lines.push(line.to_owned());
    }

    flush_para(&mut para_lines, &mut blocks);
    if let Some((lang, buf)) = in_fence {
        // Streaming unclosed code fence: still render cleanly with highlighting.
        blocks.push(MdBlock::CodeFence {
            lang,
            code: buf.join("\n"),
        });
    }
    blocks
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let no_spaces: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    no_spaces.len() >= 3
        && (no_spaces.chars().all(|c| c == '-')
            || no_spaces.chars().all(|c| c == '*')
            || no_spaces.chars().all(|c| c == '_'))
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(after_space) = rest.strip_prefix(' ') {
            return Some((hashes, after_space.trim()));
        }
    }
    None
}

fn parse_list_item(line: &str) -> Option<(String, String, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    let rest = &line[leading_spaces..];
    for prefix in ["- ", "* ", "+ "] {
        if let Some(item) = rest.strip_prefix(prefix) {
            return Some(("•".to_owned(), item.to_owned(), leading_spaces / 2));
        }
    }
    let digit_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len > 0 && rest[digit_len..].starts_with(". ") {
        let num = &rest[..digit_len + 1];
        let item = &rest[digit_len + 2..];
        return Some((num.to_owned(), item.to_owned(), leading_spaces / 2));
    }
    None
}

/// Renders Markdown prose, lists, headings, quotes, and `syntect`-highlighted
/// fenced code blocks into a zero-box Flexbox `iocraft` element.
pub fn render_markdown_element(markdown_raw: &str, max_width: usize) -> AnyElement<'static> {
    let blocks = parse_markdown_blocks(markdown_raw);
    let mut children: Vec<AnyElement<'static>> = Vec::with_capacity(blocks.len());

    for block in blocks {
        match block {
            MdBlock::Heading { level, text } => {
                let color = match level {
                    1 => ACCENT_PRIMARY,
                    2 => ACCENT_CODE,
                    _ => COLOR_TEXT,
                };
                let clean = sanitize_terminal_text(&text);
                children.push(
                    element! {
                        View(margin_top: 1) {
                            Text(content: clean, color: color, weight: Weight::Bold)
                        }
                    }
                    .into_any(),
                );
            }
            MdBlock::Paragraph(text) => {
                let mut para_rows: Vec<AnyElement<'static>> = Vec::new();
                for line in text.split('\n') {
                    let spans = parse_inline_markdown(line, COLOR_TEXT);
                    para_rows.push(
                        element! {
                            MixedText(contents: spans, wrap: TextWrap::Wrap)
                        }
                        .into_any(),
                    );
                }
                children.push(
                    element! {
                        View(flex_direction: FlexDirection::Column) {
                            #(para_rows)
                        }
                    }
                    .into_any(),
                );
            }
            MdBlock::ListItem { marker, text, indent } => {
                let pad_left = (indent as u32) * 2 + 1;
                let spans = parse_inline_markdown(&text, COLOR_TEXT);
                children.push(
                    element! {
                        View(flex_direction: FlexDirection::Row, padding_left: pad_left) {
                            Text(content: format!("{marker} "), color: COLOR_MUTED)
                            View(flex_grow: 1.0_f32, flex_shrink: 1.0_f32) {
                                MixedText(contents: spans, wrap: TextWrap::Wrap)
                            }
                        }
                    }
                    .into_any(),
                );
            }
            MdBlock::BlockQuote(text) => {
                let spans = parse_inline_markdown(&text, COLOR_MUTED);
                children.push(
                    element! {
                        View(flex_direction: FlexDirection::Row, padding_left: 1) {
                            Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                            View(flex_grow: 1.0_f32, flex_shrink: 1.0_f32) {
                                MixedText(contents: spans, wrap: TextWrap::Wrap)
                            }
                        }
                    }
                    .into_any(),
                );
            }
            MdBlock::Rule => {
                let rule_w = max_width.clamp(8, 60);
                children.push(
                    element! {
                        Text(content: hairline(rule_w), color: COLOR_DIM)
                    }
                    .into_any(),
                );
            }
            MdBlock::CodeFence { lang, code } => {
                children.push(render_code_block_element(&lang, &code));
            }
        }
    }

    element! {
        View(flex_direction: FlexDirection::Column) {
            #(children)
        }
    }
    .into_any()
}
