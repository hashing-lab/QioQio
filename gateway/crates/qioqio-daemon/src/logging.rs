//! 结构化日志（stderr JSONL）+ secret scrub。
//!
//! 只记录元数据：每行 `{"ts","level","event","fields"}`；`fields` 在写出前
//! 经过 [`scrub_value`]（敏感键 → "[redacted]"）与 token 字面量抹除。
//! 绝不记录 prompt、Authorization、API Key、Cookie 或完整 body。

use std::io::Write;
use std::sync::Mutex;

use qioqio_core::LogLevel;
use serde_json::Value;

/// 日志级别排序（debug=0 < info < warn < error）。
fn level_rank(level: LogLevel) -> u8 {
    match level {
        LogLevel::Debug => 0,
        LogLevel::Info => 1,
        LogLevel::Warn => 2,
        LogLevel::Error => 3,
    }
}

/// 需要整值脱敏的字段名（小写精确/后缀匹配）。
const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "authorization",
    "cookie",
    "api_key",
    "apikey",
    "api-key",
    "secret",
    "password",
    "bearer",
    "proxy-authorization",
    "x-agent-router-token",
];

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|pat| {
        lower == *pat || lower.ends_with(&format!("_{pat}")) || lower.ends_with(&format!("-{pat}"))
    })
}

/// 递归脱敏 JSON 值（对象键命中 → 字符串值替换为 "[redacted]"）。
pub fn scrub_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if is_sensitive_key(key) && item.is_string() {
                    *item = Value::String("[redacted]".to_string());
                } else {
                    scrub_value(item);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_value(item);
            }
        }
        _ => {}
    }
}

/// 结构化日志器（token 字面量抹除 + 敏感键脱敏 + stderr JSONL）。
pub struct Logger {
    level: LogLevel,
    token: Mutex<Option<String>>,
    stderr: Mutex<std::io::Stderr>,
}

impl std::fmt::Debug for Logger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印 token。
        f.debug_struct("Logger")
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

impl Logger {
    /// 构造；`token` 用于正文兜底抹除（恒不参与日志输出）。
    #[must_use]
    pub fn new(level: LogLevel, token: &str) -> Self {
        let token = if token.is_empty() {
            None
        } else {
            Some(token.to_string())
        };
        Self {
            level,
            token: Mutex::new(token),
            stderr: Mutex::new(std::io::stderr()),
        }
    }

    /// 记录一条结构化日志。
    pub fn log(&self, level: LogLevel, event: &str, fields: Value) {
        if level_rank(level) < level_rank(self.level) {
            return;
        }
        let mut fields = fields;
        scrub_value(&mut fields);
        if let Ok(guard) = self.token.lock()
            && let Some(token) = guard.as_deref()
        {
            let text = serde_json::to_string(&fields).unwrap_or_default();
            if text.contains(token) {
                fields = Value::String(text.replace(token, "[redacted]"));
            }
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let line = serde_json::json!({
            "ts": ts,
            "level": level.to_string(),
            "event": event,
            "fields": fields,
        });
        if let Ok(mut stderr) = self.stderr.lock() {
            let _ = writeln!(stderr, "{line}");
        }
    }

    /// info。
    pub fn info(&self, event: &str, fields: Value) {
        self.log(LogLevel::Info, event, fields);
    }

    /// warn。
    pub fn warn(&self, event: &str, fields: Value) {
        self.log(LogLevel::Warn, event, fields);
    }

    /// error。
    pub fn error(&self, event: &str, fields: Value) {
        self.log(LogLevel::Error, event, fields);
    }

    /// debug。
    pub fn debug(&self, event: &str, fields: Value) {
        self.log(LogLevel::Debug, event, fields);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sensitive_keys_are_redacted_recursively() {
        let mut value = json!({
            "host": "api.anthropic.com",
            "headers": {"authorization": "Bearer sk-test", "X-Agent-Router-Token": "tok", "host": "x"},
            "api_key": "sk-2",
            "nested": [{"password": "p", "keep": "v"}],
            "count": 3,
        });
        scrub_value(&mut value);
        assert_eq!(value["headers"]["authorization"], "[redacted]");
        assert_eq!(value["headers"]["X-Agent-Router-Token"], "[redacted]");
        assert_eq!(value["headers"]["host"], "x");
        assert_eq!(value["api_key"], "[redacted]");
        assert_eq!(value["nested"][0]["password"], "[redacted]");
        assert_eq!(value["nested"][0]["keep"], "v");
        assert_eq!(value["count"], 3);
    }

    #[test]
    fn benign_keys_with_keyword_substring_are_kept() {
        let mut value = json!({"keyspace": "users", "token_bucket_count": 5, "rule_token": "x"});
        scrub_value(&mut value);
        assert_eq!(value["keyspace"], "users");
        // token_bucket_count 是前缀匹配 → 保留。
        assert_eq!(value["token_bucket_count"], 5);
        // rule_token 以 _token 结尾 → 保守脱敏（宁多勿漏）。
        assert_eq!(value["rule_token"], "[redacted]");
    }
}
