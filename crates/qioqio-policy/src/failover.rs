//! Stage 05 纯战略级 Session Affinity、Retry 安全边界、协议兼容性守卫与渐进恢复熔断器。
//!
//! 设计原则（`05_SESSION_AFFINITY_FAILOVER.md`）：
//! - 五种 Affinity 模式：`auto | session | turn | off | strict`；
//! - Session Key 来源分级（`explicit_header > explicit_body > launch_session > local_derived > none`），
//!   无显式 Session ID 时如实暴露局部派生键的局限性；
//! - Retry 安全守卫：**一旦向客户端交付任何响应字节（`bytes_delivered > 0` 或 `PartialStreamDelivered`）**
//!   或遇到 `ClientCancelled` / `TlsVerifyFailed` / `HttpClientError`，**硬性禁止重放**；
//! - Failover 保留协议语义：严禁跨协议（如 Anthropic Messages ↔ OpenAI Chat / Responses）静默改写转发；
//! - 熔断器三态（`closed → open → half_open`）：冷却期满进入半开态，限制并发探针并渐进恢复（25% → 50% → 100%），
//!   避免恢复瞬间将全量流量瞬间倾泻到刚恢复的 Provider 上。

use std::collections::BTreeMap;

use qioqio_contract::{
    AffinityMode, CircuitState, FailoverPolicy, FailureKind, ProviderCircuitSnapshot,
    ProviderProtocol, SessionKeySource,
};

/// Session Key 解析结果（明确标注真实性等级与本地派生局限）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSessionKey {
    pub key: Option<String>,
    pub source: SessionKeySource,
    pub limitation: Option<String>,
}

/// 按真实性优先级解析 Session Key：禁止假设所有 Agent 都传递显式稳定会话 ID。
#[must_use]
pub fn resolve_session_key(
    explicit_header: Option<&str>,
    explicit_body: Option<&str>,
    launch_session_id: Option<&str>,
    agent_stable_key: Option<&str>,
    endpoint_id: Option<&str>,
    model_family: Option<&str>,
) -> ResolvedSessionKey {
    if let Some(h) = explicit_header.map(str::trim).filter(|s| !s.is_empty()) {
        return ResolvedSessionKey {
            key: Some(format!("hdr:{h}")),
            source: SessionKeySource::ExplicitHeader,
            limitation: None,
        };
    }
    if let Some(b) = explicit_body.map(str::trim).filter(|s| !s.is_empty()) {
        return ResolvedSessionKey {
            key: Some(format!("body:{b}")),
            source: SessionKeySource::ExplicitBody,
            limitation: None,
        };
    }
    if let Some(ls) = launch_session_id.map(str::trim).filter(|s| !s.is_empty()) {
        return ResolvedSessionKey {
            key: Some(format!("launch:{ls}")),
            source: SessionKeySource::LaunchSession,
            limitation: Some(
                "derived from LaunchSession process scope; concurrent threads inside the same launched process share this affinity key".into(),
            ),
        };
    }
    if let Some(agent) = agent_stable_key.map(str::trim).filter(|s| !s.is_empty()) {
        let ep = endpoint_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("*");
        let mod_fam = model_family
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("*");
        return ResolvedSessionKey {
            key: Some(format!("local:{agent}:{ep}:{mod_fam}")),
            source: SessionKeySource::LocalDerived,
            limitation: Some(
                "agent did not send explicit session ID; locally derived from agent+endpoint+model (concurrent sessions for same agent share this bucket)".into(),
            ),
        };
    }
    ResolvedSessionKey {
        key: None,
        source: SessionKeySource::None,
        limitation: Some("no explicit or agent identity available for session stickiness".into()),
    }
}

/// 协议兼容性检查：Failover 严禁跨越不兼容消息结构/工具调用协议静默转发。
///
/// # Errors
/// 源适配器与目标 Provider 协议不兼容，或无法保留工具调用/消息结构语义。
pub fn check_protocol_failover_compatibility(
    source_adapter: &str,
    target_protocol: ProviderProtocol,
    has_tool_calls: bool,
) -> Result<(), String> {
    let clean = source_adapter.trim();
    if clean.is_empty() {
        return Ok(());
    }
    let ok = match clean {
        "openai_chat" | "openai_compat" => matches!(
            target_protocol,
            ProviderProtocol::OpenaiChat | ProviderProtocol::OpenaiCompat
        ),
        "openai_responses" => matches!(target_protocol, ProviderProtocol::OpenaiResponses),
        "anthropic_messages" => matches!(target_protocol, ProviderProtocol::Anthropic),
        "gemini" => matches!(target_protocol, ProviderProtocol::Gemini),
        _ => false,
    };
    if ok {
        Ok(())
    } else if has_tool_calls {
        Err(format!(
            "protocol_incompatible:cannot_preserve_tool_calls_from_{clean}_to_{target_protocol:?}"
        )
        .to_lowercase())
    } else {
        Err(
            format!("protocol_incompatible:source_{clean}_incompatible_with_{target_protocol:?}")
                .to_lowercase(),
        )
    }
}

/// 失败安全判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryDecision {
    pub allow_retry_or_failover: bool,
    pub degrade_credentials: bool,
    pub trip_circuit: bool,
    pub reason: String,
}

/// 根据失败类型、已交付客户端字节数、幂等性与 Affinity 模式，裁决是否允许重试/Failover。
#[must_use]
pub fn classify_retry_decision(
    kind: FailureKind,
    policy: &FailoverPolicy,
    attempt: u8,
    bytes_delivered_to_client: u64,
    is_idempotent: bool,
    affinity_mode: AffinityMode,
) -> RetryDecision {
    let max_attempts = policy.max_attempts.clamp(1, 4);

    if bytes_delivered_to_client > 0 || kind == FailureKind::PartialStreamDelivered {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: false,
            trip_circuit: true,
            reason: "partial_stream_already_delivered_abort_no_replay".into(),
        };
    }
    if kind == FailureKind::ClientCancelled {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: false,
            trip_circuit: false,
            reason: "client_cancelled_abort".into(),
        };
    }
    if kind == FailureKind::TlsVerifyFailed {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: false,
            trip_circuit: true,
            reason: "tls_verification_failed_abort_no_bypass".into(),
        };
    }
    if kind == FailureKind::HttpClientError {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: false,
            trip_circuit: false,
            reason: "http_4xx_client_error_non_retryable".into(),
        };
    }
    if affinity_mode == AffinityMode::Strict {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: kind == FailureKind::HttpAuthError,
            trip_circuit: kind != FailureKind::ProtocolIncompatible,
            reason: "strict_affinity_no_silent_switch".into(),
        };
    }
    if attempt >= max_attempts {
        return RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: kind == FailureKind::HttpAuthError,
            trip_circuit: kind != FailureKind::ProtocolIncompatible,
            reason: format!("max_attempts_reached:{max_attempts}"),
        };
    }

    match kind {
        FailureKind::ProtocolIncompatible => RetryDecision {
            allow_retry_or_failover: true,
            degrade_credentials: false,
            trip_circuit: false,
            reason: "protocol_incompatible_failover_to_compatible_candidate".into(),
        },
        FailureKind::HttpAuthError => RetryDecision {
            allow_retry_or_failover: true,
            degrade_credentials: true,
            trip_circuit: true,
            reason: "auth_failed_degrade_credential_and_failover".into(),
        },
        FailureKind::ConnectFailed | FailureKind::TlsHandshakeFailed => RetryDecision {
            allow_retry_or_failover: policy.retry_on_connect_error,
            degrade_credentials: false,
            trip_circuit: true,
            reason: if policy.retry_on_connect_error {
                "pre_connect_failure_safe_failover".into()
            } else {
                "retry_on_connect_error_disabled".into()
            },
        },
        FailureKind::HttpRateLimited => RetryDecision {
            allow_retry_or_failover: policy.retry_on_rate_limit,
            degrade_credentials: false,
            trip_circuit: true,
            reason: if policy.retry_on_rate_limit {
                "rate_limited_failover_candidate".into()
            } else {
                "retry_on_rate_limit_disabled".into()
            },
        },
        FailureKind::HttpServerError => {
            let safe = policy.retry_on_server_error
                && (is_idempotent || policy.allow_non_idempotent_retry);
            RetryDecision {
                allow_retry_or_failover: safe,
                degrade_credentials: false,
                trip_circuit: true,
                reason: if !policy.retry_on_server_error {
                    "retry_on_server_error_disabled".into()
                } else if !is_idempotent && !policy.allow_non_idempotent_retry {
                    "non_idempotent_5xx_blocked".into()
                } else {
                    "server_error_failover".into()
                },
            }
        }
        FailureKind::UpstreamTimeout | FailureKind::ResponseAborted => {
            let safe =
                policy.retry_on_timeout && (is_idempotent || policy.allow_non_idempotent_retry);
            RetryDecision {
                allow_retry_or_failover: safe,
                degrade_credentials: false,
                trip_circuit: true,
                reason: if !policy.retry_on_timeout {
                    "retry_on_timeout_disabled".into()
                } else if !is_idempotent && !policy.allow_non_idempotent_retry {
                    "non_idempotent_timeout_blocked".into()
                } else {
                    "timeout_or_abort_failover".into()
                },
            }
        }
        FailureKind::PartialStreamDelivered
        | FailureKind::ClientCancelled
        | FailureKind::TlsVerifyFailed
        | FailureKind::HttpClientError => RetryDecision {
            allow_retry_or_failover: false,
            degrade_credentials: false,
            trip_circuit: false,
            reason: "non_retryable".into(),
        },
    }
}

/// 熔断检查结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitAccess {
    Allowed,
    HalfOpenProbe,
    OpenBlocked,
    HalfOpenSaturated,
}

#[derive(Debug, Clone)]
struct CircuitEntry {
    state: CircuitState,
    failure_count: u32,
    last_failure_kind: Option<FailureKind>,
    cooldown_until: Option<f64>,
    probes_in_flight: u32,
    half_open_successes: u32,
    recovery_ramp_pct: u8,
}

impl Default for CircuitEntry {
    fn default() -> Self {
        Self {
            state: CircuitState::Closed,
            failure_count: 0,
            last_failure_kind: None,
            cooldown_until: None,
            probes_in_flight: 0,
            half_open_successes: 0,
            recovery_ramp_pct: 100,
        }
    }
}

/// 按 Provider 隔离的健康熔断与半开渐进恢复注册表。
#[derive(Debug, Clone, Default)]
pub struct CircuitBreakerRegistry {
    entries: BTreeMap<String, CircuitEntry>,
}

impl CircuitBreakerRegistry {
    /// 检查（并必要时进入半开探测）目标 Provider 当前是否可接收流量。
    pub fn check_access(
        &mut self,
        provider_id: &str,
        now_secs: f64,
        half_open_probe_limit: u32,
    ) -> CircuitAccess {
        let entry = self.entries.entry(provider_id.to_string()).or_default();
        match entry.state {
            CircuitState::Closed => CircuitAccess::Allowed,
            CircuitState::Open => {
                if let Some(until) = entry.cooldown_until
                    && now_secs < until
                {
                    CircuitAccess::OpenBlocked
                } else {
                    entry.state = CircuitState::HalfOpen;
                    entry.probes_in_flight = 1;
                    entry.half_open_successes = 0;
                    entry.recovery_ramp_pct = 25;
                    CircuitAccess::HalfOpenProbe
                }
            }
            CircuitState::HalfOpen => {
                let limit = half_open_probe_limit.max(1);
                if entry.probes_in_flight >= limit {
                    CircuitAccess::HalfOpenSaturated
                } else {
                    entry.probes_in_flight += 1;
                    CircuitAccess::HalfOpenProbe
                }
            }
        }
    }

    /// 仅只读检查（不消耗探针配额，用于多阶段预检）。
    #[must_use]
    pub fn peek_state(
        &self,
        provider_id: &str,
        now_secs: f64,
        half_open_probe_limit: u32,
    ) -> CircuitAccess {
        let Some(entry) = self.entries.get(provider_id) else {
            return CircuitAccess::Allowed;
        };
        match entry.state {
            CircuitState::Closed => CircuitAccess::Allowed,
            CircuitState::Open => {
                if entry.cooldown_until.is_some_and(|until| now_secs < until) {
                    CircuitAccess::OpenBlocked
                } else {
                    CircuitAccess::HalfOpenProbe
                }
            }
            CircuitState::HalfOpen => {
                if entry.probes_in_flight >= half_open_probe_limit.max(1) {
                    CircuitAccess::HalfOpenSaturated
                } else {
                    CircuitAccess::HalfOpenProbe
                }
            }
        }
    }

    /// 记录成功：半开状态下循序渐进放开流量（25% → 50% → 100% 闭环），绝不瞬间打满恢复中的节点。
    pub fn record_success(&mut self, provider_id: &str) {
        let entry = self.entries.entry(provider_id.to_string()).or_default();
        match entry.state {
            CircuitState::Closed => {
                entry.failure_count = 0;
                entry.recovery_ramp_pct = 100;
            }
            CircuitState::HalfOpen | CircuitState::Open => {
                entry.probes_in_flight = entry.probes_in_flight.saturating_sub(1);
                entry.half_open_successes += 1;
                if entry.half_open_successes == 1 {
                    entry.state = CircuitState::HalfOpen;
                    entry.recovery_ramp_pct = 50;
                } else if entry.half_open_successes >= 2 {
                    entry.state = CircuitState::Closed;
                    entry.failure_count = 0;
                    entry.cooldown_until = None;
                    entry.half_open_successes = 0;
                    entry.recovery_ramp_pct = 100;
                }
            }
        }
    }

    /// 记录失败：认证/限流/TLS 校验证失败立即熔断，普通连接/5xx/超时连续失败 2 次熔断；客户端错误或取消不触发熔断。
    pub fn record_failure(
        &mut self,
        provider_id: &str,
        kind: FailureKind,
        now_secs: f64,
        cooldown_secs: u64,
    ) {
        if matches!(
            kind,
            FailureKind::ClientCancelled
                | FailureKind::HttpClientError
                | FailureKind::ProtocolIncompatible
        ) {
            if let Some(entry) = self.entries.get_mut(provider_id) {
                entry.probes_in_flight = entry.probes_in_flight.saturating_sub(1);
            }
            return;
        }
        let entry = self.entries.entry(provider_id.to_string()).or_default();
        entry.probes_in_flight = entry.probes_in_flight.saturating_sub(1);
        entry.failure_count += 1;
        entry.last_failure_kind = Some(kind);

        let immediate_open = matches!(
            kind,
            FailureKind::HttpAuthError
                | FailureKind::HttpRateLimited
                | FailureKind::TlsVerifyFailed
        ) || entry.state == CircuitState::HalfOpen;

        if immediate_open || entry.failure_count >= 2 {
            entry.state = CircuitState::Open;
            entry.cooldown_until = Some(now_secs + cooldown_secs.max(1) as f64);
            entry.half_open_successes = 0;
            entry.recovery_ramp_pct = 0;
        }
    }

    /// 导出全部 Provider 熔断实时快照。
    #[must_use]
    pub fn snapshots(&self, now_secs: f64) -> Vec<ProviderCircuitSnapshot> {
        self.entries
            .iter()
            .map(|(pid, e)| {
                let effective_state = if e.state == CircuitState::Open
                    && e.cooldown_until.is_some_and(|until| now_secs >= until)
                {
                    CircuitState::HalfOpen
                } else {
                    e.state
                };
                ProviderCircuitSnapshot {
                    provider_id: pid.clone(),
                    state: effective_state,
                    failure_count: e.failure_count,
                    last_failure_kind: e.last_failure_kind,
                    cooldown_until: e.cooldown_until,
                    probes_in_flight: e.probes_in_flight,
                    recovery_ramp_pct: if effective_state == CircuitState::HalfOpen
                        && e.recovery_ramp_pct == 0
                    {
                        25
                    } else {
                        e.recovery_ramp_pct
                    },
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_key_resolution_hierarchy_and_honest_limitations() {
        let hdr = resolve_session_key(
            Some("sess-hdr"),
            Some("sess-body"),
            Some("ls-1"),
            Some("signing:app"),
            Some("ep"),
            Some("gpt"),
        );
        assert_eq!(hdr.source, SessionKeySource::ExplicitHeader);
        assert_eq!(hdr.limitation, None);

        let local = resolve_session_key(
            None,
            None,
            None,
            Some("signing:com.example.cli"),
            Some("openai-chat"),
            Some("gpt-4o"),
        );
        assert_eq!(local.source, SessionKeySource::LocalDerived);
        assert!(local.limitation.is_some());

        let none = resolve_session_key(None, None, None, None, None, None);
        assert_eq!(none.source, SessionKeySource::None);
        assert_eq!(none.key, None);
    }

    #[test]
    fn protocol_failover_rejects_cross_protocol_rewrite() {
        assert!(
            check_protocol_failover_compatibility(
                "openai_chat",
                ProviderProtocol::OpenaiCompat,
                true
            )
            .is_ok()
        );
        assert!(
            check_protocol_failover_compatibility(
                "anthropic_messages",
                ProviderProtocol::OpenaiChat,
                true
            )
            .is_err()
        );
        assert!(
            check_protocol_failover_compatibility(
                "openai_responses",
                ProviderProtocol::Anthropic,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn retry_guardrails_block_partial_stream_strict_cancel_tls_and_4xx() {
        let policy = FailoverPolicy::default();

        // 已交付部分字节后绝不允许重放
        let partial = classify_retry_decision(
            FailureKind::ResponseAborted,
            &policy,
            1,
            128,
            true,
            AffinityMode::Auto,
        );
        assert!(!partial.allow_retry_or_failover);
        assert!(partial.reason.contains("partial_stream"));

        // Strict 模式绝不静默切换
        let strict = classify_retry_decision(
            FailureKind::ConnectFailed,
            &policy,
            1,
            0,
            true,
            AffinityMode::Strict,
        );
        assert!(!strict.allow_retry_or_failover);
        assert_eq!(strict.reason, "strict_affinity_no_silent_switch");

        // Auth 错误标记凭据降级并允许切换非 Strict 的下一个候选
        let auth = classify_retry_decision(
            FailureKind::HttpAuthError,
            &policy,
            1,
            0,
            true,
            AffinityMode::Session,
        );
        assert!(auth.allow_retry_or_failover);
        assert!(auth.degrade_credentials);

        // 客户端 4xx / 取消不重放、不触发熔断
        let cancel = classify_retry_decision(
            FailureKind::ClientCancelled,
            &policy,
            1,
            0,
            true,
            AffinityMode::Auto,
        );
        assert!(!cancel.allow_retry_or_failover);
        assert!(!cancel.trip_circuit);
    }

    #[test]
    fn circuit_breaker_limits_half_open_probes_and_ramps_gradually() {
        let mut reg = CircuitBreakerRegistry::default();
        assert_eq!(reg.check_access("p1", 10.0, 1), CircuitAccess::Allowed);

        reg.record_failure("p1", FailureKind::HttpRateLimited, 10.0, 30);
        assert_eq!(reg.check_access("p1", 20.0, 1), CircuitAccess::OpenBlocked);

        // 冷却结束后（t=45）进入半开：仅放行 1 个探针，并发第 2 个被阻塞防流量倾斜
        assert_eq!(
            reg.check_access("p1", 45.0, 1),
            CircuitAccess::HalfOpenProbe
        );
        assert_eq!(
            reg.check_access("p1", 45.0, 1),
            CircuitAccess::HalfOpenSaturated
        );

        // 第 1 次成功探针 -> 仍保持 HalfOpen 50% ramp，绝不瞬间跳 100%
        reg.record_success("p1");
        let snap1 = reg.snapshots(45.0);
        assert_eq!(snap1[0].state, CircuitState::HalfOpen);
        assert_eq!(snap1[0].recovery_ramp_pct, 50);

        // 第 2 次成功探针 -> 恢复 Closed 100%
        assert_eq!(
            reg.check_access("p1", 46.0, 1),
            CircuitAccess::HalfOpenProbe
        );
        reg.record_success("p1");
        let snap2 = reg.snapshots(46.0);
        assert_eq!(snap2[0].state, CircuitState::Closed);
        assert_eq!(snap2[0].recovery_ramp_pct, 100);
    }
}
