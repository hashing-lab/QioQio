fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

pub(crate) fn strip_trailing_incomplete_utf8(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let len = bytes.len();
    let mut i = len.saturating_sub(1);
    let min = len.saturating_sub(4);
    while i >= min {
        let b = bytes[i];
        if (b & 0xC0) != 0x80 {
            let expected = if b < 0x80 {
                1
            } else if (b & 0xE0) == 0xC0 {
                2
            } else if (b & 0xF0) == 0xE0 {
                3
            } else if (b & 0xF8) == 0xF0 {
                4
            } else {
                return bytes;
            };
            if len - i < expected {
                return &bytes[..i];
            }
            return bytes;
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    bytes
}

pub(crate) fn truncate_combined_utf8(
    raw_stdout: Vec<u8>,
    raw_stderr: Vec<u8>,
    stream_truncated: bool,
    max_output_bytes: Option<usize>,
) -> (String, String, bool) {
    let stdout_slice = if stream_truncated {
        strip_trailing_incomplete_utf8(&raw_stdout)
    } else {
        raw_stdout.as_slice()
    };
    let stderr_slice = if stream_truncated {
        strip_trailing_incomplete_utf8(&raw_stderr)
    } else {
        raw_stderr.as_slice()
    };
    let mut stdout = String::from_utf8_lossy(stdout_slice).into_owned();
    let mut stderr = String::from_utf8_lossy(stderr_slice).into_owned();
    let mut truncated = stream_truncated;
    if let Some(limit) = max_output_bytes
        && stdout.len() + stderr.len() > limit
    {
        truncated = true;
        let stdout_keep = floor_char_boundary(&stdout, limit);
        stdout.truncate(stdout_keep);
        let remaining = limit.saturating_sub(stdout.len());
        let stderr_keep = floor_char_boundary(&stderr, remaining);
        stderr.truncate(stderr_keep);
    }
    (stdout, stderr, truncated)
}
