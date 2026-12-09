//! Central Language Registry mapping aliases, file extensions, display badges, and engine tiers.
//!
//! Adding a new language in the future requires only registering its descriptor here (and, if
//! needed, a declarative `LexicalSpec` or Tree-sitter/TextMate grammar) — zero UI changes.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HighlightTier {
    /// High-precision Tree-sitter AST grammar.
    TreeSitter,
    /// `syntect` TextMate grammar (50+ languages out of the box).
    TextMate,
    /// Lightweight declarative `LexicalSpec` engine.
    Lexical,
    /// Unrecognized / explicit plain text (still attempts dynamic TextMate token lookup).
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LanguageId {
    // Tier 1: Tree-sitter AST
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Json,
    Jsonl,
    Bash,
    // Tier 3: Modern/domain formats with first-class declarative rules
    Toml,
    Jsonc,
    Solidity,
    Dockerfile,
    Http,
    Log,
    // Tier 2: TextMate (`syntect` default-syntaxes)
    Yaml,
    Sql,
    Go,
    C,
    Cpp,
    CSharp,
    Java,
    Html,
    Xml,
    Css,
    Diff,
    Markdown,
    Ruby,
    Php,
    Lua,
    Scala,
    Haskell,
    Makefile,
    Latex,
    Perl,
    R,
    Regex,
    // Fallback / unknown
    Plain,
}

#[derive(Clone, Copy, Debug)]
pub struct LanguageDescriptor {
    pub id: LanguageId,
    pub canonical: &'static str,
    pub display_name: &'static str,
    pub tier: HighlightTier,
    pub textmate_token: Option<&'static str>,
}

pub struct LanguageRegistry;

impl LanguageRegistry {
    #[must_use]
    pub const fn primary_names() -> &'static [&'static str] {
        &[
            "rust",
            "typescript",
            "tsx",
            "javascript",
            "python",
            "json",
            "jsonl",
            "jsonc",
            "bash",
            "toml",
            "yaml",
            "sql",
            "go",
            "c",
            "cpp",
            "csharp",
            "java",
            "html",
            "xml",
            "css",
            "diff",
            "markdown",
            "solidity",
            "dockerfile",
            "http",
            "log",
            "ruby",
            "php",
            "lua",
            "scala",
            "haskell",
            "makefile",
            "latex",
            "perl",
            "r",
            "regex",
        ]
    }

    #[must_use]
    pub fn resolve(lang: &str) -> LanguageId {
        let raw = lang.trim();
        let lower = raw.to_ascii_lowercase();
        let normalized = lower.strip_prefix('.').unwrap_or(&lower);
        match normalized {
            "rs" | "rust" => LanguageId::Rust,
            "ts" | "typescript" | "mts" | "cts" => LanguageId::TypeScript,
            "tsx" | "jsx" => LanguageId::Tsx,
            "js" | "javascript" | "mjs" | "cjs" => LanguageId::JavaScript,
            "py" | "python" | "pyi" => LanguageId::Python,
            "json" | "arb" => LanguageId::Json,
            "jsonl" | "ndjson" => LanguageId::Jsonl,
            "jsonc" | "json5" => LanguageId::Jsonc,
            "sh" | "bash" | "zsh" | "shell" | "fish" | "console" => LanguageId::Bash,
            "toml" | "cargo.lock" => LanguageId::Toml,
            "sol" | "solidity" => LanguageId::Solidity,
            "dockerfile" | "docker" | "containerfile" => LanguageId::Dockerfile,
            "http" | "rest" => LanguageId::Http,
            "log" | "logs" => LanguageId::Log,
            "yaml" | "yml" => LanguageId::Yaml,
            "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" => LanguageId::Sql,
            "go" | "golang" => LanguageId::Go,
            "c" | "h" => LanguageId::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hxx" | "hh" => LanguageId::Cpp,
            "cs" | "csharp" | "c#" => LanguageId::CSharp,
            "java" => LanguageId::Java,
            "html" | "htm" => LanguageId::Html,
            "xml" | "svg" | "plist" | "xhtml" => LanguageId::Xml,
            "css" | "scss" | "sass" | "less" => LanguageId::Css,
            "diff" | "patch" => LanguageId::Diff,
            "md" | "markdown" | "mdx" => LanguageId::Markdown,
            "rb" | "ruby" => LanguageId::Ruby,
            "php" => LanguageId::Php,
            "lua" => LanguageId::Lua,
            "scala" | "sc" => LanguageId::Scala,
            "hs" | "haskell" => LanguageId::Haskell,
            "make" | "makefile" | "mk" => LanguageId::Makefile,
            "tex" | "latex" => LanguageId::Latex,
            "pl" | "perl" => LanguageId::Perl,
            "r" => LanguageId::R,
            "regex" | "regexp" => LanguageId::Regex,
            _ => LanguageId::Plain,
        }
    }

    #[must_use]
    pub const fn descriptor(id: LanguageId) -> LanguageDescriptor {
        match id {
            LanguageId::Rust => LanguageDescriptor {
                id,
                canonical: "rust",
                display_name: "Rust",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("rs"),
            },
            LanguageId::TypeScript => LanguageDescriptor {
                id,
                canonical: "typescript",
                display_name: "TypeScript",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("js"),
            },
            LanguageId::Tsx => LanguageDescriptor {
                id,
                canonical: "tsx",
                display_name: "TSX",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("js"),
            },
            LanguageId::JavaScript => LanguageDescriptor {
                id,
                canonical: "javascript",
                display_name: "JavaScript",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("js"),
            },
            LanguageId::Python => LanguageDescriptor {
                id,
                canonical: "python",
                display_name: "Python",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("py"),
            },
            LanguageId::Json => LanguageDescriptor {
                id,
                canonical: "json",
                display_name: "JSON",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("json"),
            },
            LanguageId::Jsonl => LanguageDescriptor {
                id,
                canonical: "jsonl",
                display_name: "JSONL",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("json"),
            },
            LanguageId::Bash => LanguageDescriptor {
                id,
                canonical: "bash",
                display_name: "Shell",
                tier: HighlightTier::TreeSitter,
                textmate_token: Some("sh"),
            },
            LanguageId::Toml => LanguageDescriptor {
                id,
                canonical: "toml",
                display_name: "TOML",
                tier: HighlightTier::Lexical,
                textmate_token: None,
            },
            LanguageId::Jsonc => LanguageDescriptor {
                id,
                canonical: "jsonc",
                display_name: "JSONC",
                tier: HighlightTier::Lexical,
                textmate_token: Some("json"),
            },
            LanguageId::Solidity => LanguageDescriptor {
                id,
                canonical: "solidity",
                display_name: "Solidity",
                tier: HighlightTier::Lexical,
                textmate_token: None,
            },
            LanguageId::Dockerfile => LanguageDescriptor {
                id,
                canonical: "dockerfile",
                display_name: "Dockerfile",
                tier: HighlightTier::Lexical,
                textmate_token: None,
            },
            LanguageId::Http => LanguageDescriptor {
                id,
                canonical: "http",
                display_name: "HTTP",
                tier: HighlightTier::Lexical,
                textmate_token: None,
            },
            LanguageId::Log => LanguageDescriptor {
                id,
                canonical: "log",
                display_name: "Log",
                tier: HighlightTier::Lexical,
                textmate_token: None,
            },
            LanguageId::Yaml => LanguageDescriptor {
                id,
                canonical: "yaml",
                display_name: "YAML",
                tier: HighlightTier::TextMate,
                textmate_token: Some("yaml"),
            },
            LanguageId::Sql => LanguageDescriptor {
                id,
                canonical: "sql",
                display_name: "SQL",
                tier: HighlightTier::TextMate,
                textmate_token: Some("sql"),
            },
            LanguageId::Go => LanguageDescriptor {
                id,
                canonical: "go",
                display_name: "Go",
                tier: HighlightTier::TextMate,
                textmate_token: Some("go"),
            },
            LanguageId::C => LanguageDescriptor {
                id,
                canonical: "c",
                display_name: "C",
                tier: HighlightTier::TextMate,
                textmate_token: Some("c"),
            },
            LanguageId::Cpp => LanguageDescriptor {
                id,
                canonical: "cpp",
                display_name: "C++",
                tier: HighlightTier::TextMate,
                textmate_token: Some("cpp"),
            },
            LanguageId::CSharp => LanguageDescriptor {
                id,
                canonical: "csharp",
                display_name: "C#",
                tier: HighlightTier::TextMate,
                textmate_token: Some("cs"),
            },
            LanguageId::Java => LanguageDescriptor {
                id,
                canonical: "java",
                display_name: "Java",
                tier: HighlightTier::TextMate,
                textmate_token: Some("java"),
            },
            LanguageId::Html => LanguageDescriptor {
                id,
                canonical: "html",
                display_name: "HTML",
                tier: HighlightTier::TextMate,
                textmate_token: Some("html"),
            },
            LanguageId::Xml => LanguageDescriptor {
                id,
                canonical: "xml",
                display_name: "XML",
                tier: HighlightTier::TextMate,
                textmate_token: Some("xml"),
            },
            LanguageId::Css => LanguageDescriptor {
                id,
                canonical: "css",
                display_name: "CSS",
                tier: HighlightTier::TextMate,
                textmate_token: Some("css"),
            },
            LanguageId::Diff => LanguageDescriptor {
                id,
                canonical: "diff",
                display_name: "Diff",
                tier: HighlightTier::TextMate,
                textmate_token: Some("diff"),
            },
            LanguageId::Markdown => LanguageDescriptor {
                id,
                canonical: "markdown",
                display_name: "Markdown",
                tier: HighlightTier::TextMate,
                textmate_token: Some("md"),
            },
            LanguageId::Ruby => LanguageDescriptor {
                id,
                canonical: "ruby",
                display_name: "Ruby",
                tier: HighlightTier::TextMate,
                textmate_token: Some("rb"),
            },
            LanguageId::Php => LanguageDescriptor {
                id,
                canonical: "php",
                display_name: "PHP",
                tier: HighlightTier::TextMate,
                textmate_token: Some("php"),
            },
            LanguageId::Lua => LanguageDescriptor {
                id,
                canonical: "lua",
                display_name: "Lua",
                tier: HighlightTier::TextMate,
                textmate_token: Some("lua"),
            },
            LanguageId::Scala => LanguageDescriptor {
                id,
                canonical: "scala",
                display_name: "Scala",
                tier: HighlightTier::TextMate,
                textmate_token: Some("scala"),
            },
            LanguageId::Haskell => LanguageDescriptor {
                id,
                canonical: "haskell",
                display_name: "Haskell",
                tier: HighlightTier::TextMate,
                textmate_token: Some("hs"),
            },
            LanguageId::Makefile => LanguageDescriptor {
                id,
                canonical: "makefile",
                display_name: "Makefile",
                tier: HighlightTier::TextMate,
                textmate_token: Some("Makefile"),
            },
            LanguageId::Latex => LanguageDescriptor {
                id,
                canonical: "latex",
                display_name: "LaTeX",
                tier: HighlightTier::TextMate,
                textmate_token: Some("tex"),
            },
            LanguageId::Perl => LanguageDescriptor {
                id,
                canonical: "perl",
                display_name: "Perl",
                tier: HighlightTier::TextMate,
                textmate_token: Some("pl"),
            },
            LanguageId::R => LanguageDescriptor {
                id,
                canonical: "r",
                display_name: "R",
                tier: HighlightTier::TextMate,
                textmate_token: Some("r"),
            },
            LanguageId::Regex => LanguageDescriptor {
                id,
                canonical: "regex",
                display_name: "Regex",
                tier: HighlightTier::TextMate,
                textmate_token: Some("RegExp"),
            },
            LanguageId::Plain => LanguageDescriptor {
                id,
                canonical: "text",
                display_name: "Text",
                tier: HighlightTier::Plain,
                textmate_token: None,
            },
        }
    }

    #[must_use]
    pub fn display_name(lang: &str) -> &'static str {
        let id = Self::resolve(lang);
        Self::descriptor(id).display_name
    }
}
