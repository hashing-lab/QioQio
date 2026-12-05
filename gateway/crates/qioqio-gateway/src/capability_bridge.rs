//! Gateway 侧 Capability Loop Bridge trait（零循环依赖解耦 qioqio-daemon）。

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct CapabilityRequestMeta {
    pub host: String,
    pub path: String,
    pub method: String,
    pub agent_name: String,
    pub agent_stable_key: String,
    pub web_domain: String,
    pub origin_host: Option<String>,
    pub referer_host: Option<String>,
    pub enhance_header: bool,
    pub session_id: String,
}

#[derive(Debug, Clone)]
pub enum CapabilityBridgeDecision {
    Passthrough,
    Enhance {
        session_id: String,
        agent_id: Option<String>,
        site_domain: Option<String>,
        preamble: String,
    },
}

#[derive(Debug, Clone)]
pub struct CapabilityToolExecution {
    pub ok: bool,
    pub tool_name: String,
    pub output: Value,
    pub error: Option<String>,
    pub truncated: bool,
    pub duration_ms: u64,
}

pub trait CapabilityLoopBridge: Send + Sync {
    fn should_enhance(&self, meta: &CapabilityRequestMeta) -> CapabilityBridgeDecision;

    fn current_revision(&self) -> u64;

    fn session_delta_notice(&self, session_id: &str) -> Option<String>;

    /// 当前是否处于可增强的 `NormalRouting` 全局模式（用于多轮 Tool Loop 轮间热切换复核）。
    fn is_traffic_normal(&self) -> bool {
        true
    }

    /// Tool Loop 允许的最大轮数上限。
    fn max_tool_turns(&self) -> usize {
        10
    }

    fn execute_tool<'a>(
        &'a self,
        session_id: &'a str,
        agent_id: Option<&'a str>,
        site_domain: Option<&'a str>,
        tool_name: &'a str,
        arguments: Value,
    ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>>;

    /// 带取消信号的 Tool 执行入口（客户端断开时立即取消执行与审批等待）。
    fn execute_tool_cancellable<'a>(
        &'a self,
        session_id: &'a str,
        agent_id: Option<&'a str>,
        site_domain: Option<&'a str>,
        tool_name: &'a str,
        arguments: Value,
        _cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
        self.execute_tool(session_id, agent_id, site_domain, tool_name, arguments)
    }
}
