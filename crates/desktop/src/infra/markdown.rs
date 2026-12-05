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
}
