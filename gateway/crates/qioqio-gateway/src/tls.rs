//! TLS：动态 leaf 证书（rcgen，SAN=host，带缓存）与上游 TLS 客户端。
//!
//! - MITM 服务端：rustls + 自定义 `ResolvesServerCert`，按 ClientHello SNI
//!   现签 leaf 证书（缓存上限 512）；ALPN 同时提供 `h2` 与 `http/1.1`。
//! - 上游客户端：系统 CA（rustls-native-certs）+ 测试注入的额外根；
//!   **强制** hostname/证书校验，没有任何关闭校验的开关；上游 ALPN 只声明
//!   `http/1.1`（HTTP/2 上游是独立后续任务）。
//! - CA 私钥从 [`qioqio_platform::ca::CaStorePaths`] 的 0600 路径读取
//!   （读取前做权限审计）；测试用 [`LeafCertAuthority::generate`] 临时 CA。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    crypto::ring::sign::any_supported_type,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::error::{GatewayError, Result};

pub const ALPN_HTTP2: &[u8] = b"h2";
pub const ALPN_HTTP_1_1: &[u8] = b"http/1.1";

/// leaf 证书缓存上限（超过即整体清空；真实 agent 场景远小于此）。
const LEAF_CACHE_CAPACITY: usize = 512;

/// Ensures `rustls` has a deterministic process-level CryptoProvider (`ring`)
/// when unified workspace feature unification enables both `ring` and `aws-lc-rs`.
pub fn ensure_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// CA 权威：持 CA 证书 DER + CA 私钥，按 host 现签/缓存 leaf。
pub struct LeafCertAuthority {
    ca_cert_der: CertificateDer<'static>,
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for LeafCertAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印任何密钥材料。
        f.debug_struct("LeafCertAuthority")
            .field("ca_subject", &"(redacted)")
            .field("cached_leaves", &self.cache.lock().map(|c| c.len()))
            .finish()
    }
}

impl LeafCertAuthority {
    /// 生成全新自签 CA（测试专用；生产走 `ca init` 的持久化材料）。
    ///
    /// # Errors
    /// 密钥生成/签名失败。
    pub fn generate() -> Result<Self> {
        let ca_key = rcgen::KeyPair::generate().map_err(cert_error)?;
        let params = Self::new_ca_params()?;
        let ca_cert = params.self_signed(&ca_key).map_err(cert_error)?;
        Self::from_parts(ca_cert.der().clone(), ca_key.serialize_der())
    }

    /// 构造本地 CA 证书参数（测试 `generate()` 与 daemon `ca init` 共用）。
    ///
    /// 链校验要求签发者带 BasicConstraints CA:TRUE 与 keyCertSign（缺两者时
    /// OpenSSL 报 error 79 invalid CA certificate，Node/curl 全部拒链）；SAN 必须
    /// 留空——把 CN 当 SAN 写入会产生含空格的非法 DNS 名，SecureTransport/LibreSSL
    /// 直接以 invalid name syntax 拒绝（2026-11-23 真机 MITM 验证发现）。
    ///
    /// # Errors
    /// 有效期计算失败。
    pub fn new_ca_params() -> Result<rcgen::CertificateParams> {
        let mut params = rcgen::CertificateParams::new(Vec::new()).map_err(cert_error)?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "QioQio Local CA");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::DigitalSignature,
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
        ];
        let now = now_offset_utc();
        params.not_before = now.checked_sub(time::Duration::days(1)).unwrap_or(now);
        params.not_after = plus_days(now, 3650)?;
        Ok(params)
    }

    /// 从持久化材料构造（PEM 证书 + PKCS#8 PEM 私钥；daemon 从
    /// `CaStorePaths` 0600 路径读出后传入）。
    ///
    /// # Errors
    /// PEM 解析或 issuer 构造失败。
    pub fn from_pem(cert_pem: &str, key_pem: &str) -> Result<Self> {
        let cert_der = CertificateDer::from(pem_block_to_der(cert_pem, "CERTIFICATE")?);
        let key_der = pem_block_to_der(key_pem, "PRIVATE KEY")
            .or_else(|_| pem_block_to_der(key_pem, "EC PRIVATE KEY"))?;
        Self::from_parts(cert_der, key_der)
    }

    /// 从 platform CA 存储读取（0600 路径；读取前强制权限审计）。
    ///
    /// # Errors
    /// 路径不存在、权限不私有、PEM 解析失败。
    pub fn from_platform_store(store: &qioqio_platform::ca::CaStorePaths) -> Result<Self> {
        if !store.key_path().exists() || !store.cert_path().exists() {
            return Err(GatewayError::Ca(format!(
                "CA material missing under {} (run `qioqio ca init` first)",
                store.dir().display()
            )));
        }
        if !store
            .key_mode_is_private()
            .map_err(|err| GatewayError::Ca(err.to_string()))?
        {
            return Err(GatewayError::Ca(format!(
                "CA private key {} is not 0600",
                store.key_path().display()
            )));
        }
        let cert_pem = std::fs::read_to_string(store.cert_path())
            .map_err(|err| GatewayError::Ca(format!("read CA cert: {err}")))?;
        let key_pem = std::fs::read_to_string(store.key_path())
            .map_err(|err| GatewayError::Ca(format!("read CA key: {err}")))?;
        Self::from_pem(&cert_pem, &key_pem)
    }

    fn from_parts(ca_cert_der: CertificateDer<'static>, ca_key_der: Vec<u8>) -> Result<Self> {
        let ca_key = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(ca_key_der),
            &rcgen::PKCS_ECDSA_P256_SHA256,
        )
        .map_err(cert_error)?;
        let issuer = rcgen::Issuer::from_ca_cert_der(&ca_cert_der, ca_key).map_err(cert_error)?;
        Ok(Self {
            ca_cert_der,
            issuer,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// CA 证书 DER（测试客户端根 / CLI 导出用）。
    pub fn ca_cert_der(&self) -> &CertificateDer<'static> {
        &self.ca_cert_der
    }

    /// MITM 服务端配置：动态 SNI 证书 + ALPN [h2, http/1.1]。
    ///
    /// # Errors
    /// rustls 配置失败。
    pub fn server_config(self: &Arc<Self>) -> Result<Arc<ServerConfig>> {
        ensure_crypto_provider();
        let mut config = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(LeafResolver {
                authority: Arc::clone(self),
            }));
        config.alpn_protocols = vec![ALPN_HTTP2.to_vec(), ALPN_HTTP_1_1.to_vec()];
        Ok(Arc::new(config))
    }

    fn leaf_for(&self, host: &str) -> Result<Arc<CertifiedKey>> {
        let normalized = host.to_lowercase();
        if let Ok(cache) = self.cache.lock()
            && let Some(existing) = cache.get(&normalized)
        {
            return Ok(Arc::clone(existing));
        }
        let minted = Arc::new(self.mint_leaf(&normalized)?);
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= LEAF_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(normalized, Arc::clone(&minted));
        }
        Ok(minted)
    }

    fn mint_leaf(&self, host: &str) -> Result<CertifiedKey> {
        let leaf_key = rcgen::KeyPair::generate().map_err(cert_error)?;
        let mut params =
            rcgen::CertificateParams::new(vec![host.to_string()]).map_err(cert_error)?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, host);
        // 链校验兼容（真机验证教训）：leaf 需要 CA:FALSE、KeyUsage 与 EKU
        // serverAuth；缺失时部分客户端（SecureTransport）拒绝握手或拒链。
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let now = now_offset_utc();
        params.not_before = now.checked_sub(time::Duration::days(1)).unwrap_or(now);
        params.not_after = plus_days(now, 398)?;
        let leaf = params
            .signed_by(&leaf_key, &self.issuer)
            .map_err(cert_error)?;
        let key_der = leaf_key.serialize_der();
        let signing_key =
            any_supported_type(&PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der)))?;
        Ok(CertifiedKey {
            cert: vec![leaf.der().clone(), self.ca_cert_der.clone()],
            key: signing_key,
            ocsp: None,
        })
    }
}

#[derive(Debug)]
struct LeafResolver {
    authority: Arc<LeafCertAuthority>,
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = hello.server_name()?;
        self.authority.leaf_for(host).ok()
    }
}

/// 上游 TLS 客户端（系统 CA + 额外注入根；永不关闭校验）。
pub struct UpstreamTls {
    connector: TlsConnector,
    extra_roots: Vec<CertificateDer<'static>>,
}

impl UpstreamTls {
    /// 构建上游 TLS 客户端。
    ///
    /// # Errors
    /// 系统 CA 加载失败或 rustls 配置失败。
    pub fn new(extra_roots: &[CertificateDer<'static>]) -> Result<Self> {
        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        if native.certs.is_empty() && !native.errors.is_empty() {
            return Err(GatewayError::Ca(format!(
                "load system certificates: {}",
                native.errors[0]
            )));
        }
        for cert in native.certs {
            // 单个坏证书不致命；可信根由系统整体提供。
            let _ = roots.add(cert);
        }
        for root in extra_roots {
            roots
                .add(root.clone())
                .map_err(|err| GatewayError::Ca(format!("add injected root: {err}")))?;
        }
        ensure_crypto_provider();
        let mut config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        // 本阶段上游只声明 http/1.1（HTTP/2 上游为独立后续任务）。
        config.alpn_protocols = vec![ALPN_HTTP_1_1.to_vec()];
        Ok(Self {
            connector: TlsConnector::from(Arc::new(config)),
            extra_roots: extra_roots.to_vec(),
        })
    }

    /// 额外注入的可信根证书（供 wreq Egress 复用同一信任边界）。
    #[must_use]
    pub fn extra_roots(&self) -> &[CertificateDer<'static>] {
        &self.extra_roots
    }

    /// 在已有 TCP 隧道上完成 TLS 握手（SNI/hostname 校验强制开启）。
    ///
    /// # Errors
    /// SNI 形状非法、握手超时或证书校验失败。
    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        stream: TcpStream,
        handshake_timeout: Duration,
    ) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let server_name = server_name_for(host)?;
        let tls = tokio::time::timeout(
            handshake_timeout,
            self.connector.connect(server_name, stream),
        )
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(GatewayError::from)?;
        let _ = port; // 端口只参与连接目标，不参与身份校验。
        Ok(tls)
    }
}

/// rustls `ServerName`（DNS 名或 IP；host 已在 authority 层做过字符校验）。
///
/// # Errors
/// host 不是合法 DNS 名/IP。
pub fn server_name_for(host: &str) -> Result<ServerName<'static>> {
    ServerName::try_from(host.to_string())
        .map_err(|err| GatewayError::Other(format!("invalid tls server name {host:?}: {err}")))
}

/// MITM 服务端 acceptor。
pub fn tls_acceptor(config: Arc<ServerConfig>) -> TlsAcceptor {
    TlsAcceptor::from(config)
}

fn cert_error(err: rcgen::Error) -> GatewayError {
    GatewayError::Ca(format!("certificate generation: {err}"))
}

fn now_offset_utc() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

fn plus_days(now: time::OffsetDateTime, days: i64) -> Result<time::OffsetDateTime> {
    now.checked_add(time::Duration::days(days))
        .ok_or_else(|| GatewayError::Ca("certificate validity out of range".to_string()))
}

/// 最小 PEM 解码（取 `-----BEGIN {label}-----` 块，base64 解码）。
fn pem_block_to_der(pem: &str, label: &str) -> Result<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem
        .find(&begin)
        .ok_or_else(|| GatewayError::Ca(format!("PEM block BEGIN {label} not found")))?;
    let after_begin = &pem[start + begin.len()..];
    let stop = after_begin
        .find(&end)
        .ok_or_else(|| GatewayError::Ca(format!("PEM block END {label} not found")))?;
    let body: String = after_begin[..stop]
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|err| GatewayError::Ca(format!("PEM base64 decode ({label}): {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ca_mints_leaves_with_cache() {
        let ca = Arc::new(LeafCertAuthority::generate().unwrap());
        let leaf_a = ca.leaf_for("localhost").unwrap();
        let leaf_b = ca.leaf_for("localhost").unwrap();
        assert!(
            Arc::ptr_eq(&leaf_a, &leaf_b),
            "same host must reuse cached leaf"
        );
        let other = ca.leaf_for("api.anthropic.com").unwrap();
        assert!(!Arc::ptr_eq(&leaf_b, &other));
        let cache = ca.cache.lock().unwrap();
        assert_eq!(cache.len(), 2);
    }

    #[tokio::test]
    async fn mitm_handshake_presents_leaf_for_sni() {
        let ca = Arc::new(LeafCertAuthority::generate().unwrap());
        let server_cfg = Arc::clone(&ca).server_config().unwrap();

        // 直接对 TlsAcceptor 发起一次 rustls 客户端握手（SNI=localhost，
        // 根=临时 CA），验证 leaf 由该 CA 签发且 ALPN 选 http/1.1。
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let acceptor = tls_acceptor(server_cfg);
            let (sock, _) = listener.accept().await.unwrap();
            acceptor.accept(sock).await.unwrap();
        });

        let mut roots = RootCertStore::empty();
        roots.add(ca.ca_cert_der().clone()).unwrap();
        ensure_crypto_provider();
        let mut client_cfg = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_cfg.alpn_protocols = vec![ALPN_HTTP_1_1.to_vec()];
        let connector = TlsConnector::from(Arc::new(client_cfg));

        let sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        let tls = connector
            .connect(ServerName::try_from("localhost".to_string()).unwrap(), sock)
            .await
            .unwrap();
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(ALPN_HTTP_1_1));
        // 对端证书链首张即 MITM 为 localhost 现签的 leaf（由临时 CA 根完成信任）。
        let (_, conn) = tls.get_ref();
        let chain = conn
            .peer_certificates()
            .expect("server presented leaf chain");
        assert_eq!(chain.len(), 2, "leaf + CA cert");
    }

    #[test]
    fn loads_ca_from_platform_store_0600_path() {
        use qioqio_platform::ca::{CaStorePaths, install_ca_material};
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "qioqio-gateway-ca-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let store = CaStorePaths::under(&dir);
        // 生成 CA 材料（PEM），走与 daemon `ca init` 相同的 install_ca_material
        // 落盘（0600 key / 0644 cert），再用生产加载路径读取。
        let kp = rcgen::KeyPair::generate().unwrap();
        let params = LeafCertAuthority::new_ca_params().unwrap();
        let cert = params.self_signed(&kp).unwrap();
        let audit =
            install_ca_material(&store, cert.pem().as_bytes(), kp.serialize_pem().as_bytes())
                .expect("install ca material");
        assert!(audit.is_clean(), "audit must be clean: {audit:?}");
        assert!(store.key_mode_is_private().unwrap());
        let loaded = LeafCertAuthority::from_platform_store(&store).expect("load from store");
        let leaf = loaded.leaf_for("localhost").unwrap();
        assert!(!leaf.cert.is_empty());
        // 权限放宽后必须拒绝（fail-closed）。
        std::fs::set_permissions(store.key_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(LeafCertAuthority::from_platform_store(&store).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pem_decode_round_trip() {
        let ca = LeafCertAuthority::generate().unwrap();
        let _ = ca;
        let pem = "-----BEGIN PRIVATE KEY-----\nMIGkAg==\n-----END PRIVATE KEY-----\n";
        let der = pem_block_to_der(pem, "PRIVATE KEY").unwrap();
        assert_eq!(
            der,
            base64::engine::general_purpose::STANDARD
                .decode("MIGkAg==")
                .unwrap()
        );
        assert!(pem_block_to_der("nonsense", "PRIVATE KEY").is_err());
    }

    /// 2026-11-23 真机 MITM 验证回归：rustls 测试直接信任 CA 时放行了
    /// 缺 BasicConstraints/EKU 的证书，但 OpenSSL（error 79 invalid CA
    /// certificate）、LibreSSL/SecureTransport（invalid name syntax，SAN 含
    /// 空格的 CA CN）与 Node 全部拒链。此测试把扩展要求钉死。
    #[test]
    fn ca_and_leaf_extensions_satisfy_chain_verification() {
        use x509_parser::prelude::*;

        let authority = LeafCertAuthority::generate().unwrap();
        let (_, ca) = parse_x509_certificate(authority.ca_cert_der().as_ref()).unwrap();
        let mut ca_true = false;
        let mut key_cert_sign = false;
        for ext in ca.extensions() {
            match ext.parsed_extension() {
                ParsedExtension::BasicConstraints(bc) if bc.ca => ca_true = true,
                ParsedExtension::KeyUsage(ku) if ku.key_cert_sign() => key_cert_sign = true,
                ParsedExtension::SubjectAlternativeName(_) => {
                    panic!("CA 不应携带 SAN（CN 不是合法 DNS 名）")
                }
                _ => {}
            }
        }
        assert!(
            ca_true,
            "CA 缺 BasicConstraints CA:TRUE（OpenSSL error 79）"
        );
        assert!(key_cert_sign, "CA 缺 keyCertSign");

        let certified = authority.leaf_for("api.anthropic.com").unwrap();
        let leaf_der = certified
            .cert
            .first()
            .expect("leaf chain presents leaf first");
        let (_, leaf) = parse_x509_certificate(leaf_der.as_ref()).unwrap();
        let mut san_host = false;
        let mut ca_false = false;
        let mut server_auth = false;
        for ext in leaf.extensions() {
            match ext.parsed_extension() {
                ParsedExtension::SubjectAlternativeName(san) => {
                    assert!(
                        san.general_names.iter().any(
                            |g| matches!(g, GeneralName::DNSName(n) if *n == "api.anthropic.com")
                        ),
                        "leaf SAN 应为请求 host"
                    );
                    san_host = true;
                }
                ParsedExtension::BasicConstraints(bc) if !bc.ca => ca_false = true,
                ParsedExtension::ExtendedKeyUsage(eku) if eku.server_auth => server_auth = true,
                _ => {}
            }
        }
        assert!(san_host, "leaf 缺 SAN=host");
        assert!(ca_false, "leaf 缺 BasicConstraints CA:FALSE");
        assert!(server_auth, "leaf 缺 EKU serverAuth");
    }
}
