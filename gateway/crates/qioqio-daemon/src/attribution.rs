//! 入站 TLS 指纹归因融合引擎与画像持久化（`<home>/config/fingerprint-profiles.json`）。
//!
//! 设计红线：
//! - 融合顺序严格为 `authoritative（本机 PID/socket 等强归因） > manual_binding > unique_fingerprint > shared_fingerprint / unknown`；
//! - 当手工绑定或历史画像与本机强归因冲突时，**始终保留强归因并显式标记 `conflict = true`**，绝不静默覆盖；
//! - 多个应用/运行时共享同一 JA4（例如 `node` 与 `pi`）时，标记 `ambiguous = true` 并保留 `candidate_apps`，绝不伪造唯一归因；
//! - 弱指纹与手工绑定**绝不**写回 `AppIdentity::stable_key` 或传入 `PolicyEvaluator`，确保路由/免检/Auth 策略边界不被伪造或误触发。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, Ordering};

use qioqio_contract::{
    ApplicationAttribution, AttributionConfidence, AttributionEvidenceItem,
    AttributionFusionSource, AttributionSource, AttributionTier, FingerprintProfileRecord,
    FingerprintProfilesSnapshot, ManualBindingUpsert, ManualFingerprintBinding,
    QuicCaptureCapability,
};
use qioqio_gateway::flow::FlowRecord;
use qioqio_gateway::{IdentityResolver, PolicyPlane};
use qioqio_platform::SocketProcessResolver;
use qioqio_policy::AppIdentity;
use serde::{Deserialize, Serialize};

use crate::paths::write_private_atomic;

const SCHEMA_VERSION: u32 = 1;
const MAX_JA3_SAMPLES_PER_PROFILE: usize = 16;
const MAX_OBSERVED_APPS_PER_PROFILE: usize = 32;
const MAX_PROFILES: usize = 2048;

/// 将 `qioqio-platform` 只读 Socket->PID 解析器适配为 Gateway `IdentityResolver`。
pub struct SocketIdentityResolver {
    resolver: std::sync::Arc<dyn SocketProcessResolver>,
    listener_port: std::sync::Arc<AtomicU16>,
}

impl std::fmt::Debug for SocketIdentityResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketIdentityResolver")
            .field("listener_port", &self.listener_port.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SocketIdentityResolver {
    #[must_use]
    pub fn new(
        resolver: std::sync::Arc<dyn SocketProcessResolver>,
        listener_port: std::sync::Arc<AtomicU16>,
    ) -> Self {
        Self {
            resolver,
            listener_port,
        }
    }
}

impl IdentityResolver for SocketIdentityResolver {
    fn identify(&self, client_port: u16) -> AppIdentity {
        let listener_port = self.listener_port.load(Ordering::Acquire);
        let Some(proc) = self
            .resolver
            .resolve_client_port(client_port, listener_port)
        else {
            return AppIdentity::default();
        };
        let source = proc.attribution_source();
        let confidence = proc.attribution_confidence();
        AppIdentity {
            name: proc.app_name,
            executable: proc.executable,
            bundle_id: String::new(),
            signing_identifier: String::new(),
            pid: Some(proc.pid),
            process_start_time: proc.start_time,
            launch_session_id: String::new(),
            source,
            confidence,
            script_path: proc.script_path,
            web_domain: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedStoreFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    profiles: BTreeMap<String, FingerprintProfileRecord>,
    #[serde(default)]
    manual_bindings: BTreeMap<String, ManualFingerprintBinding>,
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

/// 线程安全且原子持久化到 `<home>/config/fingerprint-profiles.json` 的指纹画像与归因融合存储。
#[derive(Debug)]
pub struct FingerprintAttributionStore {
    path: Option<PathBuf>,
    state: Mutex<PersistedStoreFile>,
}

impl Default for FingerprintAttributionStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl FingerprintAttributionStore {
    /// 纯内存实例（单测用）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            state: Mutex::new(PersistedStoreFile {
                version: SCHEMA_VERSION,
                ..PersistedStoreFile::default()
            }),
        }
    }

    /// 从 `<home>/config/fingerprint-profiles.json` 装载；文件缺失时以空表启动。
    #[must_use]
    pub fn load_or_init(path: PathBuf) -> Self {
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedStoreFile>(&raw).ok())
            .unwrap_or_else(|| PersistedStoreFile {
                version: SCHEMA_VERSION,
                ..PersistedStoreFile::default()
            });
        Self {
            path: Some(path),
            state: Mutex::new(loaded),
        }
    }

    /// 返回 `<home>/config/fingerprint-profiles.json` 路径（内存实例为 None）。
    #[must_use]
    pub fn file_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 观察当前 `FlowRecord` 并输出融合应用归因（`RequestLog.application_attribution`）。
    ///
    /// 策略硬边界（`A06`）：本方法仅在流日志转换阶段运行，结果绝不回流 `PolicyEvaluator`
    /// 或 `AppIdentity::stable_key`。
    #[must_use]
    pub fn observe_and_fuse(&self, record: &FlowRecord, now_ms: f64) -> ApplicationAttribution {
        let ja4 = record
            .ingress_tls
            .as_ref()
            .and_then(|tls| tls.ja4.as_deref())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let ja3 = record
            .ingress_tls
            .as_ref()
            .and_then(|tls| tls.ja3.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let strong_app = strong_local_app(record);
        let strong_app_id = strong_app
            .as_ref()
            .and_then(|_| non_empty_key(&record.identity_key));

        let (result, snapshot_to_persist) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut dirty = false;

            if let Some(ref ja4_val) = ja4 {
                dirty |= record_profile_observation(
                    &mut guard.profiles,
                    ja4_val,
                    ja3.as_deref(),
                    strong_app.as_deref(),
                    now_ms,
                );
            }

            let attribution =
                fuse_attribution(&guard, record, ja4.as_deref(), strong_app, strong_app_id);
            let to_write = if dirty && self.path.is_some() {
                Some(guard.clone())
            } else {
                None
            };
            (attribution, to_write)
        };

        if let (Some(path), Some(doc)) = (self.path.as_deref(), snapshot_to_persist) {
            persist_doc(path, &doc);
        }
        result
    }

    /// 新增或更新 JA4 -> 应用名称的手工绑定，并原子落盘 `0600`。
    ///
    /// # Errors
    /// 当 `ja4` 或 `app_name` 非法，或原子落盘失败时返回可读错误。
    pub fn upsert_binding(
        &self,
        input: ManualBindingUpsert,
        now_ms: f64,
    ) -> Result<FingerprintProfilesSnapshot, String> {
        let ja4 = normalize_and_validate_ja4(&input.ja4)?;
        let app_name = validate_app_name(&input.app_name)?;
        let note = validate_note(input.note)?;

        let (doc, snapshot) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.manual_bindings.insert(
                ja4.clone(),
                ManualFingerprintBinding {
                    ja4,
                    app_name,
                    note,
                    updated_at: now_ms,
                },
            );
            (guard.clone(), build_snapshot(&guard))
        };

        if let Some(path) = self.path.as_deref() {
            write_doc_strict(path, &doc)?;
        }
        Ok(snapshot)
    }

    /// 删除指定 JA4 的手工绑定（不存在返回 `Ok(None)`）。
    ///
    /// # Errors
    /// 当 `ja4` 非法或原子落盘失败时返回可读错误。
    pub fn remove_binding(
        &self,
        raw_ja4: &str,
    ) -> Result<Option<FingerprintProfilesSnapshot>, String> {
        let ja4 = normalize_and_validate_ja4(raw_ja4)?;
        let (removed, doc, snapshot) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = guard.manual_bindings.remove(&ja4).is_some();
            (removed, guard.clone(), build_snapshot(&guard))
        };
        if !removed {
            return Ok(None);
        }
        if let Some(path) = self.path.as_deref() {
            write_doc_strict(path, &doc)?;
        }
        Ok(Some(snapshot))
    }

    /// 读取当前所有观测画像、手工绑定与真实 QUIC 采集能力声明。
    #[must_use]
    pub fn snapshot(&self) -> FingerprintProfilesSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        build_snapshot(&guard)
    }
}

fn strong_local_app(record: &FlowRecord) -> Option<String> {
    if record.identity_source == AttributionSource::Unknown {
        return None;
    }
    let name = record.app.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("unknown") {
        return None;
    }
    Some(name.to_string())
}

fn non_empty_key(key: &str) -> Option<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed == "unknown" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn record_profile_observation(
    profiles: &mut BTreeMap<String, FingerprintProfileRecord>,
    ja4: &str,
    ja3: Option<&str>,
    strong_app: Option<&str>,
    now_ms: f64,
) -> bool {
    let mut structural_change = false;
    if !profiles.contains_key(ja4) {
        if profiles.len() >= MAX_PROFILES
            && let Some(oldest) = profiles
                .iter()
                .min_by(|(_, a), (_, b)| {
                    a.last_seen_at
                        .partial_cmp(&b.last_seen_at)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(k, _)| k.clone())
        {
            profiles.remove(&oldest);
        }
        structural_change = true;
    }

    let entry = profiles
        .entry(ja4.to_string())
        .or_insert_with(|| FingerprintProfileRecord {
            ja4: ja4.to_string(),
            ..FingerprintProfileRecord::default()
        });

    entry.total_observations = entry.total_observations.saturating_add(1);
    entry.last_seen_at = now_ms;
    if entry.total_observations == 1 || entry.total_observations.is_multiple_of(32) {
        structural_change = true;
    }

    if let Some(ja3_val) = ja3
        && !entry.ja3_samples.iter().any(|existing| existing == ja3_val)
        && entry.ja3_samples.len() < MAX_JA3_SAMPLES_PER_PROFILE
    {
        entry.ja3_samples.push(ja3_val.to_string());
        structural_change = true;
    }

    // 绝不把 `"unknown"` 混入 observed_apps，避免未捕获 PID 时污染单义画像或伪造碰撞
    if let Some(app) = strong_app
        && !entry
            .observed_apps
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(app))
        && entry.observed_apps.len() < MAX_OBSERVED_APPS_PER_PROFILE
    {
        entry.observed_apps.push(app.to_string());
        entry.observed_apps.sort();
        structural_change = true;
    }

    entry.ambiguous = entry.observed_apps.len() > 1;
    entry.suggested_app = if entry.observed_apps.len() == 1 {
        Some(entry.observed_apps[0].clone())
    } else {
        None
    };

    structural_change
}

fn fuse_attribution(
    doc: &PersistedStoreFile,
    record: &FlowRecord,
    ja4: Option<&str>,
    strong_app: Option<String>,
    strong_app_id: Option<String>,
) -> ApplicationAttribution {
    let profile = ja4.and_then(|j| doc.profiles.get(j));
    let manual = ja4.and_then(|j| doc.manual_bindings.get(j));

    // 1. 强本地归因优先级最高（本机 PID / socket / launch / wrapper）
    if let Some(app_name) = strong_app {
        let mut conflict = false;
        let mut notes: Vec<String> = Vec::new();
        let pid_suffix = record
            .client_pid
            .map(|pid| format!("（pid={pid}）"))
            .unwrap_or_default();

        if let Some(manual_binding) = manual
            && !manual_binding.app_name.eq_ignore_ascii_case(&app_name)
        {
            conflict = true;
            notes.push(format!(
                "已采信本机强归因 {app_name}{pid_suffix}，与 JA4 手工绑定（{}）冲突，已保留强归因",
                manual_binding.app_name
            ));
        }

        let (ambiguous, candidate_apps) = if let Some(prof) = profile
            && prof.observed_apps.len() > 1
        {
            if notes.is_empty() {
                notes.push(format!(
                    "通过本机 {:?} 确认 {app_name}{pid_suffix}；该 JA4 也曾被 {} 共用",
                    record.identity_source,
                    prof.observed_apps.join(", ")
                ));
            }
            (true, prof.observed_apps.clone())
        } else {
            if notes.is_empty() {
                notes.push(format!(
                    "通过本机 {:?} 强归因确认 {app_name}{pid_suffix}",
                    record.identity_source
                ));
            }
            (false, Vec::new())
        };

        let mut evidence = vec![AttributionEvidenceItem {
            kind: "identity_source".to_string(),
            tier: AttributionTier::Verified,
            value: format!("{:?}", record.identity_source),
        }];
        if let Some(pid) = record.client_pid {
            evidence.push(AttributionEvidenceItem {
                kind: "pid".to_string(),
                tier: AttributionTier::Verified,
                value: format!("pid={pid}"),
            });
        }
        if !record.session_id.is_empty() {
            evidence.push(AttributionEvidenceItem {
                kind: "launch_session".to_string(),
                tier: AttributionTier::Verified,
                value: record.session_id.clone(),
            });
        }
        if !record.identity_key.is_empty() {
            evidence.push(AttributionEvidenceItem {
                kind: "identity_key".to_string(),
                tier: AttributionTier::Verified,
                value: record.identity_key.clone(),
            });
        }
        if !record.endpoint_id.is_empty() {
            evidence.push(AttributionEvidenceItem {
                kind: "endpoint".to_string(),
                tier: AttributionTier::Inferred,
                value: record.endpoint_id.clone(),
            });
        }
        if let Some(ja4_val) = ja4 {
            evidence.push(AttributionEvidenceItem {
                kind: "ja4_fingerprint".to_string(),
                tier: AttributionTier::Inferred,
                value: ja4_val.to_string(),
            });
        }

        let tier = if record.identity_confidence == AttributionConfidence::Authoritative
            || record.client_pid.is_some()
        {
            AttributionTier::Verified
        } else {
            AttributionTier::Inferred
        };

        return ApplicationAttribution {
            app_name,
            app_id: strong_app_id,
            attribution_source: AttributionFusionSource::Authoritative,
            confidence: record.identity_confidence,
            ja4: ja4.map(ToOwned::to_owned),
            ambiguous,
            conflict,
            candidate_apps,
            explanation: Some(notes.join("；")),
            tier: Some(tier),
            evidence,
        };
    }

    // 2. 用户手工绑定（无强本地归因时的第二顺位，非权威，不进入策略层）
    if let Some(manual_binding) = manual {
        let candidate_apps = profile
            .filter(|prof| prof.observed_apps.len() > 1)
            .map(|prof| prof.observed_apps.clone())
            .unwrap_or_default();
        let mut explanation = format!(
            "命中用户针对该 JA4 的手工绑定（{}）；本连接未获得本机 PID，仅作观测标注，不参与策略路由",
            manual_binding.app_name
        );
        if !candidate_apps.is_empty() {
            explanation.push_str(&format!(
                "；注：历史曾在该 JA4 上观察到多应用（{}）",
                candidate_apps.join(", ")
            ));
        }
        let mut evidence = vec![AttributionEvidenceItem {
            kind: "manual_binding".to_string(),
            tier: AttributionTier::Inferred,
            value: manual_binding.app_name.clone(),
        }];
        if let Some(ja4_val) = ja4 {
            evidence.push(AttributionEvidenceItem {
                kind: "ja4_fingerprint".to_string(),
                tier: AttributionTier::Inferred,
                value: ja4_val.to_string(),
            });
        }
        return ApplicationAttribution {
            app_name: manual_binding.app_name.clone(),
            app_id: None,
            attribution_source: AttributionFusionSource::ManualBinding,
            confidence: AttributionConfidence::Unknown,
            ja4: ja4.map(ToOwned::to_owned),
            ambiguous: false,
            conflict: false,
            candidate_apps,
            explanation: Some(explanation),
            tier: Some(AttributionTier::Inferred),
            evidence,
        };
    }

    // 3 / 4. 历史指纹画像（单义弱特征 vs 多应用共享碰撞）
    if let Some(prof) = profile {
        if prof.observed_apps.len() == 1 {
            let app = prof.observed_apps[0].clone();
            let mut evidence = vec![AttributionEvidenceItem {
                kind: "unique_fingerprint_history".to_string(),
                tier: AttributionTier::Inferred,
                value: app.clone(),
            }];
            if let Some(ja4_val) = ja4 {
                evidence.push(AttributionEvidenceItem {
                    kind: "ja4_fingerprint".to_string(),
                    tier: AttributionTier::Inferred,
                    value: ja4_val.to_string(),
                });
            }
            return ApplicationAttribution {
                app_name: app.clone(),
                app_id: None,
                attribution_source: AttributionFusionSource::UniqueFingerprint,
                confidence: AttributionConfidence::Unknown,
                ja4: ja4.map(ToOwned::to_owned),
                ambiguous: false,
                conflict: false,
                candidate_apps: Vec::new(),
                explanation: Some(format!(
                    "单义指纹弱推断：{app}（该 JA4 仅在单个已知应用上出现过，未获得本机 PID，绝不触发路由策略）"
                )),
                tier: Some(AttributionTier::Inferred),
                evidence,
            };
        }
        if prof.observed_apps.len() > 1 {
            let candidates = prof.observed_apps.clone();
            let mut evidence = Vec::new();
            if let Some(ja4_val) = ja4 {
                evidence.push(AttributionEvidenceItem {
                    kind: "shared_ja4_collision".to_string(),
                    tier: AttributionTier::Unknown,
                    value: format!("{ja4_val} -> [{}]", candidates.join(", ")),
                });
            }
            return ApplicationAttribution {
                app_name: "unknown".to_string(),
                app_id: None,
                attribution_source: AttributionFusionSource::SharedFingerprint,
                confidence: AttributionConfidence::Unknown,
                ja4: ja4.map(ToOwned::to_owned),
                ambiguous: true,
                conflict: false,
                candidate_apps: candidates.clone(),
                explanation: Some(format!(
                    "共享指纹碰撞：该 JA4 曾被 {} 共享使用且本连接未获 PID，保持 unknown 并列出候选",
                    candidates.join(", ")
                )),
                tier: Some(AttributionTier::Unknown),
                evidence,
            };
        }
    }

    // 5. 未知
    let mut evidence = Vec::new();
    if let Some(ja4_val) = ja4 {
        evidence.push(AttributionEvidenceItem {
            kind: "ja4_fingerprint".to_string(),
            tier: AttributionTier::Inferred,
            value: ja4_val.to_string(),
        });
    }
    if !record.endpoint_id.is_empty() {
        evidence.push(AttributionEvidenceItem {
            kind: "endpoint".to_string(),
            tier: AttributionTier::Inferred,
            value: record.endpoint_id.clone(),
        });
    }
    ApplicationAttribution {
        app_name: "unknown".to_string(),
        app_id: None,
        attribution_source: AttributionFusionSource::Unknown,
        confidence: AttributionConfidence::Unknown,
        ja4: ja4.map(ToOwned::to_owned),
        ambiguous: false,
        conflict: false,
        candidate_apps: Vec::new(),
        explanation: Some(if ja4.is_some() {
            "暂未获得本机 PID，且该 JA4 尚未形成唯一历史画像或手工绑定".to_string()
        } else {
            "暂未获得本机 PID 与入站 TLS JA4".to_string()
        }),
        tier: Some(AttributionTier::Unknown),
        evidence,
    }
}

fn build_snapshot(doc: &PersistedStoreFile) -> FingerprintProfilesSnapshot {
    let mut profiles: Vec<FingerprintProfileRecord> = doc.profiles.values().cloned().collect();
    profiles.sort_by(|a, b| {
        b.last_seen_at
            .partial_cmp(&a.last_seen_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.ja4.cmp(&b.ja4))
    });
    let manual_bindings: Vec<ManualFingerprintBinding> =
        doc.manual_bindings.values().cloned().collect();
    FingerprintProfilesSnapshot {
        profiles,
        manual_bindings,
        quic_capability: runtime_quic_capability(),
    }
}

/// 当前运行时 QUIC Initial 指纹采集真实能力声明（如实披露为 `unobservable`）。
#[must_use]
pub fn runtime_quic_capability() -> QuicCaptureCapability {
    qioqio_capture::current_runtime_quic_capability()
}

/// 校验并规范化 JA4 字符串（标准 3 段 `10_12_12` 小写字符）。
///
/// # Errors
/// 格式不符合标准 JA4 时返回可读校验错误。
pub fn normalize_and_validate_ja4(raw: &str) -> Result<String, String> {
    let ja4 = raw.trim().to_ascii_lowercase();
    let parts: Vec<&str> = ja4.split('_').collect();
    if parts.len() != 3 {
        return Err("invalid ja4 format: expected 3 underscore-separated segments".to_string());
    }
    let a = parts[0].as_bytes();
    if a.len() != 10
        || !matches!(a[0], b't' | b'q' | b'd')
        || !a.iter().all(u8::is_ascii_alphanumeric)
    {
        return Err(
            "invalid ja4 prefix: expected 10 alphanumeric chars starting with t/q/d".to_string(),
        );
    }
    if parts[1].len() != 12 || !parts[1].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid ja4 cipher hash segment: expected 12 hex chars".to_string());
    }
    if parts[2].len() != 12 || !parts[2].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid ja4 extension hash segment: expected 12 hex chars".to_string());
    }
    Ok(ja4)
}

fn validate_app_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("unknown")
        || trimmed.len() > 64
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(
            "invalid appName: must be 1..=64 printable chars and not 'unknown'".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

fn validate_note(raw: Option<String>) -> Result<Option<String>, String> {
    match raw {
        None => Ok(None),
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.len() > 200 || trimmed.chars().any(char::is_control) {
                Err("invalid note: max 200 chars without control characters".to_string())
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

fn persist_doc(path: &Path, doc: &PersistedStoreFile) {
    let _ = write_doc_strict(path, doc);
}

fn write_doc_strict(path: &Path, doc: &PersistedStoreFile) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(doc)
        .map_err(|err| format!("serialize fingerprint profiles failed: {err}"))?;
    write_private_atomic(path, &json)
        .map_err(|err| format!("persist fingerprint profiles failed: {err}"))
}

/// 验证规则边界辅助：强策略评估仅使用非弱指纹推导出的 `AppIdentity`，确保弱特征与手工绑定永不改变路由/免检结论。
#[must_use]
pub fn evaluate_policy_without_fingerprints(
    plane: &PolicyPlane,
    host: &str,
    port: u16,
    path: &str,
    identity: &AppIdentity,
) -> qioqio_contract::PolicyDecision {
    plane.request_decision(
        identity,
        host,
        port,
        "POST",
        path,
        false,
        qioqio_contract::IngressMode::SystemProxy,
    )
}

/// 将 `observed_apps` 的排序顺序标准化以便界面展示与单测断言。
#[must_use]
pub fn sorted_unique_apps(apps: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = apps.iter().cloned().collect();
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::IngressTlsInfo;
    use qioqio_platform::FakeSocketProcessResolver;
    use qioqio_platform::SocketPeerProcess;
    use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore};

    fn tls_record(ja4: &str, ja3: &str) -> IngressTlsInfo {
        IngressTlsInfo {
            transport: Some("tcp".to_string()),
            tls_version: Some("TLS 1.3".to_string()),
            alpn: Some("http/1.1".to_string()),
            sni_present: Some(true),
            ja3: Some(ja3.to_string()),
            ja3_raw: None,
            ja4: Some(ja4.to_string()),
            capture_status: "captured".to_string(),
            capture_point: "frontend_connect_mitm".to_string(),
            observed_at: Some(1_000),
            parser_version: Some("qioqio-tls-fp/1".to_string()),
        }
    }

    #[test]
    fn shared_ja4_collision_between_node_and_pi_marks_ambiguous_and_refuses_promotion() {
        let store = FingerprintAttributionStore::in_memory();
        let node_ja4 = "t13d5212h1_b262b3658495_e44827223d20";
        let node_ja3 = "209633c917b89d87ebf00565d15105b5";

        // 1. 裸 node（强 socket 归因）
        let node_flow = FlowRecord {
            app: "node".to_string(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            identity_key: "exec:/opt/homebrew/bin/node".to_string(),
            client_pid: Some(35501),
            ingress_tls: Some(tls_record(node_ja4, node_ja3)),
            ..FlowRecord::default()
        };
        let node_attr = store.observe_and_fuse(&node_flow, 100.0);
        assert_eq!(node_attr.app_name, "node");
        assert_eq!(
            node_attr.attribution_source,
            AttributionFusionSource::Authoritative
        );
        assert_eq!(node_attr.tier, Some(AttributionTier::Verified));
        assert!(node_attr.evidence.iter().any(|e| e.kind == "pid"));
        assert!(!node_attr.ambiguous);

        // 在只见过 node 时，缺失 PID 会给出弱单义推断
        let unknown_single = FlowRecord {
            ingress_tls: Some(tls_record(node_ja4, node_ja3)),
            ..FlowRecord::default()
        };
        let weak_attr = store.observe_and_fuse(&unknown_single, 150.0);
        assert_eq!(weak_attr.app_name, "node");
        assert_eq!(
            weak_attr.attribution_source,
            AttributionFusionSource::UniqueFingerprint
        );
        assert_eq!(weak_attr.tier, Some(AttributionTier::Inferred));
        assert_eq!(weak_attr.app_id, None);
        assert_eq!(weak_attr.confidence, AttributionConfidence::Unknown);

        // 2. 真实 pi（运行在同款 Node TLS 栈上，通过 script_path 被强归因为 pi）
        let pi_flow = FlowRecord {
            app: "pi".to_string(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            identity_key: "exec:/opt/node_modules/@earendil-works/pi-coding-agent/cli.js"
                .to_string(),
            client_pid: Some(36700),
            ingress_tls: Some(tls_record(node_ja4, node_ja3)),
            ..FlowRecord::default()
        };
        let pi_attr = store.observe_and_fuse(&pi_flow, 200.0);
        assert_eq!(pi_attr.app_name, "pi");
        assert_eq!(
            pi_attr.attribution_source,
            AttributionFusionSource::Authoritative
        );
        assert!(pi_attr.ambiguous);
        assert_eq!(
            sorted_unique_apps(&pi_attr.candidate_apps),
            vec!["node", "pi"]
        );

        // 3. 碰撞后，再次缺失 PID 时拒绝伪造唯一应用，返回 shared_fingerprint + candidates
        let unknown_after_collision = FlowRecord {
            ingress_tls: Some(tls_record(node_ja4, node_ja3)),
            ..FlowRecord::default()
        };
        let shared = store.observe_and_fuse(&unknown_after_collision, 250.0);
        assert_eq!(shared.app_name, "unknown");
        assert_eq!(
            shared.attribution_source,
            AttributionFusionSource::SharedFingerprint
        );
        assert_eq!(shared.tier, Some(AttributionTier::Unknown));
        assert!(shared.ambiguous);
        assert_eq!(
            sorted_unique_apps(&shared.candidate_apps),
            vec!["node", "pi"]
        );
    }

    #[test]
    fn manual_binding_persists_conflicts_with_strong_identity_and_revokes_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-attr-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("fingerprint-profiles.json");
        let ja4 = "t13d1713h1_5b57614c22b0_7f527383e249";
        let ja3 = "1523504b38f0fae0d881d4b6554aac1b";

        let store = FingerprintAttributionStore::load_or_init(path.clone());
        store
            .upsert_binding(
                ManualBindingUpsert {
                    ja4: ja4.to_string(),
                    app_name: "claude".to_string(),
                    note: Some("manual label".to_string()),
                },
                500.0,
            )
            .expect("upsert binding");

        // 重载磁盘状态后依然生效（含 0600 权限文件）
        let reloaded = FingerprintAttributionStore::load_or_init(path.clone());
        let unknown_flow = FlowRecord {
            ingress_tls: Some(tls_record(ja4, ja3)),
            ..FlowRecord::default()
        };
        let manual_hit = reloaded.observe_and_fuse(&unknown_flow, 600.0);
        assert_eq!(manual_hit.app_name, "claude");
        assert_eq!(
            manual_hit.attribution_source,
            AttributionFusionSource::ManualBinding
        );
        assert!(!manual_hit.conflict);

        // 若强本机 PID 明确指向 "pi"，强归因胜出并标出 conflict = true
        let strong_pi = FlowRecord {
            app: "pi".to_string(),
            identity_source: AttributionSource::SocketAttribution,
            identity_confidence: AttributionConfidence::BestEffort,
            identity_key: "exec:/usr/local/bin/pi".to_string(),
            client_pid: Some(777),
            ingress_tls: Some(tls_record(ja4, ja3)),
            ..FlowRecord::default()
        };
        let conflict_attr = reloaded.observe_and_fuse(&strong_pi, 700.0);
        assert_eq!(conflict_attr.app_name, "pi");
        assert_eq!(
            conflict_attr.attribution_source,
            AttributionFusionSource::Authoritative
        );
        assert!(conflict_attr.conflict);

        // 撤销手工绑定后，不再命手工分支
        let after_remove = reloaded
            .remove_binding(ja4)
            .expect("remove")
            .expect("was present");
        assert!(after_remove.manual_bindings.is_empty());
        let after_revoke = reloaded.observe_and_fuse(&unknown_flow, 800.0);
        assert_ne!(
            after_revoke.attribution_source,
            AttributionFusionSource::ManualBinding
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_identity_resolver_and_policy_remain_isolated_from_fingerprints() {
        let fake = std::sync::Arc::new(FakeSocketProcessResolver::new());
        let port = std::sync::Arc::new(AtomicU16::new(18080));
        fake.insert_for_listener(
            18080,
            55123,
            SocketPeerProcess {
                pid: 35870,
                ppid: None,
                start_time: Some(123.0),
                comm: "claude".into(),
                executable: "/opt/homebrew/bin/claude".into(),
                script_path: String::new(),
                signing_identifier: None,
                app_name: "claude".into(),
                is_known_agent: true,
            },
        );
        let resolver = SocketIdentityResolver::new(fake, port);
        let resolved = resolver.identify(55123);
        assert_eq!(resolved.name, "claude");
        assert_eq!(resolved.source, AttributionSource::SocketAttribution);
        assert_eq!(resolved.confidence, AttributionConfidence::BestEffort);
        let stable_before = resolved.stable_key();

        let unknown = resolver.identify(55999);
        assert_eq!(unknown.name, "unknown");
        assert_eq!(unknown.stable_key(), "unknown");

        // 即便往 attribution store 写入 JA4 手工绑定，unknown 请求的 AppIdentity::stable_key
        // 与 PolicyEvaluator 评估结果仍丝毫不受弱指纹影响（A06 红线）。
        let store = FingerprintAttributionStore::in_memory();
        let ja4 = "t13d1713h1_5b57614c22b0_7f527383e249";
        store
            .upsert_binding(
                ManualBindingUpsert {
                    ja4: ja4.to_string(),
                    app_name: "claude".to_string(),
                    note: None,
                },
                900.0,
            )
            .expect("bind");
        let plane = PolicyPlane::new(
            BypassConfig::empty(),
            OrderedRuleStore::new(),
            EndpointRegistry::builtin(),
        );
        let dec_unknown = evaluate_policy_without_fingerprints(
            &plane,
            "api.anthropic.com",
            443,
            "/v1/messages",
            &unknown,
        );
        let dec_resolved = evaluate_policy_without_fingerprints(
            &plane,
            "api.anthropic.com",
            443,
            "/v1/messages",
            &resolved,
        );
        assert_eq!(stable_before, "exec:/opt/homebrew/bin/claude");
        assert_eq!(unknown.stable_key(), "unknown");
        // Policy 仅取决于 PolicyPlane 默认/显式规则 + AppIdentity（无 TLS 指纹输入）
        assert_eq!(dec_unknown.strategy, dec_resolved.strategy);
    }
}
