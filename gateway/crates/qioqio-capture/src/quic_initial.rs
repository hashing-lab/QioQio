//! 解耦版 QUIC Initial (RFC 9001 v1 / RFC 9369 v2) 解密、CRYPTO 流重组与 JA4 `q` 前缀计算模块。
//!
//! # 诚实边界说明
//! - 本模块提供纯 Rust（`#![forbid(unsafe_code)]`）离线 / 解耦 QUIC Initial 解析能力，
//!   完整支持 RFC 9001 (v1 `0x00000001`) 与 RFC 9369 (v2 `0x6b3343cf`) 密钥派生、Header
//!   Protection 剥离、AES-128-GCM 载荷解密、有界多包 CRYPTO 乱序重组及官方 JA4 `q` 前缀计算；
//! - QioQio 当前运行期（Frontend / MITM）仅监听本机 TCP 代理端口，**并未**接入实时的 UDP/QUIC
//!   抓包或转发，因此 [`current_runtime_quic_capability`] 如实报告 `status = "unobservable"`。

#![forbid(unsafe_code)]

use std::cmp::min;

use qioqio_contract::{IngressTlsInfo, QuicCaptureCapability};
use ring::aead::quic::{AES_128, HeaderProtectionKey};
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, KeyType, Prk, Salt};

use crate::tls_fingerprint::{TlsCaptureStatus, parse_handshake_client_hello};

/// RFC 9001 QUIC v1 版本号。
pub const QUIC_V1_VERSION: u32 = 0x0000_0001;
/// RFC 9369 QUIC v2 版本号。
pub const QUIC_V2_VERSION: u32 = 0x6b33_43cf;

/// 默认 QUIC Initial CRYPTO 流重组缓冲上限（16 KiB，防内存膨胀）。
pub const MAX_CRYPTO_STREAM_BYTES: usize = 16 * 1024;
const MAX_COALESCED_PACKETS: usize = 8;
const MAX_CID_LEN: usize = 20;

const QUIC_V1_INITIAL_SALT: [u8; 20] = [
    0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad,
    0xcc, 0xbb, 0x7f, 0x0a,
];

const QUIC_V2_INITIAL_SALT: [u8; 20] = [
    0x0d, 0xed, 0xe3, 0xde, 0xf7, 0x00, 0xa6, 0xdb, 0x81, 0x93, 0x81, 0xbe, 0x6e, 0x26, 0x9d, 0xcb,
    0xf9, 0xbd, 0x2e, 0xd9,
];

/// 受支持的 QUIC Initial 版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuicVersion {
    V1,
    V2,
}

impl QuicVersion {
    #[must_use]
    pub const fn from_wire(version: u32) -> Option<Self> {
        match version {
            QUIC_V1_VERSION => Some(Self::V1),
            QUIC_V2_VERSION => Some(Self::V2),
            _ => None,
        }
    }

    #[must_use]
    pub const fn wire_version(self) -> u32 {
        match self {
            Self::V1 => QUIC_V1_VERSION,
            Self::V2 => QUIC_V2_VERSION,
        }
    }

    const fn initial_salt(self) -> &'static [u8; 20] {
        match self {
            Self::V1 => &QUIC_V1_INITIAL_SALT,
            Self::V2 => &QUIC_V2_INITIAL_SALT,
        }
    }

    const fn initial_packet_type(self) -> u8 {
        // RFC 9000 §17.2.2: v1 Initial = 0b00; RFC 9369 §3.2: v2 Initial = 0b01
        match self {
            Self::V1 => 0b00,
            Self::V2 => 0b01,
        }
    }

    const fn key_label(self) -> &'static [u8] {
        match self {
            Self::V1 => b"quic key",
            Self::V2 => b"quicv2 key",
        }
    }

    const fn iv_label(self) -> &'static [u8] {
        match self {
            Self::V1 => b"quic iv",
            Self::V2 => b"quicv2 iv",
        }
    }

    const fn hp_label(self) -> &'static [u8] {
        match self {
            Self::V1 => b"quic hp",
            Self::V2 => b"quicv2 hp",
        }
    }
}

/// 由 DCID 派生的客户端 Initial 保护密钥材料。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicInitialKeys {
    pub version: QuicVersion,
    pub client_initial_secret: [u8; 32],
    pub key: [u8; 16],
    pub iv: [u8; 12],
    pub hp: [u8; 16],
}

/// QUIC Initial 解析状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicInitialError {
    Incomplete,
    Malformed(&'static str),
    UnsupportedVersion(u32),
    NotInitialPacket,
    InsufficientKeyMaterial,
    CryptoFailed,
    BufferOverflow,
}

/// 喂入 QUIC UDP 数据报后的反馈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicFeedOutcome {
    /// 尚未收齐完整 TLS Handshake ClientHello（例如分片 CRYPTO）。
    NeedMoreData,
    /// 已收齐完整 ClientHello 并产出官方 JA4 `q` 前缀 + JA3。
    Captured(Box<IngressTlsInfo>),
    /// 遇到明确错误 / 不支持版本 / 非 Initial 包。
    Rejected(QuicInitialError),
}

struct FixedLen(usize);

impl KeyType for FixedLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// 按 RFC 9001 §5.2 / RFC 9369 §5.1 派生客户端 Initial 密钥材料。
///
/// # Errors
/// 当 HKDF 扩展失败时返回 [`QuicInitialError::CryptoFailed`]。
pub fn derive_client_initial_keys(
    version: QuicVersion,
    dcid: &[u8],
) -> Result<QuicInitialKeys, QuicInitialError> {
    let salt = Salt::new(HKDF_SHA256, version.initial_salt());
    let initial_secret = salt.extract(dcid);

    let mut client_initial_secret = [0u8; 32];
    hkdf_expand_label(&initial_secret, b"client in", &mut client_initial_secret)?;

    let client_prk = Prk::new_less_safe(HKDF_SHA256, &client_initial_secret);
    let mut key = [0u8; 16];
    let mut iv = [0u8; 12];
    let mut hp = [0u8; 16];
    hkdf_expand_label(&client_prk, version.key_label(), &mut key)?;
    hkdf_expand_label(&client_prk, version.iv_label(), &mut iv)?;
    hkdf_expand_label(&client_prk, version.hp_label(), &mut hp)?;

    Ok(QuicInitialKeys {
        version,
        client_initial_secret,
        key,
        iv,
        hp,
    })
}

fn hkdf_expand_label(prk: &Prk, label: &[u8], out: &mut [u8]) -> Result<(), QuicInitialError> {
    let out_len = u16::try_from(out.len()).map_err(|_| QuicInitialError::CryptoFailed)?;
    let full_label_len =
        u8::try_from(6usize + label.len()).map_err(|_| QuicInitialError::CryptoFailed)?;

    let mut info = Vec::with_capacity(2 + 1 + 6 + label.len() + 1);
    info.extend_from_slice(&out_len.to_be_bytes());
    info.push(full_label_len);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(0); // empty context

    let info_slices = [info.as_slice()];
    let okm = prk
        .expand(&info_slices, FixedLen(out.len()))
        .map_err(|_| QuicInitialError::CryptoFailed)?;
    okm.fill(out).map_err(|_| QuicInitialError::CryptoFailed)
}

/// 面向单条 QUIC 连接的有界 Initial CRYPTO 重组器。
#[derive(Debug)]
pub struct QuicInitialAssembler {
    buf: Vec<u8>,
    ranges: Vec<(usize, usize)>,
    largest_pn: u64,
    has_pn: bool,
    client_dcid: Option<Vec<u8>>,
    finished: Option<IngressTlsInfo>,
}

impl Default for QuicInitialAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl QuicInitialAssembler {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            ranges: Vec::new(),
            largest_pn: 0,
            has_pn: false,
            client_dcid: None,
            finished: None,
        }
    }

    /// 喂入一个可能包含 coalesced QUIC 包的 UDP 数据报，尝试解析/重组 ClientHello。
    pub fn feed_datagram(&mut self, datagram: &[u8], observed_at: u64) -> QuicFeedOutcome {
        if let Some(done) = &self.finished {
            return QuicFeedOutcome::Captured(Box::new(done.clone()));
        }
        if datagram.is_empty() {
            return QuicFeedOutcome::Rejected(QuicInitialError::Incomplete);
        }

        let mut offset = 0usize;
        let mut saw_initial = false;

        for _ in 0..MAX_COALESCED_PACKETS {
            if offset >= datagram.len() {
                break;
            }
            // RFC 9000 允许 UDP 末尾保留纯 PADDING 0x00（非标准包）
            if datagram[offset] == 0x00 && !saw_initial {
                return QuicFeedOutcome::Rejected(QuicInitialError::NotInitialPacket);
            }
            if datagram[offset] == 0x00 {
                break;
            }

            let slice = &datagram[offset..];
            match self.process_one_packet(slice) {
                Ok(consumed) => {
                    saw_initial = true;
                    offset = offset.saturating_add(consumed);
                }
                Err(QuicInitialError::NotInitialPacket) => {
                    if saw_initial {
                        // Coalesced datagram 里后面的 Handshake / 0-RTT 包对 Initial 采集无影响
                        break;
                    }
                    return QuicFeedOutcome::Rejected(QuicInitialError::NotInitialPacket);
                }
                Err(err) => {
                    return QuicFeedOutcome::Rejected(err);
                }
            }
        }

        if !saw_initial {
            return QuicFeedOutcome::Rejected(QuicInitialError::NotInitialPacket);
        }

        match self.try_extract_client_hello(observed_at) {
            Ok(Some(info)) => {
                self.finished = Some(info.clone());
                QuicFeedOutcome::Captured(Box::new(info))
            }
            Ok(None) => QuicFeedOutcome::NeedMoreData,
            Err(err) => QuicFeedOutcome::Rejected(err),
        }
    }

    /// 若超时或流中止时尚未收齐完整 ClientHello，给出真实观测状态。
    #[must_use]
    pub fn finalize_incomplete(&self, observed_at: u64) -> IngressTlsInfo {
        if let Some(done) = &self.finished {
            return done.clone();
        }
        status_info(TlsCaptureStatus::Incomplete, "quic_initial", observed_at)
    }

    fn process_one_packet(&mut self, packet: &[u8]) -> Result<usize, QuicInitialError> {
        if packet.len() < 7 {
            return Err(QuicInitialError::Incomplete);
        }
        let first_byte = packet[0];
        if (first_byte & 0x80) == 0 {
            return Err(QuicInitialError::NotInitialPacket);
        }
        let version_raw = u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]]);
        if version_raw == 0 {
            return Err(QuicInitialError::NotInitialPacket);
        }
        let version = QuicVersion::from_wire(version_raw)
            .ok_or(QuicInitialError::UnsupportedVersion(version_raw))?;

        if (first_byte & 0x40) == 0 {
            return Err(QuicInitialError::Malformed("fixed bit unset"));
        }
        let pkt_type = (first_byte >> 4) & 0x03;
        if pkt_type != version.initial_packet_type() {
            return Err(QuicInitialError::NotInitialPacket);
        }

        let mut pos = 5usize;
        let dcid_len = usize::from(*packet.get(pos).ok_or(QuicInitialError::Incomplete)?);
        pos += 1;
        if dcid_len > MAX_CID_LEN {
            return Err(QuicInitialError::Malformed("dcid length > 20"));
        }
        let dcid = packet
            .get(pos..pos + dcid_len)
            .ok_or(QuicInitialError::Incomplete)?;
        pos += dcid_len;

        let scid_len = usize::from(*packet.get(pos).ok_or(QuicInitialError::Incomplete)?);
        pos += 1;
        if scid_len > MAX_CID_LEN {
            return Err(QuicInitialError::Malformed("scid length > 20"));
        }
        if packet.len() < pos + scid_len {
            return Err(QuicInitialError::Incomplete);
        }
        pos += scid_len;

        let (token_len, tok_var_bytes) = decode_varint(&packet[pos..])?;
        pos += tok_var_bytes;
        let token_len_usize =
            usize::try_from(token_len).map_err(|_| QuicInitialError::Malformed("token len"))?;
        if packet.len() < pos + token_len_usize {
            return Err(QuicInitialError::Incomplete);
        }
        pos += token_len_usize;

        let (payload_len, len_var_bytes) = decode_varint(&packet[pos..])?;
        pos += len_var_bytes;
        let payload_len_usize =
            usize::try_from(payload_len).map_err(|_| QuicInitialError::Malformed("payload len"))?;

        let pn_offset = pos;
        let pkt_end = pn_offset
            .checked_add(payload_len_usize)
            .ok_or(QuicInitialError::Malformed("length overflow"))?;
        if packet.len() < pkt_end {
            return Err(QuicInitialError::Incomplete);
        }

        // RFC 9001 §5.4: sample = packet[pn_offset + 4 .. pn_offset + 4 + 16]
        let sample_offset = pn_offset + 4;
        if pkt_end < sample_offset + 16 {
            return Err(QuicInitialError::Malformed(
                "packet too short for HP sample",
            ));
        }

        let keys_dcid = match &self.client_dcid {
            Some(prev) => prev.as_slice(),
            None => {
                self.client_dcid = Some(dcid.to_vec());
                dcid
            }
        };
        let keys = derive_client_initial_keys(version, keys_dcid)?;

        let hp_key = HeaderProtectionKey::new(&AES_128, &keys.hp)
            .map_err(|_| QuicInitialError::CryptoFailed)?;
        let mask = hp_key
            .new_mask(&packet[sample_offset..sample_offset + 16])
            .map_err(|_| QuicInitialError::CryptoFailed)?;

        let unprotected_first = first_byte ^ (mask[0] & 0x0f);
        let pn_len = usize::from(unprotected_first & 0x03) + 1;
        if pn_offset + pn_len + 16 > pkt_end {
            return Err(QuicInitialError::Malformed(
                "packet too short for PN + AEAD tag",
            ));
        }

        let mut pn_bytes = [0u8; 4];
        let mut trunc_pn = 0u64;
        for i in 0..pn_len {
            let b = packet[pn_offset + i] ^ mask[1 + i];
            pn_bytes[i] = b;
            trunc_pn = (trunc_pn << 8) | u64::from(b);
        }

        let full_pn = if self.has_pn {
            decode_packet_number(self.largest_pn, trunc_pn, pn_len)
        } else {
            trunc_pn
        };
        if !self.has_pn || full_pn > self.largest_pn {
            self.largest_pn = full_pn;
            self.has_pn = true;
        }

        let mut aad = Vec::with_capacity(pn_offset + pn_len);
        aad.push(unprotected_first);
        aad.extend_from_slice(&packet[1..pn_offset]);
        aad.extend_from_slice(&pn_bytes[..pn_len]);

        let mut nonce_bytes = keys.iv;
        let pn_be = full_pn.to_be_bytes();
        for i in 0..8 {
            nonce_bytes[4 + i] ^= pn_be[i];
        }

        let aead_key = LessSafeKey::new(
            UnboundKey::new(&AES_128_GCM, &keys.key).map_err(|_| QuicInitialError::CryptoFailed)?,
        );
        let mut plaintext_buf = packet[pn_offset + pn_len..pkt_end].to_vec();
        let plaintext_len = aead_key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(&aad),
                &mut plaintext_buf,
            )
            .map_err(|_| QuicInitialError::CryptoFailed)?
            .len();

        self.parse_initial_frames(&plaintext_buf[..plaintext_len])?;
        Ok(pkt_end)
    }

    fn parse_initial_frames(&mut self, plaintext: &[u8]) -> Result<(), QuicInitialError> {
        let mut pos = 0usize;
        while pos < plaintext.len() {
            let (frame_type, ft_bytes) = decode_varint(&plaintext[pos..])?;
            pos += ft_bytes;
            match frame_type {
                // PADDING
                0x00 => {
                    while pos < plaintext.len() && plaintext[pos] == 0x00 {
                        pos += 1;
                    }
                }
                // PING
                0x01 => {}
                // ACK (with or without ECN counts)
                0x02 | 0x03 => {
                    let (_largest, b1) = decode_varint(&plaintext[pos..])?;
                    pos += b1;
                    let (_delay, b2) = decode_varint(&plaintext[pos..])?;
                    pos += b2;
                    let (range_count, b3) = decode_varint(&plaintext[pos..])?;
                    pos += b3;
                    let (_first_range, b4) = decode_varint(&plaintext[pos..])?;
                    pos += b4;
                    let ranges = usize::try_from(range_count)
                        .map_err(|_| QuicInitialError::Malformed("ack range count"))?;
                    for _ in 0..ranges {
                        let (_gap, g_b) = decode_varint(&plaintext[pos..])?;
                        pos += g_b;
                        let (_ack_len, a_b) = decode_varint(&plaintext[pos..])?;
                        pos += a_b;
                    }
                    if frame_type == 0x03 {
                        for _ in 0..3 {
                            let (_ecn, e_b) = decode_varint(&plaintext[pos..])?;
                            pos += e_b;
                        }
                    }
                }
                // CRYPTO
                0x06 => {
                    let (stream_offset, o_b) = decode_varint(&plaintext[pos..])?;
                    pos += o_b;
                    let (len, l_b) = decode_varint(&plaintext[pos..])?;
                    pos += l_b;
                    let off_usize = usize::try_from(stream_offset)
                        .map_err(|_| QuicInitialError::BufferOverflow)?;
                    let len_usize =
                        usize::try_from(len).map_err(|_| QuicInitialError::BufferOverflow)?;
                    if plaintext.len() < pos + len_usize {
                        return Err(QuicInitialError::Malformed("truncated CRYPTO frame"));
                    }
                    self.insert_crypto_chunk(off_usize, &plaintext[pos..pos + len_usize])?;
                    pos += len_usize;
                }
                // CONNECTION_CLOSE (transport/app)
                0x1c | 0x1d => {
                    let (_err_code, eb) = decode_varint(&plaintext[pos..])?;
                    pos += eb;
                    if frame_type == 0x1c {
                        let (_ft, fb) = decode_varint(&plaintext[pos..])?;
                        pos += fb;
                    }
                    let (reason_len, rb) = decode_varint(&plaintext[pos..])?;
                    pos += rb;
                    let reason_usize = usize::try_from(reason_len)
                        .map_err(|_| QuicInitialError::Malformed("close reason len"))?;
                    if plaintext.len() < pos + reason_usize {
                        return Err(QuicInitialError::Malformed("truncated CLOSE frame"));
                    }
                    pos += reason_usize;
                }
                _ => {
                    return Err(QuicInitialError::Malformed("unexpected frame in Initial"));
                }
            }
        }
        Ok(())
    }

    fn insert_crypto_chunk(&mut self, offset: usize, chunk: &[u8]) -> Result<(), QuicInitialError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(chunk.len())
            .ok_or(QuicInitialError::BufferOverflow)?;
        if end > MAX_CRYPTO_STREAM_BYTES {
            return Err(QuicInitialError::BufferOverflow);
        }
        if end > self.buf.len() {
            self.buf.resize(end, 0);
        }
        self.buf[offset..end].copy_from_slice(chunk);

        self.ranges.push((offset, end));
        self.ranges.sort_by_key(|&(start, _)| start);
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.ranges.len());
        for (start, finish) in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(finish);
                continue;
            }
            merged.push((start, finish));
        }
        self.ranges = merged;
        Ok(())
    }

    fn contiguous_prefix_len(&self) -> usize {
        match self.ranges.first() {
            Some(&(0, end)) => end,
            _ => 0,
        }
    }

    fn try_extract_client_hello(
        &self,
        observed_at: u64,
    ) -> Result<Option<IngressTlsInfo>, QuicInitialError> {
        let avail = self.contiguous_prefix_len();
        if avail < 4 {
            return Ok(None);
        }
        if self.buf[0] != 0x01 {
            return Err(QuicInitialError::Malformed(
                "expected TLS ClientHello (0x01)",
            ));
        }
        let hs_len = ((usize::from(self.buf[1])) << 16)
            | ((usize::from(self.buf[2])) << 8)
            | usize::from(self.buf[3]);
        let total = 4usize
            .checked_add(hs_len)
            .ok_or(QuicInitialError::BufferOverflow)?;
        if total > MAX_CRYPTO_STREAM_BYTES {
            return Err(QuicInitialError::BufferOverflow);
        }
        if avail < total {
            return Ok(None);
        }
        Ok(Some(parse_handshake_client_hello(
            &self.buf[..total],
            true,
            "quic_initial",
            observed_at,
        )))
    }
}

/// 便捷单包入口：从单个 UDP 数据报直接解析 QUIC Initial ClientHello 并输出 JA4 (`q...`) 与 JA3。
#[must_use]
pub fn parse_quic_initial_datagram(datagram: &[u8], observed_at: u64) -> IngressTlsInfo {
    let mut asm = QuicInitialAssembler::new();
    match asm.feed_datagram(datagram, observed_at) {
        QuicFeedOutcome::Captured(info) => *info,
        QuicFeedOutcome::NeedMoreData | QuicFeedOutcome::Rejected(QuicInitialError::Incomplete) => {
            status_info(TlsCaptureStatus::Incomplete, "quic_initial", observed_at)
        }
        QuicFeedOutcome::Rejected(QuicInitialError::UnsupportedVersion(_)) => {
            status_info(TlsCaptureStatus::Unsupported, "quic_initial", observed_at)
        }
        QuicFeedOutcome::Rejected(QuicInitialError::NotInitialPacket) => {
            status_info(TlsCaptureStatus::NotTls, "quic_initial", observed_at)
        }
        QuicFeedOutcome::Rejected(
            QuicInitialError::Malformed(_)
            | QuicInitialError::CryptoFailed
            | QuicInitialError::BufferOverflow
            | QuicInitialError::InsufficientKeyMaterial,
        ) => status_info(TlsCaptureStatus::Malformed, "quic_initial", observed_at),
    }
}

/// 分离式 QUIC 检查输出（明确区分指纹提取状态与仅安全透传状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicInspectionOutcome {
    /// `"captured"` | `"incomplete"` | `"parse_failed"` | `"unsupported_version"` | `"insufficient_key_material"`
    pub fingerprint_status: String,
    /// 恒为 `"passthrough_only"`（明确不提供 HTTP/3 MITM 解密）。
    pub mitm_status: String,
    pub quic_version: Option<String>,
    pub quic_version_raw: Option<u32>,
    pub ingress_tls: IngressTlsInfo,
    pub detail: Option<String>,
}

/// 轻量只读检查单个 UDP 数据报头部的 QUIC 版本与包类型（不解密载荷）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicHeaderProbe {
    pub version_raw: Option<u32>,
    pub version_label: Option<String>,
    pub is_long_header: bool,
    pub is_initial: bool,
    pub is_quic_protected_non_initial: bool,
}

#[must_use]
pub fn inspect_packet_header(datagram: &[u8]) -> QuicHeaderProbe {
    let Some(&first) = datagram.first() else {
        return QuicHeaderProbe {
            version_raw: None,
            version_label: None,
            is_long_header: false,
            is_initial: false,
            is_quic_protected_non_initial: false,
        };
    };
    let is_long = (first & 0x80) != 0;
    if !is_long {
        let fixed_set = (first & 0x40) != 0;
        return QuicHeaderProbe {
            version_raw: None,
            version_label: None,
            is_long_header: false,
            is_initial: false,
            is_quic_protected_non_initial: fixed_set && datagram.len() >= 8,
        };
    }
    if datagram.len() < 5 {
        return QuicHeaderProbe {
            version_raw: None,
            version_label: None,
            is_long_header: true,
            is_initial: false,
            is_quic_protected_non_initial: false,
        };
    }
    let version_raw = u32::from_be_bytes([datagram[1], datagram[2], datagram[3], datagram[4]]);
    let version = QuicVersion::from_wire(version_raw);
    let version_label = match version {
        Some(QuicVersion::V1) => Some("v1".to_string()),
        Some(QuicVersion::V2) => Some("v2".to_string()),
        None if version_raw == 0 => Some("version_negotiation".to_string()),
        None => Some(format!("0x{version_raw:08x}")),
    };
    let pkt_type = (first >> 4) & 0x03;
    let is_initial =
        version.is_some_and(|v| (first & 0x40) != 0 && pkt_type == v.initial_packet_type());
    let is_quic_protected_non_initial = version.is_some() && (first & 0x40) != 0 && !is_initial;
    QuicHeaderProbe {
        version_raw: Some(version_raw),
        version_label,
        is_long_header: true,
        is_initial,
        is_quic_protected_non_initial,
    }
}

/// 针对一组（单包或多包乱序）QUIC UDP 数据报执行解密分类与 JA4 `q...` 提取。
#[must_use]
pub fn inspect_quic_datagrams(datagrams: &[&[u8]], observed_at: u64) -> QuicInspectionOutcome {
    const MITM_STATUS: &str = "passthrough_only";
    if datagrams.is_empty() {
        return QuicInspectionOutcome {
            fingerprint_status: "incomplete".to_string(),
            mitm_status: MITM_STATUS.to_string(),
            quic_version: None,
            quic_version_raw: None,
            ingress_tls: status_info(TlsCaptureStatus::Incomplete, "quic_initial", observed_at),
            detail: Some("no datagrams provided".to_string()),
        };
    }
    let mut asm = QuicInitialAssembler::new();
    let mut header_probe = inspect_packet_header(datagrams[0]);
    let mut last_outcome = QuicFeedOutcome::NeedMoreData;
    for dgram in datagrams {
        let probe = inspect_packet_header(dgram);
        if header_probe.version_raw.is_none() || probe.is_initial {
            header_probe = probe;
        }
        last_outcome = asm.feed_datagram(dgram, observed_at);
        if matches!(last_outcome, QuicFeedOutcome::Captured(_)) {
            break;
        }
    }
    classify_feed_outcome(&last_outcome, &header_probe, observed_at)
}

/// 将单步 [`QuicFeedOutcome`] 与包头探测映射为面向观测/UI 的分类结论。
#[must_use]
pub fn classify_feed_outcome(
    outcome: &QuicFeedOutcome,
    header_probe: &QuicHeaderProbe,
    observed_at: u64,
) -> QuicInspectionOutcome {
    const MITM_STATUS: &str = "passthrough_only";
    match outcome {
        QuicFeedOutcome::Captured(info) => QuicInspectionOutcome {
            fingerprint_status: "captured".to_string(),
            mitm_status: MITM_STATUS.to_string(),
            quic_version: header_probe.version_label.clone(),
            quic_version_raw: header_probe.version_raw,
            ingress_tls: (**info).clone(),
            detail: None,
        },
        QuicFeedOutcome::NeedMoreData | QuicFeedOutcome::Rejected(QuicInitialError::Incomplete) => {
            QuicInspectionOutcome {
                fingerprint_status: "incomplete".to_string(),
                mitm_status: MITM_STATUS.to_string(),
                quic_version: header_probe.version_label.clone(),
                quic_version_raw: header_probe.version_raw,
                ingress_tls: status_info(TlsCaptureStatus::Incomplete, "quic_initial", observed_at),
                detail: Some("awaiting additional QUIC CRYPTO frames to complete ClientHello".to_string()),
            }
        }
        QuicFeedOutcome::Rejected(QuicInitialError::UnsupportedVersion(ver)) => {
            QuicInspectionOutcome {
                fingerprint_status: "unsupported_version".to_string(),
                mitm_status: MITM_STATUS.to_string(),
                quic_version: Some(format!("0x{ver:08x}")),
                quic_version_raw: Some(*ver),
                ingress_tls: status_info(TlsCaptureStatus::Unsupported, "quic_initial", observed_at),
                detail: Some(format!(
                    "QUIC wire version 0x{ver:08x} unsupported (only RFC 9001 v1 & RFC 9369 v2 Initial salts are supported)"
                )),
            }
        }
        QuicFeedOutcome::Rejected(QuicInitialError::InsufficientKeyMaterial) => {
            QuicInspectionOutcome {
                fingerprint_status: "insufficient_key_material".to_string(),
                mitm_status: MITM_STATUS.to_string(),
                quic_version: header_probe.version_label.clone(),
                quic_version_raw: header_probe.version_raw,
                ingress_tls: status_info(TlsCaptureStatus::Unsupported, "quic_initial", observed_at),
                detail: Some(
                    "QUIC packet uses non-Initial traffic keys not derivable from Initial salt; safe passthrough only".to_string(),
                ),
            }
        }
        QuicFeedOutcome::Rejected(QuicInitialError::NotInitialPacket) => {
            if header_probe.is_quic_protected_non_initial {
                QuicInspectionOutcome {
                    fingerprint_status: "insufficient_key_material".to_string(),
                    mitm_status: MITM_STATUS.to_string(),
                    quic_version: header_probe.version_label.clone(),
                    quic_version_raw: header_probe.version_raw,
                    ingress_tls: status_info(TlsCaptureStatus::Unsupported, "quic_initial", observed_at),
                    detail: Some(
                        "QUIC Handshake/0-RTT/1-RTT packet cannot be decrypted without TLS keylog; safe passthrough only".to_string(),
                    ),
                }
            } else {
                QuicInspectionOutcome {
                    fingerprint_status: "parse_failed".to_string(),
                    mitm_status: MITM_STATUS.to_string(),
                    quic_version: header_probe.version_label.clone(),
                    quic_version_raw: header_probe.version_raw,
                    ingress_tls: status_info(TlsCaptureStatus::NotTls, "quic_initial", observed_at),
                    detail: Some("not a QUIC Initial packet".to_string()),
                }
            }
        }
        QuicFeedOutcome::Rejected(QuicInitialError::Malformed(why)) => QuicInspectionOutcome {
            fingerprint_status: "parse_failed".to_string(),
            mitm_status: MITM_STATUS.to_string(),
            quic_version: header_probe.version_label.clone(),
            quic_version_raw: header_probe.version_raw,
            ingress_tls: status_info(TlsCaptureStatus::Malformed, "quic_initial", observed_at),
            detail: Some(format!("malformed QUIC Initial: {why}")),
        },
        QuicFeedOutcome::Rejected(QuicInitialError::CryptoFailed) => QuicInspectionOutcome {
            fingerprint_status: "parse_failed".to_string(),
            mitm_status: MITM_STATUS.to_string(),
            quic_version: header_probe.version_label.clone(),
            quic_version_raw: header_probe.version_raw,
            ingress_tls: status_info(TlsCaptureStatus::Malformed, "quic_initial", observed_at),
            detail: Some("QUIC Initial AEAD / Header Protection verification failed".to_string()),
        },
        QuicFeedOutcome::Rejected(QuicInitialError::BufferOverflow) => QuicInspectionOutcome {
            fingerprint_status: "parse_failed".to_string(),
            mitm_status: MITM_STATUS.to_string(),
            quic_version: header_probe.version_label.clone(),
            quic_version_raw: header_probe.version_raw,
            ingress_tls: status_info(TlsCaptureStatus::Malformed, "quic_initial", observed_at),
            detail: Some("QUIC Initial CRYPTO reassembly buffer exceeded 16 KiB cap".to_string()),
        },
    }
}

/// 当前运行期 QUIC Initial 采集真实能力声明（绝不虚报未挂载的实时 UDP 抓包）。
#[must_use]
pub fn current_runtime_quic_capability() -> QuicCaptureCapability {
    QuicCaptureCapability {
        status: "unobservable".to_string(),
        parser_ready: true,
        live_capture_active: false,
        reason: "当前代理前端与 MITM 网关仅监听本机 TCP 端口，未介入实时 UDP/QUIC 转发；解耦版 RFC 9001/9369 QUIC Initial 解密与 JA4 q 前缀解析器已就绪。".to_string(),
        fingerprint_status: Some("parser_ready_unmounted".to_string()),
        mitm_status: Some("passthrough_only_http3_mitm_unsupported".to_string()),
        listen_addr: None,
    }
}

/// 返回含活跃 UDP 观测/透传中继状态的真实 QUIC 能力声明（严格区分指纹识别与 HTTP/3 MITM）。
#[must_use]
pub fn live_runtime_quic_capability(listen_addr: Option<String>) -> QuicCaptureCapability {
    let active = listen_addr.is_some();
    QuicCaptureCapability {
        status: if active {
            "observing_udp_passthrough".to_string()
        } else {
            "parser_ready".to_string()
        },
        parser_ready: true,
        live_capture_active: active,
        reason: if let Some(addr) = &listen_addr {
            format!(
                "UDP QUIC 透传观测已在 {addr} 挂载：可解密 RFC 9001/9369 Initial 并计算 JA4 q 指纹；HTTP/3 MITM 明确不支持，一律安全透传。"
            )
        } else {
            "RFC 9001/9369 QUIC Initial 解密与 JA4 q 指纹解析就绪（支持 UDP 中继与样本检视）；HTTP/3 完整 MITM 明确不支持，一律安全透传。".to_string()
        },
        fingerprint_status: Some(if active {
            "supported_live".to_string()
        } else {
            "supported_offline_and_udp_relay".to_string()
        }),
        mitm_status: Some("passthrough_only_http3_mitm_unsupported".to_string()),
        listen_addr,
    }
}

fn status_info(status: TlsCaptureStatus, capture_point: &str, observed_at: u64) -> IngressTlsInfo {
    IngressTlsInfo {
        ja3: None,
        ja3_raw: None,
        ja4: None,
        alpn: None,
        sni_present: None,
        tls_version: None,
        transport: Some("quic".to_string()),
        capture_status: status.as_str().to_string(),
        capture_point: capture_point.to_string(),
        observed_at: Some(observed_at),
        parser_version: Some(crate::tls_fingerprint::PARSER_VERSION.to_string()),
    }
}

fn decode_varint(bytes: &[u8]) -> Result<(u64, usize), QuicInitialError> {
    let first = *bytes.first().ok_or(QuicInitialError::Incomplete)?;
    let prefix = first >> 6;
    let len = 1usize << prefix;
    if bytes.len() < len {
        return Err(QuicInitialError::Incomplete);
    }
    let mut val = u64::from(first & 0x3f);
    for &b in &bytes[1..len] {
        val = (val << 8) | u64::from(b);
    }
    Ok((val, len))
}

fn decode_packet_number(largest_pn: u64, truncated_pn: u64, pn_len: usize) -> u64 {
    let pn_nbits = min(pn_len * 8, 32) as u32;
    let expected_pn = largest_pn.wrapping_add(1);
    let pn_win = 1u64 << pn_nbits;
    let pn_hwin = pn_win >> 1;
    let pn_mask = pn_win - 1;
    let candidate_pn = (expected_pn & !pn_mask) | truncated_pn;
    if candidate_pn.wrapping_add(pn_hwin) <= expected_pn && candidate_pn < (1u64 << 62) - pn_win {
        candidate_pn + pn_win
    } else if candidate_pn > expected_pn.wrapping_add(pn_hwin) && candidate_pn >= pn_win {
        candidate_pn - pn_win
    } else {
        candidate_pn
    }
}

fn encode_varint_bytes(val: u64, out: &mut Vec<u8>) {
    if val < 64 {
        out.push(val as u8);
    } else if val < 16_384 {
        let v = (val as u16) | 0x4000;
        out.extend_from_slice(&v.to_be_bytes());
    } else if val < 1_073_741_824 {
        let v = (val as u32) | 0x8000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        let v = val | 0xc000_0000_0000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// 构造真实 TLS 1.3 ClientHello Handshake 报文（供 QUIC CRYPTO 测试样本与验证夹具使用）。
#[must_use]
pub fn build_sample_quic_tls_client_hello(sni: &str, alpn: &str) -> Vec<u8> {
    let mut exts = Vec::new();
    {
        let host = sni.as_bytes();
        let list_len = (1 + 2 + host.len()) as u16;
        let ext_len = 2 + list_len;
        exts.extend_from_slice(&0x0000u16.to_be_bytes());
        exts.extend_from_slice(&ext_len.to_be_bytes());
        exts.extend_from_slice(&list_len.to_be_bytes());
        exts.push(0x00);
        exts.extend_from_slice(&(host.len() as u16).to_be_bytes());
        exts.extend_from_slice(host);
    }
    exts.extend_from_slice(&[0x00, 0x0a, 0x00, 0x06, 0x00, 0x04, 0x00, 0x1d, 0x00, 0x17]);
    exts.extend_from_slice(&[0x00, 0x0d, 0x00, 0x04, 0x00, 0x02, 0x04, 0x03]);
    {
        let ab = alpn.as_bytes();
        let list_len = (1 + ab.len()) as u16;
        let ext_len = 2 + list_len;
        exts.extend_from_slice(&0x0010u16.to_be_bytes());
        exts.extend_from_slice(&ext_len.to_be_bytes());
        exts.extend_from_slice(&list_len.to_be_bytes());
        exts.push(ab.len() as u8);
        exts.extend_from_slice(ab);
    }
    exts.extend_from_slice(&[0x00, 0x2b, 0x00, 0x03, 0x02, 0x03, 0x04]);

    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]);
    body.extend_from_slice(&[0x11; 32]);
    body.push(0x00);
    body.extend_from_slice(&[0x00, 0x04, 0x13, 0x01, 0x13, 0x02]);
    body.extend_from_slice(&[0x01, 0x00]);
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    let hs_len = body.len();
    let mut msg = Vec::with_capacity(4 + hs_len);
    msg.push(0x01);
    msg.push(((hs_len >> 16) & 0xff) as u8);
    msg.push(((hs_len >> 8) & 0xff) as u8);
    msg.push((hs_len & 0xff) as u8);
    msg.extend_from_slice(&body);
    msg
}

/// 按 RFC 9001 (v1) / RFC 9369 (v2) 加密封包真实 QUIC Initial UDP 数据报（用于集成测试与检视验证）。
#[must_use]
pub fn seal_quic_initial_packet_fixture(
    version: QuicVersion,
    dcid: &[u8],
    pn: u64,
    crypto_chunks: &[(usize, &[u8])],
    pad_to_min_bytes: usize,
) -> Vec<u8> {
    let keys = derive_client_initial_keys(version, dcid).expect("derive");

    let mut plaintext = Vec::new();
    for &(offset, chunk) in crypto_chunks {
        plaintext.push(0x06);
        encode_varint_bytes(offset as u64, &mut plaintext);
        encode_varint_bytes(chunk.len() as u64, &mut plaintext);
        plaintext.extend_from_slice(chunk);
    }
    let pn_bytes = [(pn & 0xff) as u8];
    let mut hdr = Vec::new();
    let first_unprotected = 0xc0 | (version.initial_packet_type() << 4);
    hdr.push(first_unprotected);
    hdr.extend_from_slice(&version.wire_version().to_be_bytes());
    hdr.push(dcid.len() as u8);
    hdr.extend_from_slice(dcid);
    hdr.push(0x00);
    encode_varint_bytes(0, &mut hdr);
    let min_plaintext = 20usize;
    while plaintext.len() < min_plaintext
        || hdr.len() + 2 + pn_bytes.len() + plaintext.len() + 16 < pad_to_min_bytes
    {
        plaintext.push(0x00);
    }
    let payload_len = (pn_bytes.len() + plaintext.len() + 16) as u64;
    encode_varint_bytes(payload_len, &mut hdr);
    let pn_offset = hdr.len();
    hdr.extend_from_slice(&pn_bytes);

    let mut nonce_bytes = keys.iv;
    let pn_be = pn.to_be_bytes();
    for i in 0..8 {
        nonce_bytes[4 + i] ^= pn_be[i];
    }
    let aead = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &keys.key).unwrap());
    let mut payload = plaintext;
    aead.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(&hdr),
        &mut payload,
    )
    .expect("seal");

    let mut packet = hdr;
    packet.extend_from_slice(&payload);

    let hp_key = HeaderProtectionKey::new(&AES_128, &keys.hp).unwrap();
    let mask = hp_key
        .new_mask(&packet[pn_offset + 4..pn_offset + 20])
        .expect("mask");
    packet[0] ^= mask[0] & 0x0f;
    packet[pn_offset] ^= mask[1];
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2));
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
            .collect()
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    fn sample_tls_client_hello(sni: &str, alpn: &str) -> Vec<u8> {
        build_sample_quic_tls_client_hello(sni, alpn)
    }

    fn seal_quic_initial_packet(
        version: QuicVersion,
        dcid: &[u8],
        pn: u64,
        crypto_chunks: &[(usize, &[u8])],
        pad_to_min_bytes: usize,
    ) -> Vec<u8> {
        seal_quic_initial_packet_fixture(version, dcid, pn, crypto_chunks, pad_to_min_bytes)
    }

    #[test]
    fn rfc9001_v1_and_rfc9369_v2_initial_key_derivation_match_official_vectors() {
        let dcid = hex_decode("8394c8f03e515708");

        // RFC 9001 Appendix A.1 (QUIC v1)
        let v1 = derive_client_initial_keys(QuicVersion::V1, &dcid).expect("v1 keys");
        assert_eq!(
            hex_encode(&v1.client_initial_secret),
            "c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea"
        );
        assert_eq!(hex_encode(&v1.key), "1f369613dd76d5467730efcbe3b1a22d");
        assert_eq!(hex_encode(&v1.iv), "fa044b2f42a3fd3b46fb255c");
        assert_eq!(hex_encode(&v1.hp), "9f50449e04a0e810283a1e9933adedd2");

        // RFC 9369 Appendix A.2 (QUIC v2)
        let v2 = derive_client_initial_keys(QuicVersion::V2, &dcid).expect("v2 keys");
        assert_eq!(
            hex_encode(&v2.client_initial_secret),
            "14ec9d6eb9fd7af83bf5a668bc17a7e283766aade7ecd0891f70f9ff7f4bf47b"
        );
        assert_eq!(hex_encode(&v2.key), "8b1a0bc121284290a29e0971b5cd045d");
        assert_eq!(hex_encode(&v2.iv), "91f73e2351d8fa91660e909f");
        assert_eq!(hex_encode(&v2.hp), "45b95e15235d6f45a6b19cbcb0294ba9");
    }

    #[test]
    fn quic_v1_and_v2_single_and_fragmented_initial_produce_ja4_q_prefix() {
        let dcid = hex_decode("8394c8f03e515708");
        let ch = sample_tls_client_hello("api.anthropic.com", "h3");

        // 1. QUIC v1 单包解密并计算 JA4 (q 前缀 + h3 ALPN)
        let pkt_v1 = seal_quic_initial_packet(QuicVersion::V1, &dcid, 2, &[(0, &ch)], 1200);
        let res_v1 = parse_quic_initial_datagram(&pkt_v1, 1_795_450_000_000);
        assert_eq!(res_v1.capture_status, "captured");
        assert_eq!(res_v1.capture_point, "quic_initial");
        assert_eq!(res_v1.transport.as_deref(), Some("quic"));
        assert_eq!(res_v1.alpn.as_deref(), Some("h3"));
        assert_eq!(res_v1.sni_present, Some(true));
        let ja4_v1 = res_v1.ja4.as_deref().expect("v1 ja4");
        assert!(
            ja4_v1.starts_with("q13d"),
            "expected q13d* JA4, got {ja4_v1}"
        );
        assert!(res_v1.ja3.is_some());

        // 2. QUIC v2 (0x6b3343cf) 单包解密并得到一致 JA4/JA3
        let pkt_v2 = seal_quic_initial_packet(QuicVersion::V2, &dcid, 0, &[(0, &ch)], 1200);
        let res_v2 = parse_quic_initial_datagram(&pkt_v2, 1_795_450_000_001);
        assert_eq!(res_v2.capture_status, "captured");
        assert_eq!(res_v2.ja4.as_deref(), Some(ja4_v1));
        assert_eq!(res_v2.ja3, res_v1.ja3);

        // 3. 多包乱序 CRYPTO 分片重组还原完整 ClientHello
        let split = ch.len() / 2;
        let pkt_part2 =
            seal_quic_initial_packet(QuicVersion::V1, &dcid, 1, &[(split, &ch[split..])], 600);
        let pkt_part1 =
            seal_quic_initial_packet(QuicVersion::V1, &dcid, 0, &[(0, &ch[..split])], 600);
        let mut asm = QuicInitialAssembler::new();
        assert_eq!(
            asm.feed_datagram(&pkt_part2, 10),
            QuicFeedOutcome::NeedMoreData
        );
        match asm.feed_datagram(&pkt_part1, 11) {
            QuicFeedOutcome::Captured(info) => {
                assert_eq!(info.ja4.as_deref(), Some(ja4_v1));
                assert_eq!(info.ja3, res_v1.ja3);
            }
            other => panic!("expected Captured after second fragment, got {other:?}"),
        }
    }

    #[test]
    fn malformed_unsupported_and_non_initial_packets_degrade_without_panicking() {
        // 截断包 -> incomplete
        let short = [0xc0, 0x00, 0x00, 0x00, 0x01];
        assert_eq!(
            parse_quic_initial_datagram(&short, 1).capture_status,
            "incomplete"
        );

        // 未知 QUIC 版本 -> unsupported
        let mut bad_ver = vec![0xc0, 0xde, 0xad, 0xbe, 0xef, 0x08];
        bad_ver.extend_from_slice(&[0u8; 32]);
        assert_eq!(
            parse_quic_initial_datagram(&bad_ver, 1).capture_status,
            "unsupported"
        );

        // Short Header (非 Long Header) -> not_tls
        let short_hdr = [0x40, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        assert_eq!(
            parse_quic_initial_datagram(&short_hdr, 1).capture_status,
            "not_tls"
        );

        // 篡改密文或 tag 的 v1 Initial -> malformed (AES-GCM 认证失败)
        let dcid = hex_decode("8394c8f03e515708");
        let ch = sample_tls_client_hello("api.openai.com", "h3");
        let mut tampered = seal_quic_initial_packet(QuicVersion::V1, &dcid, 0, &[(0, &ch)], 1200);
        let last = tampered.len() - 1;
        tampered[last] ^= 0xff;
        assert_eq!(
            parse_quic_initial_datagram(&tampered, 1).capture_status,
            "malformed"
        );

        // 能力声明如实报告 unobservable
        let cap = current_runtime_quic_capability();
        assert_eq!(cap.status, "unobservable");
        assert!(cap.parser_ready);
        assert!(!cap.live_capture_active);
    }

    #[test]
    fn stage08_inspect_quic_datagrams_classifies_all_states_and_keeps_passthrough_status() {
        let dcid = hex_decode("8394c8f03e515708");
        let ch = sample_tls_client_hello("api.anthropic.com", "h3");

        // 1. v1 & v2 captured + passthrough_only
        let v1_pkt = seal_quic_initial_packet(QuicVersion::V1, &dcid, 0, &[(0, &ch)], 1200);
        let out_v1 = inspect_quic_datagrams(&[&v1_pkt], 100);
        assert_eq!(out_v1.fingerprint_status, "captured");
        assert_eq!(out_v1.mitm_status, "passthrough_only");
        assert_eq!(out_v1.quic_version.as_deref(), Some("v1"));
        assert!(
            out_v1
                .ingress_tls
                .ja4
                .as_deref()
                .is_some_and(|s| s.starts_with("q13d"))
        );

        let v2_pkt = seal_quic_initial_packet(QuicVersion::V2, &dcid, 0, &[(0, &ch)], 1200);
        let out_v2 = inspect_quic_datagrams(&[&v2_pkt], 101);
        assert_eq!(out_v2.fingerprint_status, "captured");
        assert_eq!(out_v2.mitm_status, "passthrough_only");
        assert_eq!(out_v2.quic_version.as_deref(), Some("v2"));
        assert_eq!(out_v2.ingress_tls.ja4, out_v1.ingress_tls.ja4);

        // 2. Fragmented out-of-order ClientHello across 2 datagrams -> captured
        let split = ch.len() / 2;
        let p2 = seal_quic_initial_packet(QuicVersion::V1, &dcid, 1, &[(split, &ch[split..])], 600);
        let p1 = seal_quic_initial_packet(QuicVersion::V1, &dcid, 0, &[(0, &ch[..split])], 600);
        let incomplete = inspect_quic_datagrams(&[&p2], 102);
        assert_eq!(incomplete.fingerprint_status, "incomplete");
        assert_eq!(incomplete.mitm_status, "passthrough_only");
        let reassembled = inspect_quic_datagrams(&[&p2, &p1], 103);
        assert_eq!(reassembled.fingerprint_status, "captured");
        assert_eq!(reassembled.ingress_tls.ja4, out_v1.ingress_tls.ja4);

        // 3. Unsupported QUIC draft version (0xff00001d) -> unsupported_version
        let mut draft = vec![0xc0, 0xff, 0x00, 0x00, 0x1d, 0x08];
        draft.extend_from_slice(&[0u8; 32]);
        let out_unsup = inspect_quic_datagrams(&[&draft], 104);
        assert_eq!(out_unsup.fingerprint_status, "unsupported_version");
        assert_eq!(out_unsup.mitm_status, "passthrough_only");

        // 4. Valid QUIC Handshake / Short Header -> insufficient_key_material
        let handshake_v1 = [
            0xe0, 0x00, 0x00, 0x00, 0x01, 0x04, 1, 2, 3, 4, 0, 10, 0, 0, 0, 0,
        ];
        let out_hs = inspect_quic_datagrams(&[&handshake_v1], 105);
        assert_eq!(out_hs.fingerprint_status, "insufficient_key_material");
        assert_eq!(out_hs.mitm_status, "passthrough_only");

        let short_hdr = [0x40, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let out_short = inspect_quic_datagrams(&[&short_hdr], 106);
        assert_eq!(out_short.fingerprint_status, "insufficient_key_material");
        assert_eq!(out_short.mitm_status, "passthrough_only");

        // 5. Corrupted AEAD packet -> parse_failed
        let mut bad = v1_pkt.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        let out_bad = inspect_quic_datagrams(&[&bad], 107);
        assert_eq!(out_bad.fingerprint_status, "parse_failed");
        assert_eq!(out_bad.mitm_status, "passthrough_only");

        let live_cap = live_runtime_quic_capability(Some("127.0.0.1:4443".into()));
        assert!(live_cap.live_capture_active);
        assert_eq!(
            live_cap.fingerprint_status.as_deref(),
            Some("supported_live")
        );
        assert_eq!(
            live_cap.mitm_status.as_deref(),
            Some("passthrough_only_http3_mitm_unsupported")
        );
    }
}
