//! 时钟抽象：所有时间判断由调用方注入，便于测试心跳/租约过期。
//!
//! 时间值统一用 f64 epoch 秒（与 Python `time.time()` 及归档 journal 兼容）。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 单调语义的墙钟（只用于超时/新鲜度判断，不做日志时间戳）。
pub trait Clock: Send + Sync {
    /// 当前 epoch 秒。
    fn now(&self) -> f64;
}

/// 真实系统时钟。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }
}

/// 测试时钟（手动推进）。
#[derive(Debug, Default)]
pub struct FakeClock {
    now: Mutex<f64>,
}

impl FakeClock {
    #[must_use]
    pub fn new(now: f64) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    /// 推进时间。
    pub fn advance(&self, seconds: f64) {
        *self.now.lock().expect("fake clock lock") += seconds;
    }

    /// 直接设定时间。
    pub fn set(&self, now: f64) {
        *self.now.lock().expect("fake clock lock") = now;
    }

    /// 读取当前值（测试断言用）。
    #[must_use]
    pub fn get(&self) -> f64 {
        *self.now.lock().expect("fake clock lock")
    }
}

impl Clock for FakeClock {
    fn now(&self) -> f64 {
        self.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_clock_returns_epoch_seconds() {
        let now = SystemClock.now();
        assert!(now > 1_700_000_000.0, "implausible epoch: {now}");
    }

    #[test]
    fn fake_clock_advances() {
        let clock = FakeClock::new(100.0);
        clock.advance(2.5);
        assert!((clock.get() - 102.5).abs() < f64::EPSILON);
        clock.set(0.0);
        assert!((clock.get()).abs() < f64::EPSILON);
    }
}
