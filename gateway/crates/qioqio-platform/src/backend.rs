//! System Proxy 后端抽象：事务层只面向此 trait，真实实现显式构造。
//!
//! trait 形状按任务书要求：`read_snapshot` / `apply` / `verify` / `restore`
//! （另加 `read_active`：effective dictionary，CAS 与 verify 的数据源）。
//! 所有自动化测试只用 [`crate::fake::FakeSystemProxyBackend`]；真实后端
//! [`crate::scproxy::ScProxySystemProxyBackend`] 只有被显式构造时才会
//! 触碰 scproxy / networksetup。

use crate::error::Result;
use crate::model::{JsonMap, ProxySnapshot};

/// SOCKS 接管目标（只在 SOCKS5 frontend 真在监听时由调用方提供）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocksTarget {
    pub host: String,
    pub port: u16,
}

/// 单服务接管写参数（HTTP/HTTPS 必写；SOCKS 可选）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverSpec {
    pub listen_host: String,
    pub listen_port: u16,
    pub socks: Option<SocksTarget>,
}

/// verify 期望值（apply 之后系统应处于的状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyExpectation {
    pub host: String,
    pub http_port: u16,
    pub socks_port: Option<u16>,
}

/// verify 结果：分项保留，聚合 `ok` 只为方便调用方。
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyReport {
    pub ok: bool,
    pub http: bool,
    pub https: bool,
    pub socks: Option<bool>,
    pub active: JsonMap,
}

/// System Proxy 后端：读两级快照、写单服务、校验、恢复单服务。
pub trait SystemProxyBackend: Send + Sync {
    /// 完整两级快照（effective + 每 service 持久化 config）；rollback 来源。
    ///
    /// # Errors
    /// helper/子进程失败时返回 [`crate::error::PlatformError`]。
    fn read_snapshot(&self) -> Result<ProxySnapshot>;

    /// effective runtime proxy dictionary（`SCDynamicStoreCopyProxies` 语义）。
    ///
    /// # Errors
    /// helper/子进程失败时返回 [`crate::error::PlatformError`]。
    fn read_active(&self) -> Result<JsonMap>;

    /// 单服务接管写：HTTPS → HTTP →（可选 SOCKS）；PAC/WPAD/bypass 保持原状。
    ///
    /// # Errors
    /// 任一步失败即返回错误（调用方负责已写部分的回滚）。
    fn apply(&self, service: &str, spec: &TakeoverSpec) -> Result<()>;

    /// 单服务恢复：把 config 描述的状态写入系统；**缺席的键不触碰**。
    ///
    /// 语义（CAS 决策由调用方完成，backend 只做 Apple API 边界）：
    /// - 每个 scheme（HTTP/HTTPS/SOCKS）：
    ///   - host+port 存在 → 写 host/port，并按 enable 键写开关；
    ///   - host/port 缺席但 enable 键存在 → 显式关闭该 scheme；
    ///   - 三键全部缺席 → 不触碰（CAS 过滤后用户改过的 scheme 保持用户值）。
    /// - PAC：URL 存在 → 写 URL + 开关；URL 缺席但 enable 键存在 → 显式关闭；
    ///   都缺席 → 不触碰。
    /// - WPAD：enable 键存在 → 应用；缺席 → 不触碰。
    /// - bypass：`ExceptionsList` 存在 → 写（可为空列表，即 Empty）；缺席 → 不触碰。
    ///
    /// 「空配置服务也必须显式全关」（plan §5.3.2）由调用方传入
    /// [`crate::restore::EXPLICIT_OFF_CONFIG`] 实现——Python 归档直接跳过
    /// 空 config 是要修的缺陷，不能复刻。
    ///
    /// # Errors
    /// 任一步失败即返回错误（调用方跨服务继续并汇总）。
    fn restore(&self, service: &str, config: &JsonMap) -> Result<()>;

    /// verify_active：读 effective dictionary 与期望逐项对拍。
    ///
    /// # Errors
    /// helper/子进程失败时返回 [`crate::error::PlatformError`]。
    fn verify(&self, expected: &VerifyExpectation) -> Result<VerifyReport>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expectation() -> VerifyExpectation {
        VerifyExpectation {
            host: "127.0.0.1".into(),
            http_port: 18_080,
            socks_port: None,
        }
    }

    // trait 对象安全 + Send/Sync 边界的编译期断言（daemon 需要跨线程持有）。
    #[test]
    fn backend_trait_is_object_safe_and_send_sync() {
        fn assert_bounds<T: SystemProxyBackend + ?Sized>() {}
        assert_bounds::<dyn SystemProxyBackend>();
        let _spec = TakeoverSpec {
            listen_host: "127.0.0.1".into(),
            listen_port: 18_080,
            socks: None,
        };
        let _expectation = expectation();
    }
}
