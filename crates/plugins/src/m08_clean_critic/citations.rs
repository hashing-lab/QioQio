use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use regex::Regex;

use super::types::{BrokenCitation, CitationRef, CitationVerificationReport};

pub struct CitationVerifier;

impl CitationVerifier {
    pub fn extract_citations(text: &str) -> Vec<CitationRef> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();

        let re_colon = Regex::new(
            r"`?(?P<path>(?:(?:\.\.?/)+|/)?[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+|[A-Za-z0-9_.-]+\.[A-Za-z0-9_]+):(?P<line>\d+)(?:-(?P<end>\d+))?`?(?:\s*(?:\(`?(?P<sym1>[A-Za-z_][A-Za-z0-9_:]*)`?\)|::(?P<sym2>[A-Za-z_][A-Za-z0-9_:]*)|`(?P<sym3>[A-Za-z_][A-Za-z0-9_:]*)`))?",
        )
        .expect("valid citation regex");

        for cap in re_colon.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            if path_s.starts_with("http") || path_s.contains("://") {
                continue;
            }
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let symbol = cap
                .name("sym1")
                .or_else(|| cap.name("sym2"))
                .or_else(|| cap.name("sym3"))
                .map(|m| m.as_str().to_owned());
            let key = (path_s.to_owned(), line, end_line, symbol.clone());
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol,
                });
            }
        }

        let re_gh = Regex::new(
            r"(?P<path>(?:\.\.?/)?[A-Za-z0-9_./-]+\.[A-Za-z0-9_]+)#L(?P<line>\d+)(?:-L(?P<end>\d+))?",
        )
        .expect("valid github citation regex");

        for cap in re_gh.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let key = (path_s.to_owned(), line, end_line, None);
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol: None,
                });
            }
        }

        found
    }

    /// Extracts deduplicated external `http://` and `https://` URLs from Markdown links
    /// (`[label](https://...)`) and bare URLs in order of first appearance.
    pub fn extract_external_urls(text: &str) -> Vec<String> {
        let mut urls = Vec::new();
        let mut seen = BTreeSet::new();

        let re_url = Regex::new(r#"https?://[^\s<>"'`\]\)]+"#).expect("valid url regex");
        // First capture Markdown inline links `[...](https?://...)` preserving balanced parens
        // inside URLs (e.g., `https://en.wikipedia.org/wiki/Rust_(programming_language)`).
        let re_md = Regex::new(r#"\[[^\]]*\]\((?P<url>https?://(?:[^\s()]+|\([^\s()]*\))+)\)"#)
            .expect("valid markdown url regex");

        let mut push_clean = |raw: &str| {
            let cleaned = trim_trailing_url_punctuation(raw);
            if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
                urls.push(cleaned);
            }
        };

        // Scan line-by-line preserving appearance order by merging Markdown link spans and bare URLs.
        let mut spans: Vec<(usize, String)> = Vec::new();
        let mut covered_ranges: Vec<(usize, usize)> = Vec::new();
        for cap in re_md.captures_iter(text) {
            if let Some(m) = cap.name("url") {
                covered_ranges.push((m.start(), m.end()));
                spans.push((m.start(), m.as_str().to_owned()));
            }
        }
        for m in re_url.find_iter(text) {
            let start = m.start();
            let end = m.end();
            let overlaps = covered_ranges
                .iter()
                .any(|&(cs, ce)| start < ce && end > cs);
            if !overlaps {
                spans.push((start, m.as_str().to_owned()));
            }
        }
        spans.sort_by_key(|(pos, _)| *pos);
        for (_, raw) in spans {
            push_clean(&raw);
        }
        urls
    }

    pub fn verify_in_workspace(
        work_dir: &Path,
        citations: &[CitationRef],
        strict_line_symbol_match: bool,
    ) -> CitationVerificationReport {
        let canon_root = std::fs::canonicalize(work_dir);
        let mut broken = Vec::new();
        let mut valid = 0usize;

        for cit in citations {
            let Ok(root) = &canon_root else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("cannot canonicalize work_dir '{}'", work_dir.display()),
                });
                continue;
            };

            let candidate = if cit.path.is_absolute() {
                cit.path.clone()
            } else {
                work_dir.join(&cit.path)
            };

            let Ok(canon_cand) = std::fs::canonicalize(&candidate) else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("file not found on disk: '{}'", cit.path.display()),
                });
                continue;
            };

            if !canon_cand.starts_with(root) {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!(
                        "citation path '{}' escapes workspace root",
                        cit.path.display()
                    ),
                });
                continue;
            }

            if !canon_cand.is_file() {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("citation path '{}' is not a file", cit.path.display()),
                });
                continue;
            }

            let Ok(bytes) = std::fs::read(&canon_cand) else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("unable to read '{}'", cit.path.display()),
                });
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();

            if let Some(l) = cit.line {
                if l == 0 || l > lines.len() {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line {l} out of range for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
                if let Some(end) = cit.end_line
                    && (end < l || end > lines.len())
                {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line range {l}-{end} invalid for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
            }

            if let Some(sym) = &cit.symbol {
                let sym_found = if let Some(l) = cit.line {
                    let start_idx = l.saturating_sub(3);
                    let end_one_based = cit
                        .end_line
                        .unwrap_or(l)
                        .saturating_add(2)
                        .min(lines.len());
                    let window_hit = lines
                        [start_idx.saturating_sub(1).min(lines.len())..end_one_based]
                        .iter()
                        .any(|line| line.contains(sym));
                    if window_hit {
                        true
                    } else if !strict_line_symbol_match {
                        text.contains(sym)
                    } else {
                        false
                    }
                } else {
                    text.contains(sym)
                };

                if !sym_found {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!("symbol '{sym}' not found in '{}'", cit.path.display()),
                    });
                    continue;
                }
            }

            valid += 1;
        }

        CitationVerificationReport {
            total_citations: citations.len(),
            valid_citations: valid,
            all_valid: broken.is_empty(),
            broken_citations: broken,
        }
    }
}

fn trim_trailing_url_punctuation(raw: &str) -> String {
    let mut s = raw.trim().to_owned();
    while let Some(last) = s.chars().last() {
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '`' | ']' | '}' => true,
            ')' => {
                let opens = s.chars().filter(|&c| c == '(').count();
                let closes = s.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            _ => false,
        };
        if should_strip {
            s.pop();
        } else {
            break;
        }
    }
    s
}
