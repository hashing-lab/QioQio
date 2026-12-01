use super::*;

/// Interactive step executed inside `PtyChatDriver` (`HarnessCmd::run_in_pty`).
pub enum PtyStep {
    SleepMs(u64),
    SendBytes(Vec<u8>),
    SendLineCr(String),
    WaitForFile {
        path: PathBuf,
        timeout_ms: u64,
    },
    WriteFile {
        path: PathBuf,
        content: String,
    },
    WaitForFileContains {
        path: PathBuf,
        substr: String,
        min_count: usize,
        timeout_ms: u64,
    },
    WaitForPtyContains {
        substr: String,
        timeout_ms: u64,
    },
    WaitForPtyContainsAfter {
        anchor: String,
        substr: String,
        timeout_ms: u64,
    },
    WaitForRawPtyContains {
        substr: String,
        timeout_ms: u64,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    SendSigint,
}

impl PtyStep {
    pub fn ctrl(ch: char) -> Self {
        let upper = ch.to_ascii_uppercase();
        assert!(
            ('@'..='_').contains(&upper),
            "unsupported Ctrl key: {ch}"
        );
        Self::SendBytes(vec![(upper as u8) - b'@'])
    }

    pub fn alt(ch: char) -> Self {
        let mut bytes = vec![0x1b];
        let mut buf = [0u8; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        Self::SendBytes(bytes)
    }

    pub fn esc() -> Self {
        Self::SendBytes(vec![0x1b])
    }

    pub fn bracketed_paste(text: &str) -> Self {
        let mut bytes = Vec::with_capacity(text.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        Self::SendBytes(bytes)
    }
}

pub struct PtyOutcome {
    pub status_code: i32,
    pub raw_bytes: Vec<u8>,
    pub cooked_restored: bool,
}

impl PtyOutcome {
    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.raw_bytes).into_owned()
    }

    pub fn stripped_text(&self) -> String {
        strip_ansi_escapes(&self.text_lossy())
    }

    pub fn contains_raw(&self, needle: &[u8]) -> bool {
        if needle.is_empty() {
            return true;
        }
        self.raw_bytes.windows(needle.len()).any(|w| w == needle)
    }

    pub fn contains_osc52(&self) -> bool {
        self.contains_raw(b"\x1b]52;")
    }

    pub fn extract_osc52_payload(&self) -> Option<String> {
        let prefix = b"\x1b]52;";
        let mut idx = 0usize;
        let mut last_decoded: Option<String> = None;
        while let Some(rel) = self.raw_bytes[idx..]
            .windows(prefix.len())
            .position(|w| w == prefix)
        {
            let start = idx + rel + prefix.len();
            if let Some(semi) = self.raw_bytes[start..].iter().position(|&b| b == b';') {
                let b64_start = start + semi + 1;
                let rest = &self.raw_bytes[b64_start..];
                let end_rel = rest
                    .iter()
                    .position(|&b| b == 0x07)
                    .into_iter()
                    .chain(rest.windows(2).position(|w| w == b"\x1b\\"))
                    .min();
                if let Some(end) = end_rel
                    && let Ok(b64_str) = std::str::from_utf8(&rest[..end])
                    && let Some(decoded) = try_decode_base64(b64_str)
                {
                    last_decoded = Some(String::from_utf8_lossy(&decoded).into_owned());
                }
            }
            idx = start;
        }
        last_decoded
    }

    pub fn contains_bell(&self) -> bool {
        self.raw_bytes.contains(&0x07)
    }

    pub fn contains_osc9(&self) -> bool {
        self.contains_raw(b"\x1b]9;")
    }
}

fn try_decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

pub(crate) fn decode_base64(input: &str) -> Vec<u8> {
    try_decode_base64(input).expect("valid base64")
}

pub fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}
