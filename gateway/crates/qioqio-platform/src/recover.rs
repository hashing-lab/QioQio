//! Stale journal 的崩溃恢复（recovery.py `recover_journal` 的 v2 版）。
//!
//! 行为基准：
//! - archive/python-legacy/router/recovery.py:196-274（恢复顺序、
//!   external_change 让出、restored 终态）；
//! - plan §5.3.3 `can_restore` 的 CasResult 决策（Terminal / OwnerAlive /
//!   NothingToRestore / ExternalChange / Restore）；
//! - plan §5.3.6 v1 保守恢复（`JournalPayload::from_value` 已升级形状）。
//!
//! 关键不变量：
//! - 恢复只从持久化 journal 读取，不依赖内存；
//! - 外部修改绝不覆盖：指纹不等 / 系统代理不再指向我们 → `external_change`，
//!   让出所有权；
//! - children 清理必须 pid + start time 双核对，PID 复用绝不误杀。

use std::sync::Arc;

use crate::backend::SystemProxyBackend;
use crate::error::Result;
use crate::journal::{RecoveryJournal, StaleReason};
use crate::transaction::{Phase, RestoreOutcome, SystemContext, restore_payload};

/// 恢复选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RecoveryOptions {
    /// `force` 只跳过「owner 存活」判断，绝不跳过指纹 CAS（plan §5.3.3）。
    pub force: bool,
}

/// 恢复报告（供日志/UI；只含元数据）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecoveryReport {
    pub recovered: bool,
    pub reason: String,
    pub phase_before: Option<Phase>,
    pub external_change: bool,
    pub proxy_restored: bool,
    pub restored_services: Vec<String>,
    pub errors: Vec<String>,
    /// 已 SIGTERM 的子进程（经 pid+start time 核对）。
    pub terminated_children: Vec<u32>,
    /// 因 PID 复用/非 owned/自身而跳过的子进程。
    pub skipped_children: Vec<(String, String)>,
}

/// 恢复 stale journal。
///
/// 调用方：daemon 启动（NET-3，先于 fresh snapshot / upstream 解析）、CLI
/// `qioqio recover`、watchdog（owner 死亡分支）。函数自身持锁语义：调用前
/// 不需要已有 [`crate::journal::JournalLock`]（恢复是短暂动作，直接更新
/// journal；并发保护由 generation CAS 提供）。
///
/// # Errors
/// journal 损坏（`JournalCorrupt`）或读写失败。
pub fn recover_journal(
    journal: &RecoveryJournal,
    backend: Arc<dyn SystemProxyBackend>,
    ctx: &SystemContext,
    options: RecoveryOptions,
) -> Result<RecoveryReport> {
    let now = ctx.clock.now();
    let Some(mut payload) = journal.load(now)? else {
        return Ok(RecoveryReport {
            recovered: false,
            reason: "no_journal".into(),
            ..RecoveryReport::default()
        });
    };
    let phase_before = Phase::parse(&payload.phase);
    let mut report = RecoveryReport {
        phase_before,
        ..RecoveryReport::default()
    };

    // 终态：恢复程序不应动作（recovery.py:213-215）。
    if payload.is_terminal() {
        report.recovered = false;
        report.reason = format!("phase_{}", payload.phase);
        return Ok(report);
    }

    // stale 判定：force 只跳过 owner 存活，不跳过其他分支。
    let stale = journal.staleness(ctx.clock.as_ref(), ctx.process.as_ref());
    if !options.force && stale == StaleReason::OwnerAlive {
        report.recovered = false;
        report.reason = "owner_alive".into();
        return Ok(report);
    }

    // CAS restore（共享实现；判断外部修改/NothingToRestore 的逻辑一致）。
    let outcome: RestoreOutcome =
        restore_payload(&mut payload, journal, backend.as_ref(), ctx.clock.now())?;
    report.external_change = outcome.external_change;
    report.proxy_restored = outcome.proxy_restored;
    report.restored_services = outcome.restored_services.clone();
    report.errors = outcome.errors.clone();
    if outcome.external_change {
        report.recovered = false;
        report.reason = "external_proxy_change_not_overwritten".into();
    } else if outcome.restored {
        report.recovered = true;
        report.reason = outcome.reason.clone();
    } else {
        report.recovered = false;
        report.reason = "restore_failed".into();
    }

    // children 清理：只终止「pid + start time 双核对通过且 owned」的子进程。
    cleanup_children(&payload, ctx, &mut report);
    Ok(report)
}

/// children 清理：pid + start time 双核对，PID 复用绝不误杀。
fn cleanup_children(
    payload: &crate::journal::JournalPayload,
    ctx: &SystemContext,
    report: &mut RecoveryReport,
) {
    let self_pid = std::process::id();
    for (name, child) in &payload.children {
        if !child.owned || child.pid == 0 || child.pid == self_pid {
            report
                .skipped_children
                .push((name.clone(), "not_owned_or_self".into()));
            continue;
        }
        if !ctx.process.is_alive(child.pid) {
            report
                .skipped_children
                .push((name.clone(), "not_alive".into()));
            continue;
        }
        if !ctx.process.matches_start_time(child.pid, child.start_time) {
            // PID 被复用：绝不能对新进程发信号。
            report
                .skipped_children
                .push((name.clone(), "pid_reused".into()));
            continue;
        }
        match ctx.control.terminate(child.pid) {
            Ok(()) => report.terminated_children.push(child.pid),
            Err(error) => report.errors.push(format!("{name}: terminate: {error}")),
        }
    }
}

/// 供 daemon/watchdog 读取的 owner 存活判定（journal + 心跳 + pid 三合一）。
#[must_use]
pub fn owner_alive(journal: &RecoveryJournal, ctx: &SystemContext) -> bool {
    journal.owner_alive(ctx.clock.as_ref(), ctx.process.as_ref())
}
