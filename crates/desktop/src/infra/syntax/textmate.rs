//! Tier 2: TextMate grammar highlighting powered by workspace `syntect` (`default-syntaxes`).
//!
//! Unlocks ~50 languages (YAML, SQL, Go, C, C++, C#, Java, HTML, XML, CSS, Diff, Markdown,
//! Ruby, PHP, Lua, Scala, Haskell, Makefile, LaTeX, Perl, R, Regex, etc.) while mapping
//! TextMate scope stacks directly onto our unified 17-slot `TokenScope` so every language
//! renders natively in all 14 `CodeThemePalette` themes.

use std::sync::OnceLock;

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

use super::{HighlightedLine, TokenScope, push_or_merge};

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static SCOPE_MATCHERS: OnceLock<ScopeMatchers> = OnceLock::new();

fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Pre-warms `SyntaxSet` and scope prefixes off the UI thread at startup.
pub(super) fn warmup() {
    let _ = syntax_set();
    let _ = matchers();
}

struct ScopeMatchers {
    diff_inserted: Scope,
    diff_deleted: Scope,
    comment: Scope,
    escape: Scope,
    property_name: Scope,
    object_key: Scope,
    attr_name: Scope,
    tag_name: Scope,
    section_name: Scope,
    heading: Scope,
    const_bool: Scope,
    const_null: Scope,
    const_undefined: Scope,
    const_lang: Scope,
    const_num: Scope,
    string: Scope,
    func_name: Scope,
    func_support: Scope,
    func_macro: Scope,
    type_name: Scope,
    class_name: Scope,
    struct_name: Scope,
    type_support: Scope,
    storage_type: Scope,
    keyword_op: Scope,
    keyword: Scope,
    storage: Scope,
    punctuation: Scope,
    variable_prop: Scope,
}

fn s(raw: &str) -> Scope {
    Scope::new(raw).unwrap_or_else(|_| Scope::new("source").expect("valid fallback scope"))
}

fn matchers() -> &'static ScopeMatchers {
    SCOPE_MATCHERS.get_or_init(|| ScopeMatchers {
        diff_inserted: s("markup.inserted"),
        diff_deleted: s("markup.deleted"),
        comment: s("comment"),
        escape: s("constant.character.escape"),
        property_name: s("support.type.property-name"),
        object_key: s("meta.object-literal.key"),
        attr_name: s("entity.other.attribute-name"),
        tag_name: s("entity.name.tag"),
        section_name: s("entity.name.section"),
        heading: s("markup.heading"),
        const_bool: s("constant.language.boolean"),
        const_null: s("constant.language.null"),
        const_undefined: s("constant.language.undefined"),
        const_lang: s("constant.language"),
        const_num: s("constant.numeric"),
        string: s("string"),
        func_name: s("entity.name.function"),
        func_support: s("support.function"),
        func_macro: s("support.macro"),
        type_name: s("entity.name.type"),
        class_name: s("entity.name.class"),
        struct_name: s("entity.name.struct"),
        type_support: s("support.type"),
        storage_type: s("storage.type"),
        keyword_op: s("keyword.operator"),
        keyword: s("keyword"),
        storage: s("storage"),
        punctuation: s("punctuation"),
        variable_prop: s("variable.other.property"),
    })
}

fn map_scope_stack(stack: &ScopeStack) -> TokenScope {
    let m = matchers();
    // Walk from innermost (most specific) TextMate scope outward.
    for &scope in stack.as_slice().iter().rev() {
        if m.diff_inserted.is_prefix_of(scope) {
            return TokenScope::DiffAdded;
        }
        if m.diff_deleted.is_prefix_of(scope) {
            return TokenScope::DiffRemoved;
        }
        if m.comment.is_prefix_of(scope) {
            return TokenScope::Comment;
        }
        if m.escape.is_prefix_of(scope) {
            return TokenScope::Escape;
        }
        if m.property_name.is_prefix_of(scope)
            || m.object_key.is_prefix_of(scope)
            || m.attr_name.is_prefix_of(scope)
            || m.variable_prop.is_prefix_of(scope)
        {
            return TokenScope::Property;
        }
        if m.tag_name.is_prefix_of(scope)
            || m.section_name.is_prefix_of(scope)
            || m.heading.is_prefix_of(scope)
        {
            return TokenScope::Tag;
        }
        if m.const_bool.is_prefix_of(scope) {
            return TokenScope::Boolean;
        }
        if m.const_null.is_prefix_of(scope) || m.const_undefined.is_prefix_of(scope) {
            return TokenScope::Null;
        }
        if m.const_num.is_prefix_of(scope) {
            return TokenScope::Number;
        }
        if m.const_lang.is_prefix_of(scope) {
            return TokenScope::Boolean;
        }
        if m.string.is_prefix_of(scope) {
            return TokenScope::String;
        }
        if m.func_macro.is_prefix_of(scope) {
            return TokenScope::Macro;
        }
        if m.func_name.is_prefix_of(scope) || m.func_support.is_prefix_of(scope) {
            return TokenScope::Function;
        }
        if m.type_name.is_prefix_of(scope)
            || m.class_name.is_prefix_of(scope)
            || m.struct_name.is_prefix_of(scope)
            || m.type_support.is_prefix_of(scope)
        {
            return TokenScope::Type;
        }
        if m.keyword_op.is_prefix_of(scope) {
            return TokenScope::Operator;
        }
        if m.keyword.is_prefix_of(scope)
            || m.storage_type.is_prefix_of(scope)
            || m.storage.is_prefix_of(scope)
        {
            return TokenScope::Keyword;
        }
        if m.punctuation.is_prefix_of(scope) {
            return TokenScope::Punctuation;
        }
    }
    TokenScope::Plain
}

pub(super) fn highlight_textmate(token: &str, source: &str) -> Option<Vec<HighlightedLine>> {
    let ss = syntax_set();
    let syntax = ss
        .find_syntax_by_token(token)
        .or_else(|| ss.find_syntax_by_name(token))?;
    if syntax.name == "Plain Text" {
        return None;
    }

    let mut parse_state = ParseState::new(syntax);
    let mut scope_stack = ScopeStack::new();
    let mut current_scope = TokenScope::Plain;

    let raw_lines: Vec<&str> = source.split('\n').collect();
    let mut out = Vec::with_capacity(raw_lines.len());
    let mut line_buf = String::new();

    for raw_line in raw_lines {
        line_buf.clear();
        line_buf.push_str(raw_line);
        line_buf.push('\n');

        let Ok(ops) = parse_state.parse_line(&line_buf, ss) else {
            out.push(HighlightedLine {
                tokens: if raw_line.is_empty() {
                    Vec::new()
                } else {
                    vec![super::HighlightToken {
                        text: raw_line.to_owned(),
                        scope: TokenScope::Plain,
                    }]
                },
            });
            continue;
        };

        let mut tokens = Vec::new();
        let mut cursor = 0usize;
        let line_len = raw_line.len();

        for (offset, op) in ops {
            let clamped = offset.min(line_len);
            if clamped > cursor
                && raw_line.is_char_boundary(cursor)
                && raw_line.is_char_boundary(clamped)
            {
                push_or_merge(&mut tokens, &raw_line[cursor..clamped], current_scope);
                cursor = clamped;
            }
            let _ = scope_stack.apply(&op);
            current_scope = map_scope_stack(&scope_stack);
        }

        if cursor < line_len && raw_line.is_char_boundary(cursor) {
            push_or_merge(&mut tokens, &raw_line[cursor..], current_scope);
        }

        out.push(HighlightedLine { tokens });
    }

    Some(out)
}
