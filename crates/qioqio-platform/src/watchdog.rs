//! Stage 08：Anti-Flap System Proxy Watchdog 状态机。
//!
//! 设计红线：
//! - **短暂 RPC 查询失败（`rpc_probe_ok == false`）绝不误判**并触发代理修改或抖动；
//! - **防抖 + 冷却**：连续健康失败达 `failure_threshold`（默认 3 次）且距上次动作超出
//!   `min_action_interval_secs`（默认 10s）后才允许触发安全恢复；
//! - **外部修改绝不覆盖**：一旦在接管态检测到系统代理不再匹配 QioQio 指纹，立即转入
//!   `ExternalConflictDetected` 并让出所有权，由恢复策略安全收尾或等待用户确认。

use qioqio_contract::{HealthState, WatchdogStatusSnapshot};

#[derive(Debug, Clone, PartialEq)]
pub struct WatchdogConfig {
    pub failure_threshold: u32,
    pub min_action_interval_secs: f64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            min_action_interval_secs: 10.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WatchdogTickInput {
    pub now_secs: f64,
    pub daemon_healthy: bool,
    pub rpc_probe_ok: bool,
    pub takeover_active: bool,
    pub current_proxy_matches_fingerprint: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogDecision {
    Healthy,
    IgnoreTransientRpcError,
    DegradedWait { consecutive: u32, threshold: u32 },
    CooldownWait,
    ExternalConflictDetected,
    TriggerSafeRestore,
}

impl WatchdogDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::IgnoreTransientRpcError => "ignore_transient_rpc_error",
            Self::DegradedWait { .. } => "degraded_wait",
            Self::CooldownWait => "cooldown_wait",
            Self::ExternalConflictDetected => "external_conflict_detected",
            Self::TriggerSafeRestore => "trigger_safe_restore",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SystemProxyWatchdog {
    config: WatchdogConfig,
    consecutive_health_failures: u32,
    transient_rpc_errors: u64,
    external_conflict_detected: bool,
    last_decision: WatchdogDecision,
    last_action_reason: Option<String>,
    last_action_at: Option<f64>,
}

impl Default for SystemProxyWatchdog {
    fn default() -> Self {
        Self::new(WatchdogConfig::default())
    }
}

impl SystemProxyWatchdog {
    #[must_use]
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config: WatchdogConfig {
                failure_threshold: config.failure_threshold.max(1),
                min_action_interval_secs: config.min_action_interval_secs.max(0.0),
            },
            consecutive_health_failures: 0,
            transient_rpc_errors: 0,
            external_conflict_detected: false,
            last_decision: WatchdogDecision::Healthy,
            last_action_reason: None,
            last_action_at: None,
        }
    }

    /// 评估一次 Watchdog 采样；绝不因单次或瞬态 RPC 错误产生代理抖动，也不覆盖外部修改。
    pub fn evaluate_tick(&mut self, input: WatchdogTickInput) -> WatchdogDecision {
        // 1. 短暂 RPC/探测通道抖动不计为组件故障，也不触发任何系统代理变更。
        if !input.rpc_probe_ok {
            self.transient_rpc_errors = self.transient_rpc_errors.saturating_add(1);
            self.last_decision = WatchdogDecision::IgnoreTransientRpcError;
            return WatchdogDecision::IgnoreTransientRpcError;
        }

        // 2. 接管态下系统代理与指纹不一致 -> 立即让出所有权（外部修改绝不覆盖）。
        if input.takeover_active && !input.current_proxy_matches_fingerprint {
            self.external_conflict_detected = true;
            self.last_decision = WatchdogDecision::ExternalConflictDetected;
            self.last_action_at = Some(input.now_secs);
            self.last_action_reason = Some(
                "external system proxy change detected during active takeover; yielding ownership without overwriting user settings".to_string(),
            );
            return WatchdogDecision::ExternalConflictDetected;
        }

        // 3. 健康采样：清空连续失败计数。
        if input.daemon_healthy {
            self.consecutive_health_failures = 0;
            self.external_conflict_detected = false;
            self.last_decision = WatchdogDecision::Healthy;
            return WatchdogDecision::Healthy;
        }

        // 4. 持续不健康：累计直至达到阈值，再检查冷却窗口。
        self.consecutive_health_failures = self.consecutive_health_failures.saturating_add(1);
        if self.consecutive_health_failures < self.config.failure_threshold {
            let decision = WatchdogDecision::DegradedWait {
                consecutive: self.consecutive_health_failures,
                threshold: self.config.failure_threshold,
            };
            self.last_decision = decision;
            return decision;
        }

        if let Some(last_at) = self.last_action_at
            && (input.now_secs - last_at) < self.config.min_action_interval_secs
        {
            self.last_decision = WatchdogDecision::CooldownWait;
            return WatchdogDecision::CooldownWait;
        }

        self.last_action_at = Some(input.now_secs);
        self.last_action_reason = Some(format!(
            "sustained {} health check failures reached threshold {}; safe CAS restore triggered",
            self.consecutive_health_failures, self.config.failure_threshold
        ));
        self.last_decision = WatchdogDecision::TriggerSafeRestore;
        WatchdogDecision::TriggerSafeRestore
    }

    pub fn record_manual_recovery_note(&mut self, reason: String, at_secs: f64) {
        self.last_action_reason = Some(reason);
        self.last_action_at = Some(at_secs);
    }

    pub fn clear_external_conflict(&mut self) {
        self.external_conflict_detected = false;
    }

    #[must_use]
    pub fn snapshot(&self, state: HealthState) -> WatchdogStatusSnapshot {
        WatchdogStatusSnapshot {
            state,
            failure_threshold: self.config.failure_threshold,
            consecutive_health_failures: self.consecutive_health_failures,
            transient_rpc_errors: self.transient_rpc_errors,
            min_action_interval_secs: self.config.min_action_interval_secs,
            external_conflict_detected: self.external_conflict_detected,
            last_decision: self.last_decision.as_str().to_string(),
            last_action_reason: self.last_action_reason.clone(),
            last_action_at: self.last_action_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_rpc_errors_never_flap_or_trigger_restore() {
        let mut wd = SystemProxyWatchdog::default();
        for i in 0..5 {
            let d = wd.evaluate_tick(WatchdogTickInput {
                now_secs: 100.0 + f64::from(i),
                daemon_healthy: false,
                rpc_probe_ok: false,
                takeover_active: true,
                current_proxy_matches_fingerprint: true,
            });
            assert_eq!(d, WatchdogDecision::IgnoreTransientRpcError);
        }
        let snap = wd.snapshot(HealthState::Ok);
        assert_eq!(snap.transient_rpc_errors, 5);
        assert_eq!(snap.consecutive_health_failures, 0);
        assert!(snap.last_action_at.is_none());
    }

    #[test]
    fn consecutive_failures_debounce_then_restore_with_cooldown() {
        let mut wd = SystemProxyWatchdog::new(WatchdogConfig {
            failure_threshold: 3,
            min_action_interval_secs: 10.0,
        });
        assert_eq!(
            wd.evaluate_tick(WatchdogTickInput {
                now_secs: 10.0,
                daemon_healthy: false,
                rpc_probe_ok: true,
                takeover_active: true,
                current_proxy_matches_fingerprint: true,
            }),
            WatchdogDecision::DegradedWait {
                consecutive: 1,
                threshold: 3,
            }
        );
        // Recovery resets counter cleanly
        assert_eq!(
            wd.evaluate_tick(WatchdogTickInput {
                now_secs: 12.0,
                daemon_healthy: true,
                rpc_probe_ok: true,
                takeover_active: true,
                current_proxy_matches_fingerprint: true,
            }),
            WatchdogDecision::Healthy
        );
        assert_eq!(wd.snapshot(HealthState::Ok).consecutive_health_failures, 0);

        for t in [20.0, 22.0] {
            assert!(matches!(
                wd.evaluate_tick(WatchdogTickInput {
                    now_secs: t,
                    daemon_healthy: false,
                    rpc_probe_ok: true,
                    takeover_active: true,
                    current_proxy_matches_fingerprint: true,
                }),
                WatchdogDecision::DegradedWait { .. }
            ));
        }
        assert_eq!(
            wd.evaluate_tick(WatchdogTickInput {
                now_secs: 24.0,
                daemon_healthy: false,
                rpc_probe_ok: true,
                takeover_active: true,
                current_proxy_matches_fingerprint: true,
            }),
            WatchdogDecision::TriggerSafeRestore
        );
        // Inside 10s cooldown -> CooldownWait (anti-flap)
        assert_eq!(
            wd.evaluate_tick(WatchdogTickInput {
                now_secs: 28.0,
                daemon_healthy: false,
                rpc_probe_ok: true,
                takeover_active: true,
                current_proxy_matches_fingerprint: true,
            }),
            WatchdogDecision::CooldownWait
        );
    }

    #[test]
    fn external_conflict_yields_ownership_without_overwriting() {
        let mut wd = SystemProxyWatchdog::default();
        let d = wd.evaluate_tick(WatchdogTickInput {
            now_secs: 50.0,
            daemon_healthy: true,
            rpc_probe_ok: true,
            takeover_active: true,
            current_proxy_matches_fingerprint: false,
        });
        assert_eq!(d, WatchdogDecision::ExternalConflictDetected);
        let snap = wd.snapshot(HealthState::Degraded);
        assert!(snap.external_conflict_detected);
        assert_eq!(snap.last_decision, "external_conflict_detected");
    }
}
