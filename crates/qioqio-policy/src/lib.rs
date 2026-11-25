//! qioqio-policy — QioQio 唯一策略评估器（Stage 9.1）。
//!
//! 纯数据、无 I/O：不做网络/文件系统副作用（时钟由调用方注入）。
//! 所有 pre-TLS / request / dry-run 决策出自 [`evaluator::PolicyEvaluator`]
//! 单一实现（ARCH §6「唯一决策器」）；frontend、MITM、Control API、CLI
//! 不得各自实现第二套规则。
//!
//! 模块：
//! - [`identity`]：AppIdentity/stableKey 优先级/applicationId；
//! - [`endpoints`]：内置 LLM endpoint 白名单 + 自定义，两阶段匹配，适配器能力表；
//! - [`rules`]：有序规则存储、default 合成、请求开始冻结快照；
//! - [`bypass`]：global/endpoint/app bypass 与 legacy 词表读取兼容；
//! - [`providers`]：Provider 元数据（无密钥）与路由期 fallback（只在提交上游前）；
//! - [`model_selection`]：manual > session > application > endpoint > default；
//! - [`glob`]：fnmatch 语义通配；
//! - [`defaults`]：编译期嵌入的内置默认资源。
//!
//! 刻意不实现：任务难度自动分类 / 自动模型选择（不属于 MVP）。
//! 未命中默认 keep（首次接触默认，ARCH §9）。

pub mod bypass;
pub mod custom_protocol;
pub mod defaults;
pub mod endpoints;
pub mod error;
pub mod evaluator;
pub mod failover;
pub mod glob;
pub mod identity;
pub mod model_selection;
pub mod providers;
pub mod routing_engine;
pub mod rules;

pub use bypass::{BypassConfig, LegacyPolicy};
pub use custom_protocol::{
    CUSTOM_PROTOCOL_SCHEMA, CustomFilePolicy, CustomOperationKind, CustomPreambleMode,
    CustomProtocolDocument, CustomProtocolMatch, CustomProtocolOperation, CustomProtocolRegistry,
    CustomProtocolSpec, CustomRequestMapping, CustomResponseMapping, CustomSafetyPolicy,
    CustomStreamingMode, CustomUsageMapping,
};
pub use endpoints::{EndpointDocument, EndpointMatch, EndpointRegistry, EndpointRule};
pub use error::PolicyError;
pub use evaluator::{EvaluateInput, PolicyEvaluator};
pub use identity::{AppIdentity, app_from_stable_key};
pub use model_selection::{
    ChooseInput, ModelEntry, ModelSelection, ModelSelectionStrategy, ModelsDocument,
    SelectionSource,
};
pub use providers::{
    InMemoryKeyStore, KeyStore, KeyStoreHandle, ProviderMeta, ProviderRegistry, ProvidersDocument,
    RouteTarget,
};
pub use rules::{
    FrozenPolicy, OrderedRuleStore, RoutingRule, RulePatch, RuleUpdate, RulesDocument,
};
