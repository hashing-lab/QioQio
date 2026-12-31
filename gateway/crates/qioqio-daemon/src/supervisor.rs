//! daemon 组合根：唯一组装 PolicyPlane / Gateway(Frontend+MITM) / 事件 /
//! 请求记录 / 监督（冷却+预算）的地方。
//!
//! 启动顺序（对齐 plan §5.2，裁剪到本阶段实现面）：
//! 1. 目录布局 → config 迁移装载 → 端口校验（生产强制；`ephemeral_ports`
//!    测试路径绑 0 并把真实端口写 `runtime-ports.json`）；
//! 2. 单实例 flock（PID + start time 校验）；
//! 3. control token（0600，复用既有）；
//! 4. 策略平面（rules/endpoints/policy/providers/models；缺失 → 内置默认，
//!    损坏 → 记诊断后用内置默认，绝不引入第二套决策器）；
//! 5. CA ensure（缺失本地生成，0600，不自动信任）；
//! 6. upstream 解析（auto → 只读 `scutil --proxy` 解析为显式值；失败安全
//!    回退 Direct + 诊断，t-upstream-scutil）；
//! 7. Control API 监听（先起：gateway bind 失败也能暴露诊断）；
//! 8. MITM → Frontend（真实端口写回 service config 副本防环）；
//! 9. 监督任务（探测 + 冷却/预算重启；ephemeral 测试模式禁用）。
//!
//! Tauri 不参与本进程生命周期（plan §5.2）；SIGTERM/SIGINT → 优雅退出。
//! 启动期 journal 恢复已接线（t-takeover-restore ④，`startup_recover`）；
//! `--takeover`（启动期自动接管）仍未接线：如实记诊断并以 services_only
//! 继续；正式接管只走 `POST /api/takeover`（control.rs，Fake/显式注入
//! backend 全链），关机时对槽内事务先 `begin_stop → restore` 再停监听。

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qioqio_contract::{HealthState, IngressMode, PortViolation, RuntimePhase, UpstreamSpec};
use qioqio_core::LogLevel;
use qioqio_gateway::config::{
    BodyCapture, DevMode, GatewayConfig, Limits, Timeouts, UploadConfig, UpstreamRoute,
};
use qioqio_gateway::events::EventSink;
use qioqio_gateway::flow::FlowSink;
use qioqio_gateway::tls::{LeafCertAuthority, UpstreamTls};
use qioqio_gateway::upstream::UpstreamConnector;
use qioqio_gateway::{
    BabelTeleContextOptimizer, ConnectionFingerprintStore, EgressTransportManager, FrontendDeps,
    FrontendHandle, FrontendServer, IdentityResolver, KeyResolver, LlmGateway, MitmDeps,
    MitmHandle, MitmServer, PolicyPlane, QuicObserverRegistry, QuicPassthroughHandle,
    QuicPassthroughRelay,
};
use qioqio_policy::{BypassConfig, EndpointRegistry, OrderedRuleStore, ProviderRegistry};
use tokio::sync::RwLock as AsyncRwLock;
use tokio::sync::watch;

use crate::config::{ConfigDocument, SCHEMA_VERSION, load_migrating};
use crate::error::{DaemonError, Result};
use crate::events::{BridgeSink, EventBus};
use crate::health::{DiagnosticStore, HealthSnapshot, RateLimiter};
use crate::instance::InstanceLock;
use crate::logging::Logger;
use crate::paths::{Paths, write_private_atomic};
use crate::requests::{FlowBridge, RequestStore};
use crate::settings::SettingsDocument;
use crate::token;
use crate::upstream_auto::{
    AutoUpstreamReject, NoScutilReader, ScutilProxyReader, platform_auto_upstream_reader,
};

/// serve 选项。
#[derive(Clone, Default)]
pub struct ServeOptions {
    /// 测试专用：control/frontend/mitm 绑临时端口（0），真实端口写
    /// `runtime-ports.json`。生产路径绝不允许（端口只来自配置）。
    pub ephemeral_ports: bool,
    /// 测试专用：Keychain 用内存 fake（隔离，绝不触碰真实钥匙串）。
    pub test_keychain: bool,
    /// 测试专用：显式禁用 System Proxy 后端（即使在 macOS 生产模式也保持
    /// `backend = None`，仅用于验证无 backend 时的 `501 not_implemented` 契约边界）。
    pub disable_system_proxy_backend: bool,
    /// 启动期自动接管系统代理（macOS 生产路径经 `SystemProxyTransaction` + recovery journal 执行；
    /// 失败时 fail-safe 记诊断并保持 `services_only` / `failed` 运行）。
    pub takeover: bool,
    /// 覆盖日志级别（缺省用 config.log_level）。
    pub log_level: Option<LogLevel>,
    /// 覆盖监督参数（测试注入短冷却）。
    pub supervision: Option<SupervisionConfig>,
    /// 测试注入：覆盖 home 目录（绕过进程级 env，允许并行测试隔离）。
    pub home_override: Option<std::path::PathBuf>,
    /// 测试注入：覆盖本地 Agent 扫描 Home 目录（允许 ephemeral 测试验证 /api/discovery）。
    pub scan_home_override: Option<std::path::PathBuf>,
    /// 测试注入：覆盖本地 Agent 扫描 Applications 目录。
    pub scan_applications_override: Option<std::path::PathBuf>,
    /// 测试注入：SSE 心跳间隔（生产恒 15s）。
    pub sse_heartbeat: Option<Duration>,
    /// 测试注入：显式 System Proxy backend（预置 active/失败注入用）。
    /// 缺省时 `test_keychain` 门造内存 Fake；两者都缺 → `None`（生产形状，
    /// 真实 `ScProxySystemProxyBackend` 本阶段不接线，绝不触碰真实系统）。
    pub system_proxy_backend: Option<Arc<dyn qioqio_platform::backend::SystemProxyBackend>>,
    /// 测试注入：system proxy 事务上下文（FakeClock/FakeProcessInfo/
    /// FakeProcessControl 字面量，platform lib.rs 导出）。缺省
    /// `SystemContext::real()`——只读 `ps`，绝不写系统；测试恒注入 fake。
    pub system_proxy_context: Option<qioqio_platform::SystemContext>,
    /// 测试注入：`scutil --proxy` 只读输出源（t-upstream-scutil）。缺省时
    /// ephemeral 测试路径**绝不 spawn 真实 scutil**（短路为
    /// `NoScutilReader`，auto 如实回退 direct）；生产路径 spawn 只读
    /// `scutil --proxy`（参数数组无 shell、无 stdin、5s 超时）。
    pub scutil_proxy: Option<Arc<dyn ScutilProxyReader>>,
    /// 测试注入：本机 socket -> 进程 PID 只读归因解析器；缺省生产路径使用只读 `MacosSocketProcessResolver`。
    pub socket_process: Option<Arc<dyn qioqio_platform::SocketProcessResolver>>,
    /// Stage 11.3：可选 UDP/QUIC 安全透传中继监听地址（需与 `quic_relay_upstream` 成对配置）。
    pub quic_relay_listen: Option<std::net::SocketAddr>,
    /// Stage 11.3：可选 UDP/QUIC 安全透传中继上游目标地址（绝不做 HTTP/3 MITM）。
    pub quic_relay_upstream: Option<std::net::SocketAddr>,
    /// 可选覆盖编译期源码指纹（供 `qioqiod` 组合根注入 16 位十六进制源码指纹，不依赖 SemVer 版本号）。
    pub source_fingerprint: Option<String>,
    /// 可选覆盖启动期可执行文件 SHA-256（缺省时由 `start_runtime` 启动时计算一次并驻留内存）。
    pub binary_sha256: Option<String>,
    /// 可选覆盖编译期构建 profile（`debug` / `release`）。
    pub build_profile: Option<String>,
    /// 可选覆盖编译期构建时间戳（秒）。
    pub build_timestamp: Option<u64>,
}

impl std::fmt::Debug for ServeOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServeOptions")
            .field("ephemeral_ports", &self.ephemeral_ports)
            .field("test_keychain", &self.test_keychain)
            .field(
                "disable_system_proxy_backend",
                &self.disable_system_proxy_backend,
            )
            .field("takeover", &self.takeover)
            .field("log_level", &self.log_level)
            .field("supervision", &self.supervision)
            .field("home_override", &self.home_override)
            .field("sse_heartbeat", &self.sse_heartbeat)
            .field("system_proxy_backend", &self.system_proxy_backend.is_some())
            .field("system_proxy_context", &self.system_proxy_context)
            .field("scutil_proxy", &self.scutil_proxy.is_some())
            .field("socket_process", &self.socket_process.is_some())
            .field("quic_relay_listen", &self.quic_relay_listen)
            .field("quic_relay_upstream", &self.quic_relay_upstream)
            .field("source_fingerprint", &self.source_fingerprint)
            .field("binary_sha256", &self.binary_sha256)
            .field("build_profile", &self.build_profile)
            .field("build_timestamp", &self.build_timestamp)
            .finish()
    }
}

/// 监督参数（冷却 + 预算，避免 crash loop）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisionConfig {
    /// 探测间隔。
    pub probe_interval: Duration,
    /// 首次重启冷却。
    pub cooldown: Duration,
    /// 退避上限。
    pub backoff_max: Duration,
    /// 预算窗口。
    pub budget_window: Duration,
    /// 窗口内最大重启次数（超过 → 组件标 down + 诊断，停止自动重启）。
    pub budget_max: u32,
}

impl Default for SupervisionConfig {
    fn default() -> Self {
        Self {
            probe_interval: Duration::from_secs(5),
            cooldown: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            budget_window: Duration::from_secs(60),
            budget_max: 5,
        }
    }
}

/// 重启预算（纯逻辑，单测覆盖）。
#[derive(Debug)]
pub struct RestartBudget {
    config: SupervisionConfig,
    window_start: Instant,
    restarts_in_window: u32,
    consecutive_failures: u32,
    gave_up: bool,
}

/// 一次故障检测后的重启决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartDecision {
    /// 按 given delay 冷却后重启。
    RestartAfter(Duration),
    /// 预算耗尽：放弃自动重启（组件标 down + 诊断事件）。
    GiveUp,
}

impl RestartBudget {
    /// 构造。
    #[must_use]
    pub fn new(config: SupervisionConfig) -> Self {
        Self {
            config,
            window_start: Instant::now(),
            restarts_in_window: 0,
            consecutive_failures: 0,
            gave_up: false,
        }
    }

    /// 组件恢复正常（重置退避与预算）。
    pub fn on_healthy(&mut self) {
        self.consecutive_failures = 0;
        self.restarts_in_window = 0;
        self.window_start = Instant::now();
        self.gave_up = false;
    }

    /// 检测到故障 → 下一步动作（冷却按 2^n 退避，封顶 `backoff_max`）。
    /// 连续未恢复故障达到 `budget_max` 或滑动窗口内重启次数达到 `budget_max` 均触发 `GiveUp`，
    /// 防止指数退避总耗时超过 `budget_window` 时重置计数器造成无限重启循环。
    #[must_use]
    pub fn on_failure_detected(&mut self) -> RestartDecision {
        if self.gave_up {
            return RestartDecision::GiveUp;
        }
        if self.consecutive_failures >= self.config.budget_max {
            self.gave_up = true;
            return RestartDecision::GiveUp;
        }
        if self.window_start.elapsed() > self.config.budget_window {
            self.window_start = Instant::now();
            self.restarts_in_window = 0;
        }
        if self.restarts_in_window >= self.config.budget_max {
            self.gave_up = true;
            return RestartDecision::GiveUp;
        }
        let shift = self.consecutive_failures.min(10);
        let backoff = self.config.cooldown.saturating_mul(1u32 << shift);
        self.consecutive_failures += 1;
        self.restarts_in_window += 1;
        RestartDecision::RestartAfter(backoff.min(self.config.backoff_max))
    }
}

/// 已解析的真实监听端口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolvedPorts {
    /// Control API。
    pub control: u16,
    /// Frontend。
    pub frontend: u16,
    /// 内部 MITM。
    pub mitm: u16,
}

/// 策略输入源（PolicyPlane 的构建材料；`/api/policy` 快照与
/// `POST /api/rules/dry-run` 共用同一份，保证控制面与数据面一致）。
#[derive(Debug, Clone, Default)]
pub struct PolicySources {
    /// bypass 配置。
    pub bypass: BypassConfig,
    /// 有序规则。
    pub rules: OrderedRuleStore,
    /// endpoint 注册表。
    pub endpoints: EndpointRegistry,
}

/// daemon 共享运行时状态（Control API 与监督任务共用）。
pub struct DaemonRuntime {
    /// 目录布局。
    pub paths: Paths,
    /// 结构化日志。
    pub logger: Arc<Logger>,
    /// 事件总线。
    pub bus: Arc<EventBus>,
    /// gateway 事件桥（sink）。
    pub sink: Arc<BridgeSink>,
    /// 请求记录存储。
    pub requests: Arc<RequestStore>,
    /// 诊断事件。
    pub diagnostics: Arc<DiagnosticStore>,
    /// 限流器。
    pub rate_limiter: Arc<RateLimiter>,
    /// Control API token。
    pub token: String,
    /// 策略平面（控制面与数据面共享同一可热更新快照）。
    pub plane: Arc<PolicyPlane>,
    /// System Proxy 只读视图（`GET /api/proxy/current|backup` 数据源；
    /// 测试注入 Fake，生产 backend=None → 端点 501）。
    pub proxy: crate::proxy::SystemProxyView,
    /// 常驻 system proxy 事务槽（t-takeover-apply：接管成功后持有事务与
    /// journal 文件锁，shutdown restore 取出；proxy.rs `TransactionSlot`）。
    pub proxy_transaction: crate::proxy::TransactionSlot,
    /// 进程内代理接管/恢复在途单飞标记（防止并发请求撞上 JournalLock 误报跨进程锁）。
    pub takeover_inflight: AtomicBool,
    /// 事务系统上下文（时钟/进程身份/进程控制；测试注入 fake，生产
    /// `SystemContext::real()` 只读 ps）。
    pub system_proxy_context: qioqio_platform::SystemContext,
    /// 是否由 macOS 生产路径自动装配 `ScProxySystemProxyBackend`（显式接管时按需编译内嵌 helper）。
    pub proxy_ensure_embedded_helper: bool,
    /// recovery 事件（t-takeover-restore ④：启动期恢复与 restore/retake/
    /// conflict resolve 的结果；`GET /api/recovery` events 来源）。
    pub recovery_events: Mutex<Vec<qioqio_contract::RecoveryEvent>>,
    /// config 文档（PATCH /api/config 写）。
    pub config: AsyncRwLock<ConfigDocument>,
    /// settings 文档。
    pub settings: AsyncRwLock<SettingsDocument>,
    /// 实验性 BabelTele 上下文优化器（与 MitmDeps 共享同一实例；变更只影响新请求）。
    pub babeltele: Arc<BabelTeleContextOptimizer>,
    /// Egress TLS Profile 传输管理器（与 MitmDeps 共享；支持动态切换绑定）。
    pub egress: Arc<EgressTransportManager>,
    /// 入站 TLS ClientHello 被动指纹存储（与 FrontendDeps / MitmDeps 共享）。
    pub fingerprints: Arc<ConnectionFingerprintStore>,
    /// 入站指纹画像与本机归因融合存储（持久化 `<home>/config/fingerprint-profiles.json`）。
    pub attribution: Arc<crate::attribution::FingerprintAttributionStore>,
    /// Agent 注册表、适配器匹配、进程发现与 Profiles 持久化。
    pub agents: Arc<crate::agents::AgentRegistry>,
    /// Console Launch 会话管理器（per-session 独立代理入口 + 子进程监管）。
    pub launch: Arc<crate::launch::LaunchManager>,
    /// Keychain 后端抽象（测试注入 Fake，生产 SecurityCli）。
    pub keychain: Arc<dyn qioqio_platform::keychain::KeychainBackend>,
    /// Provider 密钥存在性与时间戳存储（绝不落盘密钥明文）。
    pub key_store: Arc<crate::providers::KeychainKeyStore>,
    /// 本机自动探测扫描会话缓存（仅暂存进程内内存，含 TTL）。
    pub local_provider_scans: Arc<crate::provider_discovery::LocalProviderScanStore>,
    /// LLM Gateway 实例（持有热更新的模型选择策略）。
    pub llm: Arc<LlmGateway>,
    /// 分离式 Model Catalog 与 Selection 管理存储。
    pub models: Arc<crate::models::ModelCatalogStore>,
    /// 官方订阅账号元数据与 OAuth PKCE / Device Auth 状态存储。
    pub subscriptions: Arc<crate::subscriptions::SubscriptionStore>,
    /// Stage 04 路由组、可解释策略与 Intent Routing 存储。
    pub routing: Arc<crate::routing::RoutingStore>,
    /// Stage 06 Middleware 与 Gateway Lifecycle Hooks 存储（与 MitmDeps 共享）。
    pub extensions: Arc<crate::extensions::ExtensionStore>,
    /// Stage 07 Plugin Host 与外部 MCP 配置管理（严禁工具执行运行时）。
    pub plugins: Arc<crate::plugins::PluginHost>,
    /// Capability Center 外部能力只读扫描与治理策略存储。
    pub capabilities: Arc<crate::capabilities::CapabilityStore>,
    /// Stage 12：按需 Skill 发现、包资产读取与缓存撤销 Runtime。
    pub skill_runtime: Arc<crate::skill_runtime::SkillRuntime>,
    /// Stage 12：统一动态 Tool Registry & Executor。
    pub tool_runtime: Arc<crate::tool_runtime::ToolRuntime>,
    /// Stage 12：真实 MCP Client 连接生命周期管理（绝不扫描自动连接）。
    pub mcp_client: Arc<crate::mcp_client::McpClientManager>,
    /// Stage 12：有界动态能力同步与级联撤销协调器。
    pub capability_sync: Arc<crate::capability_sync::CapabilitySyncService>,
    /// Stage 12：QioQio Streamable HTTP MCP Server (`/api/mcp`)。
    pub mcp_server: Arc<crate::mcp_server::McpServerState>,
    /// Skill 与 Plugin 上游数据源与自动更新服务。
    pub capability_updates: Arc<crate::capability_updates::CapabilityUpdateService>,
    /// 浏览器扩展私有协议短期配对会话存储（仅内存 180s TTL）。
    pub extension_pairing: Arc<crate::extension_pairing::ExtensionPairingStore>,
    /// 浏览器扩展辅助研究任务代理（有界长轮询 + 高敏域名/反滥用门禁）。
    pub research_broker: Arc<crate::research_broker::ExtensionResearchBroker>,
    /// 权威定时/周期调度任务存储与运行历史（持久化 `<home>/config/schedules.json`）。
    pub schedules: Arc<crate::schedules::ScheduleStore>,
    /// Stage 08：防抖 System Proxy Watchdog（瞬态 RPC 免疫、外部修改绝不覆盖）。
    pub watchdog: Mutex<qioqio_platform::SystemProxyWatchdog>,
    /// Stage 08：UDP/QUIC 安全透传与被动 Initial JA4 观测器。
    pub quic_observer: Arc<QuicObserverRegistry>,
    /// Stage 08：TLS Pinning / 客户端拒信诊断追踪器。
    pub tls_compat: Arc<crate::events::TlsCompatibilityTracker>,
    /// Stage 08：上游代理切换递增 Epoch（已建立连接保持原路径/Epoch）。
    pub upstream_epoch: Arc<AtomicU64>,
    /// Stage 08：启动期解析的显式上游网关路由快照。
    pub resolved_upstream: AsyncRwLock<UpstreamRoute>,
    /// Stage 08：最近一次主动上游探活诊断快照。
    pub upstream_probe_diag: Mutex<Option<qioqio_contract::UpstreamProbeDiagnostic>>,
    /// 当前活跃的前端监听端口（供 SocketIdentityResolver 精准匹配连接）。
    pub frontend_listener_port: Arc<AtomicU16>,
    /// 健康快照。
    pub health: Mutex<HealthSnapshot>,
    /// 监听句柄 + 重启材料。
    pub listeners: Mutex<ListenerSet>,
    /// Control API 监听器（accept loop 用；先于 gateway 绑定）。
    pub control_listener: Arc<tokio::net::TcpListener>,
    /// 监督参数。
    pub supervision: SupervisionConfig,
    /// ephemeral 测试模式（禁用监督重启——重启会换临时端口，探测语义不成立）。
    pub ephemeral: bool,
    /// 可选测试覆盖：Agent 扫描 Home 与 Applications 目录。
    pub scan_home_override: Option<std::path::PathBuf>,
    pub scan_applications_override: Option<std::path::PathBuf>,
    /// SSE 心跳间隔（生产 15s；测试可调短）。
    pub sse_heartbeat: Duration,
    /// 关机信号。
    pub shutdown_tx: watch::Sender<bool>,
    /// 是否正在关闭。
    pub shutting_down: AtomicBool,
    /// Control 端口（解析后）。
    pub control_port: AtomicU16,
    /// 进程启动时刻。
    pub started_at: Instant,
    /// 进程启动 UNIX 毫秒时间戳。
    pub started_unix_ms: u64,
    /// 编译期源码内容指纹（不依赖 SemVer 版本号）。
    pub source_fingerprint: Option<String>,
    /// 启动期一次性计算的当前可执行文件 SHA-256 摘要。
    pub binary_sha256: Option<String>,
    /// 可选覆盖构建 profile。
    pub build_profile_override: Option<String>,
    /// 可选覆盖构建时间戳（秒）。
    pub build_timestamp_override: Option<u64>,
    /// 单实例锁（关机写入 `phase=stopped` 后立刻释放，避免其他 `Arc<DaemonRuntime>` 持有者拖住文件锁）。
    instance_lock: Mutex<Option<InstanceLock>>,
}

/// 监听句柄与重启材料。
#[derive(Default)]
pub struct ListenerSet {
    /// Frontend 句柄。
    pub frontend: Option<FrontendHandle>,
    /// MITM 句柄。
    pub mitm: Option<MitmHandle>,
    /// 可选 UDP/QUIC 安全透传中继句柄（仅观测与透传，不做 HTTP/3 MITM）。
    pub quic_relay: Option<QuicPassthroughHandle>,
    /// gateway 配置模板（重启重建用；端口字段随解析更新）。
    pub config_template: Option<GatewayConfig>,
    /// MITM deps（重启重建用）。
    pub mitm_deps: Option<Arc<MitmDeps>>,
    /// Frontend deps（重启重建用）。
    pub frontend_deps: Option<Arc<FrontendDeps>>,
}

/// 已启动但尚未进入主循环的运行时。
pub struct StartedRuntime {
    /// 共享运行时。
    pub runtime: Arc<DaemonRuntime>,
    /// 解析后的真实端口。
    pub ports: ResolvedPorts,
    shutdown_rx: watch::Receiver<bool>,
}

impl StartedRuntime {
    /// 请求优雅关机（Control API shutdown / 信号共用）。
    pub fn request_shutdown(&self) {
        self.runtime.request_shutdown();
    }

    /// 运行直到关机：Control API accept loop + 信号 + 监督任务；返回进程
    /// 退出码（0 = 优雅退出）。收尾顺序（t-takeover-apply）：槽内事务
    /// `begin_stop → restore`（恢复系统代理）→ 停监听 → stopped。
    ///
    /// # Errors
    /// Control listener 任务 panic（致命）。
    pub async fn run_until_shutdown(self) -> Result<i32> {
        let runtime = self.runtime;
        let mut control_task =
            tokio::spawn(crate::control::run_control_server(Arc::clone(&runtime)));
        let supervision_task = tokio::spawn(run_supervision(Arc::clone(&runtime)));
        let capability_updater_task =
            tokio::spawn(run_capability_auto_updater(Arc::clone(&runtime)));
        let schedule_task =
            tokio::spawn(crate::schedules::run_schedule_loop(Arc::clone(&runtime)));
        let mut shutdown_rx = self.shutdown_rx;

        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(DaemonError::Io)?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .map_err(DaemonError::Io)?;
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = sigterm.recv() => {
                    runtime.logger.info("signal", serde_json::json!({"signal": "SIGTERM"}));
                    runtime.request_shutdown();
                }
                _ = sigint.recv() => {
                    runtime.logger.info("signal", serde_json::json!({"signal": "SIGINT"}));
                    runtime.request_shutdown();
                }
                result = &mut control_task => {
                    // control server 与本循环观察同一关机信号：谁先退出都按
                    // 优雅路径收尾；只有「无关机信号的提前退出」才是致命。
                    if runtime.shutting_down.load(Ordering::SeqCst) {
                        break;
                    }
                    supervision_task.abort();
                    capability_updater_task.abort();
                    schedule_task.abort();
                    result
                        .map_err(|err| DaemonError::Other(format!("control task panicked: {err}")))?
                        .map_err(|err| DaemonError::Other(err.to_string()))?;
                    return Err(DaemonError::Other(
                        "control listener exited without shutdown signal".to_string(),
                    ));
                }
            }
        }
        control_task.abort();
        supervision_task.abort();
        capability_updater_task.abort();
        schedule_task.abort();
        // 优雅收尾：先恢复系统代理（`POST /api/shutdown`、SIGTERM、SIGINT
        // 汇流到同一路径），再停监听。restore/MCP 断开均设上限，绝不阻塞退出或长期滞留 daemon.lock。
        if tokio::time::timeout(Duration::from_secs(5), shutdown_restore(&runtime))
            .await
            .is_err()
        {
            runtime.logger.warn(
                "shutdown_restore_timeout",
                serde_json::json!({ "timeout_secs": 5 }),
            );
        }
        let _ = runtime
            .tool_runtime
            .cancel_all_active("daemon shutting down");
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            runtime.mcp_client.disconnect_all(),
        )
        .await;
        runtime.launch.shutdown_all();
        runtime.stop_listeners();
        runtime.requests.flush();
        {
            let mut health = runtime
                .health
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            health.phase = RuntimePhase::Stopped;
        }
        runtime.publish_health_event("stopped");
        write_daemon_state(&runtime, RuntimePhase::Stopped);
        // 写入 phase=stopped 后立刻释放单实例文件锁，杜绝任何剩余 Arc<DaemonRuntime> 阻塞新实例启动。
        runtime.release_instance_lock();
        runtime
            .logger
            .info("shutdown", serde_json::json!({"graceful": true}));
        Ok(0)
    }
}

/// 关机收尾（t-takeover-apply）：取出槽内事务 → `begin_stop`（stopping）
/// → `restore`（CAS 恢复；spawn_blocking，真实 backend 可达秒级）。
///
/// - 槽空或 phase 非 prepared/applied/active（failed/restored/
///   external_change）→ 视为无需恢复，不报错；
/// - restore 结果只记 metadata 日志（phase/服务计数/outcome，绝不记录
///   代理配置内容）；restore 出错记诊断后照常退出——journal 留非终态给
///   启动期恢复（t-takeover-restore），绝不阻塞退出。
async fn shutdown_restore(runtime: &Arc<DaemonRuntime>) {
    let Some(mut transaction) = runtime.proxy_transaction.take() else {
        return;
    };
    let phase = transaction.phase();
    if !matches!(
        phase,
        qioqio_platform::Phase::Prepared
            | qioqio_platform::Phase::Applied
            | qioqio_platform::Phase::Active
    ) {
        runtime.logger.info(
            "takeover_restore_skipped",
            serde_json::json!({
                "phase": phase.as_str(),
                "services": transaction.payload().applied_services.len(),
            }),
        );
        return;
    }
    let services = transaction.payload().applied_services.len();
    let joined = tokio::task::spawn_blocking(move || {
        // begin_stop 失败不阻断 restore（stopping 只是 watchdog 协作标记；
        // restore 只信任盘上 payload）。
        let stop_error = transaction.begin_stop().err();
        let outcome = transaction.restore();
        (stop_error, outcome)
    })
    .await;
    match joined {
        Ok((stop_error, Ok(outcome))) => {
            if let Some(err) = stop_error {
                runtime.logger.warn(
                    "takeover_begin_stop_failed",
                    serde_json::json!({
                        "error": err.to_string(),
                    }),
                );
            }
            runtime.logger.info(
                "takeover_restored",
                serde_json::json!({
                    "restored": outcome.restored,
                    "proxyRestored": outcome.proxy_restored,
                    "externalChange": outcome.external_change,
                    "services": services,
                    "restoredServices": outcome.restored_services.len(),
                    "errors": outcome.errors.len(),
                    "reason": outcome.reason,
                }),
            );
        }
        Ok((_, Err(err))) => {
            runtime.logger.warn(
                "takeover_restore_failed",
                serde_json::json!({"error": err.to_string()}),
            );
            runtime.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Error,
                qioqio_contract::DiagnosticKind::Incident,
                "system proxy restore failed during shutdown; recovery journal left non-terminal",
                Some(err.to_string()),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
        }
        Err(err) => {
            runtime.logger.warn(
                "takeover_restore_task_failed",
                serde_json::json!({"error": err.to_string()}),
            );
        }
    }
}

/// 启动期 journal 恢复（t-takeover-restore ④；NET-3，recovery.py
/// `_recover_self_proxy_loop` 的 v2 对应物）。
///
/// - 只读预检先走：无 journal / 终态 → 零动作（绝不创建锁文件、绝不写盘）；
/// - journal 损坏 → 诊断（journal 原样保留，绝不静默删除——fail-safe）；
/// - backend 未接线（生产本阶段形状）→ 只记诊断，绝不假装恢复；
/// - 未终态且 backend 可用 → [`qioqio_platform::recover_journal`]
///   （`force=false`：owner 存活时绝不抢——单实例 flock 已排除本进程，
///   owner 存活即另一实例 / CLI 仍持有）；
/// - 慢路径在 `spawn_blocking`（journal I/O + 可能的 children SIGTERM）；
/// - 结果全部落 metadata-only 日志 + 诊断 + recovery 事件
///   （`GET /api/recovery` 的 events）。绝不记录代理配置内容。
async fn startup_recover(
    runtime: &Arc<DaemonRuntime>,
    backend: Option<Arc<dyn qioqio_platform::backend::SystemProxyBackend>>,
) {
    let journal = qioqio_platform::RecoveryJournal::new(runtime.proxy.journal_path().to_owned());
    let now = runtime.system_proxy_context.clock.now();
    let payload = match journal.load(now) {
        Ok(Some(payload)) => payload,
        Ok(None) => return,
        Err(err) => {
            runtime.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Error,
                qioqio_contract::DiagnosticKind::Incident,
                "recovery journal unreadable at startup; left untouched (fail-safe)",
                Some(err.to_string()),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            runtime.logger.error(
                "startup_recovery_journal_unreadable",
                serde_json::json!({"error": err.to_string()}),
            );
            return;
        }
    };
    if payload.is_terminal() {
        return;
    }
    let Some(backend) = backend else {
        runtime.diagnostics.push(
            qioqio_contract::DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "non-terminal recovery journal left; system proxy backend is not wired in this stage",
            Some(format!(
                "phase={} owner_pid={}",
                payload.phase, payload.owner.pid
            )),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
        runtime.record_recovery_event(
            &payload.phase,
            "backend not wired; recovery deferred".into(),
        );
        return;
    };
    let phase_before = payload.phase.clone();
    let ctx = runtime.system_proxy_context.clone();
    let joined = {
        let journal = journal.clone();
        tokio::task::spawn_blocking(move || {
            qioqio_platform::recover_journal(
                &journal,
                backend,
                &ctx,
                qioqio_platform::RecoveryOptions::default(),
            )
        })
        .await
    };
    let report = match joined {
        Ok(Ok(report)) => report,
        Ok(Err(err)) => {
            runtime.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Error,
                qioqio_contract::DiagnosticKind::Incident,
                "startup recovery failed; journal left as-is",
                Some(err.to_string()),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            runtime.record_recovery_event(&phase_before, format!("recover_journal error: {err}"));
            return;
        }
        Err(join_error) => {
            runtime.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Error,
                qioqio_contract::DiagnosticKind::Incident,
                "startup recovery task failed; journal state unknown",
                Some(join_error.to_string()),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            runtime.record_recovery_event(
                &phase_before,
                format!("recovery task failed: {join_error}"),
            );
            return;
        }
    };
    // journal 的当前 phase（恢复动作可能已把它推进到终态；load 失败如实回退）。
    let phase_after = journal
        .load(runtime.system_proxy_context.clock.now())
        .ok()
        .flatten()
        .map(|payload| payload.phase)
        .unwrap_or_else(|| phase_before.clone());
    runtime.record_recovery_event(
        &phase_after,
        format!(
            "startup recovery: reason={} restored={} external_change={} errors={}",
            report.reason,
            report.restored_services.len(),
            report.external_change,
            report.errors.len(),
        ),
    );
    runtime.logger.info(
        "startup_recovery",
        serde_json::json!({
            "recovered": report.recovered,
            "reason": report.reason,
            "externalChange": report.external_change,
            "restoredServices": report.restored_services.len(),
            "terminatedChildren": report.terminated_children.len(),
            "errors": report.errors.len(),
        }),
    );
    if report.recovered {
        runtime.diagnostics.push(
            qioqio_contract::DiagnosticLevel::Ok,
            qioqio_contract::DiagnosticKind::Repair,
            "stale system proxy recovered at startup",
            Some(format!(
                "services={} reason={}",
                report.restored_services.len(),
                report.reason
            )),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
    } else if report.external_change {
        runtime.diagnostics.push(
            qioqio_contract::DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "startup recovery yielded to an externally modified system proxy; \
             resolve via /api/proxy/conflict/resolve",
            Some(format!(
                "services changed; see /api/recovery (reason={})",
                report.reason
            )),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
    } else if report.reason == "restore_failed" {
        let detail = if report.errors.is_empty() {
            "verification failed; journal phase=failed".to_string()
        } else {
            format!("errors: {}", report.errors.join("; "))
        };
        runtime.diagnostics.push(
            qioqio_contract::DiagnosticLevel::Error,
            qioqio_contract::DiagnosticKind::Incident,
            "startup recovery could not restore the system proxy",
            Some(detail),
            Some(qioqio_contract::DiagnosticComponent::SystemProxy),
        );
    }
}

struct TakeoverChainFailure {
    error: qioqio_platform::PlatformError,
    began: bool,
}

/// 进程内接管/恢复在途 RAII 守卫：在 async 边界立即占槽并在异常/提前返回时自动归零。
pub(crate) struct TakeoverInflightGuard<'a>(&'a AtomicBool);

impl<'a> TakeoverInflightGuard<'a> {
    pub(crate) fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for TakeoverInflightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn run_takeover_chain(
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
    journal_path: std::path::PathBuf,
    ctx: qioqio_platform::SystemContext,
    frontend_port: u16,
    upstream: String,
    state_file: String,
) -> std::result::Result<(qioqio_platform::SystemProxyTransaction, Vec<String>), TakeoverChainFailure>
{
    let snapshot = backend
        .read_snapshot()
        .map_err(|error| TakeoverChainFailure {
            error,
            began: false,
        })?;
    let selected = qioqio_platform::select_takeover_services(&snapshot);
    qioqio_platform::validate_takeover_request(
        qioqio_contract::ports::BIND_HOST,
        false,
        None,
        &selected,
    )
    .map_err(|error| TakeoverChainFailure {
        error,
        began: false,
    })?;
    qioqio_platform::assert_no_pac_conflict(&snapshot, &selected).map_err(|error| {
        TakeoverChainFailure {
            error,
            began: false,
        }
    })?;
    let mut transaction =
        qioqio_platform::SystemProxyTransaction::open(journal_path, Arc::clone(&backend), ctx)
            .map_err(|error| TakeoverChainFailure {
                error,
                began: false,
            })?;
    transaction
        .begin(qioqio_platform::BeginPlan {
            expected: qioqio_platform::ExpectedProxy {
                host: qioqio_contract::ports::BIND_HOST.to_string(),
                http_port: frontend_port,
                socks_port: None,
            },
            selected_services: selected,
            upstream,
            socks_taken_over: false,
            state_file: Some(state_file),
            children: std::collections::BTreeMap::new(),
        })
        .map_err(|error| TakeoverChainFailure {
            error,
            began: false,
        })?;
    let applied = transaction
        .apply()
        .map_err(|error| TakeoverChainFailure { error, began: true })?;
    let startup_probe = move || -> std::result::Result<(), String> {
        std::net::TcpStream::connect(std::net::SocketAddr::from(([127, 0, 0, 1], frontend_port)))
            .map(|_| ())
            .map_err(|error| format!("tcp connect 127.0.0.1:{frontend_port} failed: {error}"))
    };
    transaction
        .activate(Some(&startup_probe))
        .map_err(|error| TakeoverChainFailure { error, began: true })?;
    Ok((transaction, applied.applied_services))
}

/// 链失败后的运行态收账（以盘上 journal 是否回滚完整决定 `services_only` vs `failed`）。
pub(crate) fn takeover_apply_runtime_failure(
    rt: &Arc<DaemonRuntime>,
    error: &qioqio_platform::PlatformError,
) {
    let journal_payload = rt.proxy.journal_payload().ok().flatten();
    let phase = match journal_payload {
        Some(payload)
            if payload.phase == "failed"
                && payload
                    .rollback
                    .as_ref()
                    .is_some_and(|report| report.complete) =>
        {
            RuntimePhase::ServicesOnly
        }
        _ => RuntimePhase::Failed,
    };
    {
        let mut health = rt
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        health.phase = phase;
        health.system_proxy_state = None;
        health.system_proxy_services = Vec::new();
    }
    rt.publish_health_event(match phase {
        RuntimePhase::Failed => "failed",
        _ => "services_only",
    });
    rt.diagnostics.push(
        qioqio_contract::DiagnosticLevel::Error,
        qioqio_contract::DiagnosticKind::Incident,
        "system proxy takeover failed",
        Some(error.to_string()),
        Some(qioqio_contract::DiagnosticComponent::SystemProxy),
    );
    rt.logger.error(
        "takeover_apply_failed",
        serde_json::json!({"error": error.to_string()}),
    );
}

/// CLI `--takeover` 与 Control API `POST /api/takeover` 共用的真实接管执行器（阻塞链放 `spawn_blocking`）。
pub(crate) async fn execute_takeover_apply(
    rt: &Arc<DaemonRuntime>,
    backend: Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
) -> std::result::Result<Vec<String>, (qioqio_platform::PlatformError, bool)> {
    let resolved = rt.resolved_ports_snapshot();
    if resolved.frontend == 0 {
        return Err((qioqio_platform::PlatformError::NoServiceSelected, false));
    }
    if let Some(summary) = rt.proxy_transaction.active_summary() {
        return Ok(summary.applied_services);
    }
    let Some(_inflight) = TakeoverInflightGuard::try_acquire(&rt.takeover_inflight) else {
        return Err((
            qioqio_platform::PlatformError::InProgress(
                "a system proxy takeover or restore operation is already in progress; wait for it to finish"
                    .to_string(),
            ),
            false,
        ));
    };
    let upstream = rt.config.read().await.ports.upstream.clone();
    let journal_path = rt.proxy.journal_path().to_owned();
    let state_file = rt.paths.daemon_state_file().display().to_string();
    let frontend_port = resolved.frontend;
    let ctx = rt.system_proxy_context.clone();
    let ensure_helper = rt.proxy_ensure_embedded_helper;
    let bin_dir = rt.paths.runtime_bin_dir();

    let chain = tokio::task::spawn_blocking(move || {
        let active_backend = if ensure_helper {
            let helper =
                qioqio_platform::ScProxySystemProxyBackend::ensure_embedded_helper(&bin_dir)
                    .map_err(|error| TakeoverChainFailure {
                        error,
                        began: false,
                    })?;
            Arc::new(qioqio_platform::ScProxySystemProxyBackend::new(helper))
                as Arc<dyn qioqio_platform::backend::SystemProxyBackend>
        } else {
            backend
        };
        run_takeover_chain(
            active_backend,
            journal_path,
            ctx,
            frontend_port,
            upstream,
            state_file,
        )
    })
    .await;

    match chain {
        Ok(Ok((transaction, services))) => {
            if let Some(dropped) = rt.proxy_transaction.store(transaction) {
                rt.logger.warn(
                    "takeover_slot_store_conflict",
                    serde_json::json!({"phase": dropped.phase().as_str()}),
                );
            }
            {
                let mut health = rt
                    .health
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                health.phase = RuntimePhase::Active;
                health.system_proxy_state = Some(HealthState::Ok);
                health.system_proxy_services = services.clone();
            }
            rt.publish_health_event("active");
            rt.logger.info(
                "takeover_applied",
                serde_json::json!({"services": services.len(), "frontend": frontend_port}),
            );
            rt.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Ok,
                qioqio_contract::DiagnosticKind::Repair,
                "system proxy taken over",
                Some(format!(
                    "services={} frontend={frontend_port}",
                    services.len()
                )),
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
            Ok(services)
        }
        Ok(Err(failure)) => {
            if failure.began {
                takeover_apply_runtime_failure(rt, &failure.error);
            } else {
                rt.logger.warn(
                    "takeover_rejected",
                    serde_json::json!({"error": failure.error.to_string()}),
                );
            }
            Err((failure.error, failure.began))
        }
        Err(join_error) => {
            let err = qioqio_platform::PlatformError::Journal(format!(
                "takeover task failed: {join_error}"
            ));
            takeover_apply_runtime_failure(rt, &err);
            Err((err, true))
        }
    }
}

impl DaemonRuntime {
    /// 请求优雅关机（幂等）。
    pub fn request_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.logger
            .info("shutdown_requested", serde_json::json!({}));
        let _ = self.tool_runtime.cancel_all_active("daemon shutting down");
        let _ = self.shutdown_tx.send(true);
    }

    /// 订阅关机状态变化（供 `qioqiod` 主线程响应 `POST /api/shutdown` 并干净退出）。
    #[must_use]
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// 显式释放单实例文件锁（幂等；写入 `phase=stopped` 后立刻调用）。
    pub fn release_instance_lock(&self) {
        let mut guard = self
            .instance_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.take();
    }

    /// 停止 Gateway/Frontend/QUIC 监听（幂等）。
    pub fn stop_listeners(&self) {
        let mut listeners = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(frontend) = listeners.frontend.take() {
            frontend.shutdown();
        }
        if let Some(mitm) = listeners.mitm.take() {
            mitm.shutdown();
        }
        if let Some(quic_relay) = listeners.quic_relay.take() {
            quic_relay.shutdown();
        }
        drop(listeners);
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        health.frontend = Some(HealthState::Disabled);
        health.mitm = Some(HealthState::Disabled);
        health.gateway = Some(HealthState::Disabled);
    }

    /// 原子刷新 `runtime-ports.json`（含活跃的 `quicRelay` 端口）。
    pub fn write_runtime_ports_file(&self) -> Result<()> {
        let resolved = self.resolved_ports_snapshot();
        let quic_relay_port = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quic_relay
            .as_ref()
            .map(|h| h.local_addr().port());
        let mut doc = serde_json::Map::new();
        doc.insert("control".to_string(), serde_json::json!(resolved.control));
        doc.insert("frontend".to_string(), serde_json::json!(resolved.frontend));
        doc.insert("mitm".to_string(), serde_json::json!(resolved.mitm));
        if let Some(qp) = quic_relay_port {
            doc.insert("quicRelay".to_string(), serde_json::json!(qp));
        }
        write_private_atomic(
            &self.paths.runtime_ports_file(),
            serde_json::to_vec_pretty(&serde_json::Value::Object(doc))
                .unwrap_or_default()
                .as_slice(),
        )?;
        Ok(())
    }

    /// 发布 phase 变化事件（`health.changed`，payload 仅 phase）。
    pub fn publish_health_event(&self, phase: &str) {
        self.bus.publish(
            "health.changed",
            qioqio_contract::RuntimeEventSource::Control,
            qioqio_contract::RuntimeEventScope::System,
            serde_json::json!({"phase": phase}),
        );
    }

    /// 追加一条 recovery 事件（`GET /api/recovery` 的 events；上限 64，丢最旧）。
    /// `phase` 为 journal phase 词表（未知词跳过——绝不编造 phase）。
    pub fn record_recovery_event(&self, phase: &str, detail: String) {
        let Ok(parsed) = serde_json::from_value::<qioqio_contract::RecoveryPhase>(
            serde_json::Value::String(phase.to_string()),
        ) else {
            return;
        };
        let mut events = self
            .recovery_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = format!("rec-{}", events.len() + 1);
        events.push(qioqio_contract::RecoveryEvent {
            id,
            at: crate::events::now_unix_ms(),
            phase: parsed,
            journal_path: self.proxy.journal_path().display().to_string(),
            detail: Some(detail),
        });
        if events.len() > 64 {
            let excess = events.len() - 64;
            events.drain(..excess);
        }
    }

    /// FlowSink 桥（测试/CLI 注入 FlowRecord 用；与 MITM 同一管线）。
    #[must_use]
    pub fn flow_bridge(&self) -> crate::requests::FlowBridge {
        crate::requests::FlowBridge::with_attribution_and_agents(
            Arc::clone(&self.requests),
            self.sink.bus(),
            Arc::clone(&self.attribution),
            Arc::clone(&self.agents),
            Arc::clone(&self.system_proxy_context.process),
        )
    }

    /// 组装 Launch 会话启动依赖（读取当前 gateway 模板、端口池、CA 路径与 Agent 注册表）。
    pub async fn launch_deps(&self) -> Option<crate::launch::LaunchDeps> {
        let template = {
            let listeners = self
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            listeners.config_template.clone()?
        };
        let launch_pool = self.config.read().await.ports.launch_pool;
        Some(crate::launch::LaunchDeps {
            gateway_template: template,
            launch_pool: (launch_pool[0], launch_pool[1]),
            policy: Arc::clone(&self.plane),
            sink: Arc::clone(&self.sink) as Arc<dyn EventSink>,
            flow: Arc::new(self.flow_bridge()) as Arc<dyn FlowSink>,
            fingerprints: Arc::clone(&self.fingerprints),
            ca_cert_path: self.paths.ca_store().cert_path(),
            process_info: Arc::clone(&self.system_proxy_context.process),
            agents: Arc::clone(&self.agents),
            bus: Arc::clone(&self.bus),
        })
    }

    /// 扫描本机已安装的常见 CLI / Desktop 应用（ephemeral 测试模式默认跳过，除非显式注入 scan_home_override）。
    pub fn scan_local_agents(&self) {
        if self.ephemeral && self.scan_home_override.is_none() {
            return;
        }
        let path_env = if self.scan_home_override.is_some() {
            None
        } else {
            std::env::var("PATH").ok()
        };
        let home_dir = self.scan_home_override.clone().or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
        });
        let shim_dir = std::env::var("QIOQIO_SHIM_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| home_dir.as_ref().map(|h| h.join(".local/share/qioqio/bin")));
        let fallback_app_dir = std::path::Path::new("/Applications");
        let app_dir = if let Some(ref custom) = self.scan_applications_override {
            custom.exists().then_some(custom.as_path())
        } else if self.scan_home_override.is_none() && fallback_app_dir.exists() {
            Some(fallback_app_dir)
        } else {
            None
        };
        let now_ms = crate::events::now_unix_ms() as f64;
        let rules_path = self.paths.rules_file();
        self.agents.scan_local_installations_reconcile(
            path_env.as_deref(),
            shim_dir.as_deref(),
            app_dir,
            home_dir.as_deref(),
            self.scan_home_override.is_none(),
            Some((&self.plane, &rules_path)),
            Some(self.system_proxy_context.process.as_ref()),
            now_ms,
        );
        self.agents
            .sync_running_processes(self.system_proxy_context.process.as_ref(), now_ms);
    }

    /// 只读扫描本机 Claude Code / Pi / Codex 能力并与 QioQio 插件/MCP 归并。
    pub fn scan_capabilities_checked(&self) -> crate::capabilities::CapabilityScanOutcome {
        let path_env = if self.scan_home_override.is_some() {
            None
        } else {
            std::env::var("PATH").ok()
        };
        let override_home = std::env::var("QIOQIO_CAPABILITIES_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        let home_dir = override_home.or_else(|| {
            if self.ephemeral {
                None
            } else {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            }
        });
        let shim_dir = std::env::var("QIOQIO_SHIM_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| home_dir.as_ref().map(|h| h.join(".local/share/qioqio/bin")));
        let search_dirs = crate::agents::build_augmented_search_paths(
            path_env.as_deref(),
            home_dir.as_deref(),
            !self.ephemeral,
        );
        let plugins = self.plugins.list_plugins();
        let own_mcp = self.plugins.list_external_mcp();
        let qioqio_skills_dir = self.paths.skills_dir();
        self.capabilities.scan_with_dirs_checked(
            home_dir.as_deref(),
            &search_dirs,
            shim_dir.as_deref(),
            &plugins,
            &own_mcp,
            Some(qioqio_skills_dir.as_path()),
            crate::events::now_unix_ms(),
        )
    }

    /// 只读扫描本机 Claude Code / Pi / Codex 能力并与 QioQio 插件/MCP 归并。
    pub fn scan_capabilities(&self) -> crate::capabilities::CapabilitySnapshot {
        self.scan_capabilities_checked().snapshot
    }

    /// 扫描本机能力并级联触发动态同步（失效缓存、取消/断开被禁用能力、推送 `capabilities.delta`）。
    pub async fn scan_and_sync_capabilities(&self) -> crate::capabilities::CapabilityScanOutcome {
        let outcome = self.scan_capabilities_checked();
        self.capability_sync.on_capability_outcome(&outcome).await;
        outcome
    }

    #[must_use]
    pub fn compute_capability_sources_fingerprint(&self) -> u64 {
        let override_home = std::env::var("QIOQIO_CAPABILITIES_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        let home_dir = override_home.or_else(|| {
            if self.ephemeral {
                None
            } else {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            }
        });
        compute_dirs_fingerprint(&self.paths.skills_dir(), home_dir.as_deref())
    }

    pub async fn poll_capability_watch_once(&self, last_fp: &mut Option<u64>) -> bool {
        let skills_dir = self.paths.skills_dir();
        let override_home = std::env::var("QIOQIO_CAPABILITIES_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from);
        let home_dir = override_home.or_else(|| {
            if self.ephemeral {
                None
            } else {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            }
        });
        let Ok(fp) = tokio::task::spawn_blocking(move || {
            compute_dirs_fingerprint(&skills_dir, home_dir.as_deref())
        })
        .await
        else {
            return false;
        };
        match *last_fp {
            None => {
                *last_fp = Some(fp);
                false
            }
            Some(prev) if prev == fp => false,
            Some(_) => {
                *last_fp = Some(fp);
                let outcome = self.scan_and_sync_capabilities().await;
                self.bus.publish(
                    "capabilities.updated",
                    qioqio_contract::RuntimeEventSource::Control,
                    qioqio_contract::RuntimeEventScope::System,
                    serde_json::json!({
                        "action": "background_watch",
                        "lastScannedAt": outcome.snapshot.last_scanned_at,
                        "capabilityRevision": outcome.snapshot.capability_revision,
                        "catalogChanged": outcome.catalog_changed,
                    }),
                );
                true
            }
        }
    }

    /// 返回可用的 System Proxy 后端（若为生产 macOS 路径且内嵌 `scproxy` 尚未编译，则按需编译缓存）。
    pub async fn active_proxy_backend(
        &self,
    ) -> std::result::Result<
        Option<Arc<dyn qioqio_platform::backend::SystemProxyBackend>>,
        qioqio_platform::PlatformError,
    > {
        let Some(backend) = self.proxy.backend() else {
            return Ok(None);
        };
        if !self.proxy_ensure_embedded_helper {
            return Ok(Some(Arc::clone(backend)));
        }
        let bin_dir = self.paths.runtime_bin_dir();
        let compiled = tokio::task::spawn_blocking(move || {
            qioqio_platform::ScProxySystemProxyBackend::ensure_embedded_helper(&bin_dir).map(
                |helper| {
                    Arc::new(qioqio_platform::ScProxySystemProxyBackend::new(helper))
                        as Arc<dyn qioqio_platform::backend::SystemProxyBackend>
                },
            )
        })
        .await
        .map_err(|err| {
            qioqio_platform::PlatformError::ScProxy(format!("join helper task: {err}"))
        })?;
        compiled.map(Some)
    }

    /// 构造当前 Daemon 构建与运行态版本信息（`include_local_paths=false` 时不暴露本机文件系统路径）。
    #[must_use]
    pub fn build_info(&self, include_local_paths: bool) -> qioqio_contract::DaemonBuildInfo {
        let control_port = self.control_port.load(Ordering::SeqCst);
        let binary_path = if include_local_paths {
            std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string())
        } else {
            None
        };
        let home_dir = if include_local_paths {
            Some(self.paths.home().display().to_string())
        } else {
            None
        };
        let build_profile = self
            .build_profile_override
            .clone()
            .unwrap_or_else(|| qioqio_core::BUILD_PROFILE.to_string());
        let build_timestamp = self
            .build_timestamp_override
            .unwrap_or_else(qioqio_core::build_timestamp_secs);
        qioqio_contract::DaemonBuildInfo {
            version: qioqio_core::VERSION.to_string(),
            git_sha: qioqio_core::GIT_SHA.to_string(),
            build_id: qioqio_core::build_id(),
            build_profile,
            build_timestamp,
            api_revision: qioqio_core::DAEMON_API_REVISION,
            source_fingerprint: self.source_fingerprint.clone(),
            binary_sha256: self.binary_sha256.clone(),
            started_at: Some(self.started_unix_ms),
            binary_path,
            home_dir,
            control_addr: Some(format!("127.0.0.1:{control_port}")),
        }
    }

    /// 当前解析端口快照。
    #[must_use]
    pub fn resolved_ports_snapshot(&self) -> ResolvedPorts {
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ResolvedPorts {
            control: self.control_port.load(Ordering::SeqCst),
            frontend: listeners.frontend.as_ref().map_or(0, FrontendHandle::port),
            mitm: listeners.mitm.as_ref().map_or(0, MitmHandle::port),
        }
    }
}

/// Computes the lowercase hex SHA-256 digest of a file on disk (streaming in 64 KiB chunks).
/// Used once at daemon startup so running processes retain their true executable digest even if
/// the binary on disk is later overwritten during local development.
#[must_use]
pub fn sha256_file_hex(path: &std::path::Path) -> Option<String> {
    use sha2::Digest as _;
    use std::io::Read as _;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Some(out)
}

/// 策略存储装载结果。
struct PolicyStores {
    plane: Arc<PolicyPlane>,
    selection: qioqio_policy::ModelSelectionStrategy,
}

/// 读单个策略存储文件：None = 缺失；Some = 文件文本（可能解析失败）。
fn read_policy_file(
    path: &std::path::Path,
    degraded: &mut Vec<String>,
    name: &str,
) -> Option<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            degraded.push(format!("{name}: read error: {err}"));
            None
        }
    }
}

/// 记录降级（store 不可读 → 内置默认）。
fn note_degraded(logger: &Logger, diagnostics: &DiagnosticStore, degraded: &[String]) {
    for item in degraded {
        logger.warn("policy_store_degraded", serde_json::json!({"store": item}));
        diagnostics.push(
            qioqio_contract::DiagnosticLevel::Warn,
            qioqio_contract::DiagnosticKind::Incident,
            "policy store unreadable; built-in defaults applied",
            Some(item.clone()),
            None,
        );
    }
}

/// 装载策略存储（缺失 → 内置默认；损坏 → 记诊断 + 内置默认）。
fn load_policy_stores(
    paths: &Paths,
    logger: &Logger,
    diagnostics: &DiagnosticStore,
) -> PolicyStores {
    let policy_dir = paths.policy_dir();
    let mut degraded = Vec::new();

    let rules_text = read_policy_file(&policy_dir.join("rules.json"), &mut degraded, "rules");
    let endpoints_text = read_policy_file(
        &policy_dir.join("endpoints.json"),
        &mut degraded,
        "endpoints",
    );
    let bypass_text = read_policy_file(&policy_dir.join("policy.json"), &mut degraded, "policy");
    let overrides_text = read_policy_file(
        &policy_dir.join("overrides.json"),
        &mut degraded,
        "overrides",
    );
    let providers_text = read_policy_file(
        &policy_dir.join("providers.json"),
        &mut degraded,
        "providers",
    );
    let models_text = read_policy_file(&policy_dir.join("models.json"), &mut degraded, "models");
    let custom_protocols_text = read_policy_file(
        &paths.custom_protocols_file(),
        &mut degraded,
        "custom-protocols",
    );

    let rules = match rules_text {
        None => OrderedRuleStore::new(),
        Some(text) => OrderedRuleStore::from_document_str(&text).unwrap_or_else(|err| {
            degraded.push(format!("rules: parse error: {err}"));
            OrderedRuleStore::new()
        }),
    };
    let endpoints = match endpoints_text {
        None => EndpointRegistry::builtin(),
        Some(text) => EndpointRegistry::from_document_str(&text).unwrap_or_else(|err| {
            degraded.push(format!("endpoints: parse error: {err}"));
            EndpointRegistry::builtin()
        }),
    };
    let overrides_value = overrides_text.and_then(|text| {
        let parsed: serde_json::Value =
            serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        if parsed.is_null() && !text.trim().is_empty() {
            degraded.push("overrides: parse error".to_string());
        }
        (!parsed.is_null()).then_some(parsed)
    });
    let bypass = match bypass_text {
        None => {
            if overrides_value.is_some() {
                let policy_val =
                    serde_json::from_str(qioqio_policy::defaults::POLICY_JSON).unwrap_or_default();
                BypassConfig::from_json(&policy_val, overrides_value.as_ref())
                    .unwrap_or_else(|_| BypassConfig::builtin())
            } else {
                BypassConfig::builtin()
            }
        }
        Some(text) => {
            let value: serde_json::Value =
                serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
            if value.is_null() && !text.trim().is_empty() {
                degraded.push("policy: parse error".to_string());
            }
            BypassConfig::from_json(&value, overrides_value.as_ref()).unwrap_or_else(|err| {
                degraded.push(format!("policy: invalid document: {err}"));
                BypassConfig::builtin()
            })
        }
    };
    let providers_registry = match providers_text {
        None => ProviderRegistry::empty(),
        Some(text) => match serde_json::from_str::<qioqio_policy::ProvidersDocument>(&text) {
            Ok(doc) => ProviderRegistry::from_document(&doc).unwrap_or_else(|err| {
                degraded.push(format!("providers: invalid document: {err}"));
                ProviderRegistry::empty()
            }),
            Err(err) => {
                degraded.push(format!("providers: parse error: {err}"));
                ProviderRegistry::empty()
            }
        },
    };
    let selection = match models_text {
        None => qioqio_policy::ModelSelectionStrategy::builtin(),
        Some(text) => qioqio_policy::ModelSelectionStrategy::from_document_str(&text)
            .unwrap_or_else(|err| {
                degraded.push(format!("models: parse error: {err}"));
                qioqio_policy::ModelSelectionStrategy::builtin()
            }),
    };

    let custom_protocols = match custom_protocols_text {
        None => qioqio_policy::CustomProtocolRegistry::default(),
        Some(text) => qioqio_policy::CustomProtocolRegistry::from_document_str(&text)
            .unwrap_or_else(|err| {
                degraded.push(format!("custom-protocols: parse error: {err}"));
                qioqio_policy::CustomProtocolRegistry::default()
            }),
    };

    let plane =
        Arc::new(PolicyPlane::new(bypass, rules, endpoints).with_providers(providers_registry));
    plane.update_custom_protocols(custom_protocols);
    note_degraded(logger, diagnostics, &degraded);
    PolicyStores { plane, selection }
}

/// settings.timeout（秒，默认 30）→ gateway `Timeouts` 派生（t-settings-wire）。
///
/// 映射语义（如实约束，另见 KNOWN-LIMITATIONS §10）：
/// - `settings.timeout` 是用户意图的「上游等待上限（秒）」，映射到
///   `upstream_connect`（frontend → 上游 TCP/代理 connect 窗口，
///   消费点 frontend.rs `UpstreamConnector::new`）。
/// - 派生取 `clamp(1..=10)`：**只允许收紧** gateway 历史默认 10s，不放宽。
///   放宽涉及整体超时预算拆分（head/mitm_handshake 是否随之放大），保留给
///   后续 t-settings-limits 决策；本阶段放宽输入不放大任何窗口。
/// - 下限 1s 防呆：timeout=0 派生 1s（0 等于 connect 立即失败，不引入禁用语义）。
/// - `head` / `mitm_handshake` 保持 gateway 历史默认 15s：客户端头部读取与
///   内部 MITM 握手窗口不属于「上游超时」语义，本任务不改。
/// - 默认 settings（timeout=30）→ clamp(30)=10s，与既有 `Timeouts::default()`
///   完全一致，默认行为零回归。
/// - 派生只发生在 `start_runtime`（启动快照）：`PATCH /api/settings` 改
///   timeout 持久化并回显，但**下次 daemon 启动才生效**（不做热重载）。
#[must_use]
pub fn derive_timeouts(timeout_secs: u32) -> Timeouts {
    Timeouts {
        upstream_connect: Duration::from_secs(u64::from(timeout_secs.clamp(1, 10))),
        ..Timeouts::default()
    }
}

/// 从 `settings.json` 派生网关并发信号量上限与预发送 TCP 重试次数。
#[must_use]
pub fn derive_limits(retries: u32, concurrency: u32) -> Limits {
    Limits {
        max_concurrent_requests: concurrency.clamp(1, 512) as usize,
        upstream_connect_retries: retries.min(5),
        ..Limits::default()
    }
}

/// auto 回退告警事件名（t-upstream-scutil 前既有语义保留：改动即诊断面
/// 契约变更，需同步 UI/文档）。
const UPSTREAM_AUTO_DIRECT_EVENT: &str = "upstream_auto_resolved_direct";

/// upstream 解析决策（纯决策；日志/诊断副作用只由
/// [`warn_upstream_auto_direct`] 承担，单测可直接断言）。
#[derive(Debug)]
enum UpstreamResolution {
    /// 配置或 auto 解析成功得到的显式路由。
    Resolved(UpstreamRoute),
    /// `auto` 解析失败/被拒 → 安全回退 Direct（携带 metadata-only 原因）。
    FallbackDirect(AutoUpstreamReject),
}

/// 已解析的配置 upstream spec → 路由；`auto` 经注入的只读 scutil reader
/// 解析为显式值（t-upstream-scutil）。
///
/// 失败面（读取失败 / PAC / 未启用 / 形状非法 / 端口越界 / 撞服务端口）
/// 一律 [`UpstreamResolution::FallbackDirect`]（调用方记
/// `upstream_auto_resolved_direct` 警告 + 诊断后回退 Direct，绝不猜）；
/// 只有非 auto 配置的形状错误才 `Err`（启动失败，与既有语义一致）。
fn decide_upstream(
    spec: &UpstreamSpec,
    reader: &dyn ScutilProxyReader,
    service_ports: &[u16],
) -> std::result::Result<UpstreamResolution, PortViolation> {
    match spec {
        UpstreamSpec::Auto => match crate::upstream_auto::resolve_auto_upstream(reader) {
            // 防代理环：解析出的 upstream 不得撞任何 QioQio 服务端口——
            // 接管/恢复窗口内系统代理指向自己 frontend（127.0.0.1:18080）
            // 是真实场景，把「自己」当 upstream 会成环（另见 gateway
            // `upstream_conflict` 对显式配置的同类防线）。
            Ok(UpstreamSpec::Explicit { port, .. }) if service_ports.contains(&port) => Ok(
                UpstreamResolution::FallbackDirect(AutoUpstreamReject::SelfLoop(port)),
            ),
            Ok(resolved) => {
                UpstreamRoute::from_resolved(&resolved).map(UpstreamResolution::Resolved)
            }
            Err(reject) => Ok(UpstreamResolution::FallbackDirect(reject)),
        },
        resolved => UpstreamRoute::from_resolved(resolved).map(UpstreamResolution::Resolved),
    }
}

/// auto 回退告警：`upstream_auto_resolved_direct` 警告日志 + Warn 诊断
/// （metadata-only：原因串只含键名/端口/截断 host，无 scutil 原文）。
fn warn_upstream_auto_direct(
    logger: &Logger,
    diagnostics: &DiagnosticStore,
    reject: &AutoUpstreamReject,
) {
    let reason = reject.reason();
    logger.warn(
        UPSTREAM_AUTO_DIRECT_EVENT,
        serde_json::json!({ "reason": reason }),
    );
    diagnostics.push(
        qioqio_contract::DiagnosticLevel::Warn,
        qioqio_contract::DiagnosticKind::Incident,
        "upstream=auto resolved to direct",
        Some(reason),
        Some(qioqio_contract::DiagnosticComponent::Upstream),
    );
}

/// 启动运行时（组装 + 绑定全部监听；不进入主循环）。
///
/// # Errors
/// 单实例锁被持有 / config 损坏 / 端口校验失败 / Control bind 失败。
pub async fn start_runtime(options: ServeOptions) -> Result<StartedRuntime> {
    let paths = options
        .home_override
        .as_deref()
        .map_or_else(Paths::resolve, Paths::under);
    paths.ensure_layout()?;
    qioqio_gateway::upload::cleanup_stale_spools(&paths.spool_dir());

    // config（迁移式装载：损坏隔离 + 缺省补齐 + 回写）。
    let (config, migrated) = load_migrating(&paths.config_file())?;
    if migrated {
        eprintln!("qioqio-daemon: config migrated to schema v{SCHEMA_VERSION}");
    }

    // 端口校验（生产路径强制；ephemeral 测试路径绑 0）。
    if !options.ephemeral_ports
        && let Err(violations) = config.ports.validate()
    {
        return Err(DaemonError::Ports(violations));
    }

    // 单实例锁。
    let instance_lock = InstanceLock::acquire(&paths.instance_lock_file())?;

    // token（0600，复用既有）。
    let token = token::load_or_create(&paths.control_token_file())?;

    // 日志。
    let level = options.log_level.unwrap_or(config.log_level);
    let logger = Arc::new(Logger::new(level, &token));

    // settings（早于 RequestStore，用于读取磁盘配额与保留天数）。
    let settings = SettingsDocument::load(&paths.settings_file())?;

    // 事件/记录/诊断/限流。
    let bus = Arc::new(EventBus::default());
    let tls_compat = Arc::new(crate::events::TlsCompatibilityTracker::new());
    let sink = Arc::new(
        BridgeSink::new(
            Arc::clone(&bus),
            Arc::clone(&logger),
            paths.events_log_file(),
        )
        .with_tls_compat(Arc::clone(&tls_compat)),
    );
    let requests = Arc::new(RequestStore::with_disk(
        &paths,
        settings.log_storage_limit_mb,
        settings.log_retention,
    ));
    let diagnostics = Arc::new(DiagnosticStore::new());

    // 策略平面。
    let stores = load_policy_stores(&paths, &logger, &diagnostics);
    stores.plane.set_https_inspection(settings.https_inspection);
    stores.plane.set_traffic_mode(settings.traffic_mode);

    // CA。
    let ca: Option<Arc<LeafCertAuthority>> = match crate::ca::ensure_ca(&paths.ca_store()) {
        Ok(ca) => Some(Arc::new(ca)),
        Err(err) => {
            logger.warn(
                "ca_ensure_failed",
                serde_json::json!({"error": err.to_string()}),
            );
            diagnostics.push(
                qioqio_contract::DiagnosticLevel::Warn,
                qioqio_contract::DiagnosticKind::Incident,
                "CA material unavailable; MITM disabled",
                Some(err.to_string()),
                None,
            );
            None
        }
    };

    // upstream 解析（supervisor 侧；auto → 只读 scutil 解析，失败安全回退
    // Direct，t-upstream-scutil）。scutil 执行点可注入：显式注入桩 > ephemeral
    // 测试路径短路（绝不 spawn 真实 scutil）> 生产只读 `scutil --proxy`。
    let scutil_reader: Arc<dyn ScutilProxyReader> = match options.scutil_proxy.clone() {
        Some(reader) => reader,
        None if options.ephemeral_ports => Arc::new(NoScutilReader),
        None => platform_auto_upstream_reader(),
    };
    let upstream_route = match config.ports.parse_upstream() {
        Ok(spec) => {
            match decide_upstream(&spec, scutil_reader.as_ref(), &config.ports.service_ports()) {
                Ok(UpstreamResolution::Resolved(route)) => {
                    if matches!(spec, UpstreamSpec::Auto) {
                        // host:port 经 UpstreamRoute::display（无凭据语义）。
                        logger.info(
                            "upstream_auto_resolved",
                            serde_json::json!({ "upstream": route.display() }),
                        );
                    }
                    route
                }
                Ok(UpstreamResolution::FallbackDirect(reject)) => {
                    warn_upstream_auto_direct(&logger, &diagnostics, &reject);
                    UpstreamRoute::Direct
                }
                Err(violation) => return Err(DaemonError::PortViolation(violation)),
            }
        }
        Err(violation) => return Err(DaemonError::Ports(vec![violation])),
    };

    // Control API 监听（先于 gateway：gateway bind 失败也能暴露诊断）。
    let control_target = if options.ephemeral_ports {
        0
    } else {
        config.ports.control
    };
    let control_listener =
        tokio::net::TcpListener::bind((qioqio_contract::ports::BIND_HOST, control_target)).await?;
    let control_port = control_listener.local_addr()?.port();

    // gateway 配置（service config 副本：真实端口防环）。
    let gateway_config = GatewayConfig {
        frontend_port: if options.ephemeral_ports {
            0
        } else {
            config.ports.frontend
        },
        mitm_port: if options.ephemeral_ports {
            0
        } else {
            config.ports.mitm
        },
        reserved_ports: vec![config.ports.gateway, config.ports.socks, control_port],
        upstream: upstream_route,
        internal_token: token::generate_token(),
        session_secret: None,
        ingress_mode: IngressMode::SystemProxy,
        limits: derive_limits(settings.retries, settings.concurrency),
        upload: UploadConfig {
            spool_dir: Some(paths.spool_dir()),
            ..UploadConfig::default()
        },
        // t-settings-wire：settings.timeout 派生 upstream_connect；
        // Stage 11.6：settings.retries / concurrency 派生网关预发送重连与在途并发上限（启动快照）。
        timeouts: derive_timeouts(settings.timeout),
        // storeBodies（2026-11-23 默认 true）正文捕获 64KiB/侧截断；devMode
        // （同日用户决策）恒蕴含捕获且不截断，并采集 query/三组头部——
        // 两者都是启动快照，PATCH 后下次 daemon 启动生效。
        body_capture: BodyCapture::from_settings(settings.store_bodies, settings.dev_mode),
        dev_mode: DevMode {
            enabled: settings.dev_mode,
            redact_credentials: settings.redact,
        },
    };

    // LLM Gateway（provider key 解析经 Keychain 抽象；测试注入 fake，生产按平台选择 macOS Keychain 或 Linux 0600 Vault）。
    let keychain_backend: Arc<dyn qioqio_platform::keychain::KeychainBackend> =
        if options.test_keychain {
            Arc::new(qioqio_platform::keychain::FakeKeychain::new())
        } else {
            qioqio_platform::keychain::default_platform_keychain(
                paths.key_meta_file().with_file_name("keychain.vault.json"),
            )
        };
    let key_store = Arc::new(crate::providers::KeychainKeyStore::load_or_init(
        Arc::clone(&keychain_backend),
        Some(paths.key_meta_file()),
    ));
    let updated_reg = stores
        .plane
        .providers()
        .map(|reg| (*reg).clone())
        .unwrap_or_else(ProviderRegistry::empty)
        .with_keystore(qioqio_policy::providers::KeyStoreHandle::new(
            Arc::clone(&key_store) as Arc<dyn qioqio_policy::providers::KeyStore>,
        ));
    stores.plane.update_providers(updated_reg);
    let models = Arc::new(crate::models::ModelCatalogStore::load_or_init(
        paths.models_catalog_file(),
        paths.models_file(),
        stores.selection.clone(),
    ));
    let subscriptions = Arc::new(crate::subscriptions::SubscriptionStore::load_or_init(
        paths.subscriptions_file(),
        Arc::clone(&keychain_backend),
    ));
    let routing = Arc::new(crate::routing::RoutingStore::load_or_init(
        paths.routing_groups_file(),
        paths.intent_routing_file(),
    ));
    let key_resolver = KeyResolver::new(Arc::clone(&keychain_backend));
    let live_route_resolver: Arc<dyn qioqio_gateway::llm::LiveRouteResolver> =
        Arc::new(crate::routing::DaemonLiveRouteResolver::new(
            Arc::clone(&routing),
            Arc::clone(&models),
            Arc::clone(&subscriptions),
            Arc::clone(&key_store),
            Arc::clone(&keychain_backend),
            key_resolver.clone(),
            Arc::clone(&stores.plane),
        ));
    let llm = Arc::new(
        LlmGateway::new(key_resolver)
            .with_selection(stores.selection.clone())
            .with_live_resolver(live_route_resolver),
    );
    let extensions = Arc::new(crate::extensions::ExtensionStore::load_or_init(
        paths.middleware_file(),
        paths.hooks_file(),
        Some(Arc::clone(&sink) as Arc<dyn EventSink>),
    ));
    let plugins = Arc::new(crate::plugins::PluginHost::load_or_init(
        paths.plugins_file(),
        paths.external_mcp_file(),
    ));
    plugins.sync_enabled_to_extensions(&extensions, crate::events::now_unix_ms() as f64 / 1000.0);
    let capabilities = Arc::new(crate::capabilities::CapabilityStore::load_or_init(
        paths.capabilities_file(),
    ));
    let babeltele = Arc::new(
        BabelTeleContextOptimizer::from_agents(settings.babel_tele_agents.clone())
            .with_options(settings.babel_tele_options.clone()),
    );
    let egress = Arc::new(
        EgressTransportManager::new(&[], settings.egress_tls_profiles.clone())
            .map_err(DaemonError::Other)?,
    );
    let fingerprints = Arc::new(ConnectionFingerprintStore::default());
    let attribution = Arc::new(
        crate::attribution::FingerprintAttributionStore::load_or_init(
            paths.fingerprint_profiles_file(),
        ),
    );
    let socket_process: Arc<dyn qioqio_platform::SocketProcessResolver> = options
        .socket_process
        .clone()
        .unwrap_or_else(|| Arc::new(qioqio_platform::MacosSocketProcessResolver::new()));
    let frontend_listener_port = Arc::new(AtomicU16::new(0));
    let upstream_epoch = Arc::new(AtomicU64::new(1));
    let quic_observer = Arc::new(QuicObserverRegistry::new());
    let resolved_upstream = AsyncRwLock::new(gateway_config.upstream.clone());

    // System Proxy 后端解析：显式测试注入 > 测试显式禁用 > test_keychain 内存 Fake >
    // macOS 生产路径 `ScProxySystemProxyBackend::resolve_for_production`（只读初始化，不触碰系统代理）。
    let using_production_scproxy = options.system_proxy_backend.is_none()
        && !options.disable_system_proxy_backend
        && !options.test_keychain
        && cfg!(target_os = "macos");
    let system_proxy_backend: Option<Arc<dyn qioqio_platform::backend::SystemProxyBackend>> =
        if let Some(backend) = options.system_proxy_backend.clone() {
            Some(backend)
        } else if options.disable_system_proxy_backend {
            None
        } else if options.test_keychain {
            Some(Arc::new(qioqio_platform::FakeSystemProxyBackend::new()))
        } else {
            #[cfg(target_os = "macos")]
            {
                Some(Arc::new(
                    qioqio_platform::ScProxySystemProxyBackend::resolve_for_production(
                        &paths.runtime_bin_dir(),
                    ),
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        };
    let proxy = crate::proxy::SystemProxyView::new(
        system_proxy_backend.clone(),
        paths.recovery_journal_file(),
    );

    // 事务系统上下文（t-takeover-apply；测试注入 fake 字面量，缺省真实实现
    // ——只读 ps / 系统时钟，绝不写系统）。
    let system_proxy_context = options
        .system_proxy_context
        .unwrap_or_else(qioqio_platform::SystemContext::real);

    let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
        paths.agents_file(),
        paths.agent_profiles_file(),
    ));
    stores
        .plane
        .update_web_targets(agents.registered_web_targets());
    let skill_runtime = Arc::new(crate::skill_runtime::SkillRuntime::new(
        Arc::clone(&capabilities),
        paths.skills_dir(),
    ));
    let tool_runtime =
        crate::tool_runtime::ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&capabilities),
            skills: Arc::clone(&skill_runtime),
            plane: Arc::clone(&stores.plane),
            agents: Arc::clone(&agents),
            requests: Arc::clone(&requests),
            process: Arc::clone(&system_proxy_context.process),
            bus: Arc::clone(&bus),
        });
    tool_runtime.set_blocked_control_port(control_port);
    let mcp_client = crate::mcp_client::McpClientManager::new(
        paths.mcp_secrets_file(),
        Arc::clone(&capabilities),
        Arc::clone(&tool_runtime),
    );
    let capability_sync = crate::capability_sync::CapabilitySyncService::new(
        Arc::clone(&capabilities),
        Arc::clone(&skill_runtime),
        Arc::clone(&tool_runtime),
        Arc::clone(&bus),
    );
    capability_sync.attach_mcp_client(Arc::downgrade(&mcp_client));
    let mcp_server = crate::mcp_server::McpServerState::new(
        Arc::clone(&capabilities),
        Arc::clone(&skill_runtime),
        Arc::clone(&tool_runtime),
        Arc::clone(&capability_sync),
    );
    let capability_updates = crate::capability_updates::CapabilityUpdateService::load_or_init(
        Some(paths.capability_sources_file()),
        Some(paths.capability_updates_state_file()),
        paths.skills_dir(),
        options.scan_home_override.clone(),
    );
    let extension_pairing = Arc::new(crate::extension_pairing::ExtensionPairingStore::new());
    let research_broker = Arc::new(crate::research_broker::ExtensionResearchBroker::new());
    let schedules = Arc::new(crate::schedules::ScheduleStore::load_or_init(Some(
        paths.schedules_file(),
    )));
    tool_runtime.register_dynamic_handler(
        "qioqio.schedule.manage".into(),
        Arc::new(crate::schedules::ScheduleManageToolHandler::new(
            Arc::clone(&schedules),
            Arc::clone(&bus),
        )),
    );
    let capability_bridge = crate::capability_bridge::DaemonCapabilityBridge::new(
        Arc::clone(&capabilities),
        Arc::clone(&tool_runtime),
        Arc::clone(&capability_sync),
        Arc::clone(&agents),
        Arc::clone(&stores.plane),
    );
    let launch = Arc::new(crate::launch::LaunchManager::new());
    let local_provider_scans = Arc::new(crate::provider_discovery::LocalProviderScanStore::new());

    // MITM + Frontend 绑定（任一失败 → control-only 降级 + 诊断，进程存活）。
    let mut health = HealthSnapshot {
        gateway: None,
        frontend: None,
        mitm: None,
        socks: None,
        phase: RuntimePhase::ServicesOnly,
        system_proxy_state: None,
        system_proxy_services: Vec::new(),
        upstream_last_probe: None,
    };
    let mut listener_set = ListenerSet::default();
    let mut resolved = ResolvedPorts {
        control: control_port,
        frontend: 0,
        mitm: 0,
    };

    match bind_gateway(
        &gateway_config,
        &stores,
        &sink,
        &requests,
        ca.as_ref(),
        &llm,
        &babeltele,
        &egress,
        &fingerprints,
        &attribution,
        &agents,
        &extensions,
        &capability_bridge,
        &system_proxy_context.process,
        &socket_process,
        &frontend_listener_port,
        &upstream_epoch,
    )
    .await
    {
        Ok(material) => {
            resolved.frontend = material.frontend.port();
            resolved.mitm = material.mitm.port();
            health.frontend = Some(HealthState::Ok);
            health.mitm = Some(HealthState::Ok);
            health.gateway = Some(HealthState::Ok);
            listener_set.frontend = Some(material.frontend);
            listener_set.mitm = Some(material.mitm);
            let mut template = gateway_config.clone();
            template.mitm_port = resolved.mitm;
            template.frontend_port = resolved.frontend;
            listener_set.config_template = Some(template);
            listener_set.mitm_deps = Some(material.mitm_deps);
            listener_set.frontend_deps = Some(material.frontend_deps);
        }
        Err(err) => {
            runtimeless_log(&logger, &diagnostics, err.to_string());
            health.frontend = Some(HealthState::Down);
            health.mitm = Some(HealthState::Down);
            health.gateway = Some(HealthState::Down);
            health.phase = RuntimePhase::Failed;
        }
    }

    if let (Some(quic_listen), Some(quic_upstream)) =
        (options.quic_relay_listen, options.quic_relay_upstream)
    {
        match QuicPassthroughRelay::bind(quic_listen, quic_upstream, Arc::clone(&quic_observer))
            .await
        {
            Ok(handle) => {
                logger.info(
                    "quic_relay_started",
                    serde_json::json!({
                        "listen": handle.local_addr().to_string(),
                        "upstream": quic_upstream.to_string(),
                        "mode": "passthrough_only",
                    }),
                );
                listener_set.quic_relay = Some(handle);
            }
            Err(err) => {
                logger.warn(
                    "quic_relay_bind_failed",
                    serde_json::json!({
                        "listen": quic_listen.to_string(),
                        "upstream": quic_upstream.to_string(),
                        "error": err.to_string(),
                    }),
                );
                diagnostics.push(
                    qioqio_contract::DiagnosticLevel::Warn,
                    qioqio_contract::DiagnosticKind::Incident,
                    "failed to bind optional QUIC passthrough relay",
                    Some(err.to_string()),
                    Some(qioqio_contract::DiagnosticComponent::Gateway),
                );
            }
        }
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let supervision = options.supervision.unwrap_or_default();
    let runtime = Arc::new(DaemonRuntime {
        paths: paths.clone(),
        logger,
        bus,
        sink,
        requests,
        diagnostics,
        rate_limiter: Arc::new(RateLimiter::new()),
        token,
        plane: Arc::clone(&stores.plane),
        proxy,
        proxy_transaction: crate::proxy::TransactionSlot::new(),
        system_proxy_context,
        proxy_ensure_embedded_helper: using_production_scproxy,
        takeover_inflight: AtomicBool::new(false),
        recovery_events: Mutex::new(Vec::new()),
        config: AsyncRwLock::new(config),
        settings: AsyncRwLock::new(settings),
        babeltele,
        egress,
        fingerprints,
        attribution,
        agents,
        launch,
        keychain: keychain_backend,
        key_store,
        local_provider_scans,
        llm,
        models,
        subscriptions,
        routing,
        extensions,
        plugins,
        capabilities,
        skill_runtime,
        tool_runtime,
        mcp_client,
        capability_sync,
        mcp_server,
        capability_updates,
        extension_pairing,
        research_broker,
        schedules,
        watchdog: Mutex::new(qioqio_platform::SystemProxyWatchdog::default()),
        quic_observer,
        tls_compat,
        upstream_epoch,
        resolved_upstream,
        upstream_probe_diag: Mutex::new(None),
        frontend_listener_port,
        health: Mutex::new(health),
        listeners: Mutex::new(listener_set),
        control_listener: Arc::new(control_listener),
        supervision,
        ephemeral: options.ephemeral_ports,
        scan_home_override: options.scan_home_override.clone(),
        scan_applications_override: options.scan_applications_override.clone(),
        sse_heartbeat: options.sse_heartbeat.unwrap_or(Duration::from_secs(15)),
        shutdown_tx,
        shutting_down: AtomicBool::new(false),
        control_port: AtomicU16::new(control_port),
        started_at: Instant::now(),
        started_unix_ms: crate::events::now_unix_ms(),
        source_fingerprint: options.source_fingerprint.clone(),
        binary_sha256: options.binary_sha256.clone(),
        build_profile_override: options.build_profile.clone(),
        build_timestamp_override: options.build_timestamp,
        instance_lock: Mutex::new(Some(instance_lock)),
    });

    // 启动期 journal 恢复（t-takeover-restore ④；NET-3）：崩溃 / launchd
    // restart 留下的未终态 journal 在 ready 前收账，绝不带病运行。位置在
    // Control bind 之后、ready/对外可观测之前——恢复诊断进 runtime
    // 的事件与诊断 store，Control accept loop 到 run_until_shutdown 才启动，
    // 任何请求都不可能观察到恢复前的状态。
    startup_recover(&runtime, system_proxy_backend.clone()).await;
    let scan_runtime = Arc::clone(&runtime);
    let scan_task = tokio::task::spawn_blocking(move || {
        scan_runtime.scan_local_agents();
        let _ = scan_runtime.scan_capabilities();
    });
    if tokio::time::timeout(Duration::from_secs(3), scan_task)
        .await
        .is_err()
    {
        runtime.logger.warn(
            "startup_scan_deferred",
            serde_json::json!({ "timeout_ms": 3000 }),
        );
    }

    if options.takeover {
        if let Some(backend) = system_proxy_backend {
            if let Err((err, began)) = execute_takeover_apply(&runtime, backend).await
                && !began
            {
                runtime.diagnostics.push(
                    qioqio_contract::DiagnosticLevel::Warn,
                    qioqio_contract::DiagnosticKind::Incident,
                    "startup --takeover skipped; running services_only",
                    Some(err.to_string()),
                    Some(qioqio_contract::DiagnosticComponent::SystemProxy),
                );
            }
        } else {
            runtime
                .logger
                .warn("takeover_backend_unavailable", serde_json::json!({}));
            runtime.diagnostics.push(
                qioqio_contract::DiagnosticLevel::Warn,
                qioqio_contract::DiagnosticKind::Incident,
                "--takeover requested without a system proxy backend; running services_only",
                None,
                Some(qioqio_contract::DiagnosticComponent::SystemProxy),
            );
        }
    }

    // runtime-ports.json + daemon-state.json（0600）。
    runtime.write_runtime_ports_file()?;
    let initial_phase = runtime
        .health
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .phase;
    write_daemon_state(&runtime, initial_phase);

    runtime.logger.info(
        "ready",
        serde_json::json!({
            "control": resolved.control,
            "frontend": resolved.frontend,
            "mitm": resolved.mitm,
            "ephemeral": options.ephemeral_ports,
        }),
    );
    let ready_phase = match initial_phase {
        RuntimePhase::Active => "active",
        RuntimePhase::Failed => "failed",
        _ => "services_only",
    };
    runtime.publish_health_event(ready_phase);

    Ok(StartedRuntime {
        runtime,
        ports: resolved,
        shutdown_rx,
    })
}

/// gateway 绑定产物（句柄 + 重启材料）。
struct GatewayMaterial {
    frontend: FrontendHandle,
    mitm: MitmHandle,
    mitm_deps: Arc<MitmDeps>,
    frontend_deps: Arc<FrontendDeps>,
}

/// 绑定 MITM + Frontend（真实端口写回 service config 副本）。
#[allow(clippy::too_many_arguments)]
async fn bind_gateway(
    config: &GatewayConfig,
    stores: &PolicyStores,
    sink: &Arc<BridgeSink>,
    requests: &Arc<RequestStore>,
    ca: Option<&Arc<LeafCertAuthority>>,
    llm: &Arc<LlmGateway>,
    babeltele: &Arc<BabelTeleContextOptimizer>,
    egress: &Arc<EgressTransportManager>,
    fingerprints: &Arc<ConnectionFingerprintStore>,
    attribution: &Arc<crate::attribution::FingerprintAttributionStore>,
    agents: &Arc<crate::agents::AgentRegistry>,
    extensions: &Arc<crate::extensions::ExtensionStore>,
    capability_bridge: &Arc<crate::capability_bridge::DaemonCapabilityBridge>,
    process_info: &Arc<dyn qioqio_platform::process::ProcessInfo>,
    socket_process: &Arc<dyn qioqio_platform::SocketProcessResolver>,
    frontend_listener_port: &Arc<AtomicU16>,
    upstream_epoch: &Arc<AtomicU64>,
) -> Result<GatewayMaterial> {
    let Some(ca) = ca else {
        return Err(DaemonError::Other(
            "CA material unavailable; MITM listener cannot start".to_string(),
        ));
    };
    let upstream_connector = Arc::new(
        UpstreamConnector::new(config.upstream.clone(), config.timeouts.upstream_connect)
            .with_epoch(upstream_epoch.load(Ordering::Acquire))
            .with_connect_retries(config.limits.upstream_connect_retries),
    );
    // 同一个 FlowSink（FlowBridge）注入 MITM 与 Frontend：HTTP 行与 CONNECT
    // 隧道行（kind=tunnel）都进 /api/requests 的同一 ring，并经归因融合与 Agent 注册表标注。
    let flow_bridge: Arc<dyn FlowSink> = Arc::new(FlowBridge::with_attribution_and_agents(
        Arc::clone(requests),
        sink.bus(),
        Arc::clone(attribution),
        Arc::clone(agents),
        Arc::clone(process_info),
    ));
    let mitm_deps = Arc::new(MitmDeps {
        policy: Arc::clone(&stores.plane),
        sink: Arc::clone(sink) as Arc<dyn EventSink>,
        ca: Arc::clone(ca),
        upstream: Arc::clone(&upstream_connector),
        upstream_tls: Arc::new(UpstreamTls::new(&[])?),
        llm: Some(Arc::clone(llm)),
        flow: Some(Arc::clone(&flow_bridge)),
        babeltele: Some(Arc::clone(babeltele)),
        egress: Some(Arc::clone(egress)),
        fingerprints: Some(Arc::clone(fingerprints)),
        middleware: Some(extensions.pipeline()),
        hooks: Some(extensions.hooks()),
        capability_bridge: Some(Arc::clone(capability_bridge)
            as Arc<dyn qioqio_gateway::capability_bridge::CapabilityLoopBridge>),
    });
    let mitm = MitmServer::bind(Arc::new(config.clone()), mitm_deps.clone()).await?;
    let mut service_config = config.clone();
    service_config.mitm_port = mitm.port();
    let frontend_deps = Arc::new(FrontendDeps {
        policy: Arc::clone(&stores.plane),
        sink: Arc::clone(sink) as Arc<dyn EventSink>,
        resolver: Arc::new(crate::attribution::SocketIdentityResolver::new(
            Arc::clone(socket_process),
            Arc::clone(frontend_listener_port),
        )) as Arc<dyn IdentityResolver>,
        flow: Some(Arc::clone(&flow_bridge)),
        fingerprints: Some(Arc::clone(fingerprints)),
    });
    let frontend = FrontendServer::bind_with_upstream(
        Arc::new(service_config),
        Arc::clone(&frontend_deps),
        upstream_connector,
    )
    .await?;
    frontend_listener_port.store(frontend.port(), Ordering::Release);
    Ok(GatewayMaterial {
        frontend,
        mitm,
        mitm_deps,
        frontend_deps,
    })
}

fn runtimeless_log(logger: &Logger, diagnostics: &DiagnosticStore, error: String) {
    logger.error(
        "gateway_bind_failed",
        serde_json::json!({"error": error.clone()}),
    );
    diagnostics.push(
        qioqio_contract::DiagnosticLevel::Error,
        qioqio_contract::DiagnosticKind::Incident,
        "gateway listeners failed to bind; control-only mode",
        Some(error),
        None,
    );
}

/// 写 daemon-state.json（0600；仅元数据：pid/phase/端口/版本）。
fn write_daemon_state(runtime: &DaemonRuntime, phase: RuntimePhase) {
    let ports = runtime.resolved_ports_snapshot();
    let info = runtime.build_info(true);
    let body = serde_json::json!({
        "pid": std::process::id(),
        "phase": phase,
        "version": info.version,
        "gitSha": info.git_sha,
        "buildId": info.build_id,
        "buildProfile": info.build_profile,
        "apiRevision": info.api_revision,
        "startedAt": info.started_at,
        "binaryPath": info.binary_path,
        "ports": {
            "control": ports.control,
            "frontend": ports.frontend,
            "mitm": ports.mitm,
        },
    });
    if let Err(err) = write_private_atomic(
        &runtime.paths.daemon_state_file(),
        serde_json::to_vec_pretty(&body)
            .unwrap_or_default()
            .as_slice(),
    ) {
        runtime.logger.warn(
            "daemon_state_write_failed",
            serde_json::json!({"error": err.to_string()}),
        );
    }
}

async fn run_capability_auto_updater(runtime: Arc<DaemonRuntime>) {
    if runtime.ephemeral {
        return;
    }
    let mut shutdown_rx = runtime.shutdown_tx.subscribe();
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(90)) => {}
        _ = shutdown_rx.changed() => {
            if *shutdown_rx.borrow() { return; }
        }
    }

    loop {
        if runtime.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let cfg = runtime.capability_updates.config_snapshot();
        if cfg.auto_check_enabled {
            let now_ms = crate::events::now_unix_ms();
            let last_ms = runtime.capability_updates.last_checked_at();
            let interval_ms = u64::from(cfg.check_interval_hours.max(1)) * 3_600_000;
            if now_ms.saturating_sub(last_ms) >= interval_ms {
                let cap_snap = runtime.capabilities.snapshot();
                let plugins_list = runtime.plugins.list_plugins();
                let upstream_route = runtime.resolved_upstream.read().await.clone();
                if let Ok(checked) = runtime
                    .capability_updates
                    .check_updates(&cap_snap, &plugins_list, &upstream_route, None, now_ms)
                    .await
                {
                    let mut any_skill_updated = false;
                    let mut any_plugin_updated = false;
                    for item in checked.items {
                        if item.status != "update_available" {
                            continue;
                        }
                        let should_apply = (item.target_kind == "skill"
                            && item.managed_by_qioqio
                            && cfg.auto_update_managed_skills)
                            || (item.target_kind == "plugin"
                                && item.managed_by_qioqio
                                && cfg.auto_update_plugins);
                        if !should_apply {
                            continue;
                        }
                        if let Ok(res) = runtime
                            .capability_updates
                            .apply_update(
                                &item.target_kind,
                                &item.target_id,
                                &cap_snap,
                                &runtime.plugins,
                                &runtime.extensions,
                                &runtime.skill_runtime,
                                &upstream_route,
                                crate::events::now_unix_ms(),
                            )
                            .await
                            && res.ok
                        {
                            if item.target_kind == "plugin" {
                                any_plugin_updated = true;
                            } else {
                                any_skill_updated = true;
                            }
                        }
                    }
                    if any_skill_updated || any_plugin_updated {
                        let _ = runtime.scan_and_sync_capabilities().await;
                        if any_plugin_updated {
                            runtime.bus.publish(
                                "plugins.updated",
                                qioqio_contract::RuntimeEventSource::Control,
                                qioqio_contract::RuntimeEventScope::System,
                                serde_json::json!({ "action": "auto_updated" }),
                            );
                        }
                        runtime.bus.publish(
                            "capabilities.updated",
                            qioqio_contract::RuntimeEventSource::Control,
                            qioqio_contract::RuntimeEventScope::System,
                            serde_json::json!({ "action": "auto_updated" }),
                        );
                    }
                }
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(900)) => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() { return; }
            }
        }
    }
}

/// 监督任务：探测 frontend/mitm 端口；故障 → 冷却/预算重启；预算耗尽 →
/// 组件标 down + 诊断事件，停止自动重启。ephemeral（测试）模式直接返回。
pub async fn run_supervision(runtime: Arc<DaemonRuntime>) {
    if runtime.ephemeral {
        return;
    }
    let interval = runtime.supervision.probe_interval;
    let mut budget = RestartBudget::new(runtime.supervision.clone());
    let mut shutdown_rx = runtime.shutdown_tx.subscribe();
    let mut last_maintenance = Instant::now();
    let mut last_cap_watch = Instant::now();
    let mut cap_watch_fp: Option<u64> = Some(runtime.compute_capability_sources_fingerprint());
    let mut gateway_gave_up = false;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() { return; }
            }
        }
        if runtime.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        if last_maintenance.elapsed() >= Duration::from_secs(600) {
            last_maintenance = Instant::now();
            let _ = runtime.requests.expire_old();
        }
        if last_cap_watch.elapsed() >= Duration::from_secs(10) {
            last_cap_watch = Instant::now();
            let _ = runtime.poll_capability_watch_once(&mut cap_watch_fp).await;
        }
        renew_takeover_heartbeat(&runtime).await;
        if gateway_gave_up {
            continue;
        }
        let ports = runtime.resolved_ports_snapshot();
        let frontend_alive = probe_port(ports.frontend).await;
        let mitm_alive = probe_port(ports.mitm).await;
        let _ = evaluate_watchdog_tick(&runtime, frontend_alive && mitm_alive, true).await;
        if frontend_alive && mitm_alive {
            budget.on_healthy();
            continue;
        }
        let has_restart_material = {
            let listeners = runtime
                .listeners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            listeners.config_template.is_some()
                && listeners.mitm_deps.is_some()
                && listeners.frontend_deps.is_some()
        };
        if !has_restart_material {
            mark_gateway_down(&runtime);
            gateway_gave_up = true;
            continue;
        }
        runtime.logger.warn(
            "listener_probe_failed",
            serde_json::json!({
                "frontend_port": ports.frontend,
                "frontend_alive": frontend_alive,
                "mitm_port": ports.mitm,
                "mitm_alive": mitm_alive,
            }),
        );
        match budget.on_failure_detected() {
            RestartDecision::GiveUp => {
                mark_gateway_down(&runtime);
                gateway_gave_up = true;
            }
            RestartDecision::RestartAfter(delay) => {
                runtime.logger.info(
                    "listener_restart_scheduled",
                    serde_json::json!({"delay_ms": delay.as_millis() as u64}),
                );
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() { return; }
                    }
                }
                if runtime.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                restart_gateway(&runtime).await;
            }
        }
    }
}

/// 当槽内存在活跃的系统代理接管事务时，刷新 Recovery Journal 心跳，避免运行中 Daemon 被误判为 HeartbeatStale。
pub async fn renew_takeover_heartbeat(runtime: &Arc<DaemonRuntime>) -> bool {
    let Some((journal_path, generation)) = runtime.proxy_transaction.active_heartbeat_target()
    else {
        return false;
    };
    let now_secs = runtime.system_proxy_context.clock.now();
    let joined = tokio::task::spawn_blocking(move || {
        qioqio_platform::RecoveryJournal::new(journal_path).heartbeat_active(generation, now_secs)
    })
    .await;
    matches!(joined, Ok(Ok(true)))
}

/// Stage 08：在 Supervision 或集成验证中运行单次防抖 Watchdog 评估（瞬态 RPC 错误不抖动、外部修改绝不覆盖）。
pub async fn evaluate_watchdog_tick(
    runtime: &Arc<DaemonRuntime>,
    daemon_healthy: bool,
    rpc_probe_ok: bool,
) -> qioqio_platform::WatchdogDecision {
    let takeover_active = runtime.proxy_transaction.active_summary().is_some();
    let mut probe_rpc_ok = rpc_probe_ok;
    let mut matches_fingerprint = true;

    if probe_rpc_ok
        && takeover_active
        && let Some(backend) = runtime.proxy.backend().cloned()
        && let Ok(Some(payload)) = runtime.proxy.journal_payload()
        && let Some(fp) = payload.applied_fingerprint
    {
        let joined = tokio::task::spawn_blocking(move || backend.read_snapshot()).await;
        match joined {
            Ok(Ok(snap)) => {
                let svc_map: std::collections::BTreeMap<String, qioqio_platform::model::JsonMap> =
                    snap.services
                        .into_iter()
                        .map(|s| (s.name, s.config))
                        .collect();
                matches_fingerprint = fp.matches_current(&snap.active, &svc_map);
            }
            Ok(Err(_)) | Err(_) => {
                probe_rpc_ok = false;
            }
        }
    }

    let now_secs = runtime.system_proxy_context.clock.now();
    let decision = runtime
        .watchdog
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .evaluate_tick(qioqio_platform::WatchdogTickInput {
            now_secs,
            daemon_healthy,
            rpc_probe_ok: probe_rpc_ok,
            takeover_active,
            current_proxy_matches_fingerprint: matches_fingerprint,
        });

    match decision {
        qioqio_platform::WatchdogDecision::ExternalConflictDetected => {
            let mut should_notify = false;
            if let Ok(mut health) = runtime.health.lock()
                && health.phase == RuntimePhase::Active
            {
                health.phase = RuntimePhase::ExternalChange;
                should_notify = true;
            }
            if should_notify {
                runtime.publish_health_event("external_change");
                runtime.record_recovery_event(
                    "external_change",
                    "watchdog detected external system proxy change; yielding ownership without overwriting".to_string(),
                );
                runtime.diagnostics.push(
                    qioqio_contract::DiagnosticLevel::Warn,
                    qioqio_contract::DiagnosticKind::Incident,
                    "watchdog yielded to external system proxy change",
                    Some("user settings modified while takeover was active; QioQio will not overwrite".to_string()),
                    Some(qioqio_contract::DiagnosticComponent::Watchdog),
                );
            }
        }
        qioqio_platform::WatchdogDecision::TriggerSafeRestore => {
            if let Some(mut txn) = runtime.proxy_transaction.take() {
                let joined = tokio::task::spawn_blocking(move || {
                    let _ = txn.begin_stop();
                    txn.restore()
                })
                .await;
                if let Ok(Ok(outcome)) = joined {
                    if outcome.external_change {
                        runtime.record_recovery_event(
                            "external_change",
                            "watchdog safe restore yielded to external change".to_string(),
                        );
                    } else if outcome.proxy_restored {
                        runtime.record_recovery_event(
                            "restored",
                            format!(
                                "watchdog triggered safe CAS restore ({} services)",
                                outcome.restored_services.len()
                            ),
                        );
                        runtime.diagnostics.push(
                            qioqio_contract::DiagnosticLevel::Ok,
                            qioqio_contract::DiagnosticKind::Repair,
                            "watchdog safely restored system proxy after sustained failure",
                            Some(format!("services={}", outcome.restored_services.len())),
                            Some(qioqio_contract::DiagnosticComponent::Watchdog),
                        );
                    }
                    if let Ok(mut health) = runtime.health.lock() {
                        health.system_proxy_state = None;
                        health.system_proxy_services.clear();
                        if !outcome.external_change && health.phase == RuntimePhase::Active {
                            health.phase = RuntimePhase::ServicesOnly;
                        } else if outcome.external_change {
                            health.phase = RuntimePhase::ExternalChange;
                        }
                    }
                }
            }
        }
        _ => {}
    }

    decision
}

async fn probe_port(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    matches!(
        tokio::time::timeout(
            Duration::from_millis(500),
            tokio::net::TcpStream::connect((qioqio_contract::ports::BIND_HOST, port)),
        )
        .await,
        Ok(Ok(_))
    )
}

fn mark_gateway_down(runtime: &Arc<DaemonRuntime>) {
    runtime.diagnostics.push(
        qioqio_contract::DiagnosticLevel::Error,
        qioqio_contract::DiagnosticKind::Incident,
        "gateway restart budget exhausted; components marked down",
        None,
        Some(qioqio_contract::DiagnosticComponent::Frontend),
    );
    let mut health = runtime
        .health
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    health.frontend = Some(HealthState::Down);
    health.mitm = Some(HealthState::Down);
    health.gateway = Some(HealthState::Down);
    health.phase = RuntimePhase::Failed;
    drop(health);
    runtime.publish_health_event("failed");
}

/// 重建 MITM + Frontend（MITM 先行；frontend 依赖其真实端口）。
async fn restart_gateway(runtime: &Arc<DaemonRuntime>) {
    let (template, mitm_deps, frontend_deps, old_mitm, old_frontend) = {
        let mut listeners = runtime
            .listeners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            listeners.config_template.clone(),
            listeners.mitm_deps.clone(),
            listeners.frontend_deps.clone(),
            listeners.mitm.take(),
            listeners.frontend.take(),
        )
    };
    let (Some(template), Some(mitm_deps), Some(frontend_deps)) =
        (template, mitm_deps, frontend_deps)
    else {
        return;
    };
    // Release old listener sockets BEFORE re-binding the same configured ports, otherwise
    // an alive sibling listener (e.g. MITM still bound while Frontend died) causes EADDRINUSE.
    if let Some(old) = old_frontend {
        old.shutdown();
    }
    if let Some(old) = old_mitm {
        old.shutdown();
    }
    let shared_upstream = Arc::clone(&mitm_deps.upstream);
    match MitmServer::bind(Arc::new(template.clone()), mitm_deps).await {
        Ok(mitm) => {
            let mut template = template;
            template.mitm_port = mitm.port();
            template.frontend_port = if runtime.ephemeral {
                0
            } else {
                template.frontend_port
            };
            match FrontendServer::bind_with_upstream(
                Arc::new(template.clone()),
                frontend_deps,
                shared_upstream,
            )
            .await
            {
                Ok(frontend) => {
                    let mitm_port = mitm.port();
                    let frontend_port = frontend.port();
                    runtime
                        .frontend_listener_port
                        .store(frontend_port, Ordering::Release);
                    let mut listeners = runtime
                        .listeners
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    listeners.mitm = Some(mitm);
                    listeners.frontend = Some(frontend);
                    listeners.config_template = Some(template);
                    drop(listeners);
                    let mut health = runtime
                        .health
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    health.frontend = Some(HealthState::Ok);
                    health.mitm = Some(HealthState::Ok);
                    health.gateway = Some(HealthState::Ok);
                    if health.phase == RuntimePhase::Failed {
                        health.phase = RuntimePhase::ServicesOnly;
                    }
                    let phase = health.phase;
                    drop(health);
                    let _ = runtime.write_runtime_ports_file();
                    write_daemon_state(runtime, phase);
                    runtime.diagnostics.push(
                        qioqio_contract::DiagnosticLevel::Ok,
                        qioqio_contract::DiagnosticKind::Repair,
                        "gateway listeners restarted",
                        Some(format!("mitm={mitm_port} frontend={frontend_port}")),
                        Some(qioqio_contract::DiagnosticComponent::Frontend),
                    );
                }
                Err(err) => {
                    mitm.shutdown();
                    runtime.logger.warn(
                        "listener_restart_failed",
                        serde_json::json!({"component": "frontend", "error": err.to_string()}),
                    );
                }
            }
        }
        Err(err) => {
            runtime.logger.warn(
                "listener_restart_failed",
                serde_json::json!({"component": "mitm", "error": err.to_string()}),
            );
        }
    }
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
}

fn hash_path_metadata(
    hash: &mut u64,
    path: &std::path::Path,
    home_dir: Option<&std::path::Path>,
    depth: usize,
    remaining: &mut usize,
) {
    if *remaining == 0 {
        return;
    }
    *remaining -= 1;

    fnv1a_update(hash, path.to_string_lossy().as_bytes());
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        fnv1a_update(hash, &[0]);
        return;
    };

    let ft = meta.file_type();
    let kind_byte = if ft.is_dir() {
        1u8
    } else if ft.is_symlink() {
        2u8
    } else if ft.is_file() {
        3u8
    } else {
        4u8
    };
    fnv1a_update(hash, &[kind_byte]);
    fnv1a_update(hash, &meta.len().to_le_bytes());

    if let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        fnv1a_update(hash, &dur.as_secs().to_le_bytes());
        fnv1a_update(hash, &dur.subsec_nanos().to_le_bytes());
    }

    if ft.is_symlink() {
        if crate::capabilities::is_symlink_to_macos_tcc_folder(path, home_dir) {
            if let Ok(target) = std::fs::read_link(path) {
                fnv1a_update(hash, target.to_string_lossy().as_bytes());
            }
            return;
        }
        if let Ok(target_meta) = std::fs::metadata(path) {
            fnv1a_update(hash, &target_meta.len().to_le_bytes());
            if let Ok(modified) = target_meta.modified()
                && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                fnv1a_update(hash, &dur.as_secs().to_le_bytes());
                fnv1a_update(hash, &dur.subsec_nanos().to_le_bytes());
            }
        }
        return;
    }

    if ft.is_dir() && depth > 0 {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        let mut names: Vec<std::ffi::OsString> = entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for name in names {
            if *remaining == 0 {
                break;
            }
            hash_path_metadata(hash, &path.join(name), home_dir, depth - 1, remaining);
        }
    }
}

fn compute_dirs_fingerprint(
    skills_dir: &std::path::Path,
    home_dir: Option<&std::path::Path>,
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut remaining = 512usize;
    hash_path_metadata(&mut hash, skills_dir, home_dir, 2, &mut remaining);

    if let Some(home) = home_dir {
        let extra_roots = [
            (home.join(".claude").join("skills"), 2usize),
            (home.join(".claude").join("commands"), 2),
            (home.join(".claude").join("plugins"), 2),
            (home.join(".claude").join("settings.json"), 0),
            (home.join(".claude.json"), 0),
            (home.join(".codex").join("skills"), 2),
            (home.join(".codex").join("config.toml"), 0),
            (home.join(".agents").join("skills"), 2),
            (home.join(".pi").join("agent").join("skills"), 2),
            (home.join(".pi").join("skills"), 2),
            (home.join(".cursor").join("mcp.json"), 0),
        ];
        for (root, depth) in extra_roots {
            let mut root_budget = 512usize;
            hash_path_metadata(&mut hash, &root, home_dir, depth, &mut root_budget);
        }
    }
    hash
}

#[cfg(test)]
mod capability_watch_tests {
    use super::compute_dirs_fingerprint;

    #[test]
    fn fingerprint_detects_skill_creation_edit_and_deletion() {
        let tmp = std::env::temp_dir().join(format!("qioqio-sup-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let skills_dir = tmp.join("skills");
        let home_dir = tmp.join("home");
        std::fs::create_dir_all(&skills_dir).expect("mkdir skills");
        std::fs::create_dir_all(&home_dir).expect("mkdir home");

        let fp0 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        let fp0_repeat = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        assert_eq!(fp0, fp0_repeat, "fingerprint should be deterministic");

        let ext_skill_dir = home_dir.join(".claude").join("skills").join("demo");
        std::fs::create_dir_all(&ext_skill_dir).expect("mkdir ext skill");
        let skill_md = ext_skill_dir.join("SKILL.md");
        std::fs::write(&skill_md, "# Demo v1\n").expect("write v1");

        let fp1 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        assert_ne!(
            fp1, fp0,
            "creating external SKILL.md must change fingerprint"
        );

        std::fs::write(&skill_md, "# Demo v2 longer content\n").expect("write v2");
        let fp2 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        assert_ne!(fp2, fp1, "modifying SKILL.md must change fingerprint");

        std::fs::remove_dir_all(home_dir.join(".claude")).expect("remove ext skill");
        let fp3 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        assert_ne!(fp3, fp2, "deleting SKILL.md must change fingerprint");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fingerprint_handles_downloads_symlink_without_target_stat() {
        let tmp = std::env::temp_dir().join(format!("qioqio-sup-tcc-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let skills_dir = tmp.join("skills");
        let home_dir = tmp.join("home");
        let claude_skills = home_dir.join(".claude").join("skills");
        let dl_target = home_dir.join("Downloads").join("external-skill");
        std::fs::create_dir_all(&skills_dir).expect("mkdir skills");
        std::fs::create_dir_all(&claude_skills).expect("mkdir claude skills");
        std::fs::create_dir_all(&dl_target).expect("mkdir dl target");
        std::fs::write(dl_target.join("SKILL.md"), "# Downloads Skill\n").expect("write skill");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&dl_target, claude_skills.join("dl-link"))
            .expect("create symlink");

        let fp1 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        let fp2 = compute_dirs_fingerprint(&skills_dir, Some(&home_dir));
        assert_eq!(fp1, fp2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SupervisionConfig {
        SupervisionConfig {
            probe_interval: Duration::from_secs(1),
            cooldown: Duration::from_millis(100),
            backoff_max: Duration::from_millis(800),
            budget_window: Duration::from_secs(60),
            budget_max: 3,
        }
    }

    #[test]
    fn budget_backs_off_then_gives_up() {
        let mut budget = RestartBudget::new(config());
        let first = budget.on_failure_detected();
        assert_eq!(
            first,
            RestartDecision::RestartAfter(Duration::from_millis(100))
        );
        let second = budget.on_failure_detected();
        assert_eq!(
            second,
            RestartDecision::RestartAfter(Duration::from_millis(200))
        );
        let third = budget.on_failure_detected();
        assert_eq!(
            third,
            RestartDecision::RestartAfter(Duration::from_millis(400))
        );
        // 窗口预算（3）耗尽 → GiveUp。
        let fourth = budget.on_failure_detected();
        assert_eq!(fourth, RestartDecision::GiveUp);
        // GiveUp 稳定。
        assert_eq!(budget.on_failure_detected(), RestartDecision::GiveUp);
        // 恢复健康重置。
        budget.on_healthy();
        assert_eq!(
            budget.on_failure_detected(),
            RestartDecision::RestartAfter(Duration::from_millis(100))
        );
    }

    #[test]
    fn budget_gives_up_on_consecutive_failures_even_when_window_expires() {
        let mut cfg = config();
        cfg.budget_window = Duration::from_millis(1);
        cfg.budget_max = 3;
        let mut budget = RestartBudget::new(cfg);
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(3));
            assert!(matches!(
                budget.on_failure_detected(),
                RestartDecision::RestartAfter(_)
            ));
        }
        std::thread::sleep(Duration::from_millis(3));
        assert_eq!(
            budget.on_failure_detected(),
            RestartDecision::GiveUp,
            "consecutive failures must exhaust budget even when backoff exceeds budget_window"
        );
    }

    #[test]
    fn budget_backoff_is_capped() {
        let mut cfg = config();
        cfg.backoff_max = Duration::from_millis(300);
        let mut budget = RestartBudget::new(cfg);
        for _ in 0..3 {
            let decision = budget.on_failure_detected();
            match decision {
                RestartDecision::RestartAfter(delay) => {
                    assert!(delay <= Duration::from_millis(300), "capped: {delay:?}");
                }
                RestartDecision::GiveUp => break,
            }
        }
    }

    #[test]
    fn settings_timeout_derives_upstream_connect_only() {
        // 收紧方向：timeout=7 → upstream_connect 7s；head/mitm_handshake
        // 保持 gateway 历史默认（不在「上游超时」语义内）。
        let derived = derive_timeouts(7);
        assert_eq!(derived.upstream_connect, Duration::from_secs(7));
        assert_eq!(derived.head, Timeouts::default().head);
        assert_eq!(derived.mitm_handshake, Timeouts::default().mitm_handshake);

        // 默认 settings（timeout=30）→ 与既有 Timeouts::default() 完全一致
        // （默认行为零回归）。
        assert_eq!(
            derive_timeouts(SettingsDocument::default().timeout),
            Timeouts::default(),
            "default timeout=30 must map to historical Timeouts::default()"
        );

        // 防呆下限：0 → 1s（0 等于 connect 立即失败，不引入禁用语义）。
        assert_eq!(derive_timeouts(0).upstream_connect, Duration::from_secs(1));

        // 放宽方向本阶段不放大（t-settings-limits 决策）：45 → 历史默认 10s。
        assert_eq!(
            derive_timeouts(45).upstream_connect,
            Duration::from_secs(10)
        );
    }

    #[test]
    fn settings_retries_and_concurrency_derive_clamped_limits() {
        let default_limits = derive_limits(
            SettingsDocument::default().retries,
            SettingsDocument::default().concurrency,
        );
        assert_eq!(default_limits.upstream_connect_retries, 2);
        assert_eq!(default_limits.max_concurrent_requests, 8);
        assert_eq!(
            default_limits.max_request_body_bytes,
            Limits::default().max_request_body_bytes
        );

        let clamped_low = derive_limits(0, 0);
        assert_eq!(clamped_low.upstream_connect_retries, 0);
        assert_eq!(clamped_low.max_concurrent_requests, 1);

        let clamped_high = derive_limits(99, 9999);
        assert_eq!(clamped_high.upstream_connect_retries, 5);
        assert_eq!(clamped_high.max_concurrent_requests, 512);
    }

    // -- t-upstream-scutil：auto 解析决策 + 告警语义 ------------------------------

    /// 注入桩：固定输出/错误（绝不 spawn 真实 scutil）。
    struct FixedReader(std::result::Result<String, AutoUpstreamReject>);

    impl crate::upstream_auto::ScutilProxyReader for FixedReader {
        fn proxy_output(&self) -> std::result::Result<String, AutoUpstreamReject> {
            self.0.clone()
        }
    }

    /// 拒绝被调用的桩：非 auto 配置绝不触 scutil。
    struct PanicReader;

    impl crate::upstream_auto::ScutilProxyReader for PanicReader {
        fn proxy_output(&self) -> std::result::Result<String, AutoUpstreamReject> {
            panic!("explicit/none upstream must never read scutil");
        }
    }

    fn default_service_ports() -> Vec<u16> {
        qioqio_contract::PortsConfig::default()
            .service_ports()
            .to_vec()
    }

    fn scutil_https_on(host: &str, port: &str) -> String {
        format!("HTTPSEnable : 1\nHTTPSProxy : {host}\nHTTPSPort : {port}\n")
    }

    #[test]
    fn auto_resolves_to_explicit_http_with_injected_stub() {
        let decision = decide_upstream(
            &UpstreamSpec::Auto,
            &FixedReader(Ok(scutil_https_on("127.0.0.1", "7890"))),
            &default_service_ports(),
        )
        .expect("stub output must resolve");
        match decision {
            UpstreamResolution::Resolved(UpstreamRoute::Http { host, port }) => {
                assert_eq!(host, "127.0.0.1");
                assert_eq!(port, 7890);
            }
            other => panic!("expected Resolved(Http), got {other:?}"),
        }
    }

    #[test]
    fn auto_fallbacks_keep_direct_and_warn_semantics() {
        // 验收②：空输出 / HTTPSEnable=0 / PAC=1 / 格式异常 / 端口越界
        // → FallbackDirect，且 `upstream_auto_resolved_direct` 告警语义保留。
        let cases: [(&str, &str); 5] = [
            ("", "empty output"),
            (
                "HTTPSEnable : 0\nHTTPSProxy : 127.0.0.1\nHTTPSPort : 7890\n",
                "HTTPSEnable=0",
            ),
            (
                "HTTPSEnable : 1\nHTTPSProxy : 127.0.0.1\nHTTPSPort : 7890\nProxyAutoConfigEnable : 1\n",
                "PAC enabled",
            ),
            (
                "HTTPSEnable : 1\nHTTPSProxy : http://1.2.3.4\nHTTPSPort : 7890\n",
                "malformed host",
            ),
            (
                "HTTPSEnable : 1\nHTTPSProxy : 127.0.0.1\nHTTPSPort : 70000\n",
                "port out of range",
            ),
        ];
        for (output, tag) in cases {
            let logger = Logger::new(LogLevel::Debug, "");
            let diagnostics = DiagnosticStore::new();
            let decision = decide_upstream(
                &UpstreamSpec::Auto,
                &FixedReader(Ok(output.to_string())),
                &default_service_ports(),
            )
            .expect("fallback decisions are Ok, never Err");
            let UpstreamResolution::FallbackDirect(reject) = decision else {
                panic!("[{tag}] expected FallbackDirect");
            };
            // 回退路由由调用点写死 Direct（upstream_route == UpstreamRoute::Direct）。
            // 这里验证告警语义：事件名保留 + Warn 诊断（Incident/Upstream/detail）。
            assert_eq!(UPSTREAM_AUTO_DIRECT_EVENT, "upstream_auto_resolved_direct");
            warn_upstream_auto_direct(&logger, &diagnostics, &reject);
            let events = diagnostics.query(10, Some(qioqio_contract::DiagnosticLevel::Warn));
            assert_eq!(events.len(), 1, "[{tag}] exactly one warn diagnostic");
            assert!(
                events[0].title.contains("resolved to direct"),
                "[{tag}] title: {}",
                events[0].title
            );
            assert_eq!(
                events[0].component,
                Some(qioqio_contract::DiagnosticComponent::Upstream),
                "[{tag}]"
            );
            assert_eq!(
                events[0].detail.as_deref(),
                Some(reject.reason().as_str()),
                "[{tag}] detail must carry the metadata-only reason"
            );
        }
    }

    #[test]
    fn auto_scutil_spawn_failure_falls_back_direct() {
        let decision = decide_upstream(
            &UpstreamSpec::Auto,
            &FixedReader(Err(AutoUpstreamReject::ScutilFailed(
                "exit 1: boom".to_string(),
            ))),
            &default_service_ports(),
        )
        .expect("read failure must be a fallback, not a startup error");
        assert!(matches!(
            decision,
            UpstreamResolution::FallbackDirect(AutoUpstreamReject::ScutilFailed(_))
        ));
    }

    #[test]
    fn auto_resolved_self_loop_port_falls_back_direct() {
        // 系统代理指着自己 frontend（接管/恢复窗口真实场景）→ 防环回退。
        let output = scutil_https_on("127.0.0.1", "18080");
        let decision = decide_upstream(
            &UpstreamSpec::Auto,
            &FixedReader(Ok(output)),
            &default_service_ports(),
        )
        .expect("self-loop must be a fallback, not a startup error");
        assert!(matches!(
            decision,
            UpstreamResolution::FallbackDirect(AutoUpstreamReject::SelfLoop(18_080))
        ));
    }

    #[test]
    fn explicit_and_none_configs_bypass_scutil() {
        // 显式 http://host:port / none 原样生效，绝不触 scutil（PanicReader）。
        let explicit = qioqio_contract::parse_upstream_str("http://127.0.0.1:7890").unwrap();
        let decision = decide_upstream(&explicit, &PanicReader, &default_service_ports())
            .expect("explicit passthrough");
        match decision {
            UpstreamResolution::Resolved(UpstreamRoute::Http { port, .. }) => {
                assert_eq!(port, 7890);
            }
            other => panic!("expected Resolved(Http), got {other:?}"),
        }
        let none = qioqio_contract::parse_upstream_str("none").unwrap();
        let decision =
            decide_upstream(&none, &PanicReader, &default_service_ports()).expect("none");
        assert!(matches!(
            decision,
            UpstreamResolution::Resolved(UpstreamRoute::Direct)
        ));
    }

    #[test]
    fn no_reader_injection_is_unavailable_fallback() {
        // ephemeral 测试路径缺省形状：NoScutilReader → Unavailable 回退
        // （证明测试路径零真实 scutil）。
        let decision = decide_upstream(
            &UpstreamSpec::Auto,
            &NoScutilReader,
            &default_service_ports(),
        )
        .expect("unavailable must be a fallback");
        assert!(matches!(
            decision,
            UpstreamResolution::FallbackDirect(AutoUpstreamReject::Unavailable)
        ));
    }
}
