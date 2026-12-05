//! 契约版本常量（docs/implementation/00-api-contract.md §0）。
//!
//! 每个 JSON 响应体顶层携带 `contractVersion`；HTTP 头携带
//! `X-QioQio-Contract: 1`（头的实际写入由 daemon 负责，这里只定义常量）。

/// 契约版本。破坏性变更必须升版本并新增 URL（旧 URL 保留过渡期）。
pub const CONTRACT_VERSION: u32 = 1;

/// 携带契约版本的响应头名。
pub const CONTRACT_HEADER: &str = "X-QioQio-Contract";

/// 响应头取值（与 [`CONTRACT_VERSION`] 一致的字符串形式）。
pub const CONTRACT_HEADER_VALUE: &str = "1";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_value_matches_contract_version() {
        assert_eq!(CONTRACT_VERSION, 1);
        assert_eq!(CONTRACT_HEADER_VALUE, CONTRACT_VERSION.to_string());
        assert_eq!(CONTRACT_HEADER, "X-QioQio-Contract");
    }
}
