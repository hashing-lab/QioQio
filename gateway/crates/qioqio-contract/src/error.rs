//! 统一错误信封（docs/implementation/00-api-contract.md §0）。
//!
//! ```json
//! { "error": "machine_code", "detail": "可选人类可读说明", "contractVersion": 1 }
//! ```
//!
//! HTTP 400/404/409/500；409 专用于端口冲突 / 外部变更等状态冲突。
//! `error` 是机器码（稳定标识符，供 UI/CLI 分支），`detail` 是给人看的说明，
//! 绝不携带 prompt、Authorization、API Key、Cookie 或完整请求体。

use serde::{Deserialize, Serialize};

use crate::version::CONTRACT_VERSION;

/// 已知机器码（开放集合；未列出的仍可用 [`ApiError::new`] 携带）。
pub mod codes {
    /// 非法 PATCH /api/config（字段校验失败）。
    pub const INVALID_CONFIG: &str = "invalid_config";
    /// 端口冲突或需要重启的配置变更。
    pub const RESTART_REQUIRED: &str = "restart_required";
    /// launch 端口池耗尽（00-port-map.md §5）。
    pub const LAUNCH_POOL_EXHAUSTED: &str = "launch_pool_exhausted";
    /// 内置 endpoint 不允许删除（契约 §3.5）。
    pub const BUILTIN_ENDPOINT: &str = "builtin_endpoint";
    /// 配置文件损坏（读端点只读，返回 503，绝不写盘）。
    pub const CONFIG_INVALID: &str = "config_invalid";
    /// onboarding backup 在 active 状态被拒绝（plan §5.9）。
    pub const BACKUP_REQUIRES_SERVICES_ONLY: &str = "backup_requires_services_only";
    /// system_proxy ingress 开启但服务未运行（plan §5.9）。
    pub const SERVICES_NOT_RUNNING: &str = "services_not_running";
    /// takeover dry-run 预检：effective 或被选服务的持久化 config 启用
    /// PAC/WPAD → 拒绝接管（stage-5 §A；绝不静默禁用 PAC）。
    pub const PAC_CONFLICT: &str = "pac_conflict";
    /// system proxy 事务状态冲突：已有未终态事务（本进程槽内持有或 journal
    /// 遗留，owner pid 见 detail）或 phase 流转非法（plan §5.3；须先恢复/
    /// 清理 journal，绝不并发接管）。
    pub const TRANSACTION_CONFLICT: &str = "transaction_conflict";
    /// launch allowlist 未命中（fail-closed，plan §5.9）。
    pub const LAUNCH_NOT_ALLOWED: &str = "launch_not_allowed";
    /// scproxy helper 未构建（读端点不触发编译，plan §5.9）。
    pub const HELPER_NOT_BUILT: &str = "helper_not_built";
    /// 资源不存在。
    pub const NOT_FOUND: &str = "not_found";
    /// 请求非法。
    pub const BAD_REQUEST: &str = "bad_request";
    /// 认证失败。
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// 不支持的操作 / 适配器。
    pub const NOT_IMPLEMENTED: &str = "not_implemented";
    /// 内部错误。
    pub const INTERNAL: &str = "internal";
    /// 适配器不支持（unsupported adapter 明确报错，契约 §2）。
    pub const UNSUPPORTED_ADAPTER: &str = "unsupported_adapter";
}

/// 统一错误信封。字段名与契约 §0 / UI `ApiErrorBody` 对齐。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    /// 机器码（如 `invalid_config` / `not_found`）。
    pub error: String,
    /// 可选人类可读 detail；绝不包含敏感材料。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 契约版本，恒为 [`CONTRACT_VERSION`]。
    #[serde(default = "default_contract_version")]
    pub contract_version: u32,
}

fn default_contract_version() -> u32 {
    CONTRACT_VERSION
}

impl ApiError {
    /// 以机器码构造错误信封。
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            error: code.into(),
            detail: None,
            contract_version: CONTRACT_VERSION,
        }
    }

    /// 附加 detail。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// 便捷构造：`not_found`。
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(codes::NOT_FOUND).with_detail(detail)
    }

    /// 便捷构造：`bad_request`。
    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(codes::BAD_REQUEST).with_detail(detail)
    }

    /// 建议的 HTTP 状态码（契约 §0：400/404/409/500）。
    pub fn http_status(&self) -> u16 {
        match self.error.as_str() {
            codes::NOT_FOUND => 404,
            codes::RESTART_REQUIRED
            | codes::LAUNCH_POOL_EXHAUSTED
            | codes::BUILTIN_ENDPOINT
            | codes::BACKUP_REQUIRES_SERVICES_ONLY
            | codes::SERVICES_NOT_RUNNING
            | codes::PAC_CONFLICT
            | codes::TRANSACTION_CONFLICT
            | codes::LAUNCH_NOT_ALLOWED
            | codes::HELPER_NOT_BUILT => 409,
            codes::CONFIG_INVALID => 503,
            codes::UNAUTHORIZED => 401,
            codes::INTERNAL => 500,
            _ => 400,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{}: {}", self.error, detail),
            None => write!(f, "{}", self.error),
        }
    }
}

impl std::error::Error for ApiError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_exact_contract_shape() {
        let body = ApiError::new("not_found").with_detail("no such rule");
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["error"], "not_found");
        assert_eq!(json["detail"], "no such rule");
        assert_eq!(json["contractVersion"], 1);
        // 反序列化：省略 contractVersion 时默认为 1。
        let parsed: ApiError = serde_json::from_value(serde_json::json!({"error": "x"})).unwrap();
        assert_eq!(parsed.contract_version, 1);
        assert_eq!(parsed.detail, None);
    }

    #[test]
    fn detail_absent_when_none() {
        let json = serde_json::to_value(ApiError::new("bad_request")).unwrap();
        assert!(json.get("detail").is_none());
    }

    #[test]
    fn http_status_mapping() {
        assert_eq!(ApiError::new(codes::NOT_FOUND).http_status(), 404);
        assert_eq!(ApiError::new(codes::RESTART_REQUIRED).http_status(), 409);
        assert_eq!(ApiError::new(codes::CONFIG_INVALID).http_status(), 503);
        assert_eq!(ApiError::new(codes::INVALID_CONFIG).http_status(), 400);
        assert_eq!(ApiError::new(codes::INTERNAL).http_status(), 500);
    }

    #[test]
    fn pac_conflict_maps_to_409() {
        // takeover dry-run 的 PAC/WPAD 拒绝是状态冲突（409），不是请求格式错。
        assert_eq!(ApiError::new(codes::PAC_CONFLICT).http_status(), 409);
        let body =
            ApiError::new(codes::PAC_CONFLICT).with_detail("PAC or auto proxy discovery is active");
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["error"], "pac_conflict");
    }

    #[test]
    fn transaction_conflict_maps_to_409() {
        // 正式 apply 链的状态冲突（journal 文件锁被持有 / 未终态事务 / phase
        // 流转非法）：状态冲突（409），不是请求格式错，也绝不谎称已接管。
        assert_eq!(
            ApiError::new(codes::TRANSACTION_CONFLICT).http_status(),
            409
        );
        let body = ApiError::new(codes::TRANSACTION_CONFLICT)
            .with_detail("active transaction exists (owner pid 42)");
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["error"], "transaction_conflict");
        assert_eq!(json["detail"], "active transaction exists (owner pid 42)");
    }
}
