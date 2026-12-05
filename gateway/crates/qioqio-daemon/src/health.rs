//! 健康快照、匿名/认证限流与诊断事件存储。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use qioqio_contract::{ComponentHealth, DiagnosticEvent, HealthState, RuntimePhase};

/// 匿名（/api/health）限流桶容量（每分钟；plan §5.9：独立桶）。
pub const ANON_RATE_LIMIT_PER_MIN: u32 = 120;
/// 认证请求限流桶容量（每分钟）。
pub const AUTH_RATE_LIMIT_PER_MIN: u32 = 240;

#[derive(Debug, Default)]
struct Window {
    start: Option<Instant>,
    count: u32,
}

/// 简单滑动分钟窗限流（独立桶；超限返回 false → 429）。
#[derive(Debug)]
pub struct RateLimiter {
    anon: Mutex<Window>,
    auth: Mutex<Window>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    /// 构造（容量取 [`ANON_RATE_LIMIT_PER_MIN`] / [`AUTH_RATE_LIMIT_PER_MIN`]）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            anon: Mutex::new(Window::default()),
            auth: Mutex::new(Window::default()),
        }
    }

    /// 记录一次请求并判断是否放行。
    #[must_use]
    pub fn allow(&self, anonymous: bool) -> bool {
        let (mutex, max) = if anonymous {
            (&self.anon, ANON_RATE_LIMIT_PER_MIN)
        } else {
            (&self.auth, AUTH_RATE_LIMIT_PER_MIN)
        };
        let mut guard = mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        match guard.start {
            Some(start) if now.duration_since(start) < Duration::from_secs(60) => {
                if guard.count >= max {
                    false
                } else {
                    guard.count += 1;
                    true
                }
            }
            _ => {
                guard.start = Some(now);
                guard.count = 1;
                true
            }
        }
    }
}

/// 诊断事件 ring（`GET /api/diagnostics/events` 来源；daemon 本阶段由
/// supervisor / checks 产生 incident 条目）。
#[derive(Debug)]
pub struct DiagnosticStore {
    state: Mutex<Store>,
}

#[derive(Debug)]
struct Store {
    seq: u64,
    items: VecDeque<DiagnosticEvent>,
}

impl Default for DiagnosticStore {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticStore {
    /// 容量 256 的诊断 ring。
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(Store {
                seq: 0,
                items: VecDeque::with_capacity(256),
            }),
        }
    }

    /// 记录一条诊断事件（`level` 传原始级别）。
    pub fn push(
        &self,
        level: qioqio_contract::DiagnosticLevel,
        kind: qioqio_contract::DiagnosticKind,
        title: &str,
        detail: Option<String>,
        component: Option<qioqio_contract::DiagnosticComponent>,
    ) -> DiagnosticEvent {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.seq += 1;
        let event = DiagnosticEvent {
            id: format!("diag-{}", guard.seq),
            at: crate::events::now_unix_ms(),
            level,
            kind,
            title: title.to_string(),
            detail,
            component,
        };
        if guard.items.len() >= 256 {
            guard.items.pop_front();
        }
        guard.items.push_back(event.clone());
        event
    }

    /// 最新在前查询（limit/level 过滤）。
    #[must_use]
    pub fn query(
        &self,
        limit: u32,
        level: Option<qioqio_contract::DiagnosticLevel>,
    ) -> Vec<DiagnosticEvent> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let take = usize::try_from(limit.max(1)).unwrap_or(50).min(256);
        guard
            .items
            .iter()
            .rev()
            .filter(|event| level.is_none_or(|want| event.level == want))
            .take(take)
            .cloned()
            .collect()
    }
}

/// 运行时健康快照（daemon 各监听组件的当前状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSnapshot {
    /// gateway（LLM Gateway 经内部 MITM 承载）。
    pub gateway: Option<HealthState>,
    /// Frontend。
    pub frontend: Option<HealthState>,
    /// 内部 MITM。
    pub mitm: Option<HealthState>,
    /// SOCKS（未实现，恒 None → disabled）。
    pub socks: Option<HealthState>,
    /// 运行 phase。
    pub phase: RuntimePhase,
    /// 系统代理接管状态（t-takeover-apply：成功链 → Ok + 已接管服务；
    /// 未接管/失败回滚 → None → disabled）。
    pub system_proxy_state: Option<HealthState>,
    /// 已接管的网络服务名（读路径一律读本快照，绝不锁事务互斥量）。
    pub system_proxy_services: Vec<String>,
    /// upstream 探测缓存（None = 未探测）。
    pub upstream_last_probe: Option<(bool, u64)>,
}

impl Default for HealthSnapshot {
    fn default() -> Self {
        Self {
            gateway: None,
            frontend: None,
            mitm: None,
            socks: None,
            phase: RuntimePhase::Stopped,
            system_proxy_state: None,
            system_proxy_services: Vec::new(),
            upstream_last_probe: None,
        }
    }
}

impl HealthSnapshot {
    /// 组件状态（None → disabled）。
    #[must_use]
    pub fn component(
        &self,
        state: Option<HealthState>,
        port: u16,
        pid: Option<u32>,
    ) -> ComponentHealth {
        ComponentHealth {
            state: state.unwrap_or(HealthState::Disabled),
            port,
            pid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_buckets_are_independent() {
        let limiter = RateLimiter::new();
        // 匿名桶 120/min：前 120 放行，第 121 拒绝。
        for _ in 0..ANON_RATE_LIMIT_PER_MIN {
            assert!(limiter.allow(true), "first 120 anonymous must pass");
        }
        assert!(!limiter.allow(true));
        // 认证桶独立。
        assert!(limiter.allow(false));
    }

    #[test]
    fn diagnostics_query_limit_and_level() {
        let store = DiagnosticStore::new();
        store.push(
            qioqio_contract::DiagnosticLevel::Info,
            qioqio_contract::DiagnosticKind::Incident,
            "boot",
            None,
            None,
        );
        store.push(
            qioqio_contract::DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "warn-thing",
            Some("detail".into()),
            Some(qioqio_contract::DiagnosticComponent::Upstream),
        );
        let all = store.query(10, None);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title, "warn-thing", "最新在前");
        let warns = store.query(10, Some(qioqio_contract::DiagnosticLevel::Warn));
        assert_eq!(warns.len(), 1);
        let one = store.query(1, None);
        assert_eq!(one.len(), 1);
    }
}
