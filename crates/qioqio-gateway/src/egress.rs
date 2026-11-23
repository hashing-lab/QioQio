//! Egress TLS / HTTP2 传输适配（`standard` 默认路径 + 显式 `wreq` Profile 路径）。
//!
//! 设计边界：
//! - **strict isolation**：Profile 仅按 Egress `provider` / `endpoint` / `host` 显式配置选择，
//!   绝不自动读取或模仿 Ingress TLS ClientHello/JA4，也不隐式改变模型路由、策略或凭据；
//! - **header purity**：预设 Profile 使用 `wreq-util::Emulation` 时显式剥离全部 HTTP 头/伪装头，
//!   仅保留 TLS + HTTP/1 + HTTP/2 传输层指纹；原始认证与 Provider Header 保持原样；
//! - **no hidden proxy / redirect / retry**：禁用 `wreq` 默认系统代理自动发现、自动重定向、Referer
//!   与协议重试；显式遵循 [`UpstreamConnector`] 的直连或 HTTP CONNECT 代理配置，并在 `CertStore`
//!   上严格校验服务端证书与主机名；
//! - **pre-send compatibility fallback only**：仅在 `fallback_mode = compatibility` 且**任何上游
//!   HTTP 请求字节尚未提交前**（TCP/TLS 连接或握手构造失败、`body_committed == false` 且可回收完整
//!   `BoxBody`）才回退到标准 [`forward_request`]；一旦已建立上游请求或提交请求流字节，绝不自动重发。

use std::{
    collections::BTreeMap,
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use futures_util::TryStreamExt;
use http::Version;
use http_body::{Body as HttpBody, Frame, SizeHint};
use http_body_util::{BodyExt, StreamBody};
use qioqio_contract::{
    EgressTlsCustomConfig, EgressTlsExecutionInfo, EgressTlsFallbackMode, EgressTlsProfileBinding,
    IngressTlsInfo,
};
use rustls::pki_types::CertificateDer;
use wreq::{
    Client, Proxy,
    http2::{Http2Options, PseudoId, PseudoOrder, SettingId, SettingsOrder},
    redirect, retry,
    tls::{AlpnProtocol, TlsOptions, TlsVersion, trust::CertStore},
};
use wreq_util::{Emulation as UtilEmulation, Platform, Profile as UtilProfile};

use crate::{
    config::UpstreamRoute,
    forward::{BoxBody, BoxError, ForwardError, ForwardSpec, forward_request},
    headers::sanitize_request_headers,
};

/// 对外公开支持的一组常用 Egress Browser TLS/HTTP2 预设（全部剥离浏览器 HTTP 头）。
pub const AVAILABLE_EGRESS_PRESETS: &[&str] = &[
    "standard",
    "observed_ingress",
    "chrome_131",
    "chrome_133",
    "chrome_136",
    "chrome_145",
    "edge_134",
    "firefox_133",
    "firefox_136",
    "safari_18",
    "safari_18_5",
    "okhttp_4_12",
    "okhttp_5",
    "custom",
];

/// Egress 目标元数据（仅反映目标 Provider / Endpoint / Host，不含 Ingress Agent 指纹）。
#[derive(Debug, Clone, Default)]
pub struct EgressTarget<'a> {
    pub provider: &'a str,
    pub endpoint_id: &'a str,
    pub host: &'a str,
    pub port: u16,
}

/// [`EgressTransportManager::forward`] 的返回值（始终带结构化 Egress 观测元数据）。
pub struct EgressForwardResult {
    pub response: std::result::Result<http::Response<BoxBody>, ForwardError>,
    pub egress_tls_profile: Option<EgressTlsExecutionInfo>,
}

/// 管理 Egress TLS Profile 映射、证书存储与转发执行。
pub struct EgressTransportManager {
    bindings: RwLock<BTreeMap<String, EgressTlsProfileBinding>>,
    cert_store: CertStore,
}

impl std::fmt::Debug for EgressTransportManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.bindings.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("EgressTransportManager")
            .field("configured_bindings", &count)
            .finish_non_exhaustive()
    }
}

impl EgressTransportManager {
    /// 构建管理器并初始化系统根证书 + 测试/自定义根证书存储。
    ///
    /// # Errors
    /// 证书加载或 BoringSSL `CertStore` 构建失败。
    pub fn new(
        extra_roots: &[CertificateDer<'static>],
        bindings: BTreeMap<String, EgressTlsProfileBinding>,
    ) -> std::result::Result<Self, String> {
        let cert_store = build_cert_store(extra_roots)?;
        Ok(Self {
            bindings: RwLock::new(normalize_bindings(&bindings)),
            cert_store,
        })
    }

    /// 原子替换全部显式 Egress Profile 绑定。
    pub fn replace_bindings(&self, bindings: &BTreeMap<String, EgressTlsProfileBinding>) {
        if let Ok(mut guard) = self.bindings.write() {
            *guard = normalize_bindings(bindings);
        }
    }

    /// 校验单条 Egress Profile 绑定是否可解析（供 Control API 写入前校验）。
    ///
    /// # Errors
    /// 当 `profile` 未识别、为 `"custom"` 但缺少详细参数、或 `custom` 含非法版本/ALPN 时返回原因。
    pub fn validate_binding(binding: &EgressTlsProfileBinding) -> std::result::Result<(), String> {
        let profile = binding.profile.trim();
        if profile.is_empty()
            || profile.eq_ignore_ascii_case("standard")
            || profile.eq_ignore_ascii_case("observed_ingress")
        {
            return Ok(());
        }
        if profile.eq_ignore_ascii_case("custom") {
            let custom = binding
                .custom
                .as_ref()
                .ok_or_else(|| "profile 'custom' requires 'custom' configuration".to_string())?;
            let _ = build_custom_emulation(custom)?;
            return Ok(());
        }
        if parse_preset_profile(profile).is_some() {
            return Ok(());
        }
        Err(format!("unknown egress TLS profile '{profile}'"))
    }

    /// 更新或新增单个目标的 Egress Profile 绑定。
    pub fn set_binding(&self, target: &str, binding: EgressTlsProfileBinding) {
        let key = target.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.bindings.write() {
            let mut normalized = binding;
            normalized.profile = normalized.profile.trim().to_string();
            if normalized.profile.is_empty() {
                normalized.profile = "standard".to_string();
            }
            guard.insert(key, normalized);
        }
    }

    /// 移除单个目标的 Egress Profile 绑定。
    pub fn remove_binding(&self, target: &str) -> bool {
        let key = target.trim().to_ascii_lowercase();
        if let Ok(mut guard) = self.bindings.write() {
            guard.remove(&key).is_some()
        } else {
            false
        }
    }

    /// 返回当前已配置映射快照。
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, EgressTlsProfileBinding> {
        self.bindings.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// 针对某次请求解析命中的显式 Egress Profile 绑定（若未配置或 `"standard"` 则返回 `None`）。
    ///
    /// 查找顺序：`provider:<p>` -> `endpoint:<e>` -> `host:<h>` -> 裸 key `<p>` -> `<e>` -> `<h>`。
    #[must_use]
    pub fn resolve_binding(
        &self,
        target: &EgressTarget<'_>,
    ) -> Option<(String, EgressTlsProfileBinding)> {
        let guard = self.bindings.read().ok()?;
        if guard.is_empty() {
            return None;
        }
        let candidates = candidate_keys(target);
        for key in candidates {
            if let Some(binding) = guard.get(&key) {
                if !binding.enabled || binding.profile.eq_ignore_ascii_case("standard") {
                    return None;
                }
                return Some((key, binding.clone()));
            }
        }
        None
    }

    /// 转发 HTTP 请求（默认无入站指纹上下文，保持严格隔离）。
    pub async fn forward<'a>(
        &self,
        spec: ForwardSpec<'a>,
        target: EgressTarget<'a>,
    ) -> EgressForwardResult {
        self.forward_with_ingress(spec, target, None).await
    }

    /// 转发 HTTP 请求，并在绑定显式声明 `observed_ingress` 时按入站 ClientHello 指纹选择等价 Egress Profile；
    /// `standard` 与显式具名 Preset 仍与入站指纹保持 100% 隔离。
    pub async fn forward_with_ingress<'a>(
        &self,
        spec: ForwardSpec<'a>,
        target: EgressTarget<'a>,
        observed_ingress: Option<&IngressTlsInfo>,
    ) -> EgressForwardResult {
        let Some((target_key, binding)) = self.resolve_binding(&target) else {
            return EgressForwardResult {
                response: forward_request(spec).await,
                egress_tls_profile: None,
            };
        };

        let configured_profile = binding.profile.clone();
        let (effective_binding, observed_note) =
            if configured_profile.eq_ignore_ascii_case("observed_ingress") {
                match resolve_observed_ingress_profile(observed_ingress) {
                    Some((resolved_preset, note)) => {
                        let mut mapped = binding.clone();
                        mapped.profile = resolved_preset.to_string();
                        (mapped, Some(note))
                    }
                    None => {
                        return self
                            .handle_pre_send_error(
                                spec,
                                &target_key,
                                &binding,
                                "observed_ingress_unavailable: falling back to standard transport",
                            )
                            .await;
                    }
                }
            } else {
                (binding.clone(), None)
            };

        // 若目标路由实际走明文 HTTP，不存在 TLS ClientHello 可伪装；按严格模式报错或 pre-send 回退。
        if !spec.use_tls {
            return self
                .handle_pre_send_error(
                    spec,
                    &target_key,
                    &binding,
                    "upstream_not_tls: cannot apply TLS profile to plaintext HTTP target",
                )
                .await;
        }

        // 先构建 wreq Client（未发送任何字节，可验证 custom config / proxy URL / Emulation）。
        let client = match build_wreq_client(
            &effective_binding,
            self.cert_store.clone(),
            spec.upstream.route(),
            spec.upstream.connect_timeout(),
        ) {
            Ok(client) => client,
            Err(err_msg) => {
                return self
                    .handle_pre_send_error(spec, &target_key, &binding, &err_msg)
                    .await;
            }
        };

        // 构造无缓冲可回收请求体包装；在首帧 poll_frame 前可完整取回供 pre-send 回退。
        let ForwardSpec {
            method,
            path_and_query,
            headers,
            body,
            authority,
            use_tls,
            upstream,
            tls,
            handshake_timeout,
        } = spec;

        let uri_str = format!(
            "https://{}{}",
            authority.authority_value(),
            path_and_query.map(|pq| pq.as_str()).unwrap_or("/")
        );
        let mut client_headers = headers;
        sanitize_request_headers(&mut client_headers);
        // 让 wreq 依据 URI 自动合成 HTTP/1 Host 与 HTTP/2 :authority，避免将 HTTP/1 `Host` 违规带入 H2。
        if let Some(host_hdr) = client_headers.get(http::header::HOST)
            && host_hdr
                .to_str()
                .ok()
                .is_some_and(|v| v.eq_ignore_ascii_case(&authority.authority_value()))
        {
            client_headers.remove(http::header::HOST);
        }

        let size_hint = body.size_hint();
        let known_empty = body.is_end_stream();
        let body_slot = Arc::new(std::sync::Mutex::new(Some(body)));
        let body_committed = Arc::new(AtomicBool::new(false));
        let reclaimable = ReclaimableBody {
            slot: Arc::clone(&body_slot),
            committed: Arc::clone(&body_committed),
            size_hint,
            known_empty,
        };
        let wreq_body = wreq::Body::wrap(reclaimable);

        let wreq_res = tokio::time::timeout(
            handshake_timeout.max(upstream.connect_timeout()),
            client
                .request(method.clone(), &uri_str)
                .headers(client_headers.clone())
                .body(wreq_body)
                .send(),
        )
        .await;

        match wreq_res {
            Ok(Ok(resp)) => {
                let version = resp.version();
                let negotiated_alpn = alpn_from_version(version);
                let converted = convert_wreq_response(resp);
                EgressForwardResult {
                    response: Ok(converted),
                    egress_tls_profile: Some(EgressTlsExecutionInfo {
                        target_key: Some(target_key),
                        configured_profile: configured_profile.clone(),
                        actual_transport: "wreq".to_string(),
                        actual_profile: effective_binding.profile.clone(),
                        fallback_mode: binding.fallback_mode,
                        fallback_triggered: false,
                        fallback_reason: observed_note,
                        negotiated_alpn,
                        status: "applied".to_string(),
                    }),
                }
            }
            Ok(Err(err)) => {
                let err_detail = format_error_chain(&err);
                let can_pre_send_fallback =
                    matches!(binding.fallback_mode, EgressTlsFallbackMode::Compatibility)
                        && err.is_connect()
                        && !body_committed.load(Ordering::Acquire);
                if can_pre_send_fallback
                    && let Some(reclaimed_body) = body_slot.lock().ok().and_then(|mut g| g.take())
                {
                    let fallback_spec = ForwardSpec {
                        method,
                        path_and_query,
                        headers: client_headers,
                        body: reclaimed_body,
                        authority,
                        use_tls,
                        upstream,
                        tls,
                        handshake_timeout,
                    };
                    return self
                        .run_compatibility_fallback(
                            fallback_spec,
                            target_key,
                            configured_profile,
                            binding.fallback_mode,
                            format!("pre_send_connect_error: {err_detail}"),
                        )
                        .await;
                }
                let reason =
                    if matches!(binding.fallback_mode, EgressTlsFallbackMode::Compatibility) {
                        format!("post_send_no_retry: {err_detail}")
                    } else {
                        format!("strict_failed: {err_detail}")
                    };
                EgressForwardResult {
                    response: Err(ForwardError::Connect(crate::error::GatewayError::Upstream(
                        format!("wreq egress failed: {err_detail}"),
                    ))),
                    egress_tls_profile: Some(EgressTlsExecutionInfo {
                        target_key: Some(target_key),
                        configured_profile: configured_profile.clone(),
                        actual_transport: "wreq".to_string(),
                        actual_profile: configured_profile,
                        fallback_mode: binding.fallback_mode,
                        fallback_triggered: false,
                        fallback_reason: Some(reason),
                        negotiated_alpn: None,
                        status: "failed".to_string(),
                    }),
                }
            }
            Err(_) => {
                // 等待响应超时的情形可能已经发出请求，严禁隐式重发！
                EgressForwardResult {
                    response: Err(ForwardError::Connect(crate::error::GatewayError::Timeout)),
                    egress_tls_profile: Some(EgressTlsExecutionInfo {
                        target_key: Some(target_key),
                        configured_profile: configured_profile.clone(),
                        actual_transport: "wreq".to_string(),
                        actual_profile: configured_profile,
                        fallback_mode: binding.fallback_mode,
                        fallback_triggered: false,
                        fallback_reason: Some("wreq_request_timeout_no_retry".to_string()),
                        negotiated_alpn: None,
                        status: "failed".to_string(),
                    }),
                }
            }
        }
    }

    async fn handle_pre_send_error<'a>(
        &self,
        spec: ForwardSpec<'a>,
        target_key: &str,
        binding: &EgressTlsProfileBinding,
        reason: &str,
    ) -> EgressForwardResult {
        if matches!(binding.fallback_mode, EgressTlsFallbackMode::Compatibility) {
            return self
                .run_compatibility_fallback(
                    spec,
                    target_key.to_string(),
                    binding.profile.clone(),
                    binding.fallback_mode,
                    reason.to_string(),
                )
                .await;
        }
        EgressForwardResult {
            response: Err(ForwardError::Protocol(Box::from(format!(
                "egress TLS profile '{}' rejected in strict mode: {reason}",
                binding.profile
            )))),
            egress_tls_profile: Some(EgressTlsExecutionInfo {
                target_key: Some(target_key.to_string()),
                configured_profile: binding.profile.clone(),
                actual_transport: "wreq".to_string(),
                actual_profile: binding.profile.clone(),
                fallback_mode: binding.fallback_mode,
                fallback_triggered: false,
                fallback_reason: Some(reason.to_string()),
                negotiated_alpn: None,
                status: "failed".to_string(),
            }),
        }
    }

    async fn run_compatibility_fallback<'a>(
        &self,
        spec: ForwardSpec<'a>,
        target_key: String,
        configured_profile: String,
        fallback_mode: EgressTlsFallbackMode,
        reason: String,
    ) -> EgressForwardResult {
        let fallback_resp = forward_request(spec).await;
        let alpn = if fallback_resp.is_ok() {
            Some("http/1.1".to_string())
        } else {
            None
        };
        let status = if fallback_resp.is_ok() {
            "fallback_standard".to_string()
        } else {
            "failed".to_string()
        };
        EgressForwardResult {
            response: fallback_resp,
            egress_tls_profile: Some(EgressTlsExecutionInfo {
                target_key: Some(target_key),
                configured_profile,
                actual_transport: "standard".to_string(),
                actual_profile: "standard".to_string(),
                fallback_mode,
                fallback_triggered: true,
                fallback_reason: Some(reason),
                negotiated_alpn: alpn,
                status,
            }),
        }
    }
}

/// 可回收的请求体包装：在 BoringSSL / wreq 真正开始 `poll_frame` 提交上游前可安全取出原 `BoxBody`。
struct ReclaimableBody {
    slot: Arc<std::sync::Mutex<Option<BoxBody>>>,
    committed: Arc<AtomicBool>,
    size_hint: SizeHint,
    known_empty: bool,
}

impl HttpBody for ReclaimableBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        self.committed.store(true, Ordering::Release);
        let Ok(mut guard) = self.slot.lock() else {
            return Poll::Ready(None);
        };
        let Some(body) = guard.as_mut() else {
            return Poll::Ready(None);
        };
        match Pin::new(body).poll_frame(cx) {
            Poll::Ready(None) => {
                *guard = None;
                Poll::Ready(None)
            }
            other => other,
        }
    }

    fn is_end_stream(&self) -> bool {
        if self.known_empty {
            return true;
        }
        self.slot
            .lock()
            .map(|guard| guard.as_ref().is_none_or(HttpBody::is_end_stream))
            .unwrap_or(true)
    }

    fn size_hint(&self) -> SizeHint {
        self.size_hint
    }
}

fn candidate_keys(target: &EgressTarget<'_>) -> Vec<String> {
    let mut keys = Vec::with_capacity(6);
    if !target.provider.trim().is_empty() {
        keys.push(format!(
            "provider:{}",
            target.provider.trim().to_ascii_lowercase()
        ));
    }
    if !target.endpoint_id.trim().is_empty() {
        keys.push(format!(
            "endpoint:{}",
            target.endpoint_id.trim().to_ascii_lowercase()
        ));
    }
    if !target.host.trim().is_empty() {
        keys.push(format!("host:{}", target.host.trim().to_ascii_lowercase()));
    }
    if !target.provider.trim().is_empty() {
        keys.push(target.provider.trim().to_ascii_lowercase());
    }
    if !target.endpoint_id.trim().is_empty() {
        keys.push(target.endpoint_id.trim().to_ascii_lowercase());
    }
    if !target.host.trim().is_empty() {
        keys.push(target.host.trim().to_ascii_lowercase());
    }
    keys
}

fn normalize_bindings(
    bindings: &BTreeMap<String, EgressTlsProfileBinding>,
) -> BTreeMap<String, EgressTlsProfileBinding> {
    let mut out = BTreeMap::new();
    for (k, v) in bindings {
        let key = k.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let mut binding = v.clone();
        binding.profile = binding.profile.trim().to_string();
        if binding.profile.is_empty() {
            binding.profile = "standard".to_string();
        }
        out.insert(key, binding);
    }
    out
}

fn build_cert_store(
    extra_roots: &[CertificateDer<'static>],
) -> std::result::Result<CertStore, String> {
    let native = rustls_native_certs::load_native_certs();
    let mut ders: Vec<Vec<u8>> = native.certs.into_iter().map(|c| c.to_vec()).collect();
    for root in extra_roots {
        ders.push(root.as_ref().to_vec());
    }
    if ders.is_empty() {
        return CertStore::builder()
            .set_default_paths()
            .build()
            .map_err(|err| format!("build default cert store: {err}"));
    }
    CertStore::from_der_certs(ders.iter().map(Vec::as_slice))
        .map_err(|err| format!("build cert store: {err}"))
}

fn parse_preset_profile(name: &str) -> Option<UtilProfile> {
    match name.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "chrome_131" => Some(UtilProfile::Chrome131),
        "chrome_133" => Some(UtilProfile::Chrome133),
        "chrome_136" => Some(UtilProfile::Chrome136),
        "chrome_145" => Some(UtilProfile::Chrome145),
        "edge_134" => Some(UtilProfile::Edge134),
        "firefox_133" => Some(UtilProfile::Firefox133),
        "firefox_136" => Some(UtilProfile::Firefox136),
        "safari_18" => Some(UtilProfile::Safari18),
        "safari_18_5" | "safari_18.5" => Some(UtilProfile::Safari18_5),
        "okhttp_4_12" | "okhttp_4.12" => Some(UtilProfile::OkHttp4_12),
        "okhttp_5" => Some(UtilProfile::OkHttp5),
        _ => None,
    }
}

fn build_preset_emulation(profile: UtilProfile) -> wreq::Emulation {
    // CRITICAL: headers(false) 且构造 wreq::Emulation 时仅复制 TLS/HTTP1/HTTP2 参数，
    // 绝不带入任何 User-Agent / Accept / Sec-CH-UA 等伪造 HTTP 头。
    let util_emu = UtilEmulation::builder()
        .profile(profile)
        .platform(Platform::MacOS)
        .http2(true)
        .headers(false)
        .build();
    let raw = wreq::IntoEmulation::into_emulation(util_emu);
    let mut builder = wreq::Emulation::builder();
    if let Some(tls) = raw.tls_options {
        builder = builder.tls_options(tls);
    }
    if let Some(h1) = raw.http1_options {
        builder = builder.http1_options(h1);
    }
    if let Some(h2) = raw.http2_options {
        builder = builder.http2_options(h2);
    }
    builder.build("qioqio-preset-transport".into())
}

fn parse_tls_version(raw: &str) -> std::result::Result<TlsVersion, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1.0" | "tls1.0" | "tls_1_0" => Ok(TlsVersion::TLS_1_0),
        "1.1" | "tls1.1" | "tls_1_1" => Ok(TlsVersion::TLS_1_1),
        "1.2" | "tls1.2" | "tls_1_2" => Ok(TlsVersion::TLS_1_2),
        "1.3" | "tls1.3" | "tls_1_3" => Ok(TlsVersion::TLS_1_3),
        other => Err(format!("unsupported TLS version '{other}'")),
    }
}

fn parse_alpn_list(items: &[String]) -> std::result::Result<Vec<AlpnProtocol>, String> {
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        match raw.trim().to_ascii_lowercase().as_str() {
            "h2" | "http2" => out.push(AlpnProtocol::HTTP2),
            "http/1.1" | "http1.1" | "http1" | "http/1.0" => out.push(AlpnProtocol::HTTP1),
            other => return Err(format!("unsupported ALPN protocol '{other}'")),
        }
    }
    Ok(out)
}

fn build_custom_emulation(
    cfg: &EgressTlsCustomConfig,
) -> std::result::Result<(wreq::Emulation, bool), String> {
    let mut tls_builder = TlsOptions::builder();
    let mut force_http1_only = false;

    if !cfg.alpn.is_empty() {
        let alpns = parse_alpn_list(&cfg.alpn)?;
        force_http1_only = alpns == [AlpnProtocol::HTTP1];
        tls_builder = tls_builder.alpn_protocols(alpns);
    } else {
        tls_builder = tls_builder.alpn_protocols([AlpnProtocol::HTTP2, AlpnProtocol::HTTP1]);
    }
    if let Some(min_v) = &cfg.min_tls_version {
        tls_builder = tls_builder.min_tls_version(parse_tls_version(min_v)?);
    }
    if let Some(max_v) = &cfg.max_tls_version {
        tls_builder = tls_builder.max_tls_version(parse_tls_version(max_v)?);
    }
    if let Some(grease) = cfg.grease {
        tls_builder = tls_builder.grease_enabled(grease);
    }
    if let Some(permute) = cfg.permute_extensions {
        tls_builder = tls_builder.permute_extensions(permute);
    }
    if let Some(curves) = &cfg.curves_list {
        let trimmed = curves.trim();
        if trimmed.is_empty() {
            return Err("custom curvesList cannot be empty".to_string());
        }
        tls_builder = tls_builder.curves_list(trimmed.to_string());
    }
    if let Some(ciphers) = &cfg.cipher_list {
        let trimmed = ciphers.trim();
        if trimmed.is_empty() {
            return Err("custom cipherList cannot be empty".to_string());
        }
        tls_builder = tls_builder
            .cipher_list(trimmed.to_string())
            .preserve_tls13_cipher_list(true);
    }
    if let Some(sigalgs) = &cfg.sigalgs_list {
        let trimmed = sigalgs.trim();
        if trimmed.is_empty() {
            return Err("custom sigalgsList cannot be empty".to_string());
        }
        tls_builder = tls_builder.sigalgs_list(trimmed.to_string());
    }
    let tls_opts = tls_builder.build();

    let mut h2_builder = Http2Options::builder()
        .headers_pseudo_order(
            PseudoOrder::builder()
                .extend([
                    PseudoId::Method,
                    PseudoId::Path,
                    PseudoId::Scheme,
                    PseudoId::Authority,
                ])
                .build(),
        )
        .settings_order(
            SettingsOrder::builder()
                .extend([
                    SettingId::HeaderTableSize,
                    SettingId::EnablePush,
                    SettingId::MaxConcurrentStreams,
                    SettingId::InitialWindowSize,
                ])
                .build(),
        );
    if let Some(win) = cfg.h2_initial_window_size {
        h2_builder = h2_builder.initial_window_size(win);
    }
    if let Some(frame) = cfg.h2_max_frame_size {
        h2_builder = h2_builder.max_frame_size(frame);
    }
    if let Some(push) = cfg.h2_enable_push {
        h2_builder = h2_builder.enable_push(push);
    }
    let h2_opts = h2_builder.build();

    let emu = wreq::Emulation::builder()
        .tls_options(tls_opts)
        .http2_options(h2_opts)
        .build("qioqio-custom-transport".into());
    Ok((emu, force_http1_only))
}

fn build_wreq_client(
    binding: &EgressTlsProfileBinding,
    cert_store: CertStore,
    route: &UpstreamRoute,
    connect_timeout: std::time::Duration,
) -> std::result::Result<Client, String> {
    let (emu, force_http1_only) = if binding.profile.eq_ignore_ascii_case("custom") {
        let custom = binding
            .custom
            .as_ref()
            .ok_or_else(|| "profile 'custom' requires custom TLS configuration".to_string())?;
        build_custom_emulation(custom)?
    } else if let Some(preset) = parse_preset_profile(&binding.profile) {
        (build_preset_emulation(preset), false)
    } else {
        return Err(format!("unknown egress TLS profile '{}'", binding.profile));
    };

    let mut builder = Client::builder()
        .emulation(emu)
        .tls_cert_store(cert_store)
        .tls_verify_hostname(true)
        .tls_sni(true)
        .redirect(redirect::Policy::none())
        .referer(false)
        .retry(retry::Policy::never())
        .pool_max_idle_per_host(0)
        .connect_timeout(connect_timeout);

    if force_http1_only {
        builder = builder.http1_only();
    }

    match route {
        UpstreamRoute::Direct => {
            builder = builder.no_proxy();
        }
        UpstreamRoute::Http { host, port } => {
            let formatted = if host.contains(':') && !host.starts_with('[') {
                format!("http://[{host}]:{port}")
            } else {
                format!("http://{host}:{port}")
            };
            let proxy = Proxy::all(&formatted)
                .map_err(|err| format!("invalid upstream CONNECT proxy '{formatted}': {err}"))?;
            builder = builder.proxy(proxy);
        }
        UpstreamRoute::Socks5 { .. } => {
            return Err(
                "wreq egress transport does not enable SOCKS5 proxy; standard transport handles SOCKS5 tunnels"
                    .to_string(),
            );
        }
    }

    builder
        .build()
        .map_err(|err| format!("build wreq client failed: {err}"))
}

fn resolve_observed_ingress_profile(
    observed: Option<&IngressTlsInfo>,
) -> Option<(&'static str, String)> {
    let info = observed?;
    if info.capture_status != "captured" {
        return None;
    }
    let ja4 = info.ja4.as_deref().unwrap_or("");
    let alpn = info.alpn.as_deref().unwrap_or("");
    let ver = info.tls_version.as_deref().unwrap_or("");
    let preset = if alpn.eq_ignore_ascii_case("http/1.1") || ver.contains("1.2") {
        "okhttp_4_12"
    } else if ja4.contains("1715h2") {
        "firefox_136"
    } else if ja4.contains("1516h2") {
        "chrome_136"
    } else if ja4.starts_with("t13d") && alpn.eq_ignore_ascii_case("h2") {
        "safari_18_5"
    } else {
        "chrome_133"
    };
    Some((
        preset,
        format!("observed_ingress_profile_mapped:{preset}"),
    ))
}

fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut current = err.source();
    while let Some(src) = current {
        parts.push(src.to_string());
        current = src.source();
    }
    parts.join(": ")
}

fn alpn_from_version(version: Version) -> Option<String> {
    match version {
        Version::HTTP_2 => Some("h2".to_string()),
        Version::HTTP_11 => Some("http/1.1".to_string()),
        Version::HTTP_10 => Some("http/1.0".to_string()),
        _ => None,
    }
}

fn convert_wreq_response(resp: wreq::Response) -> http::Response<BoxBody> {
    let status = resp.status();
    let version = resp.version();
    let mut headers = resp.headers().clone();
    crate::headers::sanitize_response_headers(&mut headers);
    let stream = resp
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(|err| Box::new(err) as BoxError);
    let boxed: BoxBody = StreamBody::new(stream).boxed_unsync();
    let mut builder = http::Response::builder().status(status).version(version);
    if let Some(dst) = builder.headers_mut() {
        *dst = headers;
    }
    builder
        .body(boxed)
        .unwrap_or_else(|_| http::Response::new(crate::forward::full_body(Bytes::new())))
}
