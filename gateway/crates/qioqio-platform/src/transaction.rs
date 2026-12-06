//! System Proxy 事务：状态机 prepared → applied → active → stopping →
//! restored（另有 failed / external_change）。
//!
//! 行为基准：
//! - 事务顺序（硬性）：stage-9-rust-migration-plan.md §5.3.2
//!   （snapshot → PAC/WPAD 校验 → journal prepared → 逐服务 apply（journal
//!   记 `applyingService`/`appliedServices`）→ 指纹 → applied → verify →
//!   active）；
//! - 部分失败回滚：Python `apply_takeover`（system_proxy.py:324-384）的
//!   逐服务回滚 + plan 的「跨服务继续、汇总错误」修复；
//! - PAC/WPAD 拒绝接管：`_assert_no_pac_conflict`（system_proxy.py:386-409）；
//! - CAS restore：指纹不等或字段被用户改过 → 标记 external_change、让出
//!   所有权，绝不覆盖（plan §5.3.3）。
//!
//! 恢复只从持久化 journal 读取，不依赖内存；journal 原子写见
//! [`crate::journal`]。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use qioqio_contract::ports::BIND_HOST;

use crate::backend::{SocksTarget, SystemProxyBackend, TakeoverSpec, VerifyExpectation};
use crate::clock::Clock;
use crate::error::{PlatformError, Result};
use crate::fingerprint::AppliedFingerprint;
use crate::journal::{
    ChildRecord, ExpectedProxy, JournalBegin, JournalLock, OwnerInfo, RecoveryJournal,
    RollbackReport,
};
use crate::model::{JsonMap, ProxySnapshot, boolish, int_of, pac_or_wpad_enabled, string_of};
use crate::process::{ProcessControl, ProcessInfo};
use crate::restore::{cas_filtered_config, restore_config_or_off};

/// 事务 phase（recovery.py PHASES 的类型化版本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Prepared,
    Applied,
    Active,
    Stopping,
    Restored,
    ExternalChange,
    Failed,
}

impl Phase {
    /// journal 字符串形态。
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Applied => "applied",
            Self::Active => "active",
            Self::Stopping => "stopping",
            Self::Restored => "restored",
            Self::ExternalChange => "external_change",
            Self::Failed => "failed",
        }
    }

    /// 从 journal 字符串解析。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "prepared" => Some(Self::Prepared),
            "applied" => Some(Self::Applied),
            "active" => Some(Self::Active),
            "stopping" => Some(Self::Stopping),
            "restored" => Some(Self::Restored),
            "external_change" => Some(Self::ExternalChange),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// 依赖注入（时钟 / 进程身份 / 进程控制）。
#[derive(Clone)]
pub struct SystemContext {
    pub clock: Arc<dyn Clock>,
    pub process: Arc<dyn ProcessInfo>,
    pub control: Arc<dyn ProcessControl>,
}

impl SystemContext {
    /// 真实实现（`SystemClock` + `ps`/`kill`；显式用于 daemon，测试注入 fake）。
    #[must_use]
    pub fn real() -> Self {
        Self {
            clock: Arc::new(crate::clock::SystemClock),
            process: Arc::new(crate::process::PsProcessInfo),
            control: Arc::new(crate::process::PsProcessInfo),
        }
    }
}

impl std::fmt::Debug for SystemContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SystemContext")
            .finish_non_exhaustive()
    }
}

/// `begin` 的参数。
#[derive(Debug, Clone, Default)]
pub struct BeginPlan {
    /// 期望写入的系统代理状态（host 必须为 loopback）。
    pub expected: ExpectedProxy,
    /// 要接管的 network service（名字）。
    pub selected_services: Vec<String>,
    /// 解析后的显式 upstream（诊断记录；`auto` 必须在此之前解析）。
    pub upstream: String,
    /// 是否同时接管 SOCKS（必须已有 frontend 在监听对应端口）。
    pub socks_taken_over: bool,
    /// daemon state 文件路径（审计/传参）。
    pub state_file: Option<String>,
    /// 已启动的子进程（frontend/gateway/…；崩溃清理用）。
    pub children: BTreeMap<String, ChildRecord>,
}

/// apply 成功的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyOutcome {
    pub applied_services: Vec<String>,
}

/// 服务选择：已启用且具备活动网络设备 **或** 已有代理配置的服务（含已启用的 VPN 如 Tailscale）
/// 优先；否则退到有持久化代理 config 的服务；再否则退到全部名字。空快照 → 空列表（由校验拒绝）。
#[must_use]
pub fn select_takeover_services(snapshot: &ProxySnapshot) -> Vec<String> {
    let active: Vec<String> = snapshot
        .services
        .iter()
        .filter(|service| {
            service.enabled
                && !service.name.is_empty()
                && (!service.device.is_empty() || !service.config.is_empty())
        })
        .map(|service| service.name.clone())
        .collect();
    if !active.is_empty() {
        return active;
    }
    let configured: Vec<String> = snapshot
        .services
        .iter()
        .filter(|service| !service.name.is_empty() && !service.config.is_empty())
        .map(|service| service.name.clone())
        .collect();
    if !configured.is_empty() {
        return configured;
    }
    snapshot
        .services
        .iter()
        .filter(|service| !service.name.is_empty())
        .map(|service| service.name.clone())
        .collect()
}

/// 接管请求的纯校验（`begin` 与 dry-run 预览共用；不落盘、不触碰
/// backend）：loopback host、SOCKS 必须带端口（绝不把系统 SOCKS 指向
/// 空/死端口，system_proxy.py:344-348）、服务非空。
///
/// # Errors
/// [`PlatformError::NotLoopback`] / [`PlatformError::SocksNeedsPort`] /
/// [`PlatformError::NoServiceSelected`]。
pub fn validate_takeover_request(
    host: &str,
    socks_taken_over: bool,
    socks_port: Option<u16>,
    selected: &[String],
) -> Result<()> {
    if host != BIND_HOST && host != "localhost" {
        return Err(PlatformError::NotLoopback(host.to_string()));
    }
    if socks_taken_over && socks_port.is_none_or(|port| port == 0) {
        return Err(PlatformError::SocksNeedsPort);
    }
    if selected.is_empty() {
        return Err(PlatformError::NoServiceSelected);
    }
    Ok(())
}

/// PAC/WPAD 拒绝（`_assert_no_pac_conflict` 语义：effective 字典或任一
/// 被选服务的持久化 config 启用 PAC/WPAD → 拒绝接管，绝不静默禁用）。
///
/// # Errors
/// [`PlatformError::PacConflict`]（detail 点名 effective 级或服务级来源）。
pub fn assert_no_pac_conflict(snapshot: &ProxySnapshot, selected: &[String]) -> Result<()> {
    if pac_or_wpad_enabled(&snapshot.active) {
        return Err(PlatformError::PacConflict(
            "PAC or auto proxy discovery is active; the effective route would not be our HTTP proxy".into(),
        ));
    }
    for name in selected {
        if let Some(service) = snapshot.service(name)
            && pac_or_wpad_enabled(&service.config)
        {
            return Err(PlatformError::PacConflict(format!(
                "PAC or auto proxy discovery is configured on network service {name:?}; \
                 refusing to take over because it could not be preserved safely"
            )));
        }
    }
    Ok(())
}

/// CAS restore 的结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RestoreOutcome {
    /// 事务层面完成了（restored 或 nothing_to_restore）。
    pub restored: bool,
    /// 系统代理确证回到快照形态（effective 对拍通过）。
    pub proxy_restored: bool,
    /// 检测到外部修改 → 未写任何代理，所有权让出。
    pub external_change: bool,
    /// 被外部修改的服务（归因明细）。
    pub external_services: Vec<String>,
    /// 已恢复的服务（按恢复顺序）。
    pub restored_services: Vec<String>,
    /// 恢复过程中的错误（跨服务继续后汇总）。
    pub errors: Vec<String>,
    /// 机器可读原因。
    pub reason: String,
}

/// System Proxy 事务管理器（持有 journal 文件锁）。
pub struct SystemProxyTransaction {
    journal: RecoveryJournal,
    backend: Arc<dyn SystemProxyBackend>,
    ctx: SystemContext,
    payload: crate::journal::JournalPayload,
    _lock: JournalLock,
}

impl std::fmt::Debug for SystemProxyTransaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SystemProxyTransaction")
            .field("journal", &self.journal.path())
            .field("phase", &self.payload.phase)
            .field("generation", &self.payload.generation)
            .finish_non_exhaustive()
    }
}

impl SystemProxyTransaction {
    /// 打开事务：获取 journal 文件锁；已有未终态 journal 时拒绝
    /// （NET-3：必须先走 [`crate::recover::recover_journal`]，防止把
    /// 崩溃遗留的接管现场直接覆盖掉——launchd restart 竞争防护）。
    ///
    /// # Errors
    /// 锁被持有、journal 损坏或存在未终态事务。
    pub fn open(
        journal_path: impl Into<PathBuf>,
        backend: Arc<dyn SystemProxyBackend>,
        ctx: SystemContext,
    ) -> Result<Self> {
        let journal = RecoveryJournal::new(journal_path.into());
        let lock = JournalLock::acquire(journal.path())?;
        let payload = journal.load(ctx.clock.now())?;
        if let Some(existing) = payload {
            if !existing.is_terminal() {
                return Err(PlatformError::ActiveTransactionOwned(existing.owner.pid));
            }
            // 终态 journal 保留供审计；新事务从 generation+1 开始。
            let generation = existing.generation;
            Self::from_parts(journal, backend, ctx, lock, existing, generation)
        } else {
            Self::from_parts(
                journal,
                backend,
                ctx,
                lock,
                crate::journal::JournalPayload::default(),
                0,
            )
        }
    }

    fn from_parts(
        journal: RecoveryJournal,
        backend: Arc<dyn SystemProxyBackend>,
        ctx: SystemContext,
        lock: JournalLock,
        payload: crate::journal::JournalPayload,
        generation: u64,
    ) -> Result<Self> {
        let mut payload = payload;
        payload.generation = generation;
        Ok(Self {
            journal,
            backend,
            ctx,
            payload,
            _lock: lock,
        })
    }

    /// journal 句柄（daemon 组装 watchdog / CLI 需要同一路径）。
    #[must_use]
    pub fn journal(&self) -> &RecoveryJournal {
        &self.journal
    }

    /// 当前 payload 镜像（与盘上内容随写随同步）。
    #[must_use]
    pub fn payload(&self) -> &crate::journal::JournalPayload {
        &self.payload
    }

    /// 当前 phase。
    #[must_use]
    pub fn phase(&self) -> Phase {
        Phase::parse(&self.payload.phase).unwrap_or(Phase::Failed)
    }

    fn now(&self) -> f64 {
        self.ctx.clock.now()
    }

    fn require_phase(&self, allowed: &[Phase]) -> Result<()> {
        let current = self.phase();
        if allowed.contains(&current) {
            return Ok(());
        }
        Err(PlatformError::InvalidPhase {
            from: current.as_str().to_string(),
            to: String::new(),
        })
    }

    fn update(&mut self, mutate: impl FnOnce(&mut crate::journal::JournalPayload)) -> Result<()> {
        self.payload = self
            .journal
            .update(self.payload.generation, self.now(), mutate)?;
        Ok(())
    }

    fn update_or_mark_failed(&mut self, mutate: impl FnOnce(&mut crate::journal::JournalPayload)) {
        if let Err(err) = self.update(mutate) {
            // CAS/写盘失败时在内存镜像上标记 failed；调用方会拿到原始错误。
            self.payload.phase = Phase::Failed.as_str().to_string();
            self.payload
                .notes
                .push(format!("journal update failed: {err}"));
        }
    }

    /// 开始事务：fresh snapshot → PAC/WPD 校验 → journal `prepared`。
    ///
    /// # Errors
    /// 见 [`BeginPlan`] 校验与 [`PlatformError::PacConflict`] 等。
    pub fn begin(&mut self, plan: BeginPlan) -> Result<()> {
        // 全新事务（phase 为空）或上一个事务已终态才允许；prepared/applied/
        // active/stopping 中途再来一个 begin 属于编程错误。
        self.require_phase(&[Phase::Restored, Phase::ExternalChange, Phase::Failed])?;
        validate_takeover_request(
            &plan.expected.host,
            plan.socks_taken_over,
            plan.expected.socks_port,
            &plan.selected_services,
        )?;
        // 完整快照（两级）先于任何写。
        let snapshot = self.backend.read_snapshot()?;
        assert_no_pac_conflict(&snapshot, &plan.selected_services)?;
        let now = self.now();
        let owner = OwnerInfo {
            pid: std::process::id(),
            start_time: self.ctx.process.start_time(std::process::id()),
        };
        let socks_taken_over = plan.socks_taken_over;
        self.payload = self.journal.begin(JournalBegin {
            expected: plan.expected,
            selected_services: plan.selected_services,
            snapshot,
            owner,
            upstream: plan.upstream,
            socks_taken_over,
            children: plan.children,
            state_file: plan.state_file,
            now,
        })?;
        Ok(())
    }

    fn takeover_spec(&self) -> TakeoverSpec {
        let expected = &self.payload.expected;
        TakeoverSpec {
            listen_host: expected.host.clone(),
            listen_port: expected.http_port,
            socks: self.payload.expected_socks_port().map(|port| SocksTarget {
                host: BIND_HOST.to_string(),
                port,
            }),
        }
    }

    /// 逐服务 apply（§5.3.2 硬性顺序）。任一服务失败：
    /// 立刻恢复 `applyingService`，逆序恢复 `appliedServices`，跨服务继续、
    /// 汇总错误，`phase=failed`；回滚也不完整时保留 `applyingService`，
    /// 绝不宣称已恢复。
    ///
    /// # Errors
    /// phase 不对、journal 更新失败、apply 失败（含回滚报告）。
    pub fn apply(&mut self) -> Result<ApplyOutcome> {
        self.require_phase(&[Phase::Prepared])?;
        let spec = self.takeover_spec();
        let selected = self.payload.selected_services.clone();
        let mut applied: Vec<String> = Vec::new();
        for service in &selected {
            self.update(|payload| payload.applying_service = Some(service.clone()))?;
            if let Err(apply_error) = self.backend.apply(service, &spec) {
                // 失败服务本身可能已部分写入 → 一并回滚（plan §5.3.2）。
                let mut rollback_order = applied.clone();
                rollback_order.push(service.clone());
                rollback_order.reverse();
                let outcome = self.rollback_services(&rollback_order);
                let rollback = RollbackReport {
                    restored_services: outcome.restored_services.clone(),
                    errors: outcome.errors.clone(),
                    complete: outcome.errors.is_empty(),
                };
                let applying_kept = !rollback.complete;
                let original = apply_error.to_string();
                self.update_or_mark_failed(|payload| {
                    payload.phase = Phase::Failed.as_str().to_string();
                    payload.rollback = Some(rollback.clone());
                    if !applying_kept {
                        payload.applying_service = None;
                    }
                    payload.notes.push(format!("apply failed: {original}"));
                });
                if rollback.complete {
                    return Err(apply_error);
                }
                return Err(PlatformError::RollbackIncomplete(format!(
                    "{original}; rollback errors: {}",
                    rollback.errors.join("; ")
                )));
            }
            applied.push(service.clone());
            self.update(|payload| {
                payload.applying_service = None;
                payload.applied_services.push(service.clone());
            })?;
        }
        // 全部写完：抓取指纹（effective + 已写服务 config）→ phase=applied。
        let after = self.backend.read_snapshot()?;
        let fingerprint = AppliedFingerprint::capture(
            &after.active,
            &applied
                .iter()
                .filter_map(|name| {
                    after
                        .service(name)
                        .map(|service| (name.clone(), &service.config))
                })
                .collect::<Vec<_>>(),
        );
        self.update(|payload| {
            payload.phase = Phase::Applied.as_str().to_string();
            payload.applied_fingerprint = Some(fingerprint);
        })?;
        Ok(ApplyOutcome {
            applied_services: applied,
        })
    }

    /// 用快照恢复一批服务（回滚与恢复共用；跨服务继续、逐服务报错）。
    fn rollback_services(&self, order: &[String]) -> RestoreOutcome {
        let mut outcome = RestoreOutcome::default();
        for name in order {
            let Some(service) = self.payload.snapshot.service(name) else {
                continue;
            };
            let config = restore_config_or_off(&service.config);
            match self.backend.restore(name, &config) {
                Ok(()) => outcome.restored_services.push(name.clone()),
                Err(error) => outcome.errors.push(format!("{name}: {error}")),
            }
        }
        outcome
    }

    /// verify + 可选 startup probe → `phase=active`；失败 → CAS 回滚 → failed。
    ///
    /// # Errors
    /// phase 不对、verify 失败（已回滚）或 journal 写失败。
    pub fn activate(
        &mut self,
        startup_probe: Option<&dyn Fn() -> std::result::Result<(), String>>,
    ) -> Result<()> {
        self.require_phase(&[Phase::Applied])?;
        let expected = self.payload.expected.clone();
        let verify = self.backend.verify(&VerifyExpectation {
            host: expected.host.clone(),
            http_port: expected.http_port,
            socks_port: self.payload.expected_socks_port(),
        })?;
        let probe_result = startup_probe.map(|probe| probe());
        if verify.ok && probe_result.as_ref().is_none_or(std::result::Result::is_ok) {
            self.update(|payload| {
                payload.phase = Phase::Active.as_str().to_string();
                payload.notes.push("verified".into());
            })?;
            return Ok(());
        }
        // verify/probe 失败视同 apply 失败：回滚并 phase=failed。
        let mut detail = String::new();
        if !verify.ok {
            let eff_http = format_effective_scheme(&verify.active, "HTTP");
            let eff_https = format_effective_scheme(&verify.active, "HTTPS");
            detail.push_str(&format!(
                "verify http={} https={} socks={:?} (effective http={} https={})",
                verify.http, verify.https, verify.socks, eff_http, eff_https
            ));
        }
        if let Some(Err(probe_error)) = probe_result {
            if !detail.is_empty() {
                detail.push_str("; ");
            }
            detail.push_str(&format!("startup probe failed: {probe_error}"));
        }
        let order = self.restore_order();
        let outcome = self.rollback_services(&order);
        let rollback = RollbackReport {
            restored_services: outcome.restored_services.clone(),
            errors: outcome.errors.clone(),
            complete: outcome.errors.is_empty(),
        };
        self.update_or_mark_failed(|payload| {
            payload.phase = Phase::Failed.as_str().to_string();
            payload.rollback = Some(rollback.clone());
            payload.applying_service = None;
            payload.notes.push(format!("activate failed: {detail}"));
        });
        Err(PlatformError::VerifyFailed(detail))
    }

    /// 优雅停止的第一步：`phase=stopping`（保留 generation；watchdog 看到
    /// stopping 后等待 owner 完成，不得并发 restore）。
    ///
    /// # Errors
    /// phase 不对或 journal 写失败。
    pub fn begin_stop(&mut self) -> Result<()> {
        self.require_phase(&[Phase::Prepared, Phase::Applied, Phase::Active])?;
        self.update(|payload| {
            payload.phase = Phase::Stopping.as_str().to_string();
        })
    }

    /// 刷新活跃事务心跳（避免长运行期间被判定为 `HeartbeatStale`）。
    ///
    /// # Errors
    /// phase 不处于活跃态或 journal 写失败。
    pub fn heartbeat(&mut self) -> Result<()> {
        self.require_phase(&[Phase::Prepared, Phase::Applied, Phase::Active])?;
        let now = self.now();
        self.update(|payload| {
            payload.heartbeat_at = Some(now);
        })
    }

    /// restore 的服务顺序：applyingService 优先，appliedServices 逆序。
    fn restore_order(&self) -> Vec<String> {
        let mut order: Vec<String> = Vec::new();
        if let Some(applying) = &self.payload.applying_service {
            order.push(applying.clone());
        }
        let mut applied = self.payload.applied_services.clone();
        applied.reverse();
        for service in applied {
            if !order.contains(&service) {
                order.push(service);
            }
        }
        order
    }

    /// 当前 effective dictionary 是否仍指向我们（Python `is_ours`）。
    #[must_use]
    pub fn is_ours(&self, active: &JsonMap) -> bool {
        let port = self.payload.expected.http_port;
        (boolish(active.get("HTTPEnable"))
            && string_of(active.get("HTTPProxy")) == BIND_HOST
            && int_of(active.get("HTTPPort"), 0) == i64::from(port))
            || (boolish(active.get("HTTPSEnable"))
                && string_of(active.get("HTTPSProxy")) == BIND_HOST
                && int_of(active.get("HTTPSPort"), 0) == i64::from(port))
    }

    /// 外部变更检测（修复 Python 缺陷：HTTP/HTTPS/SOCKS 全部关闭也算变更）。
    #[must_use]
    pub fn external_change_detected(&self, active: &JsonMap) -> bool {
        let port = self.payload.expected.http_port;
        let http_ours = boolish(active.get("HTTPEnable"))
            && string_of(active.get("HTTPProxy")) == BIND_HOST
            && int_of(active.get("HTTPPort"), 0) == i64::from(port);
        let https_ours = boolish(active.get("HTTPSEnable"))
            && string_of(active.get("HTTPSProxy")) == BIND_HOST
            && int_of(active.get("HTTPSPort"), 0) == i64::from(port);
        let mut changed = !(http_ours || https_ours);
        if let Some(socks_port) = self.payload.expected_socks_port() {
            changed |= !(boolish(active.get("SOCKSEnable"))
                && string_of(active.get("SOCKSProxy")) == BIND_HOST
                && int_of(active.get("SOCKSPort"), 0) == i64::from(socks_port));
        }
        changed
    }

    /// 「当前 == lastAppliedSnapshot」守卫（Python `matches_applied`，
    /// 含 PAC/WPAD 事后启用视为外部变更）。
    #[must_use]
    pub fn matches_applied(&self, active: &JsonMap) -> bool {
        let port = self.payload.expected.http_port;
        let http = boolish(active.get("HTTPEnable"))
            && string_of(active.get("HTTPProxy")) == self.payload.expected.host
            && int_of(active.get("HTTPPort"), 0) == i64::from(port);
        let https = boolish(active.get("HTTPSEnable"))
            && string_of(active.get("HTTPSProxy")) == self.payload.expected.host
            && int_of(active.get("HTTPSPort"), 0) == i64::from(port);
        let mut all = http && https;
        if let Some(socks_port) = self.payload.expected_socks_port() {
            let socks = boolish(active.get("SOCKSEnable"))
                && string_of(active.get("SOCKSProxy")) == self.payload.expected.host
                && int_of(active.get("SOCKSPort"), 0) == i64::from(socks_port);
            all = all && socks;
        }
        all && !pac_or_wpad_enabled(active)
    }

    /// CAS restore（优雅停止的另一半；崩溃恢复走 [`crate::recover`]，
    /// 二者共用 [`restore_payload`]）。
    ///
    /// # Errors
    /// journal 读写失败。
    pub fn restore(&mut self) -> Result<RestoreOutcome> {
        let now = self.now();
        restore_payload(&mut self.payload, &self.journal, self.backend.as_ref(), now)
    }
}

/// CAS restore 的核心实现（事务与崩溃恢复共用；只信任持久化 payload）。
///
/// 流程：
/// 1. 读当前两级快照；
/// 2. 指纹 CAS：不等 → `external_change`、一个字都不写、让出所有权；
///    v1/无指纹 → `is_ours` / `external_change_detected` 保守分支；
/// 3. `prepared` 且无写入痕迹且不指向我们 → `nothing_to_restore`（restored）；
/// 4. 字段级 CAS 过滤后逐服务恢复（逆序；跨服务继续、汇总错误）；
/// 5. effective 对拍快照 → `proxyRestored`；全部成功 → `restored`，
///    否则 `failed`（回滚报告）。
///
/// # Errors
/// journal 读写失败。
pub fn restore_payload(
    payload: &mut crate::journal::JournalPayload,
    journal: &RecoveryJournal,
    backend: &dyn SystemProxyBackend,
    now: f64,
) -> Result<RestoreOutcome> {
    let mut outcome = RestoreOutcome::default();
    let generation = payload.generation;
    let current = backend.read_snapshot()?;
    let services_current: BTreeMap<String, JsonMap> = current
        .services
        .iter()
        .map(|service| (service.name.clone(), service.config.clone()))
        .collect();

    // -- 第 2 步：CAS 判定 -------------------------------------------------
    let phase = payload.phase.clone();
    let real_apply = matches!(phase.as_str(), "applied" | "active" | "stopping" | "failed")
        || payload.has_writes();
    let expected_port = payload.expected.http_port;
    let proxy = ProxyGuard {
        expected_port,
        socks_port: payload.expected_socks_port(),
    };
    if real_apply {
        if let Some(fingerprint) = payload.applied_fingerprint.clone() {
            if !fingerprint.matches_current(&current.active, &services_current) {
                let external = fingerprint.externally_changed_services(&services_current);
                outcome.external_change = true;
                outcome.external_services = external.clone();
                outcome.reason = "external_proxy_change_not_overwritten".into();
                *payload = journal.update(generation, now, |payload| {
                    payload.phase = Phase::ExternalChange.as_str().to_string();
                    payload.applying_service = None;
                    payload
                        .notes
                        .push(format!("external change in: {external:?}"));
                })?;
                return Ok(outcome);
            }
        } else if proxy.foreign(&current.active) {
            // v1/无指纹：保守分支——只有仍指向我们才允许恢复。
            outcome.external_change = true;
            outcome.reason = "external_proxy_change_not_overwritten".into();
            *payload = journal.update(generation, now, |payload| {
                payload.phase = Phase::ExternalChange.as_str().to_string();
                payload.applying_service = None;
                payload
                    .notes
                    .push("external change (no fingerprint)".into());
            })?;
            return Ok(outcome);
        }
    }

    // -- 第 3 步：nothing_to_restore ---------------------------------------
    // plan §5.3.3：prepared/stopping 且无写入痕迹且 !is_ours → 没有要回滚的东西。
    if matches!(phase.as_str(), "prepared" | "stopping")
        && !payload.has_writes()
        && !proxy.ours(&current.active)
    {
        *payload = journal.update(generation, now, |payload| {
            payload.phase = Phase::Restored.as_str().to_string();
            payload.applying_service = None;
            payload.notes.push("nothing_to_restore".into());
        })?;
        outcome.restored = true;
        outcome.proxy_restored = true;
        outcome.reason = "nothing_to_restore".into();
        return Ok(outcome);
    }

    // -- 第 4 步：逐服务恢复（字段级 CAS；跨服务继续） -----------------------
    let snapshot_services: BTreeMap<String, JsonMap> = payload
        .snapshot
        .services
        .iter()
        .map(|service| (service.name.clone(), service.config.clone()))
        .collect();
    let order: Vec<String> = {
        let mut order: Vec<String> = Vec::new();
        if let Some(applying) = &payload.applying_service {
            order.push(applying.clone());
        }
        let mut applied = payload.applied_services.clone();
        applied.reverse();
        for service in applied {
            if !order.contains(&service) {
                order.push(service);
            }
        }
        // prepared 且 has_writes 但 appliedServices 为空（崩溃在第一步写中）：
        // 按全部 selectedServices 恢复是幂等回滚（plan §5.3.6 保守规则）。
        if order.is_empty() && phase == "prepared" {
            order.extend(payload.selected_services.iter().cloned());
        }
        order
    };
    let mut restored: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut all_dropped: Vec<String> = Vec::new();
    for name in &order {
        let Some(recorded) = snapshot_services.get(name) else {
            continue;
        };
        let current_config = services_current.get(name).cloned().unwrap_or_default();
        // CAS 基线 = 我们当时写入的值（指纹优先，无指纹按 takeover 形状推导）；
        // 仍等于我们写入值的字段 → 投影为 snapshot 值写回；用户改过的字段剔除。
        let baseline = crate::restore::cas_baseline_for_service(
            payload
                .applied_fingerprint
                .as_ref()
                .and_then(|fingerprint| fingerprint.services.get(name)),
            recorded,
            &payload.expected.host,
            payload.expected.http_port,
            payload.expected_socks_port(),
        );
        let (filtered, dropped) = cas_filtered_config(&baseline, &current_config);
        all_dropped.extend(dropped.iter().map(|key| format!("{name}.{key}")));
        // 基线字段全被剔除 → 该服务已不属于我们，不再写。
        if filtered.is_empty() {
            outcome.external_services.push(name.clone());
            continue;
        }
        let config = crate::restore::project_to_snapshot(&filtered, recorded);
        match backend.restore(name, &config) {
            Ok(()) => restored.push(name.clone()),
            Err(error) => errors.push(format!("{name}: {error}")),
        }
    }
    outcome.errors = errors.clone();
    outcome.restored_services = restored.clone();

    // -- 第 5 步：验证 + 终态 ------------------------------------------------
    let active_after = backend.read_active()?;
    let proxy_restored =
        crate::fingerprint::effective_maps_equiv(&payload.snapshot.active, &active_after);
    outcome.restored = true;
    outcome.proxy_restored = proxy_restored;
    if errors.is_empty() && proxy_restored {
        *payload = journal.update(generation, now, |payload| {
            payload.phase = Phase::Restored.as_str().to_string();
            payload.applying_service = None;
            payload.rollback = Some(RollbackReport {
                restored_services: restored.clone(),
                errors: Vec::new(),
                complete: true,
            });
            if !all_dropped.is_empty() {
                payload
                    .notes
                    .push(format!("cas skipped user-modified fields: {all_dropped:?}"));
            }
            payload
                .notes
                .push(format!("verification ok={proxy_restored}"));
        })?;
    } else {
        *payload = journal.update(generation, now, |payload| {
            payload.phase = Phase::Failed.as_str().to_string();
            payload.applying_service = None;
            payload.rollback = Some(RollbackReport {
                restored_services: restored.clone(),
                errors: errors.clone(),
                complete: false,
            });
            payload
                .notes
                .push(format!("verification ok={proxy_restored}"));
        })?;
    }
    Ok(outcome)
}

fn format_effective_scheme(active: &JsonMap, prefix: &str) -> String {
    if !boolish(active.get(&format!("{prefix}Enable"))) {
        return "off".to_string();
    }
    let host = string_of(active.get(&format!("{prefix}Proxy")));
    let port = int_of(active.get(&format!("{prefix}Port")), 0);
    if host.is_empty() && port <= 0 {
        "on".to_string()
    } else {
        format!("{host}:{port}")
    }
}

/// 指向性判定的小助手（只依赖 expected 端口）。
struct ProxyGuard {
    expected_port: u16,
    socks_port: Option<u16>,
}

impl ProxyGuard {
    fn scheme_ours(&self, active: &JsonMap, prefix: &str, port: u16) -> bool {
        boolish(active.get(&format!("{prefix}Enable")))
            && string_of(active.get(&format!("{prefix}Proxy"))) == BIND_HOST
            && int_of(active.get(&format!("{prefix}Port")), 0) == i64::from(port)
    }

    /// Python `is_ours`：HTTP 或 HTTPS 指向我们。
    fn ours(&self, active: &JsonMap) -> bool {
        self.scheme_ours(active, "HTTP", self.expected_port)
            || self.scheme_ours(active, "HTTPS", self.expected_port)
    }

    /// 修复版 `external_change`：HTTP/HTTPS 都不指向我们（含全部关闭），
    /// 或被接管的 SOCKS 不指向我们 → 外部变更。
    fn foreign(&self, active: &JsonMap) -> bool {
        let mut changed = !self.ours(active);
        if let Some(socks_port) = self.socks_port {
            changed |= !self.scheme_ours(active, "SOCKS", socks_port);
        }
        changed
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::model::ServiceSnapshot;
    use crate::process::{FakeProcessControl, FakeProcessInfo};
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-platform-txn-plan-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn service(name: &str, index: usize, device: &str, config: JsonMap) -> ServiceSnapshot {
        ServiceSnapshot {
            name: name.to_string(),
            service_id: format!("svc-{index}"),
            device: device.to_string(),
            enabled: true,
            protocol_enabled: true,
            config,
        }
    }

    #[test]
    fn select_services_prefers_active_then_configured_then_all() {
        // active（enabled + device）优先。
        let snapshot = ProxySnapshot {
            services: vec![
                service("Wi-Fi", 0, "en0", JsonMap::new()),
                service("Ethernet", 1, "en1", JsonMap::new()),
            ],
            ..ProxySnapshot::default()
        };
        assert_eq!(
            select_takeover_services(&snapshot),
            vec!["Wi-Fi".to_string(), "Ethernet".to_string()]
        );

        // 无 active 设备 → 有持久化 config 的服务。
        let mut configured = JsonMap::new();
        configured.insert("HTTPEnable".into(), json!(0));
        let headless = ProxySnapshot {
            services: vec![
                service("Tailscale", 0, "", JsonMap::new()),
                service("CorpVPN", 1, "", configured),
            ],
            ..ProxySnapshot::default()
        };
        assert_eq!(
            select_takeover_services(&headless),
            vec!["CorpVPN".to_string()]
        );

        // 全空 → 全部名字兜底。
        let bare = ProxySnapshot {
            services: vec![service("USB-LAN", 0, "", JsonMap::new())],
            ..ProxySnapshot::default()
        };
        assert_eq!(select_takeover_services(&bare), vec!["USB-LAN".to_string()]);
        assert!(select_takeover_services(&ProxySnapshot::default()).is_empty());
    }

    #[test]
    fn select_services_includes_enabled_configured_vpn_alongside_physical() {
        let mut vpn_cfg = JsonMap::new();
        vpn_cfg.insert("HTTPPort".into(), json!(7890));
        let mut disabled_cfg = JsonMap::new();
        disabled_cfg.insert("HTTPPort".into(), json!(7890));
        let mut disabled_service = service("DisabledVPN", 2, "", disabled_cfg);
        disabled_service.enabled = false;
        let snapshot = ProxySnapshot {
            services: vec![
                service("Wi-Fi", 0, "en0", JsonMap::new()),
                service("Tailscale", 1, "", vpn_cfg),
                disabled_service,
                service("EmptyVirtual", 3, "", JsonMap::new()),
            ],
            ..ProxySnapshot::default()
        };
        assert_eq!(
            select_takeover_services(&snapshot),
            vec!["Wi-Fi".to_string(), "Tailscale".to_string()]
        );
    }

    #[test]
    fn validate_request_rejects_non_loopback_socks_and_empty_selection() {
        assert!(matches!(
            validate_takeover_request("0.0.0.0", false, None, &["Wi-Fi".into()]),
            Err(PlatformError::NotLoopback(_))
        ));
        assert!(matches!(
            validate_takeover_request(BIND_HOST, false, None, &[]),
            Err(PlatformError::NoServiceSelected)
        ));
        // socks 接管必须带非 0 端口。
        assert!(matches!(
            validate_takeover_request(BIND_HOST, true, None, &["Wi-Fi".into()]),
            Err(PlatformError::SocksNeedsPort)
        ));
        assert!(matches!(
            validate_takeover_request(BIND_HOST, true, Some(0), &["Wi-Fi".into()]),
            Err(PlatformError::SocksNeedsPort)
        ));
        assert!(
            validate_takeover_request(BIND_HOST, true, Some(18_083), &["Wi-Fi".into()]).is_ok()
        );
        assert!(validate_takeover_request("localhost", false, None, &["Wi-Fi".into()]).is_ok());
    }

    #[test]
    fn pac_conflict_is_reported_with_source_named() {
        let snapshot = ProxySnapshot {
            services: vec![service("Wi-Fi", 0, "en0", JsonMap::new())],
            ..ProxySnapshot::default()
        };

        // clean → Ok。
        assert!(assert_no_pac_conflict(&snapshot, &["Wi-Fi".into()]).is_ok());

        // effective 级 PAC → 拒绝。
        let mut pac_active = snapshot.clone();
        pac_active
            .active
            .insert("ProxyAutoConfigEnable".into(), json!(1));
        let err = assert_no_pac_conflict(&pac_active, &["Wi-Fi".into()]).unwrap_err();
        assert!(matches!(err, PlatformError::PacConflict(_)), "{err}");
        assert!(err.to_string().contains("effective route"));

        // effective 级 WPAD → 拒绝。
        let mut wpad_active = snapshot.clone();
        wpad_active
            .active
            .insert("ProxyAutoDiscoveryEnable".into(), json!(1));
        assert!(assert_no_pac_conflict(&wpad_active, &["Wi-Fi".into()]).is_err());

        // service 级 PAC → 拒绝并点名服务。
        let mut service_pac = snapshot;
        let mut config = JsonMap::new();
        config.insert("ProxyAutoConfigEnable".into(), json!(1));
        service_pac.services[0].config = config;
        let err = assert_no_pac_conflict(&service_pac, &["Wi-Fi".into()]).unwrap_err();
        assert!(
            err.to_string().contains("\"Wi-Fi\""),
            "service-level PAC must name the service: {err}"
        );
        // 未被选中的服务带 PAC 不阻塞（接管只写被选服务）。
        let mut config = JsonMap::new();
        config.insert("ProxyAutoConfigEnable".into(), json!(1));
        let other_pac = ProxySnapshot {
            services: vec![
                service("Ethernet", 1, "en1", config),
                service("Wi-Fi", 0, "en0", JsonMap::new()),
            ],
            ..ProxySnapshot::default()
        };
        assert!(
            assert_no_pac_conflict(&other_pac, &["Wi-Fi".into()]).is_ok(),
            "PAC on an unselected service must not block takeover"
        );
    }

    #[test]
    fn begin_rejects_plan_without_touching_backend_or_journal() {
        // begin 的纯校验前置：loopback/socks/服务非空/PAC 全走同一对函数。
        // 这里用 Fake backend 验证：校验失败时 read_snapshot 都不会被调用
        // 之外的任何写动词（Fake 的 calls 只记录写 verb）。
        let dir = temp_dir("plan-begin");
        let journal_path = dir.join("recovery.json");
        let backend = Arc::new(crate::fake::FakeSystemProxyBackend::new());
        let ctx = SystemContext {
            clock: Arc::new(FakeClock::new(100.0)),
            process: Arc::new(FakeProcessInfo::new()),
            control: Arc::new(FakeProcessControl::new()),
        };
        let mut tx =
            SystemProxyTransaction::open(journal_path.clone(), backend.clone(), ctx).unwrap();
        let mut plan = BeginPlan {
            expected: ExpectedProxy {
                host: "10.0.0.1".into(),
                http_port: 18_080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..BeginPlan::default()
        };
        assert!(matches!(
            tx.begin(plan.clone()),
            Err(PlatformError::NotLoopback(_))
        ));
        plan.expected.host = BIND_HOST.to_string();
        plan.selected_services = Vec::new();
        assert!(matches!(
            tx.begin(plan),
            Err(PlatformError::NoServiceSelected)
        ));
        assert!(
            backend.calls().is_empty(),
            "no write verbs: {:?}",
            backend.calls()
        );
        assert!(!journal_path.exists(), "journal must not be created");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn heartbeat_keeps_active_owner_fresh_across_ticks() {
        let dir = temp_dir("heartbeat-fresh");
        let journal_path = dir.join("recovery.json");
        let backend = Arc::new(crate::fake::FakeSystemProxyBackend::with_services(&[
            "Wi-Fi",
        ]));
        let clock = Arc::new(FakeClock::new(100.0));
        let proc_info = Arc::new(FakeProcessInfo::new());
        let pid = std::process::id();
        proc_info.alive(pid, 90.0);
        let ctx = SystemContext {
            clock: clock.clone(),
            process: proc_info.clone(),
            control: Arc::new(FakeProcessControl::new()),
        };
        let mut tx = SystemProxyTransaction::open(journal_path.clone(), backend, ctx).unwrap();
        tx.begin(BeginPlan {
            expected: ExpectedProxy {
                host: BIND_HOST.to_string(),
                http_port: 18_080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..BeginPlan::default()
        })
        .unwrap();
        tx.apply().unwrap();
        tx.activate(None).unwrap();

        clock.advance(8.0);
        tx.heartbeat().unwrap();
        clock.advance(8.0);
        // 总经过 16s（> 10s），因在 108s 续了心跳，仍为 OwnerAlive。
        assert_eq!(
            tx.journal().staleness(clock.as_ref(), proc_info.as_ref()),
            crate::journal::StaleReason::OwnerAlive
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
