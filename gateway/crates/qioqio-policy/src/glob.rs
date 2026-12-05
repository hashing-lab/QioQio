//! fnmatch 兼容的 glob 匹配（Python `fnmatch.fnmatchcase` 语义）。
//!
//! 支持 `*`（任意序列，含 `/`）、`?`（单字符）、`[seq]`、`[!seq]`；
//! 未闭合的 `[` 视为字面量。大小写处理由调用方决定（Python 归档在
//! host/app 维度先 `.lower()` 归一，在 path 维度大小写敏感）。

/// 大小写敏感的 fnmatch 匹配。
pub fn fnmatch(pattern: &str, value: &str) -> bool {
    match_inner(pattern.as_bytes(), value.as_bytes())
}

/// 先 lower 归一再匹配（等价 Python `fnmatchcase(value.lower(), pattern.lower())`）。
pub fn fnmatch_ci(pattern: &str, value: &str) -> bool {
    fnmatch(&pattern.to_lowercase(), &value.to_lowercase())
}

fn match_inner(pattern: &[u8], value: &[u8]) -> bool {
    let (mut p, mut v) = (0usize, 0usize);
    // 迭代 + 单一回溯点（`*`），避免深递归。
    let mut star_p: Option<usize> = None;
    let mut star_v: usize = 0;

    while v < value.len() {
        if p < pattern.len() {
            match pattern[p] {
                b'*' => {
                    star_p = Some(p);
                    star_v = v;
                    p += 1;
                    continue;
                }
                b'?' => {
                    p += 1;
                    v += 1;
                    continue;
                }
                b'[' => {
                    match match_class(&pattern[p..], value[v]) {
                        Some(consumed) => {
                            p += consumed;
                            v += 1;
                            continue;
                        }
                        // 未闭合 `[`：Python fnmatch 视为字面量。
                        None => {
                            if value[v] == b'[' {
                                p += 1;
                                v += 1;
                                continue;
                            }
                        }
                    }
                }
                ch if ch == value[v] => {
                    p += 1;
                    v += 1;
                    continue;
                }
                _ => {}
            }
        }
        // 失配：回溯到最近的 `*`，让其多吞一个字符。
        match star_p {
            Some(sp) if star_v < value.len() => {
                p = sp + 1;
                star_v += 1;
                v = star_v;
            }
            _ => return false,
        }
    }
    // 值耗尽后，剩余 pattern 必须全是 `*`。
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// 匹配 `[...]` 字符类；返回消耗的字节数（含闭合 `]`），不匹配/不闭合返回 None。
fn match_class(pattern: &[u8], ch: u8) -> Option<usize> {
    debug_assert_eq!(pattern[0], b'[');
    let mut i = 1usize;
    let negated = if i < pattern.len() && (pattern[i] == b'!' || pattern[i] == b'^') {
        i += 1;
        true
    } else {
        false
    };
    let mut matched = false;
    let mut first = true;
    while i < pattern.len() {
        if pattern[i] == b']' && !first {
            if matched != negated {
                return Some(i + 1);
            }
            return None;
        }
        first = false;
        // 区间 a-z。
        if i + 2 < pattern.len() && pattern[i + 1] == b'-' && pattern[i + 2] != b']' {
            let (lo, hi) = (pattern[i], pattern[i + 2]);
            let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
            if ch >= lo && ch <= hi {
                matched = true;
            }
            i += 3;
        } else {
            if pattern[i] == ch {
                matched = true;
            }
            i += 1;
        }
    }
    // 未闭合：Python fnmatch 把 `[` 当字面量处理。
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_and_question() {
        assert!(fnmatch("*", "anything/with/slashes"));
        assert!(fnmatch("*.github.com", "api.github.com"));
        assert!(!fnmatch("*.github.com", "github.com.evil"));
        assert!(!fnmatch("*.github.com", "github.com")); // 需要前缀
        assert!(fnmatch("github.com", "github.com"));
        assert!(fnmatch("a?c", "abc"));
        assert!(!fnmatch("a?c", "abbc"));
        assert!(fnmatch("", ""));
        assert!(!fnmatch("x", ""));
        assert!(!fnmatch("", "x"));
    }

    #[test]
    fn character_classes() {
        assert!(fnmatch("[abc]at", "bat"));
        assert!(!fnmatch("[abc]at", "dat"));
        assert!(fnmatch("[!abc]at", "dat"));
        assert!(fnmatch("[a-z]at", "mat"));
        assert!(!fnmatch("[a-z]at", "Mat"));
        // 未闭合 [ 是字面量。
        assert!(fnmatch("ab[", "ab["));
        assert!(!fnmatch("ab[", "abx"));
        // ] 作为首个成员是字面量。
        assert!(fnmatch("[]x]", "]"));
        assert!(fnmatch("[]x]", "x"));
    }

    #[test]
    fn case_insensitive_helper() {
        assert!(fnmatch_ci("*.GitHub.Com", "api.github.COM"));
        assert!(!fnmatch_ci("GitHub", "githubx"));
    }

    #[test]
    fn gemini_route_patterns() {
        // endpoints.json 内置 gemini 路由模式。
        assert!(fnmatch(
            "/v1beta/models/*:generateContent",
            "/v1beta/models/gemini-2.0-flash:generateContent"
        ));
        assert!(!fnmatch(
            "/v1beta/models/*:generateContent",
            "/v1beta/models/gemini-2.0-flash:streamGenerateContent"
        ));
    }
}
