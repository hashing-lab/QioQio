//! Unified 3-tier multi-language syntax highlighting engine for `qioqio-desktop`.
//!
//! Architecture:
//! - **Tier 1 (`treesitter.rs`)**: High-precision AST highlighting for Rust, TypeScript/JS/TSX,
//!   Python, JSON/JSONL (with accurate object-key vs string-value and escape-sequence scopes),
//!   and Bash.
//! - **Tier 2 (`textmate.rs`)**: Broad 50+ language coverage via workspace `syntect` TextMate
//!   grammars (YAML, SQL, Go, C/C++, Java, C#, HTML, XML, CSS, Diff, Markdown, Ruby, PHP, Lua,
//!   Scala, Haskell, Makefile, LaTeX, etc.), mapped directly onto our 17 semantic `TokenScope`s
//!   so all 14 `CodeThemePalette` themes render identically across every language.
//! - **Tier 3 (`lexical.rs`)**: Declarative `LexicalSpec` fast-path for modern/domain formats
//!   not in `syntect`'s default pack (TOML, JSONC/JSON5, Solidity, Dockerfile, HTTP, Log) and
//!   O(n) large-input fallback (>256KB).

mod lexical;
mod registry;
mod textmate;
mod treesitter;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

pub use registry::{HighlightTier, LanguageDescriptor, LanguageId, LanguageRegistry};

/// Maximum byte size sent through full AST / TextMate parsers before gracefully switching
/// to the O(n) declarative lexical engine so UI scrolling never stalls on huge payloads.
const LARGE_SOURCE_FAST_PATH_BYTES: usize = 256 * 1024;
const CACHE_CAPACITY: usize = 256;
const MAX_CACHEABLE_SOURCE_BYTES: usize = 128 * 1024;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenScope {
    Plain,
    Keyword,
    Type,
    Function,
    String,
    Escape,
    Number,
    Boolean,
    Null,
    Comment,
    Operator,
    Punctuation,
    Property,
    Macro,
    Tag,
    DiffAdded,
    DiffRemoved,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    lang: LanguageId,
    source_len: usize,
    source_hash: u64,
}

#[derive(Default)]
struct BoundedHighlightCache {
    map: HashMap<CacheKey, Arc<Vec<HighlightedLine>>>,
    order: VecDeque<CacheKey>,
}

impl BoundedHighlightCache {
    fn get(&self, key: &CacheKey) -> Option<Arc<Vec<HighlightedLine>>> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: CacheKey, lines: Arc<Vec<HighlightedLine>>) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.map.entry(key) {
            entry.insert(lines);
            return;
        }
        while self.order.len() >= CACHE_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.map.remove(&evicted);
            }
        }
        self.order.push_back(key);
        self.map.insert(key, lines);
    }
}

/// Shared multi-language syntax highlighter with bounded LRU-like caching.
#[derive(Clone, Default)]
pub struct SyntaxHighlighter {
    cache: Arc<Mutex<BoundedHighlightCache>>,
}

/// Returns the process-wide shared `SyntaxHighlighter` instance so all UI surfaces
/// (`code_view`, `messages_timeline`, `call_trace_view`, `diff_panel`, `file_tree_panel`)
/// share one hot cache instead of reconstructing parsers per render frame.
#[must_use]
pub fn global_highlighter() -> &'static SyntaxHighlighter {
    static GLOBAL: OnceLock<SyntaxHighlighter> = OnceLock::new();
    GLOBAL.get_or_init(SyntaxHighlighter::new)
}

/// Pre-warms Tier-2 TextMate syntax definitions on a background thread during startup
/// so the first YAML/SQL/Go/HTML snippet highlights with zero cold-start latency.
pub fn warmup_syntax_engine() {
    textmate::warmup();
}

impl SyntaxHighlighter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn supported_languages() -> &'static [&'static str] {
        LanguageRegistry::primary_names()
    }

    #[must_use]
    pub fn display_name(language: &str) -> &'static str {
        LanguageRegistry::display_name(language)
    }

    #[must_use]
    pub fn highlight(&self, language: &str, source: &str) -> Vec<HighlightedLine> {
        (*self.highlight_shared(language, source)).clone()
    }

    #[must_use]
    pub fn highlight_shared(&self, language: &str, source: &str) -> Arc<Vec<HighlightedLine>> {
        let lang_id = LanguageRegistry::resolve(language);
        let cacheable = source.len() <= MAX_CACHEABLE_SOURCE_BYTES;
        let key = CacheKey {
            lang: lang_id,
            source_len: source.len(),
            source_hash: hash_str(source),
        };

        if cacheable
            && let Ok(guard) = self.cache.lock()
            && let Some(cached) = guard.get(&key)
        {
            return cached;
        }

        let lines = Arc::new(self.highlight_uncached(lang_id, language, source));
        if cacheable && let Ok(mut guard) = self.cache.lock() {
            guard.insert(key, Arc::clone(&lines));
        }
        lines
    }

    fn highlight_uncached(
        &self,
        lang_id: LanguageId,
        raw_language: &str,
        source: &str,
    ) -> Vec<HighlightedLine> {
        if source.is_empty() {
            return vec![HighlightedLine { tokens: Vec::new() }];
        }

        let descriptor = LanguageRegistry::descriptor(lang_id);
        if source.len() > LARGE_SOURCE_FAST_PATH_BYTES {
            return lexical::highlight_lexical(lang_id, source);
        }

        match descriptor.tier {
            HighlightTier::TreeSitter => treesitter::highlight_treesitter(lang_id, source)
                .unwrap_or_else(|| lexical::highlight_lexical(lang_id, source)),
            HighlightTier::TextMate => {
                let token = descriptor
                    .textmate_token
                    .unwrap_or(raw_language.trim());
                textmate::highlight_textmate(token, source)
                    .unwrap_or_else(|| lexical::highlight_lexical(lang_id, source))
            }
            HighlightTier::Lexical => lexical::highlight_lexical(lang_id, source),
            HighlightTier::Plain => {
                // Unknown language token: still attempt TextMate lookup by raw extension/name
                // so future/niche extensions bundled in `syntect` work automatically.
                let trimmed = raw_language.trim();
                if !trimmed.is_empty()
                    && !trimmed.eq_ignore_ascii_case("text")
                    && !trimmed.eq_ignore_ascii_case("txt")
                    && !trimmed.eq_ignore_ascii_case("plain")
                    && let Some(lines) = textmate::highlight_textmate(trimmed, source)
                {
                    return lines;
                }
                plain_lines(source)
            }
        }
    }

    /// Highlights `source` into sorted non-overlapping byte ranges `(start..end, scope)`
    /// relative to `source`, suitable for `gpui_kit::base::text::TextView::code_block_highlighter`.
    #[must_use]
    pub fn highlight_byte_ranges(
        &self,
        language: &str,
        source: &str,
    ) -> Vec<(Range<usize>, TokenScope)> {
        if source.is_empty() {
            return Vec::new();
        }
        let lines = self.highlight_shared(language, source);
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
}

pub(crate) fn plain_lines(source: &str) -> Vec<HighlightedLine> {
    source
        .split('\n')
        .map(|line| HighlightedLine {
            tokens: if line.is_empty() {
                Vec::new()
            } else {
                vec![HighlightToken {
                    text: line.to_owned(),
                    scope: TokenScope::Plain,
                }]
            },
        })
        .collect()
}

pub(crate) fn push_or_merge(tokens: &mut Vec<HighlightToken>, text: &str, scope: TokenScope) {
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
        text: text.to_owned(),
        scope,
    });
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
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
