use std::collections::HashMap;
use std::sync::Mutex;

use qioqio_core::{SessionId, fnv1a_hex};
use regex::Regex;

#[derive(Clone, Debug)]
struct FingerprintBaseline {
    fingerprint: String,
    exit_code: Option<i32>,
    is_error: bool,
    call_seq: usize,
}

pub struct FingerprintTracker {
    baselines: Mutex<HashMap<(SessionId, String), FingerprintBaseline>>,
    hex_re: Regex,
    dur_re: Regex,
    ts_re: Regex,
    num_re: Regex,
}

impl Default for FingerprintTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FingerprintTracker {
    pub fn new() -> Self {
        Self {
            baselines: Mutex::new(HashMap::new()),
            hex_re: Regex::new(r"0x[0-9a-fA-F]+").expect("valid hex regex"),
            dur_re: Regex::new(r"\b\d+(?:\.\d+)?(?:ms|us|ns|s|m)\b").expect("valid dur regex"),
            ts_re: Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?")
                .expect("valid ts regex"),
            num_re: Regex::new(r"\b\d+\b").expect("valid num regex"),
        }
    }

    pub fn structural_fingerprint(&self, raw: &str) -> String {
        let s = self.ts_re.replace_all(raw, "<TS>");
        let s = self.hex_re.replace_all(&s, "<HEX>");
        let s = self.dur_re.replace_all(&s, "<DUR>");
        let s = self.num_re.replace_all(&s, "<NUM>");
        let normalized = s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        fnv1a_hex(normalized.as_bytes())
    }

    /// Records the structural fingerprint for `(session_id, target_key)` and returns
    /// `Some(prev_call_seq)` when `Δ = 0` (consecutive identical structure and status).
    pub fn observe_or_dedup(
        &self,
        session_id: &SessionId,
        target_key: &str,
        raw_content: &str,
        exit_code: Option<i32>,
        is_error: bool,
    ) -> Option<usize> {
        let fp = self.structural_fingerprint(raw_content);
        let mut guard = self.baselines.lock().ok()?;
        let key = (session_id.clone(), target_key.to_owned());
        if let Some(prev) = guard.get_mut(&key) {
            if prev.fingerprint == fp && prev.exit_code == exit_code && prev.is_error == is_error
            {
                return Some(prev.call_seq);
            }
            prev.fingerprint = fp;
            prev.exit_code = exit_code;
            prev.is_error = is_error;
            prev.call_seq += 1;
            None
        } else {
            guard.insert(
                key,
                FingerprintBaseline {
                    fingerprint: fp,
                    exit_code,
                    is_error,
                    call_seq: 1,
                },
            );
            None
        }
    }

    pub fn clear_session(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.baselines.lock() {
            guard.retain(|(sid, _), _| sid != session_id);
        }
    }
}
