//! Tier 1: High-precision Tree-sitter AST highlighter.
//!
//! Covers Rust, TypeScript, TSX/JSX, JavaScript, Python, JSON, JSONL, and Bash.
//! Includes dedicated JSON AST handling so object keys emit `TokenScope::Property`,
//! string escapes (`\n`, `\"`, `\uXXXX`) emit `TokenScope::Escape`, booleans/null emit
//! `TokenScope::Boolean`/`TokenScope::Null`, and structural delimiters emit `TokenScope::Punctuation`.

use tree_sitter::{Language, Node, Parser};

use super::{HighlightedLine, LanguageId, TokenScope, push_or_merge};

fn resolve_ts_language(id: LanguageId) -> Option<Language> {
    match id {
        LanguageId::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        LanguageId::TypeScript | LanguageId::JavaScript => {
            Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        }
        LanguageId::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        LanguageId::Python => Some(tree_sitter_python::LANGUAGE.into()),
        LanguageId::Json | LanguageId::Jsonl => Some(tree_sitter_json::LANGUAGE.into()),
        LanguageId::Bash => Some(tree_sitter_bash::LANGUAGE.into()),
        _ => None,
    }
}

pub(super) fn highlight_treesitter(id: LanguageId, source: &str) -> Option<Vec<HighlightedLine>> {
    if id == LanguageId::Jsonl {
        return highlight_jsonl(source);
    }
    let ts_lang = resolve_ts_language(id)?;
    let mut parser = Parser::new();
    parser.set_language(&ts_lang).ok()?;
    let tree = parser.parse(source, None)?;

    let mut spans: Vec<(usize, usize, TokenScope)> = Vec::new();
    collect_leaf_scopes(tree.root_node(), id == LanguageId::Json, &mut spans);
    spans.sort_by_key(|(start, _, _)| *start);

    Some(spans_to_lines(source, &spans))
}

/// Highlights JSONL / NDJSON line-by-line with `tree-sitter-json` so multi-root lines
/// do not degrade into parse errors.
fn highlight_jsonl(source: &str) -> Option<Vec<HighlightedLine>> {
    let ts_lang: Language = tree_sitter_json::LANGUAGE.into();
    let mut parser = Parser::new();
    parser.set_language(&ts_lang).ok()?;

    let mut out = Vec::new();
    for line in source.split('\n') {
        if line.trim().is_empty() {
            out.push(HighlightedLine { tokens: Vec::new() });
            continue;
        }
        if let Some(tree) = parser.parse(line, None) {
            let mut spans = Vec::new();
            collect_leaf_scopes(tree.root_node(), true, &mut spans);
            spans.sort_by_key(|(start, _, _)| *start);
            let mut parsed = spans_to_lines(line, &spans);
            if let Some(first) = parsed.pop() {
                out.push(first);
                continue;
            }
        }
        out.push(HighlightedLine {
            tokens: vec![super::HighlightToken {
                text: line.to_owned(),
                scope: TokenScope::Plain,
            }],
        });
    }
    Some(out)
}

fn spans_to_lines(source: &str, spans: &[(usize, usize, TokenScope)]) -> Vec<HighlightedLine> {
    let mut line_starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }

    let mut result = Vec::with_capacity(line_starts.len());
    let mut span_idx = 0usize;

    for (line_num, &line_start) in line_starts.iter().enumerate() {
        let line_end = if line_num + 1 < line_starts.len() {
            line_starts[line_num + 1].saturating_sub(1)
        } else {
            source.len()
        };

        let mut tokens = Vec::new();
        let mut cursor = line_start;

        while span_idx < spans.len() && spans[span_idx].1 <= line_start {
            span_idx += 1;
        }

        let mut probe = span_idx;
        while probe < spans.len() && spans[probe].0 < line_end {
            let (s_start, s_end, scope) = spans[probe];
            let seg_start = s_start.max(cursor).min(line_end);
            let seg_end = s_end.min(line_end);

            if seg_start > cursor
                && let Some(gap) = source.get(cursor..seg_start)
            {
                push_or_merge(&mut tokens, gap, TokenScope::Plain);
            }
            if seg_end > seg_start
                && let Some(tok_str) = source.get(seg_start..seg_end)
            {
                push_or_merge(&mut tokens, tok_str, scope);
                cursor = seg_end;
            }
            if s_end <= line_end {
                probe += 1;
                span_idx = probe;
            } else {
                break;
            }
        }

        if cursor < line_end
            && let Some(tail) = source.get(cursor..line_end)
        {
            push_or_merge(&mut tokens, tail, TokenScope::Plain);
        }

        result.push(HighlightedLine { tokens });
    }

    result
}

fn is_json_pair_key(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "pair" {
        return false;
    }
    parent
        .child_by_field_name("key")
        .is_some_and(|key| key.id() == node.id())
}

fn collect_string_with_escapes(
    node: Node<'_>,
    base_scope: TokenScope,
    dim_quotes: bool,
    out: &mut Vec<(usize, usize, TokenScope)>,
) {
    let node_start = node.start_byte();
    let node_end = node.end_byte();
    if node_end <= node_start {
        return;
    }

    let mut sub_spans: Vec<(usize, usize, TokenScope)> = Vec::new();
    collect_escape_and_quote_subspans(node, dim_quotes, &mut sub_spans);
    if sub_spans.is_empty() {
        out.push((node_start, node_end, base_scope));
        return;
    }

    sub_spans.sort_by_key(|(s, _, _)| *s);
    let mut cursor = node_start;
    for (s, e, sc) in sub_spans {
        let clamped_s = s.max(cursor).min(node_end);
        let clamped_e = e.min(node_end);
        if clamped_s > cursor {
            out.push((cursor, clamped_s, base_scope));
        }
        if clamped_e > clamped_s {
            out.push((clamped_s, clamped_e, sc));
            cursor = clamped_e;
        }
    }
    if cursor < node_end {
        out.push((cursor, node_end, base_scope));
    }
}

fn collect_escape_and_quote_subspans(
    node: Node<'_>,
    dim_quotes: bool,
    out: &mut Vec<(usize, usize, TokenScope)>,
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let k = child.kind();
        if k == "escape_sequence" {
            out.push((child.start_byte(), child.end_byte(), TokenScope::Escape));
        } else if dim_quotes && k == "\"" {
            out.push((child.start_byte(), child.end_byte(), TokenScope::Punctuation));
        } else if child.child_count() > 0 {
            collect_escape_and_quote_subspans(child, false, out);
        }
    }
}

fn collect_leaf_scopes(
    node: Node<'_>,
    is_json: bool,
    out: &mut Vec<(usize, usize, TokenScope)>,
) {
    let kind = node.kind();

    // JSON object keys are `"string"` nodes on the `"key"` field of `"pair"`.
    // Must be checked BEFORE the compound string short-circuit!
    if is_json && kind == "string" && is_json_pair_key(node) {
        collect_string_with_escapes(node, TokenScope::Property, true, out);
        return;
    }

    if node.child_count() == 0 {
        let start = node.start_byte();
        let end = node.end_byte();
        if end > start {
            out.push((start, end, classify_node(node)));
        }
        return;
    }

    // Compound comment nodes stay a single span.
    if matches!(kind, "line_comment" | "block_comment" | "comment") {
        let start = node.start_byte();
        let end = node.end_byte();
        if end > start {
            out.push((start, end, TokenScope::Comment));
        }
        return;
    }

    // Compound string nodes preserve escapes as `TokenScope::Escape` while keeping
    // escape-free literals as a single cohesive `TokenScope::String` span.
    if matches!(
        kind,
        "string_literal" | "raw_string_literal" | "string" | "template_string"
    ) {
        collect_string_with_escapes(node, TokenScope::String, false, out);
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_leaf_scopes(child, is_json, out);
    }
}

fn classify_node(node: Node<'_>) -> TokenScope {
    let kind = node.kind();
    let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");

    if kind.contains("comment") {
        return TokenScope::Comment;
    }
    if kind == "escape_sequence" {
        return TokenScope::Escape;
    }
    if kind.contains("string") || kind == "char_literal" {
        return TokenScope::String;
    }
    if matches!(kind, "true" | "false" | "True" | "False" | "boolean_literal") {
        return TokenScope::Boolean;
    }
    if matches!(kind, "null" | "none" | "None" | "undefined" | "nil") {
        return TokenScope::Null;
    }
    if kind.contains("integer") || kind.contains("float") || kind == "number" || kind == "NaN" {
        return TokenScope::Number;
    }
    if kind == "type_identifier"
        || kind == "primitive_type"
        || kind == "predefined_type"
        || parent_kind == "type_annotation"
    {
        return TokenScope::Type;
    }
    if kind == "macro_invocation" || parent_kind == "macro_invocation" || kind == "attribute_item" {
        return TokenScope::Macro;
    }
    let grandparent_kind = node
        .parent()
        .and_then(|p| p.parent())
        .map(|g| g.kind())
        .unwrap_or("");
    if matches!(
        kind,
        "identifier" | "property_identifier" | "field_identifier"
    ) && (matches!(
        parent_kind,
        "function_item"
            | "function_declaration"
            | "function_definition"
            | "call_expression"
            | "method_definition"
    ) || (grandparent_kind == "call_expression"
        && matches!(
            parent_kind,
            "field_expression" | "member_expression" | "attribute"
        )))
    {
        return TokenScope::Function;
    }
    if matches!(
        kind,
        "property_identifier" | "field_identifier" | "shorthand_property_identifier"
    ) || is_json_pair_key(node)
    {
        return TokenScope::Property;
    }
    if matches!(
        kind,
        "jsx_opening_element" | "jsx_closing_element" | "jsx_self_closing_element"
    ) || matches!(
        parent_kind,
        "jsx_opening_element" | "jsx_closing_element" | "jsx_self_closing_element"
    ) && kind == "identifier"
    {
        return TokenScope::Tag;
    }
    if matches!(
        kind,
        "fn" | "pub"
            | "let"
            | "mut"
            | "ref"
            | "move"
            | "dyn"
            | "const"
            | "static"
            | "type"
            | "unsafe"
            | "as"
            | "break"
            | "continue"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "use"
            | "mod"
            | "super"
            | "crate"
            | "async"
            | "await"
            | "return"
            | "if"
            | "else"
            | "elif"
            | "match"
            | "for"
            | "while"
            | "loop"
            | "in"
            | "where"
            | "export"
            | "default"
            | "import"
            | "from"
            | "function"
            | "interface"
            | "extends"
            | "implements"
            | "readonly"
            | "keyof"
            | "typeof"
            | "void"
            | "delete"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "def"
            | "class"
            | "with"
            | "lambda"
            | "pass"
            | "raise"
            | "yield"
            | "then"
            | "fi"
            | "do"
            | "done"
            | "case"
            | "esac"
            | "self"
            | "Self"
    ) {
        return TokenScope::Keyword;
    }
    if matches!(
        kind,
        "=>" | "->" | "::" | "==" | "!=" | "<=" | ">=" | "&&" | "||" | "=" | "+" | "-" | "*" | "/"
    ) {
        return TokenScope::Operator;
    }
    if matches!(kind, "{" | "}" | "[" | "]" | "(" | ")" | ":" | "," | ";" | ".") {
        return TokenScope::Punctuation;
    }

    TokenScope::Plain
}
