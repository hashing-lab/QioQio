use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItemBlock {
    pub checked: Option<bool>,
    pub spans: Vec<TextSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        spans: Vec<TextSpan>,
    },
    Paragraph {
        spans: Vec<TextSpan>,
    },
    CodeBlock {
        language: String,
        code: String,
    },
    BlockQuote {
        spans: Vec<TextSpan>,
    },
    List {
        ordered: bool,
        items: Vec<ListItemBlock>,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    ThematicBreak,
}

#[derive(Default)]
struct StyleFlags {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    link_url: Option<String>,
}

/// Hybrid segment output preserving raw prose for selectable `TextView::markdown` while
/// splitting out fenced code blocks (for Tree-sitter highlighting), local inline images, and GFM pipe tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownSegment {
    Prose(String),
    CodeBlock {
        language: String,
        code: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Image {
        alt: String,
        src: String,
    },
}

/// Structural outline node produced by [`split_markdown_outline`] so chat timelines can render
/// distinct multi-level heading/body indentation and Law-of-Proximity vertical rhythm while
/// preserving fenced code blocks, GFM tables, and 1:1 `Ctrl+F` chunk indexing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownOutlineNode {
    Heading {
        level: u8,
        markdown: String,
    },
    HorizontalRule,
    SectionBody {
        heading_level: Option<u8>,
        segments: Vec<MarkdownSegment>,
    },
}

fn parse_pipe_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|c| c.trim().to_owned()).collect()
}

fn is_gfm_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = parse_pipe_row(trimmed);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim().trim_start_matches(':').trim_end_matches(':');
            !c.is_empty() && c.chars().all(|ch| ch == '-') && c.len() >= 2
        })
}

fn parse_fence_open(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    if ch == '`' && rest.contains('`') {
        return None;
    }
    let lang = rest.split_whitespace().next().unwrap_or("text").to_owned();
    Some((ch, count, lang))
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    let trimmed = line.trim();
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn is_renderable_local_image_src(src: &str) -> bool {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
    {
        return false;
    }
    let candidate = trimmed
        .strip_prefix("file://")
        .unwrap_or(trimmed)
        .split(['?', '#'])
        .next()
        .unwrap_or(trimmed);
    crate::domain::is_image_path(candidate)
}

/// Parses a Markdown image destination `(...)` starting right after `](`, supporting
/// angle-bracketed `<path with spaces>` and optional `"title"` / `'title'`.
/// Returns `(src, byte_len_including_closing_paren)`.
fn parse_md_image_dest(after_open_paren: &str) -> Option<(String, usize)> {
    let trimmed_leading = after_open_paren.trim_start();
    let leading_ws = after_open_paren.len() - trimmed_leading.len();
    if let Some(rest) = trimmed_leading.strip_prefix('<') {
        let close_angle = rest.find('>')?;
        let src = rest[..close_angle].trim();
        let after_angle = &rest[close_angle + 1..];
        let close_paren = after_angle.find(')')?;
        let trailing = after_angle[..close_paren].trim();
        if !trailing.is_empty()
            && !trailing.starts_with('"')
            && !trailing.starts_with('\'')
        {
            return None;
        }
        let consumed = leading_ws + 1 + close_angle + 1 + close_paren + 1;
        return Some((src.to_owned(), consumed));
    }
    let mut depth = 1usize;
    let mut close_idx = None;
    for (idx, ch) in after_open_paren.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
            '\n' | '\r' => return None,
            _ => {}
        }
    }
    let close_idx = close_idx?;
    let inside = after_open_paren[..close_idx].trim();
    if inside.is_empty() {
        return None;
    }
    // Strip optional trailing "title" or 'title' while preserving spaces inside plain paths
    // unless a quoted title is explicitly separated by whitespace.
    let src = if let Some(q_idx) = inside.find(" \"").or_else(|| inside.find(" '")) {
        inside[..q_idx].trim()
    } else {
        inside
    };
    Some((src.to_owned(), close_idx + 1))
}

/// Splits a non-code line into alternating text slices and local `MarkdownSegment::Image` items,
/// ignoring inline backtick code spans and remote HTTP(S) image links.
fn split_line_local_images(line: &str) -> Vec<Result<&str, (String, String)>> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut text_start = 0usize;
    let mut i = 0usize;
    let mut backtick_fence: Option<usize> = None;

    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut ticks = 0usize;
            while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            match backtick_fence {
                None => backtick_fence = Some(ticks),
                Some(open) if open == ticks => backtick_fence = None,
                Some(_) => {}
            }
            i += ticks;
            continue;
        }
        if backtick_fence.is_some() {
            i += 1;
            continue;
        }

        // Support linked image syntax `[![alt](src)](target)` as well as plain `![alt](src)`.
        let is_linked = bytes[i] == b'[' && i + 2 < bytes.len() && bytes[i + 1] == b'!' && bytes[i + 2] == b'[';
        let is_plain = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
        if is_linked || is_plain {
            let bang_pos = if is_linked { i + 1 } else { i };
            let alt_start = bang_pos + 2;
            if let Some(rel_close_bracket) = line[alt_start..].find("](") {
                let alt = &line[alt_start..alt_start + rel_close_bracket];
                let dest_start = alt_start + rel_close_bracket + 2;
                if let Some((src, dest_len)) = parse_md_image_dest(&line[dest_start..])
                    && is_renderable_local_image_src(&src)
                {
                    let mut end_pos = dest_start + dest_len;
                    if is_linked
                        && line[end_pos..].starts_with("](")
                        && let Some((_, outer_len)) = parse_md_image_dest(&line[end_pos + 2..])
                    {
                        end_pos += 2 + outer_len;
                    }
                    if i > text_start {
                        out.push(Ok(&line[text_start..i]));
                    }
                    out.push(Err((alt.trim().to_owned(), src)));
                    i = end_pos;
                    text_start = end_pos;
                    continue;
                }
            }
        }
        i += 1;
    }

    if text_start < line.len() || out.is_empty() {
        out.push(Ok(&line[text_start..]));
    }
    out
}

/// Splits raw Markdown into selectable prose segments, fenced code blocks (including in-progress
/// streaming code fences), and GFM pipe tables.
pub fn split_markdown_segments(input: &str) -> Vec<MarkdownSegment> {
    split_markdown_inner(input, true)
}

/// Splits raw Markdown at fenced code blocks while keeping GFM pipe tables inside
/// `MarkdownSegment::Prose` so `TextView::markdown` renders prose and tables as one selectable surface.
pub fn split_markdown_preserving_tables(input: &str) -> Vec<MarkdownSegment> {
    split_markdown_inner(input, false)
}

fn parse_atx_heading_level(line: &str) -> Option<u8> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    if !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let title = after.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some(hashes as u8)
}

fn is_thematic_break_line(line: &str) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let trimmed = line[leading_spaces..].trim();
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            match marker {
                None => marker = Some(ch),
                Some(m) if m != ch => return false,
                Some(_) => {}
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

/// Splits raw Markdown into outline nodes (`Heading`, `HorizontalRule`, `SectionBody`), keeping
/// fenced code blocks intact and grouping all prose/code/images under their active heading level.
pub fn split_markdown_outline(input: &str) -> Vec<MarkdownOutlineNode> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut nodes = Vec::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut current_heading: Option<u8> = None;
    let mut open_fence: Option<(char, usize)> = None;
    let mut prev_line_blank = true;

    let flush_body = |buf: &mut Vec<&str>,
                      heading_level: Option<u8>,
                      out: &mut Vec<MarkdownOutlineNode>| {
        if buf.is_empty() {
            return;
        }
        let joined = buf.join("\n");
        buf.clear();
        let segments = split_markdown_preserving_tables(&joined);
        if !segments.is_empty() {
            out.push(MarkdownOutlineNode::SectionBody {
                heading_level,
                segments,
            });
        }
    };

    for line in lines {
        if let Some((f_ch, f_len)) = open_fence {
            body_lines.push(line);
            if is_fence_close(line, f_ch, f_len) {
                open_fence = None;
                prev_line_blank = false;
            }
            continue;
        }

        if let Some((f_ch, f_len, _)) = parse_fence_open(line) {
            body_lines.push(line);
            open_fence = Some((f_ch, f_len));
            prev_line_blank = false;
            continue;
        }

        if let Some(level) = parse_atx_heading_level(line) {
            flush_body(&mut body_lines, current_heading, &mut nodes);
            nodes.push(MarkdownOutlineNode::Heading {
                level,
                markdown: line.trim_end().to_owned(),
            });
            current_heading = Some(level);
            prev_line_blank = true;
            continue;
        }

        if prev_line_blank && is_thematic_break_line(line) {
            flush_body(&mut body_lines, current_heading, &mut nodes);
            nodes.push(MarkdownOutlineNode::HorizontalRule);
            current_heading = None;
            prev_line_blank = true;
            continue;
        }

        prev_line_blank = line.trim().is_empty();
        body_lines.push(line);
    }

    flush_body(&mut body_lines, current_heading, &mut nodes);
    nodes
}

fn split_markdown_inner(input: &str, split_tables: bool) -> Vec<MarkdownSegment> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut segments = Vec::new();
    let mut prose_lines: Vec<&str> = Vec::new();
    let mut i = 0usize;

    let flush_prose = |buf: &mut Vec<&str>, out: &mut Vec<MarkdownSegment>| {
        if !buf.is_empty() {
            let joined = buf.join("\n");
            if !joined.trim().is_empty() {
                out.push(MarkdownSegment::Prose(joined));
            }
            buf.clear();
        }
    };

    while i < lines.len() {
        let line = lines[i];
        if let Some((f_ch, f_len, lang)) = parse_fence_open(line) {
            flush_prose(&mut prose_lines, &mut segments);
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() {
                if is_fence_close(lines[i], f_ch, f_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            segments.push(MarkdownSegment::CodeBlock {
                language: if lang.is_empty() {
                    "text".to_owned()
                } else {
                    lang
                },
                code: code_lines.join("\n"),
            });
            continue;
        }

        if split_tables
            && line.contains('|')
            && i + 1 < lines.len()
            && is_gfm_table_separator(lines[i + 1])
        {
            let headers = parse_pipe_row(line);
            if !headers.is_empty() {
                flush_prose(&mut prose_lines, &mut segments);
                i += 2;
                let mut rows = Vec::new();
                while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                    let mut cells = parse_pipe_row(lines[i]);
                    cells.resize(headers.len(), String::new());
                    cells.truncate(headers.len());
                    rows.push(cells);
                    i += 1;
                }
                segments.push(MarkdownSegment::Table { headers, rows });
                continue;
            }
        }

        let parts = split_line_local_images(line);
        if parts.iter().any(Result::is_err) {
            for part in parts {
                match part {
                    Ok(txt) => {
                        if !txt.trim().is_empty() {
                            prose_lines.push(txt);
                        }
                    }
                    Err((alt, src)) => {
                        flush_prose(&mut prose_lines, &mut segments);
                        segments.push(MarkdownSegment::Image { alt, src });
                    }
                }
            }
            i += 1;
            continue;
        }

        prose_lines.push(line);
        i += 1;
    }

    flush_prose(&mut prose_lines, &mut segments);
    segments
}

/// Parses GitHub-Flavored Markdown via `pulldown-cmark` into structured UI blocks.
pub fn parse_markdown(input: &str) -> Vec<MarkdownBlock> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SMART_PUNCTUATION;
    let parser = Parser::new_ext(input, options);

    let mut blocks = Vec::new();
    let mut style = StyleFlags::default();

    let mut in_heading: Option<u8> = None;
    let mut in_paragraph = false;
    let mut in_blockquote = false;
    let mut in_code_block: Option<String> = None;
    let mut code_buf = String::new();

    let mut current_spans: Vec<TextSpan> = Vec::new();

    let mut in_list_ordered: Option<bool> = None;
    let mut list_items: Vec<ListItemBlock> = Vec::new();
    let mut in_list_item = false;
    let mut current_item_checked: Option<bool> = None;

    let mut in_table = false;
    let mut in_table_head = false;
    let mut table_headers: Vec<String> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();

    for event in parser {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
                current_spans.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(level) = in_heading.take() {
                    blocks.push(MarkdownBlock::Heading {
                        level,
                        spans: std::mem::take(&mut current_spans),
                    });
                }
            }
            Event::Start(Tag::Paragraph) => {
                in_paragraph = true;
                if !in_list_item && !in_blockquote {
                    current_spans.clear();
                }
            }
            Event::End(TagEnd::Paragraph) => {
                in_paragraph = false;
                if !in_list_item && !in_blockquote && !current_spans.is_empty() {
                    blocks.push(MarkdownBlock::Paragraph {
                        spans: std::mem::take(&mut current_spans),
                    });
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                in_blockquote = true;
                current_spans.clear();
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                in_blockquote = false;
                if !current_spans.is_empty() {
                    blocks.push(MarkdownBlock::BlockQuote {
                        spans: std::mem::take(&mut current_spans),
                    });
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("text").to_string()
                    }
                    CodeBlockKind::Indented => "text".to_string(),
                };
                in_code_block = Some(lang);
                code_buf.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(language) = in_code_block.take() {
                    blocks.push(MarkdownBlock::CodeBlock {
                        language,
                        code: code_buf.trim_end_matches('\n').to_string(),
                    });
                    code_buf.clear();
                }
            }
            Event::Start(Tag::List(start)) => {
                in_list_ordered = Some(start.is_some());
                list_items.clear();
            }
            Event::End(TagEnd::List(_)) => {
                if let Some(ordered) = in_list_ordered.take() {
                    blocks.push(MarkdownBlock::List {
                        ordered,
                        items: std::mem::take(&mut list_items),
                    });
                }
            }
            Event::Start(Tag::Item) => {
                in_list_item = true;
                current_item_checked = None;
                current_spans.clear();
            }
            Event::End(TagEnd::Item) => {
                in_list_item = false;
                list_items.push(ListItemBlock {
                    checked: current_item_checked.take(),
                    spans: std::mem::take(&mut current_spans),
                });
            }
            Event::TaskListMarker(checked) => {
                current_item_checked = Some(checked);
            }
            Event::Start(Tag::Table(_)) => {
                in_table = true;
                table_headers.clear();
                table_rows.clear();
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                blocks.push(MarkdownBlock::Table {
                    headers: std::mem::take(&mut table_headers),
                    rows: std::mem::take(&mut table_rows),
                });
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                current_row.clear();
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                table_headers = std::mem::take(&mut current_row);
            }
            Event::Start(Tag::TableRow) => {
                current_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                if !in_table_head {
                    table_rows.push(std::mem::take(&mut current_row));
                }
            }
            Event::Start(Tag::TableCell) => {
                current_cell.clear();
            }
            Event::End(TagEnd::TableCell) => {
                current_row.push(std::mem::take(&mut current_cell));
            }
            Event::Start(Tag::Strong) => style.bold = true,
            Event::End(TagEnd::Strong) => style.bold = false,
            Event::Start(Tag::Emphasis) => style.italic = true,
            Event::End(TagEnd::Emphasis) => style.italic = false,
            Event::Start(Tag::Strikethrough) => style.strikethrough = true,
            Event::End(TagEnd::Strikethrough) => style.strikethrough = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                style.link_url = Some(dest_url.to_string());
            }
            Event::End(TagEnd::Link) => {
                style.link_url = None;
            }
            Event::Text(text) => {
                if in_code_block.is_some() {
                    code_buf.push_str(&text);
                } else if in_table {
                    current_cell.push_str(&text);
                } else {
                    current_spans.push(TextSpan {
                        text: text.to_string(),
                        bold: style.bold,
                        italic: style.italic,
                        strikethrough: style.strikethrough,
                        code: false,
                        link_url: style.link_url.clone(),
                    });
                }
            }
            Event::Code(code) => {
                if in_table {
                    current_cell.push_str(&code);
                } else {
                    current_spans.push(TextSpan {
                        text: code.to_string(),
                        bold: style.bold,
                        italic: style.italic,
                        strikethrough: style.strikethrough,
                        code: true,
                        link_url: style.link_url.clone(),
                    });
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if in_code_block.is_some() {
                    code_buf.push('\n');
                } else if in_table {
                    current_cell.push(' ');
                } else if in_paragraph || in_blockquote || in_list_item {
                    current_spans.push(TextSpan {
                        text: " ".to_string(),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        code: false,
                        link_url: None,
                    });
                }
            }
            Event::Rule => {
                blocks.push(MarkdownBlock::ThematicBreak);
            }
            _ => {}
        }
    }

    if !current_spans.is_empty() {
        blocks.push(MarkdownBlock::Paragraph {
            spans: current_spans,
        });
    }

    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gfm_headings_tables_code_tasklists_and_quotes() {
        let md = r#"
### Architecture

Hello **bold** `inline_code` world.

| Crate | Role |
| --- | --- |
| `desktop` | GPUI UI |

- [x] Done step
- [ ] Pending step

```rust
fn main() { println!("hi"); }
```

> Important note
"#;

        let blocks = parse_markdown(md);
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::Heading { level: 3, .. })));
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 1)));
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::List { ordered: false, items } if items.len() == 2 && items[0].checked == Some(true))));
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::CodeBlock { language, code } if language == "rust" && code.contains("println!"))));
        assert!(blocks.iter().any(|b| matches!(b, MarkdownBlock::BlockQuote { .. })));
    }

    #[test]
    fn splits_hybrid_segments_for_prose_treesitter_code_tables_and_streaming_fence() {
        let md = "Intro **text**.\n\n```rust\nlet x = 42;\n```\n\n| Col | Val |\n| --- | --- |\n| a | 1 |\n\n```python\nprint('streaming')";
        let segs = split_markdown_segments(md);
        assert_eq!(segs.len(), 4);
        assert!(matches!(&segs[0], MarkdownSegment::Prose(p) if p.contains("Intro **text**.")));
        assert!(matches!(&segs[1], MarkdownSegment::CodeBlock { language, code } if language == "rust" && code == "let x = 42;"));
        assert!(matches!(&segs[2], MarkdownSegment::Table { headers, rows } if headers == &vec!["Col", "Val"] && rows.len() == 1));
        assert!(matches!(&segs[3], MarkdownSegment::CodeBlock { language, code } if language == "python" && code.contains("streaming")));

        let merged = split_markdown_preserving_tables(md);
        assert_eq!(merged.len(), 4);
        assert!(matches!(&merged[0], MarkdownSegment::Prose(p) if p.contains("Intro **text**.")));
        assert!(matches!(&merged[1], MarkdownSegment::CodeBlock { language, .. } if language == "rust"));
        assert!(matches!(&merged[2], MarkdownSegment::Prose(p) if p.contains("| Col | Val |")));
        assert!(matches!(&merged[3], MarkdownSegment::CodeBlock { language, .. } if language == "python"));
    }

    #[test]
    fn splits_local_markdown_images_while_preserving_inline_code_and_remote_badges() {
        let md = concat!(
            "Here is the screenshot:\n",
            "![Desktop shot](/tmp/shot-1.png)\n\n",
            "Inline ![Chart](</tmp/my chart.webp> \"Caption\") and `![ignored](/tmp/code.png)`.\n",
            "[![Linked](file:///tmp/linked.jpg)](file:///tmp/linked.jpg)\n",
            "![Remote Badge](https://img.shields.io/badge/ok-green.svg)"
        );
        let segs = split_markdown_preserving_tables(md);
        assert_eq!(segs.len(), 7);
        assert!(matches!(&segs[0], MarkdownSegment::Prose(p) if p.contains("Here is the screenshot:")));
        assert_eq!(
            segs[1],
            MarkdownSegment::Image {
                alt: "Desktop shot".to_owned(),
                src: "/tmp/shot-1.png".to_owned(),
            }
        );
        assert!(matches!(&segs[2], MarkdownSegment::Prose(p) if p.trim() == "Inline"));
        assert_eq!(
            segs[3],
            MarkdownSegment::Image {
                alt: "Chart".to_owned(),
                src: "/tmp/my chart.webp".to_owned(),
            }
        );
        assert!(matches!(&segs[4], MarkdownSegment::Prose(p) if p.contains("`![ignored](/tmp/code.png)`")));
        assert_eq!(
            segs[5],
            MarkdownSegment::Image {
                alt: "Linked".to_owned(),
                src: "file:///tmp/linked.jpg".to_owned(),
            }
        );
        assert!(matches!(&segs[6], MarkdownSegment::Prose(p) if p.contains("https://img.shields.io")));
    }

    #[test]
    fn split_markdown_outline_groups_headings_bodies_and_ignores_hashes_in_code_fences() {
        let md = concat!(
            "## 一、总体结论\n\n",
            "## 二、关键发现\n\n",
            "### C-01 严重\n\n",
            "位置说明：\n\n",
            "```python\n",
            "# comment inside fence is not a heading\n",
            "def f(): pass\n",
            "```\n\n",
            "- 要点 1\n",
            "- 要点 2\n\n",
            "---\n\n",
            "结语段落。\n"
        );
        let nodes = split_markdown_outline(md);
        assert_eq!(nodes.len(), 6);
        assert!(matches!(&nodes[0], MarkdownOutlineNode::Heading { level: 2, .. }));
        assert!(matches!(&nodes[1], MarkdownOutlineNode::Heading { level: 2, .. }));
        assert!(matches!(&nodes[2], MarkdownOutlineNode::Heading { level: 3, .. }));
        match &nodes[3] {
            MarkdownOutlineNode::SectionBody {
                heading_level,
                segments,
            } => {
                assert_eq!(*heading_level, Some(3));
                assert_eq!(segments.len(), 3);
                assert!(matches!(segments[1], MarkdownSegment::CodeBlock { .. }));
            }
            other => panic!("expected SectionBody, got {other:?}"),
        }
        assert!(matches!(&nodes[4], MarkdownOutlineNode::HorizontalRule));
        assert!(matches!(
            &nodes[5],
            MarkdownOutlineNode::SectionBody {
                heading_level: None,
                ..
            }
        ));
    }
}
