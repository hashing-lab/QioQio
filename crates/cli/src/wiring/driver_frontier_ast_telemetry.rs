//! Zero-domain-keyword syntax-level script diversity telemetry for `DeepReplan`.
//!
//! Scans recent worker scripts in workspace/artifacts directories and summarizes standard
//! programming-language operator categories, pairwise Jaccard overlap, unused standard operator
//! complement, and estimated expression composition depth. Contains ZERO domain/security
//! wordlists — strictly standard programming-language syntax tokens.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_SCRIPTS_TO_SCAN: usize = 24;
const MAX_SCRIPT_BYTES: usize = 32 * 1024;

/// Standard programming-language syntax operator/structure categories (100% domain-agnostic).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SyntaxOpCategory {
    ArithAddSub,
    ArithMulDivMod,
    BitwiseXor,
    BitwiseAndOrNot,
    BitShiftOrRotate,
    IndexingOrSlicing,
    NestedLoops,
    StatefulRecurrence,
}

impl SyntaxOpCategory {
    pub(crate) const ALL: [Self; 8] = [
        Self::ArithAddSub,
        Self::ArithMulDivMod,
        Self::BitwiseXor,
        Self::BitwiseAndOrNot,
        Self::BitShiftOrRotate,
        Self::IndexingOrSlicing,
        Self::NestedLoops,
        Self::StatefulRecurrence,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ArithAddSub => "arith_add_sub(+,-)",
            Self::ArithMulDivMod => "arith_mul_div_mod(*,/,%)",
            Self::BitwiseXor => "bitwise_xor(^)",
            Self::BitwiseAndOrNot => "bitwise_and_or_not(&,|,~)",
            Self::BitShiftOrRotate => "bit_shift_rotate(<<,>>)",
            Self::IndexingOrSlicing => "indexing_slicing([...])",
            Self::NestedLoops => "nested_loops",
            Self::StatefulRecurrence => "stateful_recurrence",
        }
    }
}

/// Aggregated structural diversity report across recent worker scripts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScriptDiversityReport {
    pub scripts_analyzed: usize,
    pub category_counts: BTreeMap<SyntaxOpCategory, usize>,
    pub unused_categories: Vec<SyntaxOpCategory>,
    pub mean_pairwise_jaccard: f64,
    pub max_expr_op_chain: usize,
}

impl ScriptDiversityReport {
    /// Renders a compact, objective telemetry section for `DeepReplan`.
    pub(crate) fn format_block(&self) -> String {
        if self.scripts_analyzed == 0 {
            return String::new();
        }
        let used: Vec<String> = self
            .category_counts
            .iter()
            .filter(|&(_, &cnt)| cnt > 0)
            .map(|(cat, cnt)| format!("{}={cnt}/{}", cat.as_str(), self.scripts_analyzed))
            .collect();
        let unused: Vec<&str> = self.unused_categories.iter().map(|c| c.as_str()).collect();
        let overlap_flag = if self.scripts_analyzed >= 3 && self.mean_pairwise_jaccard >= 0.75 {
            " [HIGH_HOMOGENEITY: recent scripts heavily repeat the same syntax operator subset]"
        } else {
            ""
        };
        format!(
            "execution_diversity_telemetry (syntax-level across {} recent worker scripts):\n\
             - mean_operator_jaccard={:.2}, max_expr_composition_depth={}{}\n\
             - observed_syntax_ops: {}\n\
             - unobserved_language_op_complement: {}",
            self.scripts_analyzed,
            self.mean_pairwise_jaccard,
            self.max_expr_op_chain,
            overlap_flag,
            if used.is_empty() {
                "none".to_owned()
            } else {
                used.join(", ")
            },
            if unused.is_empty() {
                "none".to_owned()
            } else {
                unused.join(", ")
            },
        )
    }
}

/// Strips string literals and `#` / `//` line comments so syntax operator counting reflects code
/// structure rather than literal text or prose comments.
fn strip_comments_and_strings(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let mut in_single = false;
        let mut in_double = false;
        let mut escape = false;
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if in_single {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '\'' {
                    in_single = false;
                    out.push(' ');
                }
                i += 1;
                continue;
            }
            if in_double {
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    in_double = false;
                    out.push(' ');
                }
                i += 1;
                continue;
            }
            if ch == '#' {
                break;
            }
            if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                break;
            }
            if ch == '\'' {
                in_single = true;
                i += 1;
                continue;
            }
            if ch == '"' {
                in_double = true;
                i += 1;
                continue;
            }
            out.push(ch);
            i += 1;
        }
        out.push('\n');
    }
    out
}

/// Extracts syntax operator categories and estimated max expression operator chain depth from a
/// single script's source text.
pub(crate) fn analyze_script_source(src: &str) -> (BTreeSet<SyntaxOpCategory>, usize) {
    let clean = strip_comments_and_strings(src);
    let mut cats = BTreeSet::new();
    let mut max_chain = 0usize;
    let mut loop_indents: Vec<usize> = Vec::new();
    let mut has_nested_loops = false;
    let mut has_stateful_recurrence = false;

    for raw_line in clean.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw_line.len().saturating_sub(raw_line.trim_start().len());
        while let Some(&top) = loop_indents.last() {
            if indent <= top {
                loop_indents.pop();
            } else {
                break;
            }
        }
        let is_loop_header = trimmed.starts_with("for ")
            || trimmed.starts_with("while ")
            || trimmed.starts_with("for(")
            || trimmed.starts_with("while(");
        if is_loop_header {
            if !loop_indents.is_empty() {
                has_nested_loops = true;
            }
            loop_indents.push(indent);
        }

        if !loop_indents.is_empty()
            && (trimmed.contains("+=")
                || trimmed.contains("-=")
                || trimmed.contains("^=")
                || trimmed.contains("*=")
                || trimmed.contains("<<=")
                || trimmed.contains(">>="))
        {
            has_stateful_recurrence = true;
        }

        let mut line_op_kinds: BTreeSet<SyntaxOpCategory> = BTreeSet::new();
        let bytes = trimmed.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            let next = bytes.get(i + 1).copied();
            match (b, next) {
                (b'<', Some(b'<')) | (b'>', Some(b'>')) => {
                    cats.insert(SyntaxOpCategory::BitShiftOrRotate);
                    line_op_kinds.insert(SyntaxOpCategory::BitShiftOrRotate);
                    i += 2;
                    continue;
                }
                (b'=', Some(b'=')) | (b'!', Some(b'=')) | (b'<', Some(b'=')) | (b'>', Some(b'='))
                | (b'-', Some(b'>')) => {
                    i += 2;
                    continue;
                }
                (b'+', _) | (b'-', _) => {
                    cats.insert(SyntaxOpCategory::ArithAddSub);
                    line_op_kinds.insert(SyntaxOpCategory::ArithAddSub);
                }
                (b'*', _) | (b'/', _) | (b'%', _) => {
                    cats.insert(SyntaxOpCategory::ArithMulDivMod);
                    line_op_kinds.insert(SyntaxOpCategory::ArithMulDivMod);
                }
                (b'^', _) => {
                    cats.insert(SyntaxOpCategory::BitwiseXor);
                    line_op_kinds.insert(SyntaxOpCategory::BitwiseXor);
                }
                (b'&', Some(b'&')) | (b'|', Some(b'|')) => {
                    i += 2;
                    continue;
                }
                (b'&', _) | (b'|', _) | (b'~', _) => {
                    cats.insert(SyntaxOpCategory::BitwiseAndOrNot);
                    line_op_kinds.insert(SyntaxOpCategory::BitwiseAndOrNot);
                }
                (b'[', _) => {
                    cats.insert(SyntaxOpCategory::IndexingOrSlicing);
                }
                _ => {}
            }
            i += 1;
        }
        // Distinct operator categories chained within a single statement/expression approximates
        // cross-family composition depth (e.g. XOR + shift + add/sub = depth 3).
        max_chain = max_chain.max(line_op_kinds.len());
    }

    if has_nested_loops {
        cats.insert(SyntaxOpCategory::NestedLoops);
    }
    if has_stateful_recurrence {
        cats.insert(SyntaxOpCategory::StatefulRecurrence);
    }
    (cats, max_chain)
}

fn is_candidate_script(path: &Path) -> bool {
    if matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("py" | "js" | "ts" | "rs" | "c" | "go" | "sh")
    ) {
        return true;
    }
    // Cross-round archived worker scripts under `artifacts/invocations/<sha256>` are extensionless.
    path.extension().is_none()
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("invocations"))
}

fn collect_recent_scripts(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = roots.iter().cloned().map(|p| (p, 0)).collect();
    let mut visited_dirs = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 || visited_dirs > 64 || !dir.is_dir() {
            continue;
        }
        visited_dirs += 1;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push((path, depth + 1));
            } else if meta.is_file() && meta.len() > 0 && is_candidate_script(&path) {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((mtime, path));
            }
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.truncate(MAX_SCRIPTS_TO_SCAN);
    found.into_iter().map(|(_, p)| p).collect()
}

/// Scans recent worker scripts under `roots` and builds an objective syntax-diversity report.
pub(crate) fn compute_script_diversity_report(roots: &[PathBuf]) -> ScriptDiversityReport {
    let paths = collect_recent_scripts(roots);
    let mut per_script: Vec<BTreeSet<SyntaxOpCategory>> = Vec::new();
    let mut category_counts: BTreeMap<SyntaxOpCategory, usize> = BTreeMap::new();
    let mut max_expr_op_chain = 0usize;

    for path in paths {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let bounded = &bytes[..bytes.len().min(MAX_SCRIPT_BYTES)];
        if bounded.contains(&0) {
            continue;
        }
        let src = String::from_utf8_lossy(bounded);
        let (cats, chain) = analyze_script_source(&src);
        if cats.is_empty() {
            continue;
        }
        for &c in &cats {
            *category_counts.entry(c).or_insert(0) += 1;
        }
        max_expr_op_chain = max_expr_op_chain.max(chain);
        per_script.push(cats);
    }

    let n = per_script.len();
    let mut jaccard_sum = 0.0f64;
    let mut pairs = 0usize;
    for i in 0..n {
        for j in (i + 1)..n {
            let inter = per_script[i].intersection(&per_script[j]).count();
            let uni = per_script[i].union(&per_script[j]).count();
            if uni > 0 {
                jaccard_sum += (inter as f64) / (uni as f64);
                pairs += 1;
            }
        }
    }
    let mean_pairwise_jaccard = if pairs > 0 {
        jaccard_sum / (pairs as f64)
    } else {
        0.0
    };
    let unused_categories = SyntaxOpCategory::ALL
        .into_iter()
        .filter(|c| category_counts.get(c).copied().unwrap_or(0) == 0)
        .collect();

    ScriptDiversityReport {
        scripts_analyzed: n,
        category_counts,
        unused_categories,
        mean_pairwise_jaccard,
        max_expr_op_chain,
    }
}

/// Injects `telemetry_block` right before the `instructions:` section of a `DeepReplan` prompt.
pub(crate) fn inject_diversity_telemetry_into_synth_prompt(
    base_synth_prompt: &str,
    telemetry_block: &str,
) -> String {
    let trimmed = telemetry_block.trim();
    if trimmed.is_empty() {
        return base_synth_prompt.to_owned();
    }
    if let Some((head, tail)) = base_synth_prompt.rsplit_once("\ninstructions:") {
        format!("{head}\n{trimmed}\ninstructions:{tail}")
    } else {
        format!("{base_synth_prompt}\n{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_operator_homogeneity_and_unobserved_shift_complement() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_ast_telemetry_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..3 {
            let script = format!(
                "for x in range(256):\n  y = (a[x] ^ k[x % 4]) + {i}\n  print(y)\n"
            );
            fs::write(dir.join(format!("sweep_{i}.py")), script).unwrap();
        }
        let report = compute_script_diversity_report(std::slice::from_ref(&dir));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(report.scripts_analyzed, 3);
        assert!(report.mean_pairwise_jaccard >= 0.99);
        assert!(report.unused_categories.contains(&SyntaxOpCategory::BitShiftOrRotate));
        assert!(report.unused_categories.contains(&SyntaxOpCategory::StatefulRecurrence));
        let block = report.format_block();
        assert!(block.contains("HIGH_HOMOGENEITY"));
        assert!(block.contains("bit_shift_rotate(<<,>>)"));
    }

    #[test]
    fn recognizes_multi_op_composition_and_ignores_comment_noise() {
        let src = concat!(
            "# << >> should be ignored in comments\n",
            "s = '<< >>'\n",
            "for i in range(31):\n",
            "    acc ^= ((buf[i] ^ key[i & 3]) >> 3) - 17\n",
        );
        let (cats, chain) = analyze_script_source(src);
        assert!(cats.contains(&SyntaxOpCategory::BitShiftOrRotate));
        assert!(cats.contains(&SyntaxOpCategory::BitwiseXor));
        assert!(cats.contains(&SyntaxOpCategory::ArithAddSub));
        assert!(cats.contains(&SyntaxOpCategory::StatefulRecurrence));
        assert!(chain >= 3, "expected >=3 distinct chained ops, got {chain}");
    }

    #[test]
    fn scans_extensionless_archived_invocations_and_skips_binaries() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_ast_invocations_test_{}",
            std::process::id()
        ));
        let inv = dir.join("invocations");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&inv).unwrap();
        fs::write(inv.join("deadbeef01"), "for i in range(10):\n    x = a[i] ^ b[i]\n").unwrap();
        fs::write(inv.join("deadbeef02"), b"\x7fELF\x00\x01\x02\x03binary").unwrap();
        let report = compute_script_diversity_report(std::slice::from_ref(&inv));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(report.scripts_analyzed, 1);
        assert!(report.category_counts.contains_key(&SyntaxOpCategory::BitwiseXor));
    }
}
