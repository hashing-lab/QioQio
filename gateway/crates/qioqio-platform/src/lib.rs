//! qioqio-platform — macOS 平台层（Stage 9.5 交付面）。
//!
//! 职责（stage-9-rust-migration-plan.md §4.1）：SystemConfiguration 两级
//! 快照读 / networksetup 写的 System Proxy 事务、Recovery Journal（原子写、
//! generation CAS、heartbeat、watchdog lease、文件锁）、进程身份
//! （PID 复用防护）、Keychain 与 CA 存储抽象。
//!
//! **不含**（对齐任务书）：策略决策、HTTP 协议、launch 会话编排。
//!
//! 安全边界：
//! - 所有监听只绑 `127.0.0.1`；端口只来自 `qioqio_contract::ports`；
//! - 日志/记录只含元数据：密钥材料（[`keychain::SecretString`]）无
//!   Serialize/Debug 暴露面；journal 只存代理形状；
//! - 自动化测试只用 [`fake::FakeSystemProxyBackend`] + 注入进程表 +
//!   隔离目录；真实 scproxy/networksetup/`security` 只在显式构造时使用，
//!   默认路径零系统写。
//!
//! 模块：
//! - [`model`]：两级快照（effective + 每 service 持久化 config）、PROXY_KEYS；
//! - [`backend`]：`SystemProxyBackend` trait（read_snapshot/apply/verify/restore）；
//! - [`fake`]：注入式内存后端（外部修改 / 部分失败注入）；
//! - [`scproxy`]：真实后端（scproxy helper 只读 + networksetup 写，显式构造；
//!   `resources/scproxy.swift` 是 Swift 边界源码）；
//! - [`journal`]：Recovery Journal v2（含 v1 归档升级读入）、原子 0600 写、
//!   flock、generation CAS、heartbeat、watchdog lease；
//! - [`fingerprint`]：CAS 指纹与规范化比较（含 ExceptionsList 保序）；
//! - [`restore`]：恢复 config 构造与字段级 CAS 过滤；
//! - [`transaction`]：状态机 prepared → applied → active → stopping →
//!   restored（failed / external_change），逐服务 apply、部分失败回滚、
//!   PAC/WPAD 拒绝接管；
//! - [`recover`]：stale journal 恢复（崩溃 / launchd restart）与 children
//!   PID 清理（pid + start time 双核对）；
//! - [`process`]：`ProcessInfo`/`ProcessControl`（`ps -o lstart=` TZ=UTC 解析）；
//! - [`clock`]：时钟注入（心跳/租约测试不依赖真实时间）；
//! - [`keychain`]：Keychain key 引用 + 密钥材料抽象（fake + security CLI）；
//! - [`ca`]：CA 私钥路径（0600/0700、不进应用包）+ CA trust 探测抽象。

pub mod backend;
pub mod ca;
pub mod clock;
pub mod error;
pub mod fake;
pub mod fingerprint;
pub mod journal;
pub mod keychain;
pub mod model;
pub mod process;
pub mod recover;
pub mod restore;
pub mod scproxy;
pub mod socket_process;
pub mod transaction;
pub mod watchdog;

pub use backend::{SocksTarget, SystemProxyBackend, TakeoverSpec, VerifyExpectation, VerifyReport};
pub use ca::{
    CaIdentity, CaStoreAudit, CaStorePaths, CaTrustProbe, FakeCaTrustProbe, SecurityCliCaProbe,
    TrustState,
};
pub use clock::{Clock, FakeClock, SystemClock};
pub use error::{PlatformError, Result};
pub use fake::FakeSystemProxyBackend;
pub use fingerprint::AppliedFingerprint;
pub use journal::{
    ChildRecord, ExpectedProxy, JOURNAL_VERSION, JournalBegin, JournalLock, JournalPayload,
    OwnerInfo, PHASES, RecoveryJournal, RollbackReport, StaleReason, TERMINAL_PHASES,
    WatchdogLease,
};
pub use keychain::{
    FakeKeychain, FileVaultKeychain, KeyRef, KeychainBackend, PROVIDER_KEY_SERVICE, SecretString,
    SecurityCliKeychain, default_platform_keychain,
};
pub use model::{PROXY_KEYS, ProxySnapshot, ServiceSnapshot};
pub use process::{
    FakeProcessControl, FakeProcessInfo, ProcessControl, ProcessEntry, ProcessInfo, PsProcessInfo,
};
pub use recover::{RecoveryOptions, RecoveryReport, owner_alive, recover_journal};
pub use scproxy::ScProxySystemProxyBackend;
pub use socket_process::{
    FakeSocketProcessResolver, MacosSocketProcessResolver, NoopSocketProcessResolver,
    SocketPeerProcess, SocketProcessResolver, SocketResolverMetricsSnapshot, classify_process,
    parse_lsof_pcn, parse_lsof_pcn_table, parse_netstat_anv_tcp, parse_ps_lstart_and_args,
};
pub use transaction::{
    ApplyOutcome, BeginPlan, Phase, RestoreOutcome, SystemContext, SystemProxyTransaction,
    assert_no_pac_conflict, restore_payload, select_takeover_services, validate_takeover_request,
};
pub use watchdog::{SystemProxyWatchdog, WatchdogConfig, WatchdogDecision, WatchdogTickInput};

/// 诚实输出 macOS 与 Windows 网络兼容与测试覆盖矩阵（明确区分已实测 vs 本机未测试）。
#[must_use]
pub fn platform_network_capabilities() -> Vec<qioqio_contract::PlatformNetworkCapability> {
    vec![
        qioqio_contract::PlatformNetworkCapability {
            platform: "macos".to_string(),
            takeover_mechanism: "SystemConfiguration snapshot + networksetup CLI + Journal CAS + Anti-Flap Watchdog".to_string(),
            process_attribution: "lsof + ps (PID + lstart start_time + ppid + executable/script)".to_string(),
            quic_capture_support: "QUIC v1/v2 Initial decrypt + JA4 q* via UDP passthrough relay (HTTP/3 MITM unsupported, safe passthrough only)".to_string(),
            ca_trust_policy: "Explicit user-authorized Security.framework trust only; never silent global install".to_string(),
            test_coverage: "verified_loopback_and_mocked_backend (real System Proxy & live Redirector NE bridge intentionally isolated in automated CI)".to_string(),
            notes: "All state transitions protected by flock recovery journal and field-level CAS so user proxy changes are never overwritten.".to_string(),
        },
        qioqio_contract::PlatformNetworkCapability {
            platform: "windows".to_string(),
            takeover_mechanism: "Planned: WinINET / Per-User Registry Proxy + WinHTTP isolation (not wired in macOS host build)".to_string(),
            process_attribution: "Planned: GetExtendedTcpTable + CreateToolhelp32Snapshot / Process StartTime (not implemented yet)".to_string(),
            quic_capture_support: "Protocol-level QUIC v1/v2 Initial parser & JA4 q* shared cleanly; UDP passthrough relay portable across Tokio sockets".to_string(),
            ca_trust_policy: "Explicit user-authorized CertMgr/Root store only (never silent trust)".to_string(),
            test_coverage: "not_tested_on_macos_host".to_string(),
            notes: "Windows native takeover backend, registry snapshot restore, and WinDivert/WFP hooks have not been executed on this macOS host.".to_string(),
        },
    ]
}
