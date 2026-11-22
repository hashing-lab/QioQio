//! 常量时间凭据比较（内部 MITM token / Console Launch 会话凭据）。
//!
//! 与 archive `hmac.compare_digest` 语义对齐：loopback 端口也不让计时泄露。

/// 常量时间字节比较（长度差异立即返回——与 Python `compare_digest` 相同，
/// 不泄露内容，长度本身不视为秘密）。
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_and_mismatches() {
        assert!(constant_time_eq("token-a", "token-a"));
        assert!(!constant_time_eq("token-a", "token-b"));
        assert!(!constant_time_eq("token-a", "token-aa"));
        assert!(!constant_time_eq("", "x"));
        assert!(constant_time_eq("", ""));
    }
}
