//! Control API capability token（0600 文件；安装级持久，daemon 重启复用）。
//!
//! 生成：两个 UUIDv4 拼接的 64 hex（≈244 bit 随机）；文件以 0600 原子写。
//! 既有 token 恒复用（plan §5.9：显式 rotate 才更换）。token 只进
//! Authorization 头与文件，绝不进日志/事件。

use std::path::Path;

use crate::error::Result;
use crate::paths::write_private_atomic;

/// 生成 64 hex 随机 token（uuid v4 ×2；uuid v4 底层走 OS 随机源）。
#[must_use]
pub fn generate_token() -> String {
    let a = uuid::Uuid::new_v4().simple().to_string();
    let b = uuid::Uuid::new_v4().simple().to_string();
    format!("{a}{b}")
}

/// 装载或创建 control token（存在即复用；空文件视为无效并重写）。
///
/// # Errors
/// I/O 失败。
pub fn load_or_create(path: &Path) -> Result<String> {
    if let Ok(text) = std::fs::read_to_string(path) {
        let token = text.trim().to_string();
        if !token.is_empty() {
            return Ok(token);
        }
    }
    let token = generate_token();
    write_private_atomic(path, token.as_bytes())?;
    Ok(token)
}

/// 常量时间字节比较（长度不等直接 false；长度不视为秘密）。
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_64_hex_and_unique() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn constant_time_compare_basic_semantics() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
        assert!(!constant_time_eq("", "x"));
        assert!(constant_time_eq("", ""));
    }
}
