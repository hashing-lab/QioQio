# 阶段 03 实施总结：Provider、Model 目录与官方订阅账号管理

## 1. 完成的核心能力

### 1.1 契约与策略层（`qioqio-contract` / `qioqio-policy` / `qioqio-gateway`）
- [crates/qioqio-contract/src/api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs):
  - 扩展 `ProviderConfig`（`authType`、`configSource`、`lastError`、`discoveredModels`、`createdAt`、`updatedAt`）与 `ProviderTestResult`（`discoveredModels`）。
  - 扩展 `Model` 并新增 `ProviderModelEntry`、`ModelCapabilities`，支持**同逻辑模型 ID 挂载多个 Provider**（各自独立上下文、输入/输出/缓存单价、来源、`priceVerified` 与已验证能力标记）。
  - 新增官方订阅账号契约：`SubscriptionAuthMethod`（仅 `oauth_pkce` 与 `device_auth`）、`SubscriptionAuthStatus`（含 `reauth_required`）、`SubscriptionQuota`（默认 `known = false`，无法读取时不伪造额度）、`SubscriptionAccount` 与 `DeviceAuthStartResponse`。
- [crates/qioqio-policy/src/providers.rs](file:///Volumes/data/git/qioqio/crates/qioqio-policy/src/providers.rs): 扩展 `ProviderMeta` 与 `patch_in_place` 原位更新能力。
- [crates/qioqio-gateway/src/llm/mod.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/llm/mod.rs): 新增 `LlmGateway::update_selection`，使 `PUT /api/models` 写盘后热同步至数据面。

### 1.2 Daemon 存储、探测与 Control API（`qioqio-daemon`）
- [crates/qioqio-daemon/src/providers.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/providers.rs):
  - `KeychainKeyStore` + `ScopedCredentialReader`：API Key 仅存于 Keychain，`<home>/config/providers.json` 与 `key-meta.json` 绝不写入密钥明文，且禁止跨 Provider 越权读取凭据。
  - `probe_provider`：复用 `UpstreamTls` 强制系统根证书与主机名校验执行真实 HTTP/HTTPS `/v1/models`（或 Anthropic/Gemini 对应端点）探测并提取模型列表，任何错误均经过 `scrub_secrets` 脱敏。
  - `delete_provider`：存在 `RuleAction::Route` 引用且未传 `?force=true` 时返回 409 `provider_in_use`；传 `?force=true` 时自动迁移至安全 fallback 或降级为 `keep`，消除悬空引用。
- [crates/qioqio-daemon/src/models.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/models.rs): 分离管理 `<home>/config/models-catalog.json` 与 `models.json`，支持同模型多 Provider 合并与 `Unknown` 诚实标注。
- [crates/qioqio-daemon/src/subscriptions.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/subscriptions.rs): 官方 OAuth 2.0 PKCE（含 S256 与 CSRF `state` 校验）及 RFC 8628 Device Authorization 流程；Token 独立存储于 `QioQio.SubscriptionTokens` Keychain 命名空间；刷新遇 `invalid_grant`（400/401）精准转为 `reauth_required`；不支持任何客户端逆向或 Cookie 窃取。
- [crates/qioqio-daemon/src/control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 与 [crates/qioqio-daemon/src/supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs): 全量接线上述 REST 端点与 SSE 变更通知，拒绝在创建/更新接口传入明文 `key` / `accessToken` / `refreshToken`。

### 1.3 前端 UI 与 Store（`app/`）
- [app/src/lib/api/schema.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/schema.ts)、[app/src/data/types.ts](file:///Volumes/data/git/qioqio/app/src/data/types.ts)、[app/src/lib/api/client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts)、[app/src/store/serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts)、[app/src/store/useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts)、[app/src/pages/Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx):
  - Provider 详情增加「探测与发现模型」、认证方式/配置来源/错误/已发现模型列表，以及删除触发 409 `provider_in_use` 时的强制迁移确认交互；
  - Models 页移除 Stage 03 占位横幅，展示同 ID 多 Provider 维度的上下文、定价与仅在 `verified=true` 时展示的能力标签（未知一律显示 `Unknown`），提供「添加 / 绑定模型」与删除操作，并修复单体更新覆盖全表的隐患；
  - Subscriptions 页完整接入官方 OAuth PKCE / Device Auth 账号创建、授权发起/兑换、Token 刷新、额度 `Unknown` 诚实展示与删号清理。

## 2. 验证结果
- Rust Lint：`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` —— 通过（0 错误，无新 clippy 警告）。
- Rust 测试：`RUSTC_WRAPPER= cargo test --workspace --offline` —— **659 passed; 0 failed; 1 ignored**（`manual_real_machine_probe`，需人工在本机验证 Redirector app）；新增 `stage03_provider_model_subscription_end_to_end` 覆盖 Keychain 隔离、本地 Loopback `/v1/models` 探测、401 脱敏、409 悬空防护与 `?force=true` 迁移、同模型多 Provider 与 Unknown 诚实性、OAuth PKCE CSRF 防护、Device Auth 与 `invalid_grant -> reauth_required`。
- 前端校验（`app/`）：
  - `bun test` —— **10 pass; 0 fail**（32 expects）
  - `./node_modules/.bin/tsc --noEmit` —— **0 错误**
  - `pnpm build` —— **构建成功**（Vite 产物正常生成）
