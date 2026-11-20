//! qioqio-capture：把本机发往 LLM 网关的流量捕获成结构化事件。
//!
//! 对应 Python MVP 的 `capture/` 模块。骨架阶段只定义接口形状，
//! 具体后端（透明捕获 / 系统代理 / 环境变量注入）后续填充。

use qioqio_core::Result;

/// 单条捕获记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureEvent {
    /// 发起请求的进程 ID（尽力归属，见 MVP 结论：socket→PID 是 best-effort）。
    pub pid: Option<u32>,
    /// 上游主机，例如 `api.anthropic.com`。
    pub host: String,
    /// 请求大小（字节）。
    pub request_bytes: u64,
}

/// 捕获会话句柄；drop 即停止。
#[derive(Debug)]
pub struct CaptureHandle {
    started: bool,
}

impl CaptureHandle {
    pub fn is_running(&self) -> bool {
        self.started
    }
}

/// 启动捕获。骨架阶段返回一个占位句柄。
pub fn start(loopback: bool) -> Result<CaptureHandle> {
    // TODO: 接入真实捕获后端（TUN / 代理 / env 注入）后在此初始化。
    let _ = loopback;
    Ok(CaptureHandle { started: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_reports_running() {
        let handle = start(false).unwrap();
        assert!(handle.is_running());
    }
}
