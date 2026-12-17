//! Pure-Rust HTML5 (`html5ever` + `markup5ever_rcdom`) Readability extractor and
//! GFM Markdown converter with `encoding_rs` charset decoding and hidden-DOM injection stripping.

use std::cell::RefCell;

use encoding_rs::Encoding;
use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use url::Url;

use super::snapshot::{HeadingAnchor, collect_markdown_headings};

/// Extracted Markdown and document metadata from an HTML payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedMarkdown {
    pub title: String,
    pub canonical_url: Option<String>,
    pub markdown: String,
    pub headings: Vec<HeadingAnchor>,
}

/// Decodes raw HTTP response bytes into UTF-8 using `Content-Type` charset, BOM sniffing,
/// or `<meta charset=...>` detection via `encoding_rs`.
pub fn decode_html_bytes(bytes: &[u8], content_type: Option<&str>) -> String {
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(&bytes[bom_len..]);
        return cow.into_owned();
    }
    if let Some(label) = content_type.and_then(extract_charset_from_content_type)
        && let Some(enc) = Encoding::for_label(label.as_bytes())
    {
        let (cow, _, _) = enc.decode(bytes);
        return cow.into_owned();
    }
    let probe_len = bytes.len().min(4096);
    if let Some(label) = sniff_meta_charset(&bytes[..probe_len])
        && let Some(enc) = Encoding::for_label(label.as_bytes())
    {
        let (cow, _, _) = enc.decode(bytes);
        return cow.into_owned();
    }
    let (cow, _, _) = encoding_rs::UTF_8.decode(bytes);
    cow.into_owned()
}

fn extract_charset_from_content_type(ct: &str) -> Option<&str> {
    for part in ct.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            let clean = v.trim().trim_matches(['"', '\'']);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn sniff_meta_charset(head_bytes: &[u8]) -> Option<String> {
    let ascii = String::from_utf8_lossy(head_bytes);
    let lower = ascii.to_ascii_lowercase();
    let idx = lower.find("charset=")?;
    let rest = &ascii[idx + "charset=".len()..];
    let trimmed = rest.trim_start_matches([' ', '\t', '"', '\'']);
    let label: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    (!label.is_empty()).then_some(label)
}

/// Converts an HTML5 string into clean GFM Markdown, stripping executable/hidden elements
/// (including `display:none`, `visibility:hidden`, `hidden`, `aria-hidden="true"`, comments,
/// scripts/styles/SVGs) and selecting the main readable container.
pub fn html_to_markdown(html: &str, base_url: Option<&Url>) -> ExtractedMarkdown {
    let dom = parse_document(RcDom::default(), Default::default())
        .from_utf8()
        .read_from(&mut html.as_bytes())
        .unwrap_or_else(|_| RcDom::default());

    let mut title = String::new();
    let mut canonical_url: Option<String> = None;
    extract_head_metadata(&dom.document, base_url, &mut title, &mut canonical_url);

    let root = select_main_content_node(&dom.document).unwrap_or_else(|| dom.document.clone());
    let mut renderer = MdRenderer::new(base_url);
    renderer.render_children(&root);
    let markdown = normalize_markdown_whitespace(&renderer.finish());
    let headings = collect_markdown_headings(&markdown);

    if title.is_empty()
        && let Some(first_h1) = headings.first()
    {
        title = first_h1.title.clone();
    }

    ExtractedMarkdown {
        title,
        canonical_url,
        markdown,
        headings,
    }
}

fn tag_name_lower(handle: &Handle) -> Option<String> {
    match &handle.data {
        NodeData::Element { name, .. } => Some(name.local.as_ref().to_ascii_lowercase()),
        _ => None,
    }
}

fn attr_value(attrs: &RefCell<Vec<html5ever::Attribute>>, key: &str) -> Option<String> {
    attrs
        .borrow()
        .iter()
        .find(|a| a.name.local.as_ref().eq_ignore_ascii_case(key))
        .map(|a| a.value.to_string())
}

fn has_attr(attrs: &RefCell<Vec<html5ever::Attribute>>, key: &str) -> bool {
    attrs
        .borrow()
        .iter()
        .any(|a| a.name.local.as_ref().eq_ignore_ascii_case(key))
}

fn style_hides_element(style: &str) -> bool {
    let compact: String = style
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    compact.contains("display:none") || compact.contains("visibility:hidden")
}

fn is_hidden_or_non_content_element(handle: &Handle) -> bool {
    let NodeData::Element { name, attrs, .. } = &handle.data else {
        return false;
    };
    let tag = name.local.as_ref().to_ascii_lowercase();
    if matches!(
        tag.as_str(),
        "script" | "style" | "svg" | "noscript" | "template" | "iframe" | "object" | "embed"
    ) {
        return true;
    }
    if has_attr(attrs, "hidden") {
        return true;
    }
    if attr_value(attrs, "aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if attr_value(attrs, "style").is_some_and(|s| style_hides_element(&s)) {
        return true;
    }
    false
}

fn is_boilerplate_chrome_tag(tag: &str) -> bool {
    matches!(tag, "nav" | "header" | "footer" | "aside")
}

fn extract_head_metadata(
    node: &Handle,
    base_url: Option<&Url>,
    title: &mut String,
    canonical: &mut Option<String>,
) {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let tag = name.local.as_ref().to_ascii_lowercase();
        if tag == "title" && title.is_empty() {
            let raw = collect_visible_text(node);
            let clean = collapse_inline_whitespace(&raw);
            if !clean.is_empty() {
                *title = clean;
            }
            return;
        }
        if tag == "link"
            && canonical.is_none()
            && attr_value(attrs, "rel").is_some_and(|r| {
                r.split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case("canonical"))
            })
            && let Some(href) = attr_value(attrs, "href")
        {
            *canonical = resolve_href(&href, base_url);
        }
    }
    for child in node.children.borrow().iter() {
        extract_head_metadata(child, base_url, title, canonical);
    }
}

fn select_main_content_node(doc: &Handle) -> Option<Handle> {
    let mut best_article: Option<(usize, Handle)> = None;
    let mut best_main: Option<(usize, Handle)> = None;
    let mut best_density: Option<(isize, Handle)> = None;
    let mut body: Option<Handle> = None;

    fn walk(
        node: &Handle,
        best_article: &mut Option<(usize, Handle)>,
        best_main: &mut Option<(usize, Handle)>,
        best_density: &mut Option<(isize, Handle)>,
        body: &mut Option<Handle>,
    ) {
        if is_hidden_or_non_content_element(node) {
            return;
        }
        if let Some(tag) = tag_name_lower(node) {
            if tag == "head" {
                return;
            }
            if tag == "body" && body.is_none() {
                *body = Some(node.clone());
            }
            if tag == "article" {
                let len = visible_text_len(node);
                if len >= 40 && best_article.as_ref().is_none_or(|(b, _)| len > *b) {
                    *best_article = Some((len, node.clone()));
                }
            } else if tag == "main" {
                let len = visible_text_len(node);
                if len >= 40 && best_main.as_ref().is_none_or(|(b, _)| len > *b) {
                    *best_main = Some((len, node.clone()));
                }
            } else if matches!(tag.as_str(), "section" | "div") {
                let (text_len, link_len, p_count) = density_metrics(node);
                if text_len >= 120 {
                    let non_link = text_len.saturating_sub(link_len);
                    let score = (non_link as isize) + (p_count as isize) * 40 - (link_len as isize);
                    if best_density.as_ref().is_none_or(|(s, _)| score > *s) {
                        *best_density = Some((score, node.clone()));
                    }
                }
            }
        }
        for child in node.children.borrow().iter() {
            walk(child, best_article, best_main, best_density, body);
        }
    }

    walk(
        doc,
        &mut best_article,
        &mut best_main,
        &mut best_density,
        &mut body,
    );

    if let Some((_, n)) = best_article {
        return Some(n);
    }
    if let Some((_, n)) = best_main {
        return Some(n);
    }
    if let Some((score, n)) = best_density
        && score > 160
    {
        return Some(n);
    }
    body
}

fn visible_text_len(node: &Handle) -> usize {
    collect_visible_text(node).chars().count()
}

fn density_metrics(node: &Handle) -> (usize, usize, usize) {
    fn walk(node: &Handle, in_link: bool, text: &mut usize, link: &mut usize, paras: &mut usize) {
        if is_hidden_or_non_content_element(node) {
            return;
        }
        match &node.data {
            NodeData::Text { contents } => {
                let n = contents.borrow().split_whitespace().map(str::len).sum::<usize>();
                *text += n;
                if in_link {
                    *link += n;
                }
            }
            NodeData::Element { name, .. } => {
                let tag = name.local.as_ref().to_ascii_lowercase();
                if is_boilerplate_chrome_tag(&tag) {
                    return;
                }
                if tag == "p" {
                    *paras += 1;
                }
                let next_link = in_link || tag == "a";
                for child in node.children.borrow().iter() {
                    walk(child, next_link, text, link, paras);
                }
            }
            _ => {
                for child in node.children.borrow().iter() {
                    walk(child, in_link, text, link, paras);
                }
            }
        }
    }
    let (mut t, mut l, mut p) = (0, 0, 0);
    walk(node, false, &mut t, &mut l, &mut p);
    (t, l, p)
}

fn collect_visible_text(node: &Handle) -> String {
    let mut out = String::new();
    fn walk(node: &Handle, out: &mut String) {
        if is_hidden_or_non_content_element(node) {
            return;
        }
        match &node.data {
            NodeData::Text { contents } => {
                out.push_str(&contents.borrow());
            }
            NodeData::Comment { .. } => {}
            _ => {
                for child in node.children.borrow().iter() {
                    walk(child, out);
                }
            }
        }
    }
    walk(node, &mut out);
    out
}

fn resolve_href(raw: &str, base_url: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return None;
    }
    if let Ok(abs) = Url::parse(trimmed) {
        return matches!(abs.scheme(), "http" | "https" | "mailto").then(|| abs.to_string());
    }
    base_url
        .and_then(|b| b.join(trimmed).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.to_string())
}

fn collapse_inline_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

struct MdRenderer<'a> {
    base_url: Option<&'a Url>,
    out: String,
    list_depth: usize,
    blockquote_depth: usize,
    in_pre: bool,
}

impl<'a> MdRenderer<'a> {
    fn new(base_url: Option<&'a Url>) -> Self {
        Self {
            base_url,
            out: String::new(),
            list_depth: 0,
            blockquote_depth: 0,
            in_pre: false,
        }
    }

    fn finish(self) -> String {
        self.out
    }

    fn ensure_blank_line(&mut self) {
        let trimmed_end = self.out.trim_end_matches([' ', '\t']);
        let trailing_newlines = trimmed_end
            .bytes()
            .rev()
            .take_while(|&b| b == b'\n')
            .count();
        if trimmed_end.is_empty() {
            return;
        }
        self.out.truncate(trimmed_end.len());
        match trailing_newlines {
            0 => self.out.push_str("\n\n"),
            1 => self.out.push('\n'),
            _ => {}
        }
    }

    fn ensure_newline(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn render_children(&mut self, node: &Handle) {
        for child in node.children.borrow().iter() {
            self.render_node(child);
        }
    }

    fn render_node(&mut self, node: &Handle) {
        if is_hidden_or_non_content_element(node) {
            return;
        }
        match &node.data {
            NodeData::Comment { .. } | NodeData::Doctype { .. } | NodeData::ProcessingInstruction { .. } => {}
            NodeData::Text { contents } => {
                let text = contents.borrow();
                if self.in_pre {
                    self.out.push_str(&text);
                } else {
                    self.push_inline_text(&text);
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_ref().to_ascii_lowercase();
                if tag == "head" || is_boilerplate_chrome_tag(&tag) {
                    return;
                }
                match tag.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6) as usize;
                        let heading_text = collapse_inline_whitespace(&collect_visible_text(node));
                        if !heading_text.is_empty() {
                            self.ensure_blank_line();
                            self.out.push_str(&"#".repeat(level));
                            self.out.push(' ');
                            self.out.push_str(&heading_text);
                            self.out.push_str("\n\n");
                        }
                    }
                    "p" => {
                        self.ensure_blank_line();
                        self.push_blockquote_prefix_if_needed();
                        self.render_children(node);
                        self.ensure_blank_line();
                    }
                    "br" => {
                        self.out.push('\n');
                        self.push_blockquote_prefix_if_needed();
                    }
                    "hr" => {
                        self.ensure_blank_line();
                        self.out.push_str("---\n\n");
                    }
                    "blockquote" => {
                        self.ensure_blank_line();
                        self.blockquote_depth += 1;
                        let mut inner = MdRenderer::new(self.base_url);
                        inner.render_children(node);
                        let body = normalize_markdown_whitespace(&inner.finish());
                        for line in body.lines() {
                            self.out.push_str("> ");
                            self.out.push_str(line);
                            self.out.push('\n');
                        }
                        self.blockquote_depth -= 1;
                        self.out.push('\n');
                    }
                    "pre" => {
                        self.ensure_blank_line();
                        let code_text = collect_visible_text(node);
                        let trimmed = code_text.trim_matches('\n');
                        let lang = detect_code_lang(node);
                        self.out.push_str("```");
                        if let Some(l) = lang {
                            self.out.push_str(&l);
                        }
                        self.out.push('\n');
                        self.out.push_str(trimmed);
                        self.out.push_str("\n```\n\n");
                    }
                    "code" => {
                        if self.in_pre {
                            self.render_children(node);
                        } else {
                            let code = collapse_inline_whitespace(&collect_visible_text(node));
                            if !code.is_empty() {
                                self.push_space_if_needed();
                                self.out.push('`');
                                self.out.push_str(&code.replace('`', "'"));
                                self.out.push('`');
                            }
                        }
                    }
                    "strong" | "b" => {
                        let mut inner = MdRenderer::new(self.base_url);
                        inner.render_children(node);
                        let text = inner.finish().trim().to_owned();
                        if !text.is_empty() {
                            self.push_space_if_needed();
                            self.out.push_str("**");
                            self.out.push_str(&text);
                            self.out.push_str("**");
                        }
                    }
                    "em" | "i" => {
                        let mut inner = MdRenderer::new(self.base_url);
                        inner.render_children(node);
                        let text = inner.finish().trim().to_owned();
                        if !text.is_empty() {
                            self.push_space_if_needed();
                            self.out.push('*');
                            self.out.push_str(&text);
                            self.out.push('*');
                        }
                    }
                    "a" => {
                        let mut inner = MdRenderer::new(self.base_url);
                        inner.render_children(node);
                        let label = collapse_inline_whitespace(&inner.finish());
                        if label.is_empty() {
                            return;
                        }
                        self.push_space_if_needed();
                        if let Some(href) = attr_value(attrs, "href")
                            .and_then(|h| resolve_href(&h, self.base_url))
                        {
                            self.out.push('[');
                            self.out.push_str(&label.replace(['[', ']'], ""));
                            self.out.push_str("](");
                            self.out.push_str(&href);
                            self.out.push(')');
                        } else {
                            self.out.push_str(&label);
                        }
                    }
                    "ul" | "ol" => {
                        self.render_list(node, tag == "ol");
                    }
                    "table" => {
                        self.render_table(node);
                    }
                    "div" | "section" | "article" | "main" | "figure" | "figcaption" => {
                        self.ensure_newline();
                        self.render_children(node);
                        self.ensure_newline();
                    }
                    _ => {
                        self.render_children(node);
                    }
                }
            }
            NodeData::Document => self.render_children(node),
        }
    }

    fn render_list(&mut self, list_node: &Handle, ordered: bool) {
        if self.list_depth == 0 {
            self.ensure_blank_line();
        } else {
            self.ensure_newline();
        }
        let indent = "  ".repeat(self.list_depth);
        self.list_depth += 1;
        let mut idx = 1usize;
        for child in list_node.children.borrow().iter() {
            if tag_name_lower(child).as_deref() != Some("li")
                || is_hidden_or_non_content_element(child)
            {
                continue;
            }
            let mut item_renderer = MdRenderer::new(self.base_url);
            item_renderer.list_depth = self.list_depth;
            item_renderer.render_children(child);
            let rendered = item_renderer.finish();
            let trimmed = rendered.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.out.push_str(&indent);
            if ordered {
                self.out.push_str(&format!("{idx}. "));
                idx += 1;
            } else {
                self.out.push_str("- ");
            }
            let mut lines = trimmed.lines();
            if let Some(first) = lines.next() {
                self.out.push_str(first);
                self.out.push('\n');
            }
            for cont in lines {
                if !cont.is_empty() {
                    self.out.push_str(&indent);
                    self.out.push_str("  ");
                    self.out.push_str(cont);
                }
                self.out.push('\n');
            }
        }
        self.list_depth -= 1;
        if self.list_depth == 0 {
            self.out.push('\n');
        }
    }

    fn render_table(&mut self, table_node: &Handle) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        collect_table_rows(table_node, self.base_url, &mut rows);
        if rows.is_empty() {
            return;
        }
        let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);
        if col_count == 0 {
            return;
        }
        self.ensure_blank_line();
        for (r_idx, row) in rows.iter().enumerate() {
            self.out.push('|');
            for c_idx in 0..col_count {
                let cell = row
                    .get(c_idx)
                    .map(|s| s.replace('|', "\\|"))
                    .unwrap_or_default();
                self.out.push(' ');
                self.out.push_str(&cell);
                self.out.push_str(" |");
            }
            self.out.push('\n');
            if r_idx == 0 {
                self.out.push('|');
                for _ in 0..col_count {
                    self.out.push_str(" --- |");
                }
                self.out.push('\n');
            }
        }
        self.out.push('\n');
    }

    fn push_blockquote_prefix_if_needed(&mut self) {
        if self.blockquote_depth > 0 && (self.out.is_empty() || self.out.ends_with('\n')) {
            for _ in 0..self.blockquote_depth {
                self.out.push_str("> ");
            }
        }
    }

    fn push_space_if_needed(&mut self) {
        if let Some(last) = self.out.chars().last()
            && !last.is_whitespace()
            && !matches!(last, '(' | '[' | '`')
        {
            self.out.push(' ');
        }
    }

    fn push_inline_text(&mut self, raw: &str) {
        let leading_ws = raw.chars().next().is_some_and(char::is_whitespace);
        let trailing_ws = raw.chars().last().is_some_and(char::is_whitespace);
        let collapsed = collapse_inline_whitespace(raw);
        if collapsed.is_empty() {
            if leading_ws {
                self.push_space_if_needed();
            }
            return;
        }
        if leading_ws {
            self.push_space_if_needed();
        }
        self.out.push_str(&collapsed);
        if trailing_ws {
            self.out.push(' ');
        }
    }
}

fn detect_code_lang(pre_node: &Handle) -> Option<String> {
    for child in pre_node.children.borrow().iter() {
        if let NodeData::Element { name, attrs, .. } = &child.data
            && name.local.as_ref().eq_ignore_ascii_case("code")
            && let Some(cls) = attr_value(attrs, "class")
        {
            for tok in cls.split_whitespace() {
                if let Some(lang) = tok
                    .strip_prefix("language-")
                    .or_else(|| tok.strip_prefix("lang-"))
                {
                    let clean: String = lang
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
                        .collect();
                    if !clean.is_empty() {
                        return Some(clean);
                    }
                }
            }
        }
    }
    None
}

fn collect_table_rows(node: &Handle, base_url: Option<&Url>, rows: &mut Vec<Vec<String>>) {
    if is_hidden_or_non_content_element(node) {
        return;
    }
    if tag_name_lower(node).as_deref() == Some("tr") {
        let mut cells = Vec::new();
        for cell in node.children.borrow().iter() {
            if is_hidden_or_non_content_element(cell) {
                continue;
            }
            if matches!(tag_name_lower(cell).as_deref(), Some("th" | "td")) {
                let mut r = MdRenderer::new(base_url);
                r.render_children(cell);
                cells.push(collapse_inline_whitespace(&r.finish()));
            }
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
        return;
    }
    for child in node.children.borrow().iter() {
        collect_table_rows(child, base_url, rows);
    }
}

fn normalize_markdown_whitespace(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") {
            in_fence = !in_fence;
            blank_run = 0;
            lines.push(line.trim_end().to_owned());
            continue;
        }
        if in_fence {
            lines.push(line.to_owned());
            continue;
        }
        let cleaned = line.trim_end();
        if cleaned.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push(String::new());
            }
        } else {
            blank_run = 0;
            lines.push(cleaned.to_owned());
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}
