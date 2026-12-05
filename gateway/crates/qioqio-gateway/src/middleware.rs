//! Stage 06：可组合、确定性、隔离的 Gateway Request / ResponseHeaders Middleware 管道。
//!
//! 边界与安全约束：
//! - Middleware 仅负责短时、确定性、请求路径内的轻量变换，不引入脚本运行时或 Tool Calling Loop；
//! - Routing Strategy 只负责候选排序，不混入 Middleware；
//! - 默认按 `(order, id)` 确定性顺序执行；禁用后立即恢复零解析快速直通；
//! - 受保护凭据/传输头与内部安全边界永不可被插件绕过（`BlockedSecurity`）；
//! - `SystemPromptInject` 必须显式启用，仅在 Trace 记录长度变化与 SHA-256 摘要，不落敏感正文；
//! - 流式响应路径绝不缓冲整包响应正文，仅可调整安全响应头。

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use qioqio_contract::{
    MiddlewareErrorPolicy, MiddlewareKind, MiddlewarePhase, MiddlewarePreviewResult,
    MiddlewareSpec, MiddlewareStatus, MiddlewareTraceEntry,
};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::llm::AdapterKind;

const PROTECTED_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "x-goog-api-key",
    "x-agent-router-token",
    "x-agent-router-app",
    "x-agent-router-forward-host",
    "host",
    "content-length",
    "transfer-encoding",
];

const PROTECTED_JSON_KEYS: &[&str] = &[
    "api_key",
    "apiKey",
    "authorization",
    "token",
    "secret",
    "password",
    "private_key",
];

/// 请求开始冻结的不可变 Middleware 快照。
#[derive(Debug, Clone, Default)]
pub struct MiddlewareSnapshot {
    pub version: u64,
    pub specs: Vec<MiddlewareSpec>,
}

/// 线程安全、支持原子热替换的 Gateway Middleware 管道。
#[derive(Debug)]
pub struct MiddlewarePipeline {
    inner: RwLock<Arc<MiddlewareSnapshot>>,
}

impl Default for MiddlewarePipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl MiddlewarePipeline {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(Arc::new(MiddlewareSnapshot::default())),
        }
    }

    #[must_use]
    pub fn from_specs(version: u64, specs: Vec<MiddlewareSpec>) -> Self {
        let pipe = Self::new();
        pipe.replace_all(version, specs);
        pipe
    }

    /// 原子替换全量规则（按 `(order, id)` 排好确定性执行序）。
    pub fn replace_all(&self, version: u64, mut specs: Vec<MiddlewareSpec>) {
        specs.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        let next = Arc::new(MiddlewareSnapshot { version, specs });
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next;
    }

    /// 冻结当前请求生命周期内只读快照（控制面并发改写绝不撕裂在途请求）。
    #[must_use]
    pub fn freeze(&self) -> Arc<MiddlewareSnapshot> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 导出当前配置版本与规范列表。
    #[must_use]
    pub fn list(&self) -> (u64, Vec<MiddlewareSpec>) {
        let snap = self.freeze();
        (snap.version, snap.specs.clone())
    }

    /// 在请求路径提交上游之前应用所有启用的 `Request` 阶段 Middleware。
    pub async fn apply_request(
        &self,
        snapshot: &MiddlewareSnapshot,
        adapter: Option<AdapterKind>,
        headers: &mut HeaderMap,
        body_bytes: Option<&[u8]>,
    ) -> MiddlewareRequestOutcome {
        let active: Vec<&MiddlewareSpec> = snapshot
            .specs
            .iter()
            .filter(|s| s.enabled && s.phase == MiddlewarePhase::Request)
            .collect();
        if active.is_empty() {
            return MiddlewareRequestOutcome::default();
        }

        let needs_body = active.iter().any(|s| {
            matches!(
                s.kind,
                MiddlewareKind::ParamTransform
                    | MiddlewareKind::ModelAlias
                    | MiddlewareKind::SystemPromptInject
                    | MiddlewareKind::HistoryTrim
                    | MiddlewareKind::SensitiveRedact
            )
        });

        let mut body_json: Option<Value> = if needs_body {
            body_bytes.and_then(|raw| serde_json::from_slice::<Value>(raw).ok())
        } else {
            None
        };

        let mut trace = Vec::with_capacity(active.len());
        let mut any_headers_modified = false;
        let mut any_body_modified = false;

        for spec in active {
            let step_start = Instant::now();
            let prev_headers = headers.clone();
            let prev_body = body_json.clone();

            let sim_delay_ms = spec.config.get("_testDelayMs").and_then(Value::as_u64);
            let timeout_dur = Duration::from_millis(spec.timeout_ms.clamp(1, 5000));

            let exec_res = tokio::time::timeout(timeout_dur, async {
                if let Some(delay) = sim_delay_ms {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                catch_unwind(AssertUnwindSafe(|| {
                    run_request_step(spec, adapter, headers, body_json.as_mut())
                }))
            })
            .await;

            let duration_us = step_start.elapsed().as_micros() as u64;
            match exec_res {
                Err(_elapsed) => {
                    *headers = prev_headers;
                    body_json = prev_body;
                    if spec.error_policy == MiddlewareErrorPolicy::FailClosed {
                        let reason = format!(
                            "middleware '{}' timed out after {}ms (fail_closed)",
                            spec.id, spec.timeout_ms
                        );
                        trace.push(MiddlewareTraceEntry {
                            id: spec.id.clone(),
                            kind: spec.kind,
                            phase: spec.phase,
                            order: spec.order,
                            duration_us,
                            status: MiddlewareStatus::TimedOut,
                            modified: false,
                            prompt_mutated: false,
                            note: Some(reason.clone()),
                        });
                        return MiddlewareRequestOutcome {
                            modified: any_headers_modified || any_body_modified,
                            body_bytes: None,
                            headers_modified: any_headers_modified,
                            rejected: Some((StatusCode::BAD_GATEWAY, reason)),
                            trace,
                        };
                    }
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: MiddlewareStatus::TimedOut,
                        modified: false,
                        prompt_mutated: false,
                        note: Some(format!("timed out after {}ms (fail_open)", spec.timeout_ms)),
                    });
                }
                Ok(Err(_panic)) => {
                    *headers = prev_headers;
                    body_json = prev_body;
                    if spec.error_policy == MiddlewareErrorPolicy::FailClosed {
                        let reason = format!("middleware '{}' panicked (fail_closed)", spec.id);
                        trace.push(MiddlewareTraceEntry {
                            id: spec.id.clone(),
                            kind: spec.kind,
                            phase: spec.phase,
                            order: spec.order,
                            duration_us,
                            status: MiddlewareStatus::ErrorFailClosed,
                            modified: false,
                            prompt_mutated: false,
                            note: Some(reason.clone()),
                        });
                        return MiddlewareRequestOutcome {
                            modified: any_headers_modified || any_body_modified,
                            body_bytes: None,
                            headers_modified: any_headers_modified,
                            rejected: Some((StatusCode::BAD_GATEWAY, reason)),
                            trace,
                        };
                    }
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: MiddlewareStatus::ErrorFailOpen,
                        modified: false,
                        prompt_mutated: false,
                        note: Some("panic isolated (fail_open)".into()),
                    });
                }
                Ok(Ok(Err(err))) => {
                    *headers = prev_headers;
                    body_json = prev_body;
                    if err.security_blocked {
                        trace.push(MiddlewareTraceEntry {
                            id: spec.id.clone(),
                            kind: spec.kind,
                            phase: spec.phase,
                            order: spec.order,
                            duration_us,
                            status: MiddlewareStatus::BlockedSecurity,
                            modified: false,
                            prompt_mutated: false,
                            note: Some(err.message),
                        });
                        continue;
                    }
                    if spec.error_policy == MiddlewareErrorPolicy::FailClosed {
                        let reason = format!("middleware '{}' failed: {}", spec.id, err.message);
                        trace.push(MiddlewareTraceEntry {
                            id: spec.id.clone(),
                            kind: spec.kind,
                            phase: spec.phase,
                            order: spec.order,
                            duration_us,
                            status: MiddlewareStatus::ErrorFailClosed,
                            modified: false,
                            prompt_mutated: false,
                            note: Some(reason.clone()),
                        });
                        return MiddlewareRequestOutcome {
                            modified: any_headers_modified || any_body_modified,
                            body_bytes: None,
                            headers_modified: any_headers_modified,
                            rejected: Some((StatusCode::BAD_GATEWAY, reason)),
                            trace,
                        };
                    }
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: MiddlewareStatus::ErrorFailOpen,
                        modified: false,
                        prompt_mutated: false,
                        note: Some(err.message),
                    });
                }
                Ok(Ok(Ok(step))) => {
                    if step.header_modified {
                        any_headers_modified = true;
                    }
                    if step.body_modified {
                        any_body_modified = true;
                    }
                    let modified = step.header_modified || step.body_modified;
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: if modified {
                            MiddlewareStatus::Applied
                        } else {
                            MiddlewareStatus::Skipped
                        },
                        modified,
                        prompt_mutated: step.prompt_mutated,
                        note: step.note,
                    });
                }
            }
        }

        let out_bytes = if any_body_modified
            && let Some(val) = body_json
            && let Ok(vec) = serde_json::to_vec(&val)
        {
            Some(Bytes::from(vec))
        } else {
            None
        };

        MiddlewareRequestOutcome {
            modified: any_headers_modified || out_bytes.is_some(),
            body_bytes: out_bytes,
            headers_modified: any_headers_modified,
            rejected: None,
            trace,
        }
    }

    /// 响应头阶段 Middleware（绝不触碰或缓冲响应 Body 流）。
    pub fn apply_response_headers(
        &self,
        snapshot: &MiddlewareSnapshot,
        headers: &mut HeaderMap,
    ) -> Vec<MiddlewareTraceEntry> {
        let active: Vec<&MiddlewareSpec> = snapshot
            .specs
            .iter()
            .filter(|s| s.enabled && s.phase == MiddlewarePhase::ResponseHeaders)
            .collect();
        if active.is_empty() {
            return Vec::new();
        }
        let mut trace = Vec::with_capacity(active.len());
        for spec in active {
            let start = Instant::now();
            let prev = headers.clone();
            let res = catch_unwind(AssertUnwindSafe(|| {
                apply_header_rules(&spec.config, headers)
            }));
            let duration_us = start.elapsed().as_micros() as u64;
            match res {
                Err(_) => {
                    *headers = prev;
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: MiddlewareStatus::ErrorFailOpen,
                        modified: false,
                        prompt_mutated: false,
                        note: Some("panic isolated on response headers".into()),
                    });
                }
                Ok(Err(err)) => {
                    *headers = prev;
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: if err.security_blocked {
                            MiddlewareStatus::BlockedSecurity
                        } else {
                            MiddlewareStatus::ErrorFailOpen
                        },
                        modified: false,
                        prompt_mutated: false,
                        note: Some(err.message),
                    });
                }
                Ok(Ok((changed, note))) => {
                    trace.push(MiddlewareTraceEntry {
                        id: spec.id.clone(),
                        kind: spec.kind,
                        phase: spec.phase,
                        order: spec.order,
                        duration_us,
                        status: if changed {
                            MiddlewareStatus::Applied
                        } else {
                            MiddlewareStatus::Skipped
                        },
                        modified: changed,
                        prompt_mutated: false,
                        note,
                    });
                }
            }
        }
        trace
    }

    /// 控制面预检接口：使用当前冻结快照对示例请求做无副作用 Dry Preview。
    pub async fn preview(
        &self,
        adapter: Option<AdapterKind>,
        raw_headers: &BTreeMap<String, String>,
        mut body: Value,
    ) -> MiddlewarePreviewResult {
        let snapshot = self.freeze();
        let mut hmap = HeaderMap::new();
        for (k, v) in raw_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                hmap.insert(hn, hv);
            }
        }
        let body_bytes = serde_json::to_vec(&body).ok();
        let outcome = self
            .apply_request(&snapshot, adapter, &mut hmap, body_bytes.as_deref())
            .await;

        let mut out_headers = BTreeMap::new();
        for (k, v) in &hmap {
            if let Ok(vs) = v.to_str() {
                out_headers.insert(k.as_str().to_string(), vs.to_string());
            }
        }
        if let Some(ref b) = outcome.body_bytes
            && let Ok(parsed) = serde_json::from_slice::<Value>(b)
        {
            body = parsed;
        }
        MiddlewarePreviewResult {
            allowed: outcome.rejected.is_none(),
            error: outcome.rejected.map(|(_, msg)| msg),
            modified: outcome.modified,
            headers: out_headers,
            body,
            trace: outcome.trace,
        }
    }
}

/// 请求阶段 Middleware 管道结果。
#[derive(Debug, Default)]
pub struct MiddlewareRequestOutcome {
    pub modified: bool,
    pub body_bytes: Option<Bytes>,
    pub headers_modified: bool,
    pub rejected: Option<(StatusCode, String)>,
    pub trace: Vec<MiddlewareTraceEntry>,
}

/// 校验一条 Middleware 配置的安全边界与字段合法性。
///
/// # Errors
/// 空 ID/名称、非法超时、阶段不匹配，或试图修改受保护凭据/安全头时返回错误说明。
pub fn validate_middleware_spec(spec: &MiddlewareSpec) -> Result<(), String> {
    if spec.id.trim().is_empty() {
        return Err("middleware id cannot be empty".into());
    }
    if spec.name.trim().is_empty() {
        return Err("middleware name cannot be empty".into());
    }
    if spec.timeout_ms == 0 || spec.timeout_ms > 5000 {
        return Err("middleware timeoutMs must be within 1..=5000".into());
    }
    if spec.kind == MiddlewareKind::ResponseHeaderFix
        && spec.phase != MiddlewarePhase::ResponseHeaders
    {
        return Err("response_header_fix must use phase 'response_headers'".into());
    }
    if spec.kind != MiddlewareKind::ResponseHeaderFix
        && spec.phase == MiddlewarePhase::ResponseHeaders
    {
        return Err("only response_header_fix may use phase 'response_headers'".into());
    }
    if matches!(
        spec.kind,
        MiddlewareKind::HeaderNormalize | MiddlewareKind::ResponseHeaderFix
    ) {
        if let Some(set_obj) = spec.config.get("set").and_then(Value::as_object) {
            for k in set_obj.keys() {
                if is_protected_header(k) {
                    return Err(format!("middleware cannot modify protected header '{k}'"));
                }
            }
        }
        if let Some(rem_arr) = spec.config.get("remove").and_then(Value::as_array) {
            for item in rem_arr {
                if let Some(k) = item.as_str()
                    && is_protected_header(k)
                {
                    return Err(format!("middleware cannot remove protected header '{k}'"));
                }
            }
        }
    }
    if spec.kind == MiddlewareKind::ParamTransform {
        if let Some(ov) = spec.config.get("overrides").and_then(Value::as_object) {
            for k in ov.keys() {
                if is_protected_json_key(k) {
                    return Err(format!(
                        "param_transform cannot override protected key '{k}'"
                    ));
                }
            }
        }
        if let Some(ren) = spec.config.get("rename").and_then(Value::as_object) {
            for (k, v) in ren {
                if is_protected_json_key(k) || v.as_str().is_some_and(is_protected_json_key) {
                    return Err("param_transform cannot rename protected credential keys".into());
                }
            }
        }
    }
    Ok(())
}

fn is_protected_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    PROTECTED_HEADERS.contains(&lower.as_str())
}

fn is_protected_json_key(key: &str) -> bool {
    let trimmed = key.trim();
    PROTECTED_JSON_KEYS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(trimmed))
}

struct StepOutcome {
    header_modified: bool,
    body_modified: bool,
    prompt_mutated: bool,
    note: Option<String>,
}

struct StepError {
    security_blocked: bool,
    message: String,
}

fn run_request_step(
    spec: &MiddlewareSpec,
    adapter: Option<AdapterKind>,
    headers: &mut HeaderMap,
    body_json: Option<&mut Value>,
) -> Result<StepOutcome, StepError> {
    if let Some(force_panic) = spec.config.get("_testForcePanic").and_then(Value::as_bool)
        && force_panic
    {
        panic!("simulated middleware panic");
    }
    if let Some(force_err) = spec.config.get("_testForceError").and_then(Value::as_str) {
        return Err(StepError {
            security_blocked: false,
            message: force_err.to_string(),
        });
    }

    match spec.kind {
        MiddlewareKind::HeaderNormalize | MiddlewareKind::ResponseHeaderFix => {
            let (changed, note) = apply_header_rules(&spec.config, headers)?;
            Ok(StepOutcome {
                header_modified: changed,
                body_modified: false,
                prompt_mutated: false,
                note,
            })
        }
        MiddlewareKind::ParamTransform => {
            let Some(Value::Object(obj)) = body_json else {
                return Ok(skipped("non_json_body"));
            };
            apply_param_transform(&spec.config, obj)
        }
        MiddlewareKind::ModelAlias => {
            let Some(Value::Object(obj)) = body_json else {
                return Ok(skipped("non_json_body"));
            };
            apply_model_alias(&spec.config, obj)
        }
        MiddlewareKind::SystemPromptInject => {
            let Some(Value::Object(obj)) = body_json else {
                return Ok(skipped("non_json_body"));
            };
            apply_system_prompt_inject(&spec.config, adapter, obj)
        }
        MiddlewareKind::HistoryTrim => {
            let Some(Value::Object(obj)) = body_json else {
                return Ok(skipped("non_json_body"));
            };
            Ok(apply_history_trim(&spec.config, obj))
        }
        MiddlewareKind::SensitiveRedact => {
            let Some(val) = body_json else {
                return Ok(skipped("non_json_body"));
            };
            let count = redact_json_strings(val);
            Ok(StepOutcome {
                header_modified: false,
                body_modified: count > 0,
                prompt_mutated: false,
                note: (count > 0).then(|| format!("redacted_{count}_tokens")),
            })
        }
    }
}

fn skipped(reason: &str) -> StepOutcome {
    StepOutcome {
        header_modified: false,
        body_modified: false,
        prompt_mutated: false,
        note: Some(reason.to_string()),
    }
}

fn apply_header_rules(
    config: &Value,
    headers: &mut HeaderMap,
) -> Result<(bool, Option<String>), StepError> {
    let mut modified = false;
    let mut ops = 0usize;
    if let Some(rem_arr) = config.get("remove").and_then(Value::as_array) {
        for item in rem_arr {
            if let Some(name_str) = item.as_str() {
                if is_protected_header(name_str) {
                    return Err(StepError {
                        security_blocked: true,
                        message: format!("blocked_protected_header_remove:{name_str}"),
                    });
                }
                if let Ok(hn) = HeaderName::from_bytes(name_str.trim().as_bytes())
                    && headers.remove(&hn).is_some()
                {
                    modified = true;
                    ops += 1;
                }
            }
        }
    }
    if let Some(set_obj) = config.get("set").and_then(Value::as_object) {
        for (name_str, val) in set_obj {
            if is_protected_header(name_str) {
                return Err(StepError {
                    security_blocked: true,
                    message: format!("blocked_protected_header_set:{name_str}"),
                });
            }
            if let Some(val_str) = val.as_str()
                && let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(name_str.trim().as_bytes()),
                    HeaderValue::from_str(val_str),
                )
            {
                headers.insert(hn, hv);
                modified = true;
                ops += 1;
            }
        }
    }
    Ok((modified, modified.then(|| format!("headers_updated:{ops}"))))
}

fn apply_param_transform(
    config: &Value,
    obj: &mut Map<String, Value>,
) -> Result<StepOutcome, StepError> {
    let mut modified = false;
    let mut notes = Vec::new();

    if let Some(rem_arr) = config.get("remove").and_then(Value::as_array) {
        for item in rem_arr {
            if let Some(k) = item.as_str() {
                if is_protected_json_key(k) {
                    return Err(StepError {
                        security_blocked: true,
                        message: format!("blocked_protected_param:{k}"),
                    });
                }
                if obj.remove(k).is_some() {
                    modified = true;
                    notes.push(format!("-{k}"));
                }
            }
        }
    }

    if let Some(rename_obj) = config.get("rename").and_then(Value::as_object) {
        for (old_k, new_k_val) in rename_obj {
            if let Some(new_k) = new_k_val.as_str() {
                if is_protected_json_key(old_k) || is_protected_json_key(new_k) {
                    return Err(StepError {
                        security_blocked: true,
                        message: "blocked_protected_param_rename".into(),
                    });
                }
                if let Some(existing) = obj.remove(old_k) {
                    obj.insert(new_k.to_string(), existing);
                    modified = true;
                    notes.push(format!("{old_k}->{new_k}"));
                }
            }
        }
    }

    if let Some(overrides) = config.get("overrides").and_then(Value::as_object) {
        for (k, v) in overrides {
            if is_protected_json_key(k) {
                return Err(StepError {
                    security_blocked: true,
                    message: format!("blocked_protected_param:{k}"),
                });
            }
            if obj.get(k) != Some(v) {
                obj.insert(k.clone(), v.clone());
                modified = true;
                notes.push(format!("={k}"));
            }
        }
    }

    Ok(StepOutcome {
        header_modified: false,
        body_modified: modified,
        prompt_mutated: false,
        note: (!notes.is_empty()).then(|| notes.join(",")),
    })
}

fn apply_model_alias(
    config: &Value,
    obj: &mut Map<String, Value>,
) -> Result<StepOutcome, StepError> {
    let Some(aliases) = config.get("aliases").and_then(Value::as_object) else {
        return Ok(skipped("no_aliases_configured"));
    };
    let Some(cur_model) = obj.get("model").and_then(Value::as_str).map(str::to_string) else {
        return Ok(skipped("missing_model_field"));
    };
    if let Some(target_model) = aliases.get(&cur_model).and_then(Value::as_str)
        && !target_model.trim().is_empty()
        && target_model != cur_model
    {
        obj.insert("model".into(), Value::String(target_model.to_string()));
        return Ok(StepOutcome {
            header_modified: false,
            body_modified: true,
            prompt_mutated: false,
            note: Some(format!("{cur_model}->{target_model}")),
        });
    }
    Ok(skipped("model_not_aliased"))
}

fn apply_system_prompt_inject(
    config: &Value,
    adapter: Option<AdapterKind>,
    obj: &mut Map<String, Value>,
) -> Result<StepOutcome, StepError> {
    let Some(prompt) = config
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(skipped("empty_system_prompt"));
    };
    let append = config
        .get("position")
        .and_then(Value::as_str)
        .is_some_and(|p| p.eq_ignore_ascii_case("append"));

    let digest_hex: String = Sha256::digest(prompt.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let audit_note = format!(
        "prompt_mutated:+{}B sha256:{}",
        prompt.len(),
        &digest_hex[..8]
    );

    if adapter == Some(AdapterKind::AnthropicMessages)
        || (obj.contains_key("system") && !obj.contains_key("messages"))
    {
        match obj.get_mut("system") {
            Some(Value::String(existing)) => {
                *existing = if append {
                    format!("{existing}\n\n{prompt}")
                } else {
                    format!("{prompt}\n\n{existing}")
                };
            }
            Some(Value::Array(blocks)) => {
                let block = serde_json::json!({"type": "text", "text": prompt});
                if append {
                    blocks.push(block);
                } else {
                    blocks.insert(0, block);
                }
            }
            _ => {
                obj.insert("system".into(), Value::String(prompt.to_string()));
            }
        }
        return Ok(StepOutcome {
            header_modified: false,
            body_modified: true,
            prompt_mutated: true,
            note: Some(audit_note),
        });
    }

    if let Some(Value::Array(messages)) = obj.get_mut("messages") {
        let sys_msg = serde_json::json!({"role": "system", "content": prompt});
        if append {
            let insert_at = messages
                .iter()
                .position(|m| !is_system_role(m))
                .unwrap_or(messages.len());
            messages.insert(insert_at, sys_msg);
        } else {
            messages.insert(0, sys_msg);
        }
        return Ok(StepOutcome {
            header_modified: false,
            body_modified: true,
            prompt_mutated: true,
            note: Some(audit_note),
        });
    }

    if adapter == Some(AdapterKind::OpenAiResponses) || obj.contains_key("input") {
        match obj.get_mut("instructions") {
            Some(Value::String(existing)) => {
                *existing = if append {
                    format!("{existing}\n\n{prompt}")
                } else {
                    format!("{prompt}\n\n{existing}")
                };
            }
            _ => {
                obj.insert("instructions".into(), Value::String(prompt.to_string()));
            }
        }
        return Ok(StepOutcome {
            header_modified: false,
            body_modified: true,
            prompt_mutated: true,
            note: Some(audit_note),
        });
    }

    Ok(skipped("unsupported_prompt_shape"))
}

fn is_system_role(msg: &Value) -> bool {
    msg.get("role")
        .and_then(Value::as_str)
        .is_some_and(|r| r == "system" || r == "developer")
}

fn has_openai_tool_calls(msg: &Value) -> bool {
    msg.get("role").and_then(Value::as_str) == Some("assistant")
        && msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
}

fn has_anthropic_tool_use(msg: &Value) -> bool {
    msg.get("role").and_then(Value::as_str) == Some("assistant")
        && msg
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            })
}

fn has_anthropic_tool_result(msg: &Value) -> bool {
    msg.get("role").and_then(Value::as_str) == Some("user")
        && msg
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            })
}

fn apply_history_trim(config: &Value, obj: &mut Map<String, Value>) -> StepOutcome {
    let max_messages = config
        .get("maxMessages")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .max(1) as usize;

    let Some(Value::Array(messages)) = obj.get("messages") else {
        return skipped("no_messages_array");
    };
    if messages.len() <= max_messages {
        return skipped("within_message_budget");
    }

    let original_len = messages.len();
    let mut system_msgs = Vec::new();
    let mut non_system = Vec::new();
    for msg in messages {
        if is_system_role(msg) {
            system_msgs.push(msg.clone());
        } else {
            non_system.push(msg.clone());
        }
    }

    // 按工具调用配对边界切分为不可拆分的语义组（OpenAI tool_calls+tool / Anthropic tool_use+tool_result）。
    let mut units: Vec<Vec<Value>> = Vec::new();
    let mut idx = 0usize;
    while idx < non_system.len() {
        let cur = &non_system[idx];
        if has_openai_tool_calls(cur) {
            let mut group = vec![cur.clone()];
            idx += 1;
            while idx < non_system.len()
                && non_system[idx].get("role").and_then(Value::as_str) == Some("tool")
            {
                group.push(non_system[idx].clone());
                idx += 1;
            }
            units.push(group);
        } else if has_anthropic_tool_use(cur)
            && idx + 1 < non_system.len()
            && has_anthropic_tool_result(&non_system[idx + 1])
        {
            units.push(vec![cur.clone(), non_system[idx + 1].clone()]);
            idx += 2;
        } else {
            units.push(vec![cur.clone()]);
            idx += 1;
        }
    }

    let budget = max_messages.saturating_sub(system_msgs.len());
    let mut kept_units_rev = Vec::new();
    let mut used = 0usize;
    for unit in units.into_iter().rev() {
        if used + unit.len() <= budget {
            used += unit.len();
            kept_units_rev.push(unit);
        } else {
            break;
        }
    }
    kept_units_rev.reverse();

    let mut trimmed = system_msgs;
    for unit in kept_units_rev {
        trimmed.extend(unit);
    }

    let removed = original_len.saturating_sub(trimmed.len());
    if removed == 0 {
        return skipped("no_atomic_group_dropped");
    }

    obj.insert("messages".into(), Value::Array(trimmed));
    StepOutcome {
        header_modified: false,
        body_modified: true,
        prompt_mutated: false,
        note: Some(format!("trimmed_{removed}_messages")),
    }
}

fn redact_json_strings(val: &mut Value) -> usize {
    static PATTERNS: std::sync::OnceLock<Vec<Regex>> = std::sync::OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"sk-[A-Za-z0-9_\-]{6,}").expect("valid regex"),
            Regex::new(r"Bearer\s+[A-Za-z0-9._\-]{6,}").expect("valid regex"),
            Regex::new(r"ghp_[A-Za-z0-9]{6,}").expect("valid regex"),
            Regex::new(r"AKIA[0-9A-Z]{8,}").expect("valid regex"),
        ]
    });

    match val {
        Value::String(s) => {
            let mut next = s.clone();
            let mut hits = 0usize;
            for re in patterns {
                if re.is_match(&next) {
                    hits += re.find_iter(&next).count();
                    next = re.replace_all(&next, "[REDACTED]").into_owned();
                }
            }
            if hits > 0 {
                *s = next;
            }
            hits
        }
        Value::Array(arr) => arr.iter_mut().map(redact_json_strings).sum(),
        Value::Object(map) => map.values_mut().map(redact_json_strings).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(id: &str, kind: MiddlewareKind, order: i32, config: Value) -> MiddlewareSpec {
        MiddlewareSpec {
            id: id.into(),
            name: id.into(),
            kind,
            phase: if kind == MiddlewareKind::ResponseHeaderFix {
                MiddlewarePhase::ResponseHeaders
            } else {
                MiddlewarePhase::Request
            },
            enabled: true,
            order,
            timeout_ms: 50,
            error_policy: MiddlewareErrorPolicy::FailOpen,
            side_effects: vec![],
            io_spec: "test".into(),
            config,
            updated_at: None,
        }
    }

    #[tokio::test]
    async fn deterministic_order_and_disable_restores_baseline() {
        let pipe = MiddlewarePipeline::from_specs(
            1,
            vec![
                spec(
                    "mw-second",
                    MiddlewareKind::ParamTransform,
                    20,
                    json!({"overrides":{"temperature":0.2}}),
                ),
                spec(
                    "mw-first",
                    MiddlewareKind::ModelAlias,
                    10,
                    json!({"aliases":{"gpt-fast":"gpt-4o-mini"}}),
                ),
            ],
        );
        let snap = pipe.freeze();
        let raw = json!({"model":"gpt-fast","messages":[{"role":"user","content":"hi"}]});
        let raw_bytes = serde_json::to_vec(&raw).unwrap();
        let mut h = HeaderMap::new();

        let out = pipe
            .apply_request(
                &snap,
                Some(AdapterKind::OpenAiChat),
                &mut h,
                Some(&raw_bytes),
            )
            .await;
        assert!(out.modified);
        assert_eq!(out.trace.len(), 2);
        assert_eq!(out.trace[0].id, "mw-first");
        assert_eq!(out.trace[1].id, "mw-second");
        let modified: Value = serde_json::from_slice(out.body_bytes.as_ref().unwrap()).unwrap();
        assert_eq!(modified["model"], "gpt-4o-mini");
        assert_eq!(modified["temperature"], 0.2);

        // 禁用全部插件后：零 Trace、零改动、原样透传
        pipe.replace_all(2, vec![]);
        let snap_off = pipe.freeze();
        let out_off = pipe
            .apply_request(
                &snap_off,
                Some(AdapterKind::OpenAiChat),
                &mut h,
                Some(&raw_bytes),
            )
            .await;
        assert!(!out_off.modified);
        assert!(out_off.body_bytes.is_none());
        assert!(out_off.trace.is_empty());
    }

    #[tokio::test]
    async fn history_trim_preserves_system_and_atomic_tool_call_pairs() {
        let pipe = MiddlewarePipeline::from_specs(
            1,
            vec![spec(
                "mw-trim",
                MiddlewareKind::HistoryTrim,
                10,
                json!({"maxMessages": 4}),
            )],
        );
        let snap = pipe.freeze();
        let mut h = HeaderMap::new();

        // OpenAI 格式：system + (assistant tool_calls + tool response) 原子保留，裁掉更早的 user/assistant
        let oai_body = serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "messages": [
                {"role":"system","content":"be concise"},
                {"role":"user","content":"old q"},
                {"role":"assistant","content":"old a"},
                {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"f"}}]},
                {"role":"tool","tool_call_id":"c1","content":"ok"},
                {"role":"user","content":"latest"}
            ]
        }))
        .unwrap();
        let out = pipe
            .apply_request(
                &snap,
                Some(AdapterKind::OpenAiChat),
                &mut h,
                Some(&oai_body),
            )
            .await;
        let trimmed: Value = serde_json::from_slice(out.body_bytes.as_ref().unwrap()).unwrap();
        let msgs = trimmed["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[3]["content"], "latest");

        // Anthropic 格式：tool_use 与配对 tool_result 一起保留或丢弃，不留孤儿
        let anth_body = serde_json::to_vec(&json!({
            "model": "claude-sonnet-4",
            "messages": [
                {"role":"user","content":"t1"},
                {"role":"assistant","content":[{"type":"tool_use","id":"u1","name":"ls","input":{}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"u1","content":"a.rs"}]},
                {"role":"assistant","content":"done"},
                {"role":"user","content":"next"}
            ]
        }))
        .unwrap();
        let out_a = pipe
            .apply_request(
                &snap,
                Some(AdapterKind::AnthropicMessages),
                &mut h,
                Some(&anth_body),
            )
            .await;
        let trimmed_a: Value = serde_json::from_slice(out_a.body_bytes.as_ref().unwrap()).unwrap();
        let amsgs = trimmed_a["messages"].as_array().unwrap();
        assert_eq!(amsgs.len(), 4);
        assert!(has_anthropic_tool_use(&amsgs[0]));
        assert!(has_anthropic_tool_result(&amsgs[1]));
        assert_eq!(amsgs[3]["content"], "next");
    }

    #[tokio::test]
    async fn system_prompt_inject_auditable_without_leaking_body_and_protected_headers_blocked() {
        let mut s_hdr = spec(
            "mw-hdr",
            MiddlewareKind::HeaderNormalize,
            10,
            json!({"set":{"authorization":"Bearer hijack","x-custom-tag":"v1"}}),
        );
        assert!(validate_middleware_spec(&s_hdr).is_err());

        // 强制直接塞入未校验 spec，验证运行时防线依然拦截 protected header
        s_hdr.config = json!({"set":{"x-api-key":"stolen"}});
        let s_sys = spec(
            "mw-sys",
            MiddlewareKind::SystemPromptInject,
            20,
            json!({"prompt":"SECRET_SYSTEM_INSTRUCTIONS_TEXT","position":"prepend"}),
        );
        let pipe = MiddlewarePipeline::from_specs(1, vec![s_hdr, s_sys]);
        let snap = pipe.freeze();
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_static("Bearer real-key"));
        let body = serde_json::to_vec(
            &json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
        )
        .unwrap();

        let out = pipe
            .apply_request(&snap, Some(AdapterKind::OpenAiChat), &mut h, Some(&body))
            .await;
        assert_eq!(h.get("authorization").unwrap(), "Bearer real-key");
        assert!(h.get("x-api-key").is_none());
        assert_eq!(out.trace[0].status, MiddlewareStatus::BlockedSecurity);
        assert_eq!(out.trace[1].status, MiddlewareStatus::Applied);
        assert!(out.trace[1].prompt_mutated);
        let note = out.trace[1].note.as_deref().unwrap();
        assert!(note.contains("prompt_mutated:"));
        assert!(note.contains("sha256:"));
        assert!(!note.contains("SECRET_SYSTEM_INSTRUCTIONS_TEXT"));
    }

    #[tokio::test]
    async fn timeout_fail_open_and_fail_closed_isolation() {
        let mut s_open = spec(
            "mw-slow-open",
            MiddlewareKind::ParamTransform,
            10,
            json!({"overrides":{"x":1},"_testDelayMs":30}),
        );
        s_open.timeout_ms = 5;
        s_open.error_policy = MiddlewareErrorPolicy::FailOpen;

        let pipe = MiddlewarePipeline::from_specs(1, vec![s_open]);
        let snap = pipe.freeze();
        let mut h = HeaderMap::new();
        let raw = serde_json::to_vec(&json!({"model":"gpt-4o"})).unwrap();

        let out_open = pipe
            .apply_request(&snap, Some(AdapterKind::OpenAiChat), &mut h, Some(&raw))
            .await;
        assert!(out_open.rejected.is_none());
        assert!(!out_open.modified);
        assert_eq!(out_open.trace[0].status, MiddlewareStatus::TimedOut);

        let mut s_closed = spec(
            "mw-err-closed",
            MiddlewareKind::ParamTransform,
            10,
            json!({"_testForceError":"boom"}),
        );
        s_closed.error_policy = MiddlewareErrorPolicy::FailClosed;
        pipe.replace_all(2, vec![s_closed]);
        let snap2 = pipe.freeze();
        let out_closed = pipe
            .apply_request(&snap2, Some(AdapterKind::OpenAiChat), &mut h, Some(&raw))
            .await;
        assert!(out_closed.rejected.is_some());
        assert_eq!(
            out_closed.trace[0].status,
            MiddlewareStatus::ErrorFailClosed
        );
    }

    #[tokio::test]
    async fn baseline_performance_overhead_measurement() {
        let raw = serde_json::to_vec(&json!({
            "model": "gpt-fast",
            "messages": [
                {"role":"system","content":"sys"},
                {"role":"user","content":"hello world"}
            ]
        }))
        .unwrap();

        let pipe_off = MiddlewarePipeline::new();
        let snap_off = pipe_off.freeze();
        let t0 = Instant::now();
        for _ in 0..1000 {
            let mut h = HeaderMap::new();
            let _ = pipe_off
                .apply_request(&snap_off, Some(AdapterKind::OpenAiChat), &mut h, Some(&raw))
                .await;
        }
        let off_us = t0.elapsed().as_micros() as f64 / 1000.0;

        let pipe_on = MiddlewarePipeline::from_specs(
            1,
            vec![
                spec(
                    "m1",
                    MiddlewareKind::HeaderNormalize,
                    10,
                    json!({"set":{"x-req-env":"prod"}}),
                ),
                spec(
                    "m2",
                    MiddlewareKind::ModelAlias,
                    20,
                    json!({"aliases":{"gpt-fast":"gpt-4o-mini"}}),
                ),
                spec(
                    "m3",
                    MiddlewareKind::ParamTransform,
                    30,
                    json!({"overrides":{"temperature":0.1}}),
                ),
                spec(
                    "m4",
                    MiddlewareKind::HistoryTrim,
                    40,
                    json!({"maxMessages":10}),
                ),
            ],
        );
        let snap_on = pipe_on.freeze();
        let t1 = Instant::now();
        for _ in 0..1000 {
            let mut h = HeaderMap::new();
            let _ = pipe_on
                .apply_request(&snap_on, Some(AdapterKind::OpenAiChat), &mut h, Some(&raw))
                .await;
        }
        let on_us = t1.elapsed().as_micros() as f64 / 1000.0;
        println!("middleware_baseline_us_per_req off={off_us:.2}us on_4mw={on_us:.2}us");
        assert!(
            on_us < 1000.0,
            "expected < 1ms/req middleware overhead, got {on_us:.2}us"
        );
    }
}
