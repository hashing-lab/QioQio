//! Zero-knowledge End-to-End Encryption (E2EE) channel for untrusted Relay transport.
//!
//! Uses `ring` (zero `unsafe` code):
//! - Key exchange: X25519 ECDH (`ring::agreement::X25519`)
//! - Key derivation: HKDF-SHA256 deriving independent directional 256-bit keys (`Host -> Client`
//!   and `Client -> Host`) bound to `room_id`
//! - AEAD: AES-256-GCM with monotonic 64-bit sequence nonces and AAD binding (`room_id || sender || seq`),
//!   preventing ciphertext tampering, reflection, and replay attacks.

use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::error::{DaemonError, DaemonResult};

/// Wire version for [`E2eeEnvelope`].
pub const E2EE_VERSION: u8 = 1;

/// Endpoint role determining directional AEAD keys and nonce domain separation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum E2eeRole {
    Host,
    Client,
}

impl E2eeRole {
    const fn domain_byte(self) -> u8 {
        match self {
            Self::Host => 0x01,
            Self::Client => 0x02,
        }
    }

    const fn peer(self) -> Self {
        match self {
            Self::Host => Self::Client,
            Self::Client => Self::Host,
        }
    }
}

/// Opaque relay frame carrying authenticated ciphertext (Relay sees zero plaintext).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct E2eeEnvelope {
    pub version: u8,
    pub room_id: String,
    pub sender: E2eeRole,
    pub seq: u64,
    pub ciphertext_b64: String,
}

/// Ephemeral X25519 keypair generated during QR/Relay session establishment.
pub struct E2eeKeypair {
    private: EphemeralPrivateKey,
    public_bytes: [u8; 32],
}

impl E2eeKeypair {
    /// Generates a fresh X25519 keypair from OS CSPRNG.
    pub fn generate() -> DaemonResult<Self> {
        let rng = SystemRandom::new();
        let private = EphemeralPrivateKey::generate(&X25519, &rng)
            .map_err(|_| DaemonError::Backend("failed generating X25519 keypair".to_owned()))?;
        let pub_key = private
            .compute_public_key()
            .map_err(|_| DaemonError::Backend("failed computing X25519 public key".to_owned()))?;
        let public_bytes: [u8; 32] = pub_key
            .as_ref()
            .try_into()
            .map_err(|_| DaemonError::Protocol("unexpected X25519 public key length".to_owned()))?;
        Ok(Self {
            private,
            public_bytes,
        })
    }

    #[must_use]
    pub fn public_bytes(&self) -> &[u8; 32] {
        &self.public_bytes
    }

    #[must_use]
    pub fn public_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.public_bytes)
    }

    /// Completes X25519 ECDH with `peer_public_b64` and derives a directional [`E2eeChannel`].
    pub fn derive_channel_from_b64(
        self,
        peer_public_b64: &str,
        room_id: impl Into<String>,
        role: E2eeRole,
    ) -> DaemonResult<E2eeChannel> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(peer_public_b64.trim())
            .map_err(|e| DaemonError::Protocol(format!("invalid peer X25519 base64: {e}")))?;
        let peer_bytes: [u8; 32] = raw
            .try_into()
            .map_err(|_| DaemonError::Protocol("peer X25519 public key must be 32 bytes".to_owned()))?;
        self.derive_channel(&peer_bytes, room_id, role)
    }

    /// Completes X25519 ECDH with raw 32-byte peer public key and derives [`E2eeChannel`].
    pub fn derive_channel(
        self,
        peer_public: &[u8; 32],
        room_id: impl Into<String>,
        role: E2eeRole,
    ) -> DaemonResult<E2eeChannel> {
        let (channel, _) = self.derive_channel_with_psk(peer_public, None, room_id, role)?;
        Ok(channel)
    }

    /// Completes X25519 ECDH with base64 peer public key and optional 32-byte PSK
    /// (bootstrap secret during QR pairing, or `SHA-256(device_token)` on reconnect),
    /// returning `(E2eeChannel, sas_6digit_code)`.
    pub fn derive_channel_from_b64_with_psk(
        self,
        peer_public_b64: &str,
        psk: Option<&[u8]>,
        room_id: impl Into<String>,
        role: E2eeRole,
    ) -> DaemonResult<(E2eeChannel, String)> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(peer_public_b64.trim())
            .map_err(|e| DaemonError::Protocol(format!("invalid peer X25519 base64: {e}")))?;
        let peer_bytes: [u8; 32] = raw
            .try_into()
            .map_err(|_| DaemonError::Protocol("peer X25519 public key must be 32 bytes".to_owned()))?;
        self.derive_channel_with_psk(&peer_bytes, psk, room_id, role)
    }

    /// Completes X25519 ECDH with raw 32-byte peer public key and optional PSK mixed into the
    /// HKDF-SHA256 salt (`room_id` when `psk` is `None`, or `room_id || ":" || psk` when `Some`).
    ///
    /// Mixing the out-of-band PSK prevents an untrusted Relay from performing a MITM attack on
    /// ephemeral X25519 exchanges during initial pairing or reconnects.
    pub fn derive_channel_with_psk(
        self,
        peer_public: &[u8; 32],
        psk: Option<&[u8]>,
        room_id: impl Into<String>,
        role: E2eeRole,
    ) -> DaemonResult<(E2eeChannel, String)> {
        let room_id = room_id.into();
        if room_id.trim().is_empty() {
            return Err(DaemonError::InvalidTarget("E2EE room_id must not be empty".to_owned()));
        }
        let salt_bytes: Vec<u8> = match psk {
            Some(secret) if !secret.is_empty() => {
                let mut buf = Vec::with_capacity(room_id.len() + 1 + secret.len());
                buf.extend_from_slice(room_id.as_bytes());
                buf.push(b':');
                buf.extend_from_slice(secret);
                buf
            }
            _ => room_id.as_bytes().to_vec(),
        };
        let peer = UnparsedPublicKey::new(&X25519, peer_public);
        agreement::agree_ephemeral(self.private, &peer, |shared_secret| {
            let salt = Salt::new(HKDF_SHA256, &salt_bytes);
            let prk = salt.extract(shared_secret);

            let h2c = derive_aes_key(&prk, b"qioqio-e2ee-v1-host-to-client")?;
            let c2h = derive_aes_key(&prk, b"qioqio-e2ee-v1-client-to-host")?;
            let sas = derive_sas_code(&prk)?;

            let (tx_key, rx_key) = match role {
                E2eeRole::Host => (h2c, c2h),
                E2eeRole::Client => (c2h, h2c),
            };
            Ok((
                E2eeChannel {
                    room_id: room_id.clone(),
                    role,
                    tx_key,
                    rx_key,
                    next_tx_seq: AtomicU64::new(1),
                    last_rx_seq: std::sync::Mutex::new(ReplayWindow::default()),
                },
                sas,
            ))
        })
        .map_err(|_| DaemonError::Unauthorized("X25519 key agreement failed".to_owned()))?
    }
}

struct KeyLen32;
impl KeyType for KeyLen32 {
    fn len(&self) -> usize {
        32
    }
}

struct KeyLen4;
impl KeyType for KeyLen4 {
    fn len(&self) -> usize {
        4
    }
}

fn derive_aes_key(prk: &ring::hkdf::Prk, info: &[u8]) -> DaemonResult<LessSafeKey> {
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, KeyLen32)
        .map_err(|_| DaemonError::Backend("HKDF expansion failed".to_owned()))?;
    let mut raw = [0u8; 32];
    okm.fill(&mut raw)
        .map_err(|_| DaemonError::Backend("HKDF fill failed".to_owned()))?;
    let unbound = UnboundKey::new(&AES_256_GCM, &raw)
        .map_err(|_| DaemonError::Backend("AES-256-GCM key init failed".to_owned()))?;
    Ok(LessSafeKey::new(unbound))
}

fn derive_sas_code(prk: &ring::hkdf::Prk) -> DaemonResult<String> {
    let info_slices = [b"qioqio-e2ee-v2-sas".as_slice()];
    let okm = prk
        .expand(&info_slices, KeyLen4)
        .map_err(|_| DaemonError::Backend("HKDF SAS expansion failed".to_owned()))?;
    let mut raw = [0u8; 4];
    okm.fill(&mut raw)
        .map_err(|_| DaemonError::Backend("HKDF SAS fill failed".to_owned()))?;
    let code = u32::from_be_bytes(raw) % 1_000_000;
    Ok(format!("{code:06}"))
}

/// Decodes a 64-character lowercase/uppercase hex string into a 32-byte key/digest.
pub fn decode_hex_32(hex_str: &str) -> DaemonResult<[u8; 32]> {
    let s = hex_str.trim();
    if s.len() != 64 {
        return Err(DaemonError::Protocol(format!(
            "expected 64-char hex string, got {} chars",
            s.len()
        )));
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[idx * 2])?;
        let lo = hex_nibble(bytes[idx * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> DaemonResult<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(DaemonError::Protocol("invalid hex character".to_owned())),
    }
}

fn build_nonce(sender: E2eeRole, seq: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[0] = E2EE_VERSION;
    bytes[1] = sender.domain_byte();
    bytes[4..12].copy_from_slice(&seq.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

fn build_aad(room_id: &str, sender: E2eeRole, seq: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(room_id.len() + 10);
    aad.push(E2EE_VERSION);
    aad.push(sender.domain_byte());
    aad.extend_from_slice(&seq.to_be_bytes());
    aad.extend_from_slice(room_id.as_bytes());
    aad
}

#[derive(Default)]
struct ReplayWindow {
    max_seq: u64,
    bitmap: u64,
}

impl ReplayWindow {
    fn check(&self, seq: u64) -> Result<(), String> {
        if seq == 0 {
            return Err("E2EE invalid seq 0 rejected".to_owned());
        }
        if seq > self.max_seq {
            return Ok(());
        }
        let diff = self.max_seq - seq;
        if diff >= 64 {
            return Err(format!(
                "E2EE replay rejected (seq {seq} older than window max {})",
                self.max_seq
            ));
        }
        if (self.bitmap & (1u64 << diff)) != 0 {
            return Err(format!("E2EE duplicate replay rejected (seq {seq})"));
        }
        Ok(())
    }

    fn record(&mut self, seq: u64) {
        if seq == 0 {
            return;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= 64 {
                self.bitmap = 1u64;
            } else {
                self.bitmap = (self.bitmap << shift) | 1u64;
            }
            self.max_seq = seq;
        } else {
            let diff = self.max_seq - seq;
            if diff < 64 {
                self.bitmap |= 1u64 << diff;
            }
        }
    }
}

/// Authenticated bidirectional E2EE channel with 64-bit sliding replay window.
pub struct E2eeChannel {
    room_id: String,
    role: E2eeRole,
    tx_key: LessSafeKey,
    rx_key: LessSafeKey,
    next_tx_seq: AtomicU64,
    last_rx_seq: std::sync::Mutex<ReplayWindow>,
}

impl E2eeChannel {
    /// Generates 32 random cryptographically secure bytes encoded as hex (for room/device tokens).
    pub fn random_hex_token() -> DaemonResult<String> {
        let rng = SystemRandom::new();
        let mut bytes = [0u8; 32];
        rng.fill(&mut bytes)
            .map_err(|_| DaemonError::Backend("OS CSPRNG failure".to_owned()))?;
        let mut out = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        Ok(out)
    }

    /// Encrypts `plaintext` into a signed/sealed [`E2eeEnvelope`] with a fresh monotonic `seq`.
    pub fn encrypt(&self, plaintext: &[u8]) -> DaemonResult<E2eeEnvelope> {
        let seq = self.next_tx_seq.fetch_add(1, Ordering::AcqRel);
        let nonce = build_nonce(self.role, seq);
        let aad_bytes = build_aad(&self.room_id, self.role, seq);
        let mut in_out = plaintext.to_vec();
        self.tx_key
            .seal_in_place_append_tag(nonce, Aad::from(&aad_bytes), &mut in_out)
            .map_err(|_| DaemonError::Backend("AES-256-GCM encryption failed".to_owned()))?;
        Ok(E2eeEnvelope {
            version: E2EE_VERSION,
            room_id: self.room_id.clone(),
            sender: self.role,
            seq,
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(in_out),
        })
    }

    /// Decrypts and authenticates an inbound [`E2eeEnvelope`], rejecting tampering, wrong role,
    /// wrong room, or replayed/non-monotonic sequence numbers.
    pub fn decrypt(&self, envelope: &E2eeEnvelope) -> DaemonResult<Vec<u8>> {
        if envelope.version != E2EE_VERSION {
            return Err(DaemonError::Protocol(format!(
                "unsupported E2EE version {}",
                envelope.version
            )));
        }
        if envelope.room_id != self.room_id {
            return Err(DaemonError::Unauthorized("E2EE room_id mismatch".to_owned()));
        }
        if envelope.sender != self.role.peer() {
            return Err(DaemonError::Unauthorized(
                "E2EE sender role reflection rejected".to_owned(),
            ));
        }
        {
            let win = self
                .last_rx_seq
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(msg) = win.check(envelope.seq) {
                return Err(DaemonError::Unauthorized(msg));
            }
        }

        let mut buf = base64::engine::general_purpose::STANDARD
            .decode(envelope.ciphertext_b64.trim())
            .map_err(|e| DaemonError::Protocol(format!("invalid E2EE ciphertext base64: {e}")))?;
        let nonce = build_nonce(envelope.sender, envelope.seq);
        let aad_bytes = build_aad(&self.room_id, envelope.sender, envelope.seq);
        let plain = self
            .rx_key
            .open_in_place(nonce, Aad::from(&aad_bytes), &mut buf)
            .map_err(|_| DaemonError::Unauthorized("E2EE authentication tag verification failed".to_owned()))?;
        let out = plain.to_vec();
        {
            let mut win = self
                .last_rx_seq
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            win.check(envelope.seq).map_err(DaemonError::Unauthorized)?;
            win.record(envelope.seq);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x25519_aes_gcm_roundtrip_and_tamper_replay_rejection() {
        let host_kp = E2eeKeypair::generate().unwrap();
        let client_kp = E2eeKeypair::generate().unwrap();
        let host_pub = host_kp.public_b64();
        let client_pub = client_kp.public_b64();

        let host_ch = host_kp
            .derive_channel_from_b64(&client_pub, "room-alpha", E2eeRole::Host)
            .unwrap();
        let client_ch = client_kp
            .derive_channel_from_b64(&host_pub, "room-alpha", E2eeRole::Client)
            .unwrap();

        let env = host_ch.encrypt(b"secret diff + HITL approval").unwrap();
        assert!(!env.ciphertext_b64.contains("secret"));
        assert_eq!(client_ch.decrypt(&env).unwrap(), b"secret diff + HITL approval");

        // Replay must fail
        assert!(client_ch.decrypt(&env).is_err());

        // Tampered ciphertext must fail
        let mut bad = client_ch.encrypt(b"approve cmd").unwrap();
        bad.ciphertext_b64.push('A');
        assert!(host_ch.decrypt(&bad).is_err());

        // Reflection to sender must fail
        let env2 = host_ch.encrypt(b"from host").unwrap();
        assert!(host_ch.decrypt(&env2).is_err());
    }
}
