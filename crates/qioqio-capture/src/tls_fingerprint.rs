//! 被动 TLS ClientHello 解析与 JA3 / FoxIO JA4 计算（TCP 记录重组 + QUIC Handshake 共用）。
//!
//! 设计约束：
//! - **只读、纯元数据**：不保存任何原始 TLS 握手字节或私钥/会话票据；
//! - **有界安全**：支持 ClientHello 跨多次 TCP read 与多个 TLS Handshake Record (`0x16`)
//!   分片，受 `MAX_HANDSHAKE_BYTES`（32 KiB）与 `MAX_TLS_RECORDS`（16 条）约束；
//! - **标准一致**：
//!   - JA3 遵循 Salesforce JA3 规范（`legacy_version,ciphers,exts,groups,ec_points`，GREASE 剔除 + MD5 hex）；
//!   - JA4 遵循 FoxIO BSD-3-Clause 规范（由经验证的 `ja4 = "=0.3.0"` `ring` 后端计算，`t` = TCP TLS / `q` = QUIC）。
//! - **诚实观测状态**：明文 HTTP、畸形、超限、截断、不支持或超时均返回清晰 `capture_status`，绝不捏造指纹。

use qioqio_contract::IngressTlsInfo;

/// 当前解析器版本标识（用于离线样本与评估追溯）。
pub const PARSER_VERSION: &str = "qioqio-tls-fp/1";

/// 单条 TLS Record 最大允许片段长度（RFC 8446 / TLS 1.2 + 容错余量）。
pub const MAX_RECORD_FRAGMENT_BYTES: usize = 18 * 1024;
/// 单个 ClientHello Handshake 重组缓冲上限（32 KiB）。
pub const MAX_HANDSHAKE_BYTES: usize = 32 * 1024;
/// 单个 ClientHello 允许跨越的最大 TLS Record 数。
pub const MAX_TLS_RECORDS: usize = 16;

/// 入站 TLS 捕获终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsCaptureStatus {
    Captured,
    NotTls,
    Incomplete,
    Malformed,
    Unsupported,
    Timeout,
    NotObserved,
}

impl TlsCaptureStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Captured => "captured",
            Self::NotTls => "not_tls",
            Self::Incomplete => "incomplete",
            Self::Malformed => "malformed",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
            Self::NotObserved => "not_observed",
        }
    }
}

/// RFC 8701 GREASE 值判断（高字节 == 低字节，且低半字节均为 `0xA`）。
#[must_use]
pub const fn is_grease(val: u16) -> bool {
    (val & 0x0f0f) == 0x0a0a && (val >> 8) == (val & 0xff)
}

/// 纯 Rust RFC 1321 MD5，输出 32 位小写十六进制字符串（仅供标准 JA3 指纹哈希）。
#[must_use]
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(input.len() + 72);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (idx, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            m[idx] = u32::from_le_bytes(*word);
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
    }
    out
}

/// 增量 TLS ClientHello 重组器（处理跨 TCP read 与跨 TLS Handshake Record 分片）。
#[derive(Debug)]
pub struct ClientHelloAssembler {
    stream_buf: Vec<u8>,
    handshake_buf: Vec<u8>,
    records_seen: usize,
    expected_handshake_len: Option<usize>,
    done: Option<TlsCaptureOutcome>,
}

/// 组装器的单步或终态输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsCaptureOutcome {
    Ready(Box<IngressTlsInfo>),
    NonCaptured(TlsCaptureStatus),
}

impl Default for ClientHelloAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientHelloAssembler {
    #[must_use]
    pub fn new() -> Self {
        Self {
            stream_buf: Vec::new(),
            handshake_buf: Vec::new(),
            records_seen: 0,
            expected_handshake_len: None,
            done: None,
        }
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.done.is_some()
    }

    /// 增量喂入一段来自客户端 TCP 流的新增只读字节（绝不修改原字节）。
    pub fn push(
        &mut self,
        chunk: &[u8],
        capture_point: &str,
        observed_at: u64,
    ) -> Option<IngressTlsInfo> {
        if let Some(outcome) = &self.done {
            return Some(outcome_to_info(outcome, "tcp", capture_point, observed_at));
        }
        if chunk.is_empty() {
            return None;
        }
        if self.stream_buf.len().saturating_add(chunk.len()) > MAX_HANDSHAKE_BYTES + 1024 {
            let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Malformed);
            self.done = Some(outcome.clone());
            self.clear_buffers();
            return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
        }
        self.stream_buf.extend_from_slice(chunk);

        loop {
            if self.stream_buf.is_empty() {
                break;
            }
            // 首个 Record 首字节检查
            if self.records_seen == 0 {
                let first = self.stream_buf[0];
                if first != 0x16 {
                    // SSLv2 ClientHello 常见以高位长度 (0x80 | len) + 0x01 开头
                    let status = if (first & 0x80) != 0
                        && self.stream_buf.len() >= 3
                        && self.stream_buf[2] == 0x01
                    {
                        TlsCaptureStatus::Unsupported
                    } else {
                        TlsCaptureStatus::NotTls
                    };
                    let outcome = TlsCaptureOutcome::NonCaptured(status);
                    self.done = Some(outcome.clone());
                    self.clear_buffers();
                    return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
                }
            }
            if self.stream_buf.len() < 5 {
                break;
            }
            let content_type = self.stream_buf[0];
            let rec_ver_major = self.stream_buf[1];
            let rec_len = u16::from_be_bytes([self.stream_buf[3], self.stream_buf[4]]) as usize;

            if content_type != 0x16 || rec_ver_major != 0x03 {
                let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Malformed);
                self.done = Some(outcome.clone());
                self.clear_buffers();
                return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
            }
            if rec_len == 0 || rec_len > MAX_RECORD_FRAGMENT_BYTES {
                let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Malformed);
                self.done = Some(outcome.clone());
                self.clear_buffers();
                return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
            }
            if self.stream_buf.len() < 5 + rec_len {
                break;
            }

            self.records_seen += 1;
            if self.records_seen > MAX_TLS_RECORDS
                || self.handshake_buf.len().saturating_add(rec_len) > MAX_HANDSHAKE_BYTES
            {
                let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Malformed);
                self.done = Some(outcome.clone());
                self.clear_buffers();
                return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
            }

            self.handshake_buf
                .extend_from_slice(&self.stream_buf[5..5 + rec_len]);
            self.stream_buf.drain(..5 + rec_len);

            if self.expected_handshake_len.is_none() && self.handshake_buf.len() >= 4 {
                if self.handshake_buf[0] != 0x01 {
                    let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Unsupported);
                    self.done = Some(outcome.clone());
                    self.clear_buffers();
                    return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
                }
                let msg_len = ((self.handshake_buf[1] as usize) << 16)
                    | ((self.handshake_buf[2] as usize) << 8)
                    | (self.handshake_buf[3] as usize);
                if 4 + msg_len > MAX_HANDSHAKE_BYTES {
                    let outcome = TlsCaptureOutcome::NonCaptured(TlsCaptureStatus::Malformed);
                    self.done = Some(outcome.clone());
                    self.clear_buffers();
                    return Some(outcome_to_info(&outcome, "tcp", capture_point, observed_at));
                }
                self.expected_handshake_len = Some(4 + msg_len);
            }

            if let Some(total_len) = self.expected_handshake_len
                && self.handshake_buf.len() >= total_len
            {
                let info = parse_handshake_client_hello(
                    &self.handshake_buf[..total_len],
                    false,
                    capture_point,
                    observed_at,
                );
                let outcome = TlsCaptureOutcome::Ready(Box::new(info.clone()));
                self.done = Some(outcome);
                self.clear_buffers();
                return Some(info);
            }
        }
        None
    }

    /// 连接提前关闭 / 超时时生成诚实终态（绝不留存原始字节）。
    pub fn finish_incomplete(
        &mut self,
        status: TlsCaptureStatus,
        capture_point: &str,
        observed_at: u64,
    ) -> IngressTlsInfo {
        if let Some(outcome) = &self.done {
            return outcome_to_info(outcome, "tcp", capture_point, observed_at);
        }
        let outcome = TlsCaptureOutcome::NonCaptured(status);
        self.done = Some(outcome.clone());
        self.clear_buffers();
        outcome_to_info(&outcome, "tcp", capture_point, observed_at)
    }

    fn clear_buffers(&mut self) {
        self.stream_buf.clear();
        self.stream_buf.shrink_to_fit();
        self.handshake_buf.clear();
        self.handshake_buf.shrink_to_fit();
    }
}

fn outcome_to_info(
    outcome: &TlsCaptureOutcome,
    transport: &str,
    capture_point: &str,
    observed_at: u64,
) -> IngressTlsInfo {
    match outcome {
        TlsCaptureOutcome::Ready(info) => (**info).clone(),
        TlsCaptureOutcome::NonCaptured(status) => IngressTlsInfo {
            ja3: None,
            ja3_raw: None,
            ja4: None,
            tls_version: None,
            alpn: None,
            sni_present: None,
            transport: if matches!(status, TlsCaptureStatus::NotTls) {
                None
            } else {
                Some(transport.to_string())
            },
            capture_status: status.as_str().to_string(),
            capture_point: capture_point.to_string(),
            observed_at: Some(observed_at),
            parser_version: Some(PARSER_VERSION.to_string()),
        },
    }
}

/// 构造明文 HTTP 或全局旁路未观测条目。
#[must_use]
pub fn non_tls_info(capture_point: &str, observed_at: u64) -> IngressTlsInfo {
    IngressTlsInfo {
        ja3: None,
        ja3_raw: None,
        ja4: None,
        tls_version: None,
        alpn: None,
        sni_present: None,
        transport: None,
        capture_status: TlsCaptureStatus::NotTls.as_str().to_string(),
        capture_point: capture_point.to_string(),
        observed_at: Some(observed_at),
        parser_version: Some(PARSER_VERSION.to_string()),
    }
}

/// 解析完整的 ClientHello TLS Handshake 消息（`0x01 || u24 len || body`）。
///
/// 当 `is_quic = false`（TCP TLS）时同时产出 `t` 前缀官方 JA4 与标准 JA3；
/// 当 `is_quic = true`（QUIC Initial CRYPTO 流）时产出 `q` 前缀官方 JA4 与标准 JA3。
#[must_use]
pub fn parse_handshake_client_hello(
    handshake_msg: &[u8],
    is_quic: bool,
    capture_point: &str,
    observed_at: u64,
) -> IngressTlsInfo {
    let transport = if is_quic { "quic" } else { "tcp" };
    let make_err = |status: TlsCaptureStatus| IngressTlsInfo {
        ja3: None,
        ja3_raw: None,
        ja4: None,
        tls_version: None,
        alpn: None,
        sni_present: None,
        transport: Some(transport.to_string()),
        capture_status: status.as_str().to_string(),
        capture_point: capture_point.to_string(),
        observed_at: Some(observed_at),
        parser_version: Some(PARSER_VERSION.to_string()),
    };

    if handshake_msg.len() < 4 || handshake_msg[0] != 0x01 {
        return make_err(TlsCaptureStatus::Malformed);
    }
    let msg_len = ((handshake_msg[1] as usize) << 16)
        | ((handshake_msg[2] as usize) << 8)
        | (handshake_msg[3] as usize);
    if handshake_msg.len() < 4 + msg_len {
        return make_err(TlsCaptureStatus::Incomplete);
    }
    let mut cursor = &handshake_msg[4..4 + msg_len];

    let Some(legacy_version) = read_u16(&mut cursor) else {
        return make_err(TlsCaptureStatus::Malformed);
    };
    if read_bytes(&mut cursor, 32).is_none() {
        return make_err(TlsCaptureStatus::Malformed);
    }
    if read_vec_u8(&mut cursor).is_none() {
        return make_err(TlsCaptureStatus::Malformed);
    }
    let Some(cipher_bytes) = read_vec_u16(&mut cursor) else {
        return make_err(TlsCaptureStatus::Malformed);
    };
    if !cipher_bytes.len().is_multiple_of(2) {
        return make_err(TlsCaptureStatus::Malformed);
    }
    let mut ja3_ciphers = Vec::new();
    for pair in cipher_bytes.as_chunks::<2>().0 {
        let code = u16::from_be_bytes(*pair);
        if !is_grease(code) {
            ja3_ciphers.push(code);
        }
    }
    if read_vec_u8(&mut cursor).is_none() {
        return make_err(TlsCaptureStatus::Malformed);
    }

    let mut ja3_exts = Vec::new();
    let mut ja3_groups = Vec::new();
    let mut ja3_ec_points = Vec::new();
    let mut sni_present = false;
    let mut alpn: Option<String> = None;
    let mut supported_versions_max: Option<u16> = None;

    if !cursor.is_empty() {
        let Some(mut ext_slice) = read_vec_u16(&mut cursor) else {
            return make_err(TlsCaptureStatus::Malformed);
        };
        while !ext_slice.is_empty() {
            let Some(ext_type) = read_u16(&mut ext_slice) else {
                return make_err(TlsCaptureStatus::Malformed);
            };
            let Some(ext_payload) = read_vec_u16(&mut ext_slice) else {
                return make_err(TlsCaptureStatus::Malformed);
            };
            if is_grease(ext_type) {
                continue;
            }
            ja3_exts.push(ext_type);

            match ext_type {
                0x0000 => {
                    // SNI extension
                    let mut p = ext_payload;
                    if let Some(mut list) = read_vec_u16(&mut p) {
                        while !list.is_empty() {
                            if let (Some(kind), Some(name)) =
                                (read_u8(&mut list), read_vec_u16(&mut list))
                            {
                                if kind == 0 && !name.is_empty() {
                                    sni_present = true;
                                }
                            } else {
                                break;
                            }
                        }
                    }
                }
                0x000a => {
                    // supported_groups (elliptic_curves)
                    let mut p = ext_payload;
                    if let Some(list) = read_vec_u16(&mut p) {
                        for pair in list.as_chunks::<2>().0 {
                            let g = u16::from_be_bytes(*pair);
                            if !is_grease(g) {
                                ja3_groups.push(g);
                            }
                        }
                    }
                }
                0x000b => {
                    // ec_point_formats
                    let mut p = ext_payload;
                    if let Some(list) = read_vec_u8(&mut p) {
                        ja3_ec_points.extend_from_slice(list);
                    }
                }
                0x0010 => {
                    // ALPN: 取第一条非空协议名
                    let mut p = ext_payload;
                    if let Some(mut list) = read_vec_u16(&mut p)
                        && let Some(proto) = read_vec_u8(&mut list)
                        && !proto.is_empty()
                    {
                        alpn = Some(String::from_utf8_lossy(proto).into_owned());
                    }
                }
                0x002b => {
                    // supported_versions (ClientHello 格式为 u8 长度前缀)
                    let mut p = ext_payload;
                    if let Some(list) = read_vec_u8(&mut p) {
                        for pair in list.as_chunks::<2>().0 {
                            let ver = u16::from_be_bytes(*pair);
                            if !is_grease(ver) {
                                supported_versions_max =
                                    Some(supported_versions_max.map_or(ver, |cur| cur.max(ver)));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let ja3_raw = format!(
        "{},{},{},{},{}",
        legacy_version,
        join_u16(&ja3_ciphers),
        join_u16(&ja3_exts),
        join_u16(&ja3_groups),
        join_u8(&ja3_ec_points),
    );
    let ja3 = md5_hex(ja3_raw.as_bytes());

    let canonical_msg = &handshake_msg[..4 + msg_len];
    let ja4_opt = if is_quic {
        ja4::parse_ja4(canonical_msg, true)
    } else if let Ok(rec_len) = u16::try_from(canonical_msg.len()) {
        // 统一重建成单条 canonical TLS record 送入 `ja4::parse_ja4(..., false)`，
        // 保证跨多 record 分片的 ClientHello 也能严格按 FoxIO JA4 计算 `t` 前缀。
        let mut record = Vec::with_capacity(5 + canonical_msg.len());
        record.extend_from_slice(&[0x16, 0x03, 0x01]);
        record.extend_from_slice(&rec_len.to_be_bytes());
        record.extend_from_slice(canonical_msg);
        ja4::parse_ja4(&record, false)
    } else {
        None
    };

    let Some(ja4_res) = ja4_opt else {
        return make_err(TlsCaptureStatus::Unsupported);
    };

    let effective_ver = supported_versions_max.unwrap_or(legacy_version);
    IngressTlsInfo {
        ja3: Some(ja3),
        ja3_raw: Some(ja3_raw),
        ja4: Some(ja4_res.as_str().to_string()),
        tls_version: Some(format_tls_version(effective_ver)),
        alpn,
        sni_present: Some(sni_present),
        transport: Some(transport.to_string()),
        capture_status: TlsCaptureStatus::Captured.as_str().to_string(),
        capture_point: capture_point.to_string(),
        observed_at: Some(observed_at),
        parser_version: Some(PARSER_VERSION.to_string()),
    }
}

fn format_tls_version(ver: u16) -> String {
    match ver {
        0x0304 => "TLS 1.3".to_string(),
        0x0303 => "TLS 1.2".to_string(),
        0x0302 => "TLS 1.1".to_string(),
        0x0301 => "TLS 1.0".to_string(),
        0x0300 => "SSL 3.0".to_string(),
        other => format!("0x{other:04x}"),
    }
}

fn join_u16(vals: &[u16]) -> String {
    vals.iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join("-")
}

fn join_u8(vals: &[u8]) -> String {
    vals.iter().map(u8::to_string).collect::<Vec<_>>().join("-")
}

fn read_u8(buf: &mut &[u8]) -> Option<u8> {
    let (&first, rest) = buf.split_first()?;
    *buf = rest;
    Some(first)
}

fn read_u16(buf: &mut &[u8]) -> Option<u16> {
    if buf.len() < 2 {
        return None;
    }
    let (head, rest) = buf.split_at(2);
    *buf = rest;
    Some(u16::from_be_bytes([head[0], head[1]]))
}

fn read_bytes<'a>(buf: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    if buf.len() < len {
        return None;
    }
    let (head, rest) = buf.split_at(len);
    *buf = rest;
    Some(head)
}

fn read_vec_u8<'a>(buf: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = usize::from(read_u8(buf)?);
    read_bytes(buf, len)
}

fn read_vec_u16<'a>(buf: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = usize::from(read_u16(buf)?);
    read_bytes(buf, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_u16s(vals: &[u16]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn u8_prefixed(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(body.len() as u8);
        out.extend_from_slice(body);
        out
    }

    fn u16_prefixed(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + body.len());
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn build_client_hello(
        legacy_version: u16,
        ciphers: &[u16],
        exts: &[(u16, Vec<u8>)],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&legacy_version.to_be_bytes());
        body.extend_from_slice(&[0x42u8; 32]); // deterministic random
        body.push(0); // empty session_id
        body.extend_from_slice(&u16_prefixed(&be_u16s(ciphers)));
        body.extend_from_slice(&[1, 0]); // null compression

        if !exts.is_empty() {
            let mut ext_bytes = Vec::new();
            for (ext_id, payload) in exts {
                ext_bytes.extend_from_slice(&ext_id.to_be_bytes());
                ext_bytes.extend_from_slice(&u16_prefixed(payload));
            }
            body.extend_from_slice(&u16_prefixed(&ext_bytes));
        }

        let len = body.len();
        let mut msg = Vec::with_capacity(4 + len);
        msg.push(0x01);
        msg.push(((len >> 16) & 0xff) as u8);
        msg.push(((len >> 8) & 0xff) as u8);
        msg.push((len & 0xff) as u8);
        msg.extend_from_slice(&body);
        msg
    }

    fn wrap_tls_record(record_version: u16, frag: &[u8]) -> Vec<u8> {
        let mut rec = Vec::with_capacity(5 + frag.len());
        rec.push(0x16);
        rec.extend_from_slice(&record_version.to_be_bytes());
        rec.extend_from_slice(&(frag.len() as u16).to_be_bytes());
        rec.extend_from_slice(frag);
        rec
    }

    fn sni_ext(host: &str) -> (u16, Vec<u8>) {
        let mut entry = Vec::new();
        entry.push(0x00); // host_name
        entry.extend_from_slice(&u16_prefixed(host.as_bytes()));
        (0x0000, u16_prefixed(&entry))
    }

    fn alpn_ext(proto: &[u8]) -> (u16, Vec<u8>) {
        (0x0010, u16_prefixed(&u8_prefixed(proto)))
    }

    #[test]
    fn md5_matches_rfc1321_official_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }

    #[test]
    fn ja3_and_ja4_match_foxio_vector_with_grease_and_sni() {
        // 对齐 FoxIO & ja4 crate 官方向量：GREASE(0x0a0a/0x1a1a/0x2a2a) 过滤 + 排序 + sigalgs + h2
        let hello = build_client_hello(
            0x0303,
            &[0x0a0a, 0x1302, 0x1a1a, 0x1301],
            &[
                (0x002b, u8_prefixed(&be_u16s(&[0x3a3a, 0x0304, 0x0303]))),
                (0x4a4a, vec![1, 2, 3, 4]),
                (0x000d, u16_prefixed(&be_u16s(&[0x5a5a, 0x0403, 0x0804]))),
                sni_ext("api.anthropic.com"),
                alpn_ext(b"h2"),
            ],
        );

        let tcp_info = parse_handshake_client_hello(&hello, false, "frontend_connect_mitm", 1000);
        assert_eq!(tcp_info.capture_status, "captured");
        assert_eq!(tcp_info.transport.as_deref(), Some("tcp"));
        assert_eq!(tcp_info.tls_version.as_deref(), Some("TLS 1.3"));
        assert_eq!(tcp_info.alpn.as_deref(), Some("h2"));
        assert_eq!(tcp_info.sni_present, Some(true));
        // JA3: version=771, ciphers=4866-4865, exts=43-13-0-16, groups="", ec_points=""
        let expected_ja3_raw = "771,4866-4865,43-13-0-16,,";
        assert_eq!(tcp_info.ja3_raw.as_deref(), Some(expected_ja3_raw));
        assert_eq!(
            tcp_info.ja3.as_deref(),
            Some(md5_hex(expected_ja3_raw.as_bytes()).as_str())
        );
        // FoxIO JA4 official vector: "t13d0204h2_62ed6f6ca7ad_ef5f37ab036a"
        assert_eq!(
            tcp_info.ja4.as_deref(),
            Some("t13d0204h2_62ed6f6ca7ad_ef5f37ab036a")
        );

        // QUIC q prefix agrees identically
        let quic_info = parse_handshake_client_hello(&hello, true, "quic_initial", 1001);
        assert_eq!(
            quic_info.ja4.as_deref(),
            Some("q13d0204h2_62ed6f6ca7ad_ef5f37ab036a")
        );
        assert_eq!(quic_info.transport.as_deref(), Some("quic"));
    }

    #[test]
    fn tls12_no_sni_no_alpn_with_groups_and_ec_points() {
        let hello = build_client_hello(
            0x0303,
            &[0xc02f, 0xc030],
            &[
                (0x000a, u16_prefixed(&be_u16s(&[0x0a0a, 0x001d, 0x0017]))),
                (0x000b, u8_prefixed(&[0x00])),
            ],
        );
        let info =
            parse_handshake_client_hello(&hello, false, "frontend_connect_passthrough", 2000);
        assert_eq!(info.capture_status, "captured");
        assert_eq!(info.tls_version.as_deref(), Some("TLS 1.2"));
        assert_eq!(info.alpn, None);
        assert_eq!(info.sni_present, Some(false));
        assert_eq!(
            info.ja3_raw.as_deref(),
            Some("771,49199-49200,10-11,29-23,0")
        );
        let ja4 = info.ja4.as_deref().unwrap();
        assert!(ja4.starts_with("t12i020200_"), "{ja4}");
    }

    #[test]
    fn reassembles_across_multi_chunk_and_multi_tls_records() {
        let hello = build_client_hello(
            0x0303,
            &[0x1301, 0x1302],
            &[
                (0x002b, u8_prefixed(&be_u16s(&[0x0304]))),
                sni_ext("api.openai.com"),
                alpn_ext(b"http/1.1"),
                (0x000d, u16_prefixed(&be_u16s(&[0x0403]))),
            ],
        );
        // Split single ClientHello handshake across 3 TLS Handshake records!
        let split1 = hello.len() / 3;
        let split2 = (hello.len() * 2) / 3;
        let mut wire = Vec::new();
        wire.extend_from_slice(&wrap_tls_record(0x0301, &hello[..split1]));
        wire.extend_from_slice(&wrap_tls_record(0x0301, &hello[split1..split2]));
        wire.extend_from_slice(&wrap_tls_record(0x0301, &hello[split2..]));

        // Feed in tiny odd TCP chunks (5 bytes at a time)
        let mut asm = ClientHelloAssembler::new();
        let mut observed = None;
        for chunk in wire.chunks(5) {
            if let Some(res) = asm.push(chunk, "frontend_connect_mitm", 3000) {
                observed = Some(res);
            }
        }
        let info = observed.expect("reassembled fragmented multi-record ClientHello");
        assert_eq!(info.capture_status, "captured");
        assert_eq!(info.alpn.as_deref(), Some("http/1.1"));
        assert_eq!(info.tls_version.as_deref(), Some("TLS 1.3"));
        assert!(info.ja4.as_deref().unwrap().starts_with("t13d0204h1_"));
    }

    #[test]
    fn non_tls_malformed_and_incomplete_report_honest_status() {
        let mut asm_http = ClientHelloAssembler::new();
        let res_http = asm_http
            .push(
                b"GET /v1/models HTTP/1.1\r\n",
                "frontend_connect_passthrough",
                1,
            )
            .expect("not_tls immediate");
        assert_eq!(res_http.capture_status, "not_tls");
        assert!(res_http.ja3.is_none());
        assert!(res_http.ja4.is_none());

        let mut asm_inc = ClientHelloAssembler::new();
        assert!(
            asm_inc
                .push(
                    &[0x16, 0x03, 0x01, 0x00, 0x20, 0x01, 0x00],
                    "frontend_connect_mitm",
                    2
                )
                .is_none()
        );
        let inc =
            asm_inc.finish_incomplete(TlsCaptureStatus::Incomplete, "frontend_connect_mitm", 3);
        assert_eq!(inc.capture_status, "incomplete");
        assert!(inc.ja4.is_none());

        let mut asm_bad = ClientHelloAssembler::new();
        let bad = asm_bad
            .push(&[0x16, 0x03, 0x01, 0x00, 0x00], "frontend_connect_mitm", 4)
            .expect("zero length record malformed");
        assert_eq!(bad.capture_status, "malformed");
    }
}
