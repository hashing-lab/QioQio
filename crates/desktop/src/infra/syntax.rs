use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tree_sitter::{Language, Node, Parser};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenScope {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Property,
    Macro,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightToken {
    pub text: String,
    pub scope: TokenScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightedLine {
    pub tokens: Vec<HighlightToken>,
}

type HighlightCache = Arc<Mutex<HashMap<(String, String), Vec<HighlightedLine>>>>;

/// Tree-sitter backed multi-language syntax highlighter with per-snippet caching.
#[derive(Clone, Default)]
pub struct SyntaxHighlighter {
    cache: HighlightCache,
}

impl SyntaxHighlighter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn supported_languages() -> &'static [&'static str] {
        &["rust", "typescript", "tsx", "javascript", "python", "json", "bash", "sh"]
    }

    fn resolve_language(lang: &str) -> Option<Language> {
        match lang.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
            "ts" | "typescript" | "js" | "javascript" => {
                Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            }
            "tsx" | "jsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            "py" | "python" => Some(tree_sitter_python::LANGUAGE.into()),
            "json" | "jsonc" => Some(tree_sitter_json::LANGUAGE.into()),
            "sh" | "bash" | "zsh" | "shell" => Some(tree_sitter_bash::LANGUAGE.into()),
            _ => None,
        }
    }

    pub fn highlight(&self, language: &str, source: &str) -> Vec<HighlightedLine> {
        let key = (language.to_ascii_lowercase(), source.to_string());
        if let Ok(guard) = self.cache.lock()
            && let Some(cached) = guard.get(&key)
        {
            return cached.clone();
        }

        let lines = self.highlight_uncached(language, source);
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(key, lines.clone());
        }
        lines
    }

    fn highlight_uncached(&self, language: &str, source: &str) -> Vec<HighlightedLine> {
        let Some(ts_lang) = Self::resolve_language(language) else {
            return Self::fallback_lexical_lines(language, source);
        };

        let mut parser = Parser::new();
        if parser.set_language(&ts_lang).is_err() {
            return Self::plain_lines(source);
        }
        let Some(tree) = parser.parse(source, None) else {
            return Self::plain_lines(source);
        };

        let mut spans: Vec<(usize, usize, TokenScope)> = Vec::new();
        collect_leaf_scopes(tree.root_node(), &mut spans);
        spans.sort_by_key(|(start, _, _)| *start);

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

    /// Highlights `source` into sorted non-overlapping byte ranges `(start..end, scope)`
    /// relative to `source`, suitable for `gpui_kit::base::text::TextView::code_block_highlighter`.
    #[must_use]
    pub fn highlight_byte_ranges(
        &self,
        language: &str,
        source: &str,
    ) -> Vec<(std::ops::Range<usize>, TokenScope)> {
        if source.is_empty() {
            return Vec::new();
        }
        let lines = self.highlight(language, source);
        let mut ranges = Vec::new();
        let mut line_start = 0usize;
        for (line_idx, raw_line) in source.split('\n').enumerate() {
            let line_end = line_start + raw_line.len();
            if let Some(hl_line) = lines.get(line_idx) {
                let mut cursor = line_start;
                for tok in &hl_line.tokens {
                    let next = (cursor + tok.text.len()).min(line_end);
                    if next > cursor
                        && tok.scope != TokenScope::Plain
                        && source.is_char_boundary(cursor)
                        && source.is_char_boundary(next)
                    {
                        ranges.push((cursor..next, tok.scope));
                    }
                    cursor = next;
                }
            }
            line_start = (line_end + 1).min(source.len());
        }
        ranges
    }

    fn plain_lines(source: &str) -> Vec<HighlightedLine> {
        source
            .split('\n')
            .map(|line| HighlightedLine {
                tokens: if line.is_empty() {
                    Vec::new()
                } else {
                    vec![HighlightToken {
                        text: line.to_string(),
                        scope: TokenScope::Plain,
                    }]
                },
            })
            .collect()
    }

    /// Lightweight pure-Rust lexical fallback for languages without a bundled Tree-sitter grammar
    /// (`toml`, `yaml`, `sql`, `go`, `c`/`cpp`, `html`, `css`, `diff`, `sol`, `md`).
    fn fallback_lexical_lines(language: &str, source: &str) -> Vec<HighlightedLine> {
        let lang = language.trim().to_ascii_lowercase();
        let supported = matches!(
            lang.as_str(),
            "toml"
                | "yaml"
                | "yml"
                | "sql"
                | "go"
                | "c"
                | "cpp"
                | "cc"
                | "h"
                | "hpp"
                | "html"
                | "xml"
                | "css"
                | "scss"
                | "sol"
                | "solidity"
                | "md"
                | "markdown"
        );
        if !supported {
            return Self::plain_lines(source);
        }

        let is_hash_comment = matches!(lang.as_str(), "toml" | "yaml" | "yml");
        let is_sql = lang == "sql";
        let is_c_like = matches!(
            lang.as_str(),
            "go" | "c" | "cpp" | "cc" | "h" | "hpp" | "sol" | "solidity" | "css" | "scss"
        );
        let keywords: &[&str] = if is_sql {
            &[
                "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE", "SET", "DELETE",
                "CREATE", "TABLE", "ALTER", "DROP", "JOIN", "LEFT", "RIGHT", "INNER", "ON", "AND",
                "OR", "NOT", "NULL", "ORDER", "BY", "ASC", "DESC", "LIMIT", "AS", "PRAGMA",
                "select", "from", "where", "insert", "into", "values", "update", "set", "delete",
                "create", "table", "alter", "drop", "join", "left", "right", "inner", "on", "and",
                "or", "not", "null", "order", "by", "asc", "desc", "limit", "as", "pragma",
            ]
        } else {
            &[
                "fn", "func", "package", "import", "return", "if", "else", "for", "switch", "case",
                "struct", "interface", "type", "const", "var", "let", "defer", "go", "select",
                "pragma", "contract", "function", "event", "mapping", "public", "private",
                "external", "internal", "view", "pure", "returns", "require", "emit", "true",
                "false", "null", "nil", "void", "int", "uint", "uint256", "address", "bool",
                "string", "static", "inline", "class", "template", "namespace", "using",
            ]
        };

        source
            .split('\n')
            .map(|line| {
                let mut tokens = Vec::new();
                let bytes = line.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    if is_hash_comment && bytes[i] == b'#'
                        || is_c_like && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/'
                        || is_sql && i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-'
                    {
                        push_or_merge(&mut tokens, &line[i..], TokenScope::Comment);
                        break;
                    }
                    if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let q = bytes[i];
                        let start = i;
                        i += 1;
                        while i < bytes.len() {
                            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                                i += 2;
                                continue;
                            }
                            if bytes[i] == q {
                                i += 1;
                                break;
                            }
                            i += 1;
                        }
                        push_or_merge(&mut tokens, &line[start..i], TokenScope::String);
                        continue;
                    }
                    if bytes[i] == b'[' && lang == "toml" && i == 0 {
                        push_or_merge(&mut tokens, line, TokenScope::Type);
                        break;
                    }
                    if bytes[i].is_ascii_digit() {
                        let start = i;
                        while i < bytes.len()
                            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
                        {
                            i += 1;
                        }
                        push_or_merge(&mut tokens, &line[start..i], TokenScope::Number);
                        continue;
                    }
                    if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                        let start = i;
                        while i < bytes.len()
                            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                        {
                            i += 1;
                        }
                        let word = &line[start..i];
                        let after = line[i..].trim_start();
                        let scope = if keywords.contains(&word) {
                            if matches!(word, "true" | "false" | "null" | "nil") {
                                TokenScope::Number
                            } else {
                                TokenScope::Keyword
                            }
                        } else if after.starts_with('(') {
                            TokenScope::Function
                        } else if (is_hash_comment && after.starts_with('='))
                            || (matches!(lang.as_str(), "yaml" | "yml" | "css" | "scss")
                                && after.starts_with(':'))
                        {
                            TokenScope::Property
                        } else if word.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                            TokenScope::Type
                        } else {
                            TokenScope::Plain
                        };
                        push_or_merge(&mut tokens, word, scope);
                        continue;
                    }
                    let ch_len = line[i..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    let ch = &line[i..i + ch_len];
                    let scope = if matches!(ch, "=" | ":" | "+" | "-" | "*" | "/" | "<" | ">" | "!") {
                        TokenScope::Operator
                    } else {
                        TokenScope::Plain
                    };
                    push_or_merge(&mut tokens, ch, scope);
                    i += ch_len;
                }
                HighlightedLine { tokens }
            })
            .collect()
    }
}

fn push_or_merge(tokens: &mut Vec<HighlightToken>, text: &str, scope: TokenScope) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = tokens.last_mut()
        && last.scope == scope
    {
        last.text.push_str(text);
        return;
    }
    tokens.push(HighlightToken {
        text: text.to_string(),
        scope,
    });
}

fn collect_leaf_scopes(node: Node<'_>, out: &mut Vec<(usize, usize, TokenScope)>) {
    if node.child_count() == 0 {
        let start = node.start_byte();
        let end = node.end_byte();
        if end > start {
            out.push((start, end, classify_node(node)));
        }
        return;
    }

    // Treat compound string/comment nodes as single scopes so quotes and contents share color.
    let kind = node.kind();
    if matches!(
        kind,
        "string_literal"
            | "raw_string_literal"
            | "string"
            | "template_string"
            | "line_comment"
            | "block_comment"
            | "comment"
    ) {
        let start = node.start_byte();
        let end = node.end_byte();
        if end > start {
            let scope = if kind.contains("comment") {
                TokenScope::Comment
            } else {
                TokenScope::String
            };
            out.push((start, end, scope));
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_leaf_scopes(child, out);
    }
}

fn classify_node(node: Node<'_>) -> TokenScope {
    let kind = node.kind();
    let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");

    if kind.contains("comment") {
        return TokenScope::Comment;
    }
    if kind.contains("string") || kind == "char_literal" || kind == "escape_sequence" {
        return TokenScope::String;
    }
    if kind.contains("integer")
        || kind.contains("float")
        || kind == "number"
        || kind == "boolean_literal"
        || matches!(
            kind,
            "true" | "false" | "null" | "none" | "True" | "False" | "None" | "undefined" | "NaN"
        )
    {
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
        && matches!(parent_kind, "field_expression" | "member_expression" | "attribute")))
    {
        return TokenScope::Function;
    }
    if matches!(
        kind,
        "property_identifier" | "field_identifier" | "shorthand_property_identifier"
    ) || parent_kind == "pair"
    {
        return TokenScope::Property;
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

    TokenScope::Plain
}

/// Wraps raw source in a dynamically sized Markdown backtick fence with no info string
/// so `gpui-base::TextView` renders a selectable `CodeBlock` safely even if `code` contains `` ``` ``.
#[must_use]
pub fn wrap_in_markdown_fence(code: &str) -> String {
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for b in code.bytes() {
        if b == b'`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    let fence = "`".repeat(max_run.max(2) + 1);
    let body = code.strip_suffix('\n').unwrap_or(code);
    format!("{fence}\n{body}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_typescript_python_json_and_bash() {
        let hl = SyntaxHighlighter::new();

        let rust_lines = hl.highlight("rust", "pub async fn run() -> usize {\n    // ok\n    42\n}");
        assert_eq!(rust_lines.len(), 4);
        assert!(rust_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword));
        assert!(rust_lines[1].tokens.iter().any(|t| t.scope == TokenScope::Comment));
        assert!(rust_lines[2].tokens.iter().any(|t| t.scope == TokenScope::Number));

        let ts_lines = hl.highlight("typescript", "export function greet(name: string) { return \"hi\"; }");
        assert!(ts_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword));
        assert!(ts_lines[0].tokens.iter().any(|t| t.scope == TokenScope::String));

        let py_lines = hl.highlight("python", "def add(a, b):\n    return a + b");
        assert!(py_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword));

        let json_lines = hl.highlight("json", "{\"enabled\": true, \"count\": 7}");
        assert!(json_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Number));

        let bash_lines = hl.highlight("bash", "# build\necho \"hello\"");
        assert!(bash_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Comment));

        let plain = hl.highlight("unknown_lang", "hello world");
        assert_eq!(plain[0].tokens[0].scope, TokenScope::Plain);
    }

    #[test]
    fn highlight_byte_ranges_handles_cjk_and_dynamic_fences() {
        let hl = SyntaxHighlighter::new();
        let code = "let msg = \"你好\";\nlet n = 42;";
        let ranges = hl.highlight_byte_ranges("rust", code);
        assert!(ranges.iter().any(|(r, s)| *s == TokenScope::String && &code[r.clone()] == "\"你好\""));
        assert!(ranges.iter().any(|(r, s)| *s == TokenScope::Number && &code[r.clone()] == "42"));
        for w in ranges.windows(2) {
            assert!(w[0].0.end <= w[1].0.start, "ranges must not overlap");
        }

        let fenced = wrap_in_markdown_fence("```rust\nlet x = 1;\n```");
        assert!(fenced.starts_with("````\n") && fenced.ends_with("\n````"));
    }
}
