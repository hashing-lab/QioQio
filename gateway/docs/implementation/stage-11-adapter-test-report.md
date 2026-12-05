# Stage 11 — Magpie 适配器审计与第一批原生 Rust 订阅适配器测试报告

> **完成日期**：2026-11-24  
> **对照参考仓库**：`/Volumes/data/git/magpie`（全程只读，零修改，零子进程/Go 运行时耦合）  
> **完整盘点矩阵**：[magpie-adapter-porting-matrix.md](file:///Volumes/data/git/qioqio/docs/implementation/magpie-adapter-porting-matrix.md)

---

## 1. 许可证审计与架构原则

- **Magpie 许可证核查**：`/Volumes/data/git/magpie` 根 `LICENSE` 为 **MIT License（`Copyright (c) 2026 yetone`）**。QioQio 所有迁移适配器均在遵循 MIT 归属与条款约束的前提下，基于 QioQio 原生 Rust 架构重新设计实现，未复制不兼容第三方代码或 Magpie Go 运行时结构。
- **架构边界清晰**：
  - 认证、刷新、模型发现与额度查询封装在 [adapters/mod.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/adapters/mod.rs) 的 `SubscriptionAdapter` trait 与 `AdapterRegistry`，与网关上游协议转发器解耦；
  - Token 经 [subscriptions.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/subscriptions.rs) 的每账号异步刷新互斥锁保护并发刷新（防止单次使用的 `refresh_token` 轮转碰撞丢失），并通过 `KeychainBackend`（`SecretString` / `SubscriptionTokenSet`）安全持久化，状态文件（0600）及普通日志绝不落盘明文令牌，[providers.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/providers.rs) 补充 `ghu_` / `gho_` / `ghp_` / `token ` 脱敏。

---

## 2. 第一批迁移适配器实现总览

| Adapter ID | 实现模块 | 认证方式 | 核心能力与安全收敛 |
|---|---|---|---|
| `github_copilot` | [copilot.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/adapters/copilot.rs) (`GitHubCopilotAdapter`) | OAuth Device Flow (`device/code` + `oauth/access_token`) | 支持 `authorization_pending` / `slow_down` / `expired_token` / `access_denied`；支持 GitHub Enterprise 严格域名校验；`/copilot_internal/v2/token` 会话换取与 401/403 状态区分（`Revoked` vs `ReauthRequired`）；`/models` 发现并区分真实响应 vs 本地别名（绝不伪造缺失能力）；`/copilot_internal/user` 混合 string/number 额度解析与按单位分窗展示。 |
| `openai_chatgpt` | [openai_chatgpt.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/adapters/openai_chatgpt.rs) (`OpenAiChatGptAdapter`) | OAuth PKCE S256 与两段式 Codex Device Auth | 严格校验 OAuth `state` 与 PKCE `code_verifier`；解析 JWT identity 与 `chatgptAccountId`；支持 `refresh_token` 轮转与 `refresh_token_reused` / `token_revoked` 永久失效态转换；支持模型目录 `priority` 排序与 `visibility=hide` 过滤；支持 `/wham/usage` 5h/7d 百分比窗口与 credits 独立单位窗口（绝不混算）。 |
| `openai_siwc` | [openai_siwc.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/adapters/openai_siwc.rs) (`OpenAiSiwcAdapter`) | OAuth PKCE（含动态 client 注册回退与直接 API scope 门禁） | 严格校验 `iss` / `aud` / `nonce` / `exp` 与必需直接 API scope；持久化动态签发的 `clientId` 与 `subject`；重新授权强约束一致的 `clientId` 与 `subject`；支持刷新轮转、吊销注销与诚实 Unknown 额度降级。 |
| `generic_oauth` | [adapters/mod.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/adapters/mod.rs) (`GenericOAuthAdapter`) | 通用 OAuth 2.0 PKCE / Device Auth | 兼容既有通用订阅账号、直接 Token 录入与自定义配置字段。 |

### 2.1 Control API 与桌面 UI 接线
- **契约与后端接口**：[api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs) 新增 `SubscriptionAuthStatus::{Revoked, Disabled}`、`SubscriptionQuotaWindow`、`SubscriptionModelRecord`、`SubscriptionAdapterFieldSchema`、`SubscriptionAdapterDescriptor` 与 `DeviceAuthStartResponse.poll_interval_secs`；[control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 新增/升级 `GET /api/subscriptions/adapters`、`POST /api/subscriptions/{id}/models/discover`、`POST /api/subscriptions/{id}/quota/refresh`、异步 `DELETE /api/subscriptions/{id}`，并在创建/更新前严禁在 `adapterConfig` 传入 `clientSecret` 等明文秘密字段。
- **前端 Schema 驱动 UI**：[Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx)、[subscriptionFormatting.ts](file:///Volumes/data/git/qioqio/app/src/core/subscriptionFormatting.ts)、[schema.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/schema.ts)、[client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts)、[serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts) 与 [useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts) 接入统一动态表单、账号身份/订阅/模型数/多单位额度窗口/重置与更新时间戳/重新授权/禁用与删除操作，对不可用或过期缓存额度明确标注 Unknown 或 stale。

---

## 3. §5.1–§5.5 测试覆盖矩阵

后端独立测试套位于 [subscription_adapters.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/subscription_adapters.rs)（5 个离线集成矩阵用例，全部使用本地回环 Mock HTTP Server，不依赖真实外网与付费账号）：

| 规范要求分类 | 覆盖矩阵函数 | 实测验证点（均来自真实源码断言） |
|---|---|---|
| **§5.1 Authentication Tests** | `matrix_01` / `matrix_02` / `matrix_03` | `OAuth state` 正确/错误校验；`PKCE S256` `code_verifier` 正确/错误校验；Device Auth `authorization_pending` → `slow_down` → 完成；`expired_token` 超时；`access_denied` 拒权；两段式 Codex Device Auth；动态 `clientId` 缺失拒收；`iss`/`aud`/`nonce`/`exp`/scope 严格验证；`refresh_token` 成功轮转与 `refresh_token_reused` / `token_revoked` 吊销状态；401 → `Revoked` / 403 → `ReauthRequired`；重新授权恢复 `Active`；Disable 隔离。 |
| **§5.2 HTTP Tests** | `matrix_04_http_error_classification_timeout_tls_dns_and_malformed_json` | HTTP 200 / 400 / 401 / 403 / 429（含 Retry-After 解析）/ 500 / 502 / 503；真实本地慢 socket 超时分类；真实本地非 TLS 端口触发的 TLS 握手失败分类；DNS 失败分类；非 JSON 响应、缺失字段、字段类型突变与未知错误体均不 panic 并返回诚实错误或 `known=false`。 |
| **§5.3 Model Tests** | `matrix_01` / `matrix_02` / `matrix_03` / `matrix_05` | 正常模型列表解析；去重与无效/内部/隐藏项过滤；`minimal-model` 缺失能力不伪造推断；服务商模型下线后从发现集合移除但保留本地模型别名；空列表处理；模型刷新失败不破坏账号认证状态。 |
| **§5.4 Quota Tests** | `matrix_01` / `matrix_02` / `matrix_03` / `matrix_05` | string/number 混合额度解析；`5h`/`7d` 百分比窗口与 `credits` / `requests` 等多单位分窗展示绝不混算；缺快照字段诚实返回 `known=false`；过期重置时间标记 `stale=true`；额度接口报错时保留旧缓存并标 `stale=true` 且**绝不**降级 `auth_status`。 |
| **§5.5 Security & Control API Tests** | `matrix_01` / `matrix_02` / `matrix_03` / `matrix_05` | 状态磁盘文件 0600 权限且零 Token 明文泄漏；`SubscriptionTokenSet` `Debug` 输出与事件日志脱敏；Keychain 往返完整；`POST /api/subscriptions` 拒绝 `adapterConfig` 内联 secret；端到端 `adapters -> create -> auth -> models/discover -> quota/refresh -> delete`。 |
| **前端格式化单测** | [subscriptionFormatting.test.ts](file:///Volumes/data/git/qioqio/app/tests/subscriptionFormatting.test.ts) | 5 个纯函数单测（2026-11-24 终期门禁与全体 19 项单测一起通过）：全部 8 种认证状态映射（含 `revoked`/`disabled`）、秒/毫秒时间戳归一、多单位窗口隔离展示、Unknown/不可用额度诚实渲染、默认 adapter 配置生成与内联 secret 字段剥离。 |

---

## 4. 终期离线验证记录

- **Adapter 集成与单元测试**：`CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test -p qioqio-daemon --offline` 与全工作区 `cargo test --workspace --offline`（最终代码后运行：`subscription_adapters.rs` **5 passed; 0 failed**；`qioqio-daemon` **184 passed; 0 failed**）。
- **前端测试与构建**：`cd app && bun test && npm run build`（**19 pass; 0 fail**，`subscriptionFormatting.test.ts` 5/5 通过；`tsc && vite build` 零错误）。
- **未迁入账号说明**：[magpie-adapter-porting-matrix.md](file:///Volumes/data/git/qioqio/docs/implementation/magpie-adapter-porting-matrix.md) 中其余服务商适配器（如 Google/Anthropic 等非本批迁移项）已记录依赖与暂缓原因；因无合法第三方付费订阅测试账号，本次未向任何线上真实订阅端点发起实号认证调用。
