//! Domain-agnostic structural surface path parser and bilingual FTS5 tokenizer.
//!
//! - [`parse_structural_path`] mirrors the 5 universal clustering rules proven in `frontier_ui.html`
//!   (URI, `::` namespace, `/` path, `@` scoped, leading token).
//! - [`normalize_for_fts`] indexes ASCII/engineering identifiers (preserving `_:/.-@` symbols)
//!   alongside CJK unigrams & bigrams so Contentless SQLite FTS5 supports both exact symbol lookup
//!   and Chinese substring matching without external segmenters.

/// Parsed structural clustering root and optional immediate subgroup for any `surface` string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructuralSurface {
    pub root: String,
    pub sub: Option<String>,
}

/// Domain-agnostic universal structural parser for grouping surfaces into hierarchical trees.
pub fn parse_structural_path(surface: &str) -> StructuralSurface {
    let s = surface.trim();
    if s.is_empty() {
        return StructuralSurface {
            root: String::new(),
            sub: None,
        };
    }

    // 1. URI scheme://authority/path...
    if let Some(scheme_pos) = s.find("://")
        && scheme_pos > 0
        && s[..scheme_pos]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    {
        let after = &s[scheme_pos + 3..];
        let auth_end = after
            .find(['/', '?', '#', ' '])
            .unwrap_or(after.len());
        let root = s[..scheme_pos + 3 + auth_end].to_owned();
        let rest = after[auth_end..].split(['?', '#']).next().unwrap_or("");
        let segs: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        let sub = (segs.len() >= 2).then(|| format!("/{}", segs[0]));
        return StructuralSurface { root, sub };
    }

    // 2. Namespace delimiter "::" (e.g. win::ntoskrnl::AlpcpCreateView, chromium::v8::maglev)
    if s.contains("::") {
        let parts: Vec<&str> = s.split("::").filter(|p| !p.is_empty()).collect();
        if parts.len() >= 3 {
            return StructuralSurface {
                root: parts[0].to_owned(),
                sub: Some(parts[1].to_owned()),
            };
        }
        if parts.len() == 2 {
            return StructuralSurface {
                root: parts[0].to_owned(),
                sub: None,
            };
        }
    }

    // 3. Path-like "/" without URI scheme
    if s.contains('/') {
        let leading_slash = s.starts_with('/');
        let segs: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
        if segs.len() >= 2 {
            let root = if leading_slash {
                format!("/{}", segs[0])
            } else {
                segs[0].to_owned()
            };
            let sub = (segs.len() >= 3).then(|| segs[1].to_owned());
            return StructuralSurface { root, sub };
        }
    }

    // 4. Scoped "@" delimiter
    if let Some(idx) = s.find('@')
        && idx > 0
        && idx < s.len() - 1
    {
        return StructuralSurface {
            root: format!("{}@", &s[..idx]),
            sub: None,
        };
    }

    // 5. Generic leading token before ":", whitespace, or "."
    if let Some(idx) = s.find([':', '.', ' ', '\t'])
        && idx >= 2
    {
        return StructuralSurface {
            root: s[..idx].to_owned(),
            sub: None,
        };
    }

    StructuralSurface {
        root: s.to_owned(),
        sub: None,
    }
}

/// Extracts only the primary structural root used in `facts.surface_root`.
pub fn extract_surface_root(surface: &str) -> String {
    parse_structural_path(surface).root
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
    )
}

fn is_symbol_token_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | ':' | '/' | '.' | '-' | '@')
}

fn flush_cjk_for_index(cjk: &mut Vec<char>, tokens: &mut Vec<String>) {
    if cjk.is_empty() {
        return;
    }
    for &ch in cjk.iter() {
        tokens.push(ch.to_string());
    }
    for pair in cjk.windows(2) {
        let mut bi = String::with_capacity(6);
        bi.push(pair[0]);
        bi.push(pair[1]);
        tokens.push(bi);
    }
    cjk.clear();
}

/// Splits composite engineering symbols (e.g. `win::ntoskrnl::AlpcpCreateView` or `Vault.sol`)
/// so BOTH the exact composite token AND its inner word segments are searchable.
fn flush_word_for_index(word: &mut String, tokens: &mut Vec<String>) {
    if word.is_empty() {
        return;
    }
    let full = std::mem::take(word);
    let trimmed = full.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
    if trimmed.is_empty() {
        return;
    }
    tokens.push(trimmed.to_owned());

    // Emit sub-segments when the token contains path/namespace/dot/hyphen separators so
    // querying `maglev` matches `chromium::v8::maglev` and `0.8.24` matches cleanly too.
    if trimmed.contains([':', '/', '.', '-', '@']) {
        for part in trimmed.split([':', '/', '.', '-', '@']) {
            if !part.is_empty() && part != trimmed {
                tokens.push(part.to_owned());
            }
        }
    }
    // Also emit underscore-separated parts for snake_case identifiers.
    if trimmed.contains('_') {
        for part in trimmed.split('_') {
            if part.len() >= 2 && part != trimmed {
                tokens.push(part.to_owned());
            }
        }
    }
}

/// Normalizes text for Contentless FTS5 indexing (preserving engineering symbols + CJK bigrams).
pub fn normalize_for_fts(text: &str) -> String {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            flush_word_for_index(&mut word, &mut tokens);
            cjk.push(ch);
        } else if is_symbol_token_char(ch) {
            flush_cjk_for_index(&mut cjk, &mut tokens);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            flush_word_for_index(&mut word, &mut tokens);
            flush_cjk_for_index(&mut cjk, &mut tokens);
        }
    }
    flush_word_for_index(&mut word, &mut tokens);
    flush_cjk_for_index(&mut cjk, &mut tokens);
    tokens.join(" ")
}

fn flush_cjk_for_query(cjk: &mut Vec<char>, terms: &mut Vec<String>) {
    if cjk.is_empty() {
        return;
    }
    if cjk.len() == 1 {
        terms.push(format!("\"{}\"", cjk[0]));
    } else {
        for pair in cjk.windows(2) {
            terms.push(format!("\"{}{}\"", pair[0], pair[1]));
        }
    }
    cjk.clear();
}

fn flush_word_for_query(word: &mut String, terms: &mut Vec<String>) {
    if word.is_empty() {
        return;
    }
    let full = std::mem::take(word);
    let trimmed = full.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
    if trimmed.is_empty() {
        return;
    }
    // Neutralize quotes inside FTS5 literal strings and use prefix match for partial symbols.
    let safe = trimmed.replace('"', "");
    if !safe.is_empty() {
        terms.push(format!("\"{safe}\"*"));
    }
}

fn is_query_stopword(bare: &str) -> bool {
    matches!(
        bare,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "of"
            | "to"
            | "in"
            | "on"
            | "for"
            | "with"
            | "from"
            | "by"
            | "at"
            | "as"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "been"
            | "has"
            | "have"
            | "had"
            | "do"
            | "does"
            | "did"
            | "not"
            | "but"
            | "if"
            | "that"
            | "this"
            | "these"
            | "those"
            | "it"
            | "its"
            | "into"
            | "over"
            | "under"
            | "via"
            | "using"
            | "use"
            | "when"
            | "where"
            | "what"
            | "how"
            | "why"
    )
}

fn extract_fts5_terms(raw: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    for ch in raw.chars() {
        if is_cjk_ideograph(ch) {
            flush_word_for_query(&mut word, &mut terms);
            cjk.push(ch);
        } else if is_symbol_token_char(ch) {
            flush_cjk_for_query(&mut cjk, &mut terms);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            flush_word_for_query(&mut word, &mut terms);
            flush_cjk_for_query(&mut cjk, &mut terms);
        }
    }
    flush_word_for_query(&mut word, &mut terms);
    flush_cjk_for_query(&mut cjk, &mut terms);

    let mut deduped = Vec::with_capacity(terms.len());
    for term in terms {
        if !deduped.contains(&term) {
            deduped.push(term);
        }
    }
    deduped
}

fn filter_query_terms_for_relaxed_bm25(terms: Vec<String>) -> Vec<String> {
    let non_stop: Vec<String> = terms
        .iter()
        .filter(|t| {
            let bare = t.trim_end_matches('*').trim_matches('"');
            !is_query_stopword(bare)
        })
        .cloned()
        .collect();
    if non_stop.is_empty() {
        terms
    } else {
        non_stop
    }
}

/// Extracts deduplicated bare lowercase search terms (dropping common English function stopwords
/// when substantive terms remain) for term-coverage scoring alongside relaxed FTS5 BM25.
pub fn extract_query_plain_terms(raw: &str) -> Vec<String> {
    filter_query_terms_for_relaxed_bm25(extract_fts5_terms(raw))
        .into_iter()
        .map(|t| t.trim_end_matches('*').trim_matches('"').to_owned())
        .filter(|t| !t.is_empty())
        .collect()
}

/// Sanitizes an arbitrary query into a strict quoted FTS5 `MATCH` expression (implicit `AND`),
/// neutralizing FTS5 boolean operators and syntax characters while supporting CJK bigrams and
/// prefix matching.
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let terms = extract_fts5_terms(raw);
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Sanitizes an arbitrary query into a relaxed `OR` FTS5 `MATCH` expression for weighted BM25
/// ranking, filtering common English function stopwords when substantive terms exist.
pub fn sanitize_fts5_or_query(raw: &str) -> Option<String> {
    let terms = filter_query_terms_for_relaxed_bm25(extract_fts5_terms(raw));
    (!terms.is_empty()).then(|| terms.join(" OR "))
}
