//! 内置默认资源（编译期嵌入；运行时不依赖仓库 `config/`，plan §9.0）。
//!
//! 单一物理副本：golden fixtures（`tests/fixtures/*.json`，字节等同
//! archive/python-legacy/config/*.json）在编译期 include 进来。
//! 文件缺失不可能静默 fail-open（include_str! 是编译期检查）。

use crate::bypass::BypassConfig;
use crate::endpoints::EndpointRegistry;
use crate::model_selection::ModelSelectionStrategy;
use crate::providers::ProviderRegistry;

/// 内置 endpoint 白名单（6 条：5 enabled + 1 disabled 示例）。
pub const ENDPOINTS_JSON: &str = include_str!("../tests/fixtures/endpoints.json");

/// 内置 bypass 默认（github/npm/pypi/ubuntu/apple + anthropic 元数据路径）。
pub const POLICY_JSON: &str = include_str!("../tests/fixtures/policy.json");

/// 内置模型选择默认（mock 目录 + endpoint 覆盖）。
pub const MODELS_JSON: &str = include_str!("../tests/fixtures/models.json");

/// 内置 endpoint id（`custom=false` 判定来源；endpoints.json §1.7）。
pub const BUILTIN_ENDPOINT_IDS: &[&str] = &[
    "openai-responses",
    "openai-chat",
    "anthropic-messages",
    "anthropic-messages-bigmodel",
    "openai-codex-backend",
    "gemini-generate",
    "custom-openai-compatible-example",
];

/// 内置 endpoint 注册表。
pub fn builtin_registry() -> EndpointRegistry {
    EndpointRegistry::builtin()
}

/// 内置 bypass 配置。
pub fn builtin_bypass() -> BypassConfig {
    BypassConfig::builtin()
}

/// 内置模型选择。
pub fn builtin_models() -> ModelSelectionStrategy {
    ModelSelectionStrategy::builtin()
}

/// 内置 provider 注册表（mock → 本地 gateway）。
pub fn builtin_providers() -> ProviderRegistry {
    ProviderRegistry::with_defaults()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_ids_match_fixture() {
        let registry = builtin_registry();
        let ids: Vec<&str> = registry.endpoints().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), BUILTIN_ENDPOINT_IDS.len());
        for id in BUILTIN_ENDPOINT_IDS {
            assert!(ids.contains(id), "missing builtin endpoint {id}");
        }
    }

    #[test]
    fn custom_example_is_disabled() {
        // custom-openai-compatible-example：内置但 enabled=false（§9.0 交付清单）。
        let registry = builtin_registry();
        let custom = registry
            .endpoints()
            .iter()
            .find(|e| e.id == "custom-openai-compatible-example")
            .expect("custom example present");
        assert!(!custom.enabled);
        assert_eq!(registry.builtin_ids().len(), 7);
        assert!(registry.to_contract().iter().all(|e| !e.custom));
    }

    #[test]
    fn builtin_endpoint_counts() {
        let registry = builtin_registry();
        assert_eq!(registry.endpoints().iter().filter(|e| e.enabled).count(), 6);
    }
}
