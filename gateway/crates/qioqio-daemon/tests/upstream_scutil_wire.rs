//! t-upstream-scutil 集成：`ServeOptions.scutil_proxy` 注入点端到端接线
//! （supervisor `auto` 分支 → `resolve_auto_upstream` → 显式路由 /
//! 失败安全回退 Direct + `upstream_auto_resolved_direct` 告警诊断）。
//!
//! 硬边界（同全部 daemon 集成测试）：scutil 一律经注入桩（固定字符串/
//! 错误），**零真实 scutil 子进程**；临时 QIOQIO_HOME + ephemeral 端口；
//! 只读观察 `runtime.diagnostics`（公开字段），绝不触碰系统设置。

mod support;

use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::DiagnosticEvent;
use qioqio_gateway_daemon::upstream_auto::{AutoUpstreamReject, ScutilProxyReader};

use support::{cleanup, temp_home};

/// 固定输出/错误桩（绝不 spawn 真实 scutil）。
struct FixedReader(std::result::Result<String, AutoUpstreamReject>);

impl ScutilProxyReader for FixedReader {
    fn proxy_output(&self) -> std::result::Result<String, AutoUpstreamReject> {
        self.0.clone()
    }
}

/// 形如 `scutil --proxy` 的固定输出。
fn scutil_output(host: &str, port: &str, https_enable: &str, pac: &str) -> String {
    format!(
        "<dictionary> {{\n  HTTPSEnable : {https_enable}\n  HTTPSPort : {port}\n  HTTPSProxy : {host}\n  ProxyAutoConfigEnable : {pac}\n}}\n"
    )
}

/// 注入桩启动 → 优雅关机 → 返回全部诊断事件（只读观察）。
async fn boot_with_stub(tag: &str, stub: FixedReader) -> Vec<DiagnosticEvent> {
    let home = temp_home(tag);
    let mut options = support::test_options(&home);
    options.scutil_proxy = Some(Arc::new(stub));
    let started = qioqio_gateway_daemon::start_runtime(options)
        .await
        .expect("daemon start");
    let runtime = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());
    runtime.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("graceful stop within 10s");
    let events = runtime.diagnostics.query(256, None);
    cleanup(&home);
    events
}

/// 缺省 test_options（不注入 scutil 桩）启动 → 关机 → 诊断事件。
async fn boot_default(tag: &str) -> Vec<DiagnosticEvent> {
    let home = temp_home(tag);
    let options = support::test_options(&home);
    let started = qioqio_gateway_daemon::start_runtime(options)
        .await
        .expect("daemon start");
    let runtime = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());
    runtime.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("graceful stop within 10s");
    let events = runtime.diagnostics.query(256, None);
    cleanup(&home);
    events
}

/// 筛出 auto 回退告警事件（title 锚定，不依赖完整文案）。
fn auto_direct_incidents(events: &[DiagnosticEvent]) -> Vec<&DiagnosticEvent> {
    events
        .iter()
        .filter(|event| event.title.contains("resolved to direct"))
        .collect()
}

#[tokio::test]
async fn injected_disabled_output_falls_back_with_direct_warn() {
    // HTTPSEnable=0（系统代理关）→ 如实回退 direct + 告警诊断
    // （metadata-only 原因进 detail；daemon 照常起，绝不失败启动）。
    let events = boot_with_stub(
        "scutil-disabled",
        FixedReader(Ok(scutil_output("127.0.0.1", "7890", "0", "0"))),
    )
    .await;
    let incidents = auto_direct_incidents(&events);
    assert_eq!(incidents.len(), 1, "exactly one fallback: {events:?}");
    let reason = incidents[0]
        .detail
        .as_deref()
        .expect("detail carries reason");
    assert!(
        reason.contains("HTTPSEnable != 1"),
        "disabled reason must be honest: {reason}"
    );
}

#[tokio::test]
async fn injected_pac_output_falls_back_with_reason_detail() {
    // PAC 启用 → 静态解析被拒 → 回退 direct（daemon 照常起）。
    let events = boot_with_stub(
        "scutil-pac",
        FixedReader(Ok(scutil_output("127.0.0.1", "7890", "1", "1"))),
    )
    .await;
    let incidents = auto_direct_incidents(&events);
    assert_eq!(incidents.len(), 1, "exactly one fallback: {events:?}");
    let reason = incidents[0]
        .detail
        .as_deref()
        .expect("detail carries reason");
    assert!(
        reason.contains("PAC enabled"),
        "pac reason must be honest: {reason}"
    );
}

#[tokio::test]
async fn injected_valid_output_resolves_without_direct_fallback() {
    // HTTPSEnable=1 + 127.0.0.1:7890（用户真实上游形状）→ 成功解析，
    // 绝不产生回退告警（路由映射 Http 由单测覆盖；这里证明注入链生效）。
    let events = boot_with_stub(
        "scutil-valid",
        FixedReader(Ok(scutil_output("127.0.0.1", "7890", "1", "0"))),
    )
    .await;
    let incidents = auto_direct_incidents(&events);
    assert!(
        incidents.is_empty(),
        "valid stub output must not fall back to direct: {incidents:?}"
    );
}

#[tokio::test]
async fn default_test_options_skip_real_scutil_with_unavailable_reason() {
    // 缺省（不注入）+ ephemeral 测试路径 → 短路为 NoScutilReader：回退告警
    // 的原因串必须如实暴露「测试路径跳过 scutil」（证明零真实 scutil 子进程，
    // 而非静默假装读过）。
    let events = boot_default("scutil-default").await;
    let incidents = auto_direct_incidents(&events);
    assert_eq!(
        incidents.len(),
        1,
        "exactly one fallback incident: {events:?}"
    );
    let reason = incidents[0]
        .detail
        .as_deref()
        .expect("detail carries reason");
    assert!(
        reason.contains("ephemeral test path"),
        "unavailable reason must reveal the test-path skip: {reason}"
    );
}
