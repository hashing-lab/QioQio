//! Tier 3: Declarative `LexicalSpec` engine for modern/domain formats not bundled in `syntect`
//! (`TOML`, `JSONC`/`JSON5`, `Solidity`, `Dockerfile`, `HTTP`, `Log`) and fast O(n) fallback
//! for oversized (>256KB) files.

use super::{HighlightedLine, LanguageId, TokenScope, push_or_merge};

#[derive(Clone, Copy)]
struct LexicalSpec {
    hash_comment: bool,
    slash_comment: bool,
    dash_comment: bool,
    toml_sections: bool,
    key_colon_or_eq: Option<u8>,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    booleans: &'static [&'static str],
    nulls: &'static [&'static str],
}

const TOML_SPEC: LexicalSpec = LexicalSpec {
    hash_comment: true,
    slash_comment: false,
    dash_comment: false,
    toml_sections: true,
    key_colon_or_eq: Some(b'='),
    keywords: &[],
    types: &[],
    booleans: &["true", "false"],
    nulls: &[],
};

const JSONC_SPEC: LexicalSpec = LexicalSpec {
    hash_comment: false,
    slash_comment: true,
    dash_comment: false,
    toml_sections: false,
    key_colon_or_eq: Some(b':'),
    keywords: &[],
    types: &[],
    booleans: &["true", "false"],
    nulls: &["null"],
};

const SOLIDITY_SPEC: LexicalSpec = LexicalSpec {
    hash_comment: false,
    slash_comment: true,
    dash_comment: false,
    toml_sections: false,
    key_colon_or_eq: None,
    keywords: &[
        "pragma",
        "solidity",
        "import",
        "contract",
        "interface",
        "library",
        "abstract",
        "is",
        "function",
        "modifier",
        "event",
        "error",
        "struct",
        "enum",
        "mapping",
        "public",
        "private",
        "internal",
        "external",
        "view",
        "pure",
        "payable",
        "memory",
        "storage",
        "calldata",
        "immutable",
        "constant",
        "virtual",
        "override",
        "returns",
        "return",
        "require",
        "revert",
        "emit",
        "if",
        "else",
        "for",
        "while",
        "constructor",
        "fallback",
        "receive",
        "unchecked",
        "using",
        "delete",
        "new",
    ],
    types: &[
        "address", "bool", "string", "bytes", "bytes32", "bytes4", "uint", "uint8", "uint16",
        "uint32", "uint64", "uint128", "uint256", "int", "int256",
    ],
    booleans: &["true", "false"],
    nulls: &[],
};

const DOCKERFILE_SPEC: LexicalSpec = LexicalSpec {
    hash_comment: true,
    slash_comment: false,
    dash_comment: false,
    toml_sections: false,
    key_colon_or_eq: Some(b'='),
    keywords: &[
        "FROM",
        "AS",
        "RUN",
        "CMD",
        "LABEL",
        "EXPOSE",
        "ENV",
        "ADD",
        "COPY",
        "ENTRYPOINT",
        "VOLUME",
        "USER",
        "WORKDIR",
        "ARG",
        "ONBUILD",
        "STOPSIGNAL",
        "HEALTHCHECK",
        "SHELL",
    ],
    types: &[],
    booleans: &["true", "false"],
    nulls: &[],
};

const GENERIC_FALLBACK_SPEC: LexicalSpec = LexicalSpec {
    hash_comment: true,
    slash_comment: true,
    dash_comment: false,
    toml_sections: false,
    key_colon_or_eq: Some(b':'),
    keywords: &[
        "fn", "pub", "let", "mut", "const", "struct", "enum", "impl", "trait", "use", "async",
        "await", "return", "if", "else", "match", "for", "while", "def", "class", "import",
        "from", "export", "function", "type", "interface", "package", "func", "var", "select",
        "where", "join",
    ],
    types: &["String", "usize", "i64", "u64", "bool", "Option", "Result", "Vec"],
    booleans: &["true", "false", "True", "False"],
    nulls: &["null", "nil", "None", "undefined"],
};

pub(super) fn highlight_lexical(id: LanguageId, source: &str) -> Vec<HighlightedLine> {
    match id {
        LanguageId::Toml => highlight_with_spec(source, &TOML_SPEC),
        LanguageId::Json | LanguageId::Jsonl | LanguageId::Jsonc => {
            highlight_with_spec(source, &JSONC_SPEC)
        }
        LanguageId::Solidity => highlight_with_spec(source, &SOLIDITY_SPEC),
        LanguageId::Dockerfile => highlight_with_spec(source, &DOCKERFILE_SPEC),
        LanguageId::Http => highlight_http(source),
        LanguageId::Log => highlight_log(source),
        LanguageId::Diff => highlight_diff(source),
        _ => highlight_with_spec(source, &GENERIC_FALLBACK_SPEC),
    }
}

fn highlight_with_spec(source: &str, spec: &LexicalSpec) -> Vec<HighlightedLine> {
    let mut in_block_comment = false;
    source
        .split('\n')
        .map(|line| {
            let mut tokens = Vec::new();
            let trimmed = line.trim();

            if in_block_comment {
                if let Some(end_pos) = line.find("*/") {
                    let close = end_pos + 2;
                    push_or_merge(&mut tokens, &line[..close], TokenScope::Comment);
                    in_block_comment = false;
                    lex_line_segment(&line[close..], spec, &mut tokens, &mut in_block_comment);
                } else {
                    push_or_merge(&mut tokens, line, TokenScope::Comment);
                }
                return HighlightedLine { tokens };
            }

            // TOML table headers: `[section]` / `[[array.of.tables]]`
            if spec.toml_sections && trimmed.starts_with('[') && trimmed.ends_with(']') {
                let lead_ws = line.len() - line.trim_start().len();
                if lead_ws > 0 {
                    push_or_merge(&mut tokens, &line[..lead_ws], TokenScope::Plain);
                }
                push_or_merge(&mut tokens, trimmed, TokenScope::Tag);
                return HighlightedLine { tokens };
            }

            lex_line_segment(line, spec, &mut tokens, &mut in_block_comment);
            HighlightedLine { tokens }
        })
        .collect()
}

fn lex_line_segment(
    line: &str,
    spec: &LexicalSpec,
    tokens: &mut Vec<super::HighlightToken>,
    in_block_comment: &mut bool,
) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut after_sep = false;

    while i < bytes.len() {
        let b = bytes[i];

        if spec.hash_comment && b == b'#' {
            push_or_merge(tokens, &line[i..], TokenScope::Comment);
            break;
        }
        if spec.slash_comment && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            push_or_merge(tokens, &line[i..], TokenScope::Comment);
            break;
        }
        if spec.slash_comment && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel_end) = line[i + 2..].find("*/") {
                let end = i + 2 + rel_end + 2;
                push_or_merge(tokens, &line[i..end], TokenScope::Comment);
                i = end;
                continue;
            }
            push_or_merge(tokens, &line[i..], TokenScope::Comment);
            *in_block_comment = true;
            break;
        }
        if spec.dash_comment && b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            push_or_merge(tokens, &line[i..], TokenScope::Comment);
            break;
        }

        // Quoted strings with inline escape_sequence highlighting
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && quote == b'"' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let raw_str = &line[start..i];
            let next_non_ws = bytes[i..]
                .iter()
                .copied()
                .find(|c| !c.is_ascii_whitespace());
            let is_quoted_key =
                !after_sep && spec.key_colon_or_eq.is_some_and(|sep| next_non_ws == Some(sep));
            if is_quoted_key {
                if raw_str.len() >= 2 {
                    push_or_merge(tokens, &raw_str[..1], TokenScope::Punctuation);
                    push_or_merge(
                        tokens,
                        &raw_str[1..raw_str.len() - 1],
                        TokenScope::Property,
                    );
                    push_or_merge(tokens, &raw_str[raw_str.len() - 1..], TokenScope::Punctuation);
                } else {
                    push_or_merge(tokens, raw_str, TokenScope::Property);
                }
            } else {
                push_string_with_escapes(tokens, raw_str, quote == b'"');
            }
            continue;
        }

        // Numbers (including negative numbers in JSON/TOML and hex 0x...)
        if b.is_ascii_digit()
            || (b == b'-'
                && i + 1 < bytes.len()
                && bytes[i + 1].is_ascii_digit()
                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()))
        {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_hexdigit()
                    || matches!(bytes[i], b'.' | b'_' | b'x' | b'X' | b'e' | b'E' | b'-' | b':'))
            {
                // Stop before a trailing ':' separator
                if bytes[i] == b':' && (i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_digit()) {
                    break;
                }
                i += 1;
            }
            push_or_merge(tokens, &line[start..i], TokenScope::Number);
            continue;
        }

        // Identifiers / keywords / keys
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-'))
            {
                i += 1;
            }
            let word = &line[start..i];
            let next_non_ws = bytes[i..]
                .iter()
                .copied()
                .find(|c| !c.is_ascii_whitespace());

            let scope = if word.starts_with('$') {
                TokenScope::Property
            } else if spec.booleans.contains(&word) {
                TokenScope::Boolean
            } else if spec.nulls.contains(&word) {
                TokenScope::Null
            } else if spec.keywords.contains(&word) {
                TokenScope::Keyword
            } else if spec.types.contains(&word) {
                TokenScope::Type
            } else if !after_sep
                && spec
                    .key_colon_or_eq
                    .is_some_and(|sep| next_non_ws == Some(sep))
            {
                TokenScope::Property
            } else if next_non_ws == Some(b'(') {
                TokenScope::Function
            } else if word
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                && word.chars().any(|c| c.is_ascii_lowercase())
            {
                TokenScope::Type
            } else {
                TokenScope::Plain
            };
            push_or_merge(tokens, word, scope);
            continue;
        }

        // Punctuation & operators
        let ch = line[i..].chars().next().unwrap_or(' ');
        let next_i = i + ch.len_utf8();
        if spec.key_colon_or_eq == Some(b) {
            after_sep = true;
            push_or_merge(tokens, &line[i..next_i], TokenScope::Punctuation);
        } else if matches!(b, b'{' | b'}' | b'[' | b']' | b'(' | b')' | b',' | b';' | b':') {
            push_or_merge(tokens, &line[i..next_i], TokenScope::Punctuation);
        } else if matches!(b, b'=' | b'+' | b'-' | b'*' | b'/' | b'<' | b'>' | b'!' | b'&' | b'|')
        {
            push_or_merge(tokens, &line[i..next_i], TokenScope::Operator);
        } else {
            push_or_merge(tokens, &line[i..next_i], TokenScope::Plain);
        }
        i = next_i;
    }
}

fn push_string_with_escapes(
    tokens: &mut Vec<super::HighlightToken>,
    raw: &str,
    parse_escapes: bool,
) {
    if !parse_escapes || !raw.contains('\\') {
        push_or_merge(tokens, raw, TokenScope::String);
        return;
    }
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if i > start {
                push_or_merge(tokens, &raw[start..i], TokenScope::String);
            }
            let esc_end = if bytes[i + 1] == b'u' && i + 6 <= bytes.len() {
                i + 6
            } else {
                i + 2
            };
            push_or_merge(tokens, &raw[i..esc_end], TokenScope::Escape);
            i = esc_end;
            start = i;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
    }
    if start < raw.len() {
        push_or_merge(tokens, &raw[start..], TokenScope::String);
    }
}

fn highlight_http(source: &str) -> Vec<HighlightedLine> {
    let mut in_body = false;
    source
        .split('\n')
        .map(|line| {
            let mut tokens = Vec::new();
            if line.trim().is_empty() {
                in_body = true;
                return HighlightedLine { tokens };
            }
            if in_body {
                let mut block_c = false;
                lex_line_segment(line, &JSONC_SPEC, &mut tokens, &mut block_c);
                return HighlightedLine { tokens };
            }
            if line.starts_with("HTTP/") {
                let mut parts = line.splitn(3, ' ');
                if let Some(proto) = parts.next() {
                    push_or_merge(&mut tokens, proto, TokenScope::Keyword);
                }
                if let Some(status) = parts.next() {
                    push_or_merge(&mut tokens, " ", TokenScope::Plain);
                    push_or_merge(&mut tokens, status, TokenScope::Number);
                }
                if let Some(reason) = parts.next() {
                    push_or_merge(&mut tokens, " ", TokenScope::Plain);
                    push_or_merge(&mut tokens, reason, TokenScope::String);
                }
                return HighlightedLine { tokens };
            }
            if let Some(colon) = line.find(':') {
                let name = &line[..colon];
                if !name.contains(' ') {
                    push_or_merge(&mut tokens, name, TokenScope::Property);
                    push_or_merge(&mut tokens, ":", TokenScope::Punctuation);
                    push_or_merge(&mut tokens, &line[colon + 1..], TokenScope::String);
                    return HighlightedLine { tokens };
                }
            }
            // Request line: `POST /v1/messages HTTP/1.1`
            let mut parts = line.splitn(3, ' ');
            if let Some(method) = parts.next() {
                push_or_merge(&mut tokens, method, TokenScope::Keyword);
            }
            if let Some(path) = parts.next() {
                push_or_merge(&mut tokens, " ", TokenScope::Plain);
                push_or_merge(&mut tokens, path, TokenScope::String);
            }
            if let Some(ver) = parts.next() {
                push_or_merge(&mut tokens, " ", TokenScope::Plain);
                push_or_merge(&mut tokens, ver, TokenScope::Comment);
            }
            HighlightedLine { tokens }
        })
        .collect()
}

fn highlight_log(source: &str) -> Vec<HighlightedLine> {
    source
        .split('\n')
        .map(|line| {
            let mut tokens = Vec::new();
            let mut i = 0usize;
            for part in line.split_inclusive(char::is_whitespace) {
                let trimmed = part.trim();
                let scope = match trimmed {
                    "ERROR" | "FATAL" | "CRIT" | "PANIC" | "[ERROR]" => TokenScope::DiffRemoved,
                    "WARN" | "WARNING" | "[WARN]" => TokenScope::Macro,
                    "INFO" | "[INFO]" => TokenScope::Function,
                    "DEBUG" | "TRACE" | "[DEBUG]" => TokenScope::Comment,
                    _ if i == 0
                        && trimmed.len() >= 10
                        && trimmed.as_bytes()[0].is_ascii_digit()
                        && (trimmed.contains('-') || trimmed.contains(':')) =>
                    {
                        TokenScope::Comment
                    }
                    _ if trimmed.contains('=') && !trimmed.starts_with('=') => {
                        if let Some(eq) = part.find('=') {
                            push_or_merge(&mut tokens, &part[..eq], TokenScope::Property);
                            push_or_merge(&mut tokens, "=", TokenScope::Punctuation);
                            push_or_merge(&mut tokens, &part[eq + 1..], TokenScope::String);
                            i += 1;
                            continue;
                        }
                        TokenScope::Plain
                    }
                    _ => TokenScope::Plain,
                };
                push_or_merge(&mut tokens, part, scope);
                i += 1;
            }
            HighlightedLine { tokens }
        })
        .collect()
}

fn highlight_diff(source: &str) -> Vec<HighlightedLine> {
    source
        .split('\n')
        .map(|line| {
            let scope = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") {
                TokenScope::Keyword
            } else if line.starts_with("@@") {
                TokenScope::Tag
            } else if line.starts_with('+') {
                TokenScope::DiffAdded
            } else if line.starts_with('-') {
                TokenScope::DiffRemoved
            } else {
                TokenScope::Plain
            };
            HighlightedLine {
                tokens: if line.is_empty() {
                    Vec::new()
                } else {
                    vec![super::HighlightToken {
                        text: line.to_owned(),
                        scope,
                    }]
                },
            }
        })
        .collect()
}
