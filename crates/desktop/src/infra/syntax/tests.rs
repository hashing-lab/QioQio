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

    let bash_lines = hl.highlight("bash", "# build\necho \"hello\"");
    assert!(bash_lines[0].tokens.iter().any(|t| t.scope == TokenScope::Comment));

    let plain = hl.highlight("unknown_lang", "hello world");
    assert_eq!(plain[0].tokens[0].scope, TokenScope::Plain);
}

#[test]
fn json_distinguishes_keys_strings_escapes_numbers_booleans_null_and_punctuation() {
    let hl = SyntaxHighlighter::new();
    let json = r#"{"model": "claude\n4", "enabled": true, "error": null, "tokens": 128}"#;
    let lines = hl.highlight("json", json);
    assert_eq!(lines.len(), 1);
    let toks = &lines[0].tokens;

    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Property && t.text == "model"),
        "expected JSON key `model` as Property, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::String && t.text.contains("claude")),
        "expected JSON string value as String, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Escape && t.text == "\\n"),
        "expected JSON escape sequence as Escape, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Boolean && t.text == "true"),
        "expected JSON boolean as Boolean, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Null && t.text == "null"),
        "expected JSON null as Null, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Number && t.text == "128"),
        "expected JSON number as Number, got {toks:?}"
    );
    assert!(
        toks.iter()
            .any(|t| t.scope == TokenScope::Punctuation && t.text.contains('{')),
        "expected JSON structural delimiters as Punctuation, got {toks:?}"
    );
}

#[test]
fn highlights_jsonl_multi_line_without_parse_failure() {
    let hl = SyntaxHighlighter::new();
    let jsonl = "{\"seq\": 1, \"ok\": true}\n{\"seq\": 2, \"err\": null}";
    let lines = hl.highlight("jsonl", jsonl);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].tokens.iter().any(|t| t.scope == TokenScope::Property && t.text == "seq"));
    assert!(lines[0].tokens.iter().any(|t| t.scope == TokenScope::Boolean && t.text == "true"));
    assert!(lines[1].tokens.iter().any(|t| t.scope == TokenScope::Null && t.text == "null"));
}

#[test]
fn tier2_textmate_highlights_yaml_sql_go_html_and_diff() {
    let hl = SyntaxHighlighter::new();

    let yaml = hl.highlight("yaml", "# config\nmodel: claude-sonnet-4\nstream: true");
    assert!(yaml[0].tokens.iter().any(|t| t.scope == TokenScope::Comment));
    assert!(yaml[1].tokens.iter().any(|t| t.scope != TokenScope::Plain));

    let sql = hl.highlight("sql", "SELECT id, name FROM threads WHERE active = 1;");
    assert!(sql[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword));
    assert!(sql[0].tokens.iter().any(|t| t.scope == TokenScope::Number));

    let go = hl.highlight("go", "package main\nfunc main() { return }");
    assert!(go[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword));
    assert!(go[1].tokens.iter().any(|t| t.scope == TokenScope::Function));

    let html = hl.highlight("html", "<div class=\"card\">Hello</div>");
    assert!(html[0].tokens.iter().any(|t| t.scope == TokenScope::Tag));
    assert!(html[0].tokens.iter().any(|t| t.scope == TokenScope::Property));
    assert!(html[0].tokens.iter().any(|t| t.scope == TokenScope::String));

    let diff = hl.highlight("diff", "--- a/x.rs\n+++ b/x.rs\n-old\n+new");
    assert!(diff[2].tokens.iter().any(|t| t.scope == TokenScope::DiffRemoved));
    assert!(diff[3].tokens.iter().any(|t| t.scope == TokenScope::DiffAdded));
}

#[test]
fn tier3_lexical_highlights_toml_solidity_dockerfile_and_http() {
    let hl = SyntaxHighlighter::new();

    let toml = hl.highlight(
        "toml",
        "# profile\n[modules]\nenabled = [\"m01\", \"m10\"]\nstrict = true",
    );
    assert!(toml[0].tokens.iter().any(|t| t.scope == TokenScope::Comment));
    assert!(toml[1].tokens.iter().any(|t| t.scope == TokenScope::Tag));
    assert!(toml[2].tokens.iter().any(|t| t.scope == TokenScope::Property && t.text == "enabled"));
    assert!(toml[2].tokens.iter().any(|t| t.scope == TokenScope::String));
    assert!(toml[3].tokens.iter().any(|t| t.scope == TokenScope::Boolean && t.text == "true"));

    let sol = hl.highlight("solidity", "contract Vault { uint256 public balance; }");
    assert!(sol[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword && t.text == "contract"));
    assert!(sol[0].tokens.iter().any(|t| t.scope == TokenScope::Type && t.text == "uint256"));

    let http = hl.highlight("http", "POST /v1/messages HTTP/1.1\nContent-Type: application/json\n\n{\"ok\": true}");
    assert!(http[0].tokens.iter().any(|t| t.scope == TokenScope::Keyword && t.text == "POST"));
    assert!(http[1].tokens.iter().any(|t| t.scope == TokenScope::Property && t.text == "Content-Type"));
    assert!(http[3].tokens.iter().any(|t| t.scope == TokenScope::Boolean && t.text == "true"));
}

#[test]
fn highlight_byte_ranges_handles_cjk_and_dynamic_fences() {
    let hl = SyntaxHighlighter::new();
    let code = "let msg = \"你好\";\nlet n = 42;";
    let ranges = hl.highlight_byte_ranges("rust", code);
    assert!(
        ranges
            .iter()
            .any(|(r, s)| *s == TokenScope::String && &code[r.clone()] == "\"你好\"")
    );
    assert!(
        ranges
            .iter()
            .any(|(r, s)| *s == TokenScope::Number && &code[r.clone()] == "42")
    );
    for w in ranges.windows(2) {
        assert!(w[0].0.end <= w[1].0.start, "ranges must not overlap");
    }

    let fenced = wrap_in_markdown_fence("```rust\nlet x = 1;\n```");
    assert!(fenced.starts_with("````\n") && fenced.ends_with("\n````"));
}

#[test]
fn registry_normalizes_display_names_and_global_cache_reuses_arc() {
    assert_eq!(LanguageRegistry::display_name("json"), "JSON");
    assert_eq!(LanguageRegistry::display_name("yml"), "YAML");
    assert_eq!(LanguageRegistry::display_name("toml"), "TOML");
    assert_eq!(LanguageRegistry::display_name("rs"), "Rust");

    let g = global_highlighter();
    let a = g.highlight_shared("json", "{\"k\": 1}");
    let b = g.highlight_shared("json", "{\"k\": 1}");
    assert!(Arc::ptr_eq(&a, &b), "identical lookup should hit shared cache");
}
