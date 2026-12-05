# Stage 07：Plugin System 与非运行时 External MCP 配置宿主完成报告

## 1. 阶段目标与安全边界

本阶段在严格守住 QioQio 产品边界的前提下，建立了 **声明式、Deny-by-Default 权限校验、支持版本回滚与资源零残留清理的 Plugin Host** 与 **纯配置型 External MCP 服务元数据管理**：

- **禁止自建运行时**：绝不内置 MCP Tool Server、Tool Registry、Tool Execution Runtime 或 Gateway-internal Tool Calling Loop；`external_mcp_adapter` 与 External MCP 清单管理严格停留在配置元数据层级（仅允许声明环境变量名 `env_keys`，拒绝包含 `=`、`sk-`、`Bearer ` 等原始凭据或内联密钥）。
- **独立闭环**：不依赖任何第三方竞品运行时，内置 5 项官方声明式插件并通过既有 `ExtensionStore` 绑定 Gateway Middleware 与 Lifecycle Hooks。

## 2. 核心架构与文件变更

### 2.1 契约模型 (`crates/qioqio-contract/src/api.rs`)
- 新增 `PLUGIN_API_VERSION = 1` 及强类型 DTO：`PluginLifecycleState`、`PluginOrigin`、`PluginTrustBoundary`、`PluginUiSlot`、`PluginIntegrityMetadata`、`PluginManifest`、`PluginVersionRecord`、`PluginLifecycleEvent`、`PluginRecord`、`PluginValidationResult`、`ExternalMcpServerConfig`。
- 增加 `stage07_plugin_manifest_dto_serde_roundtrip` 单测验证前后端契约序列化一致性。

### 2.2 Daemon `PluginHost` 与 Control API (`crates/qioqio-daemon/`)
- **`paths.rs`**：新增 `plugins_file()`（`plugins.json`）与 `external_mcp_file()`（`external-mcp.json`）持久化路径。
- **`plugins.rs` & `lib.rs`**：实现 `PluginHost`：
  - **Deny-by-Default 校验（`validate_plugin_manifest`）**：校验 API 版本、白名单能力与权限边界，显式拒绝越权或未知能力声明，并支持基于 JSON Schema 的 `validate_config_against_schema` 与 semver 版本约束检查。
  - **内置 5 个官方插件**：`qioqio.builtin.safe-header-hygiene`、`qioqio.builtin.lifecycle-audit`、`qioqio.builtin.external-mcp-adapter`、`qioqio.builtin.agent-skill-pack`、`qioqio.builtin.analytics-slot`。
  - **9 阶段全生命周期**：覆盖 `discover` / `install` / `validate` / `enable` / `configure` / `disable` / `update` / `rollback` / `uninstall`，升级失败或模拟失败时自动回滚至上一可用版本，停用或卸载时彻底回收 `ExtensionStore` 中关联的 `mw-plugin-*` 与 `hk-plugin-*` 资源。
  - **External MCP 纯配置存储**：校验并持久化服务配置元数据，硬拦截 `env_keys` 中的 `=`、`sk-`、`Bearer ` 等敏感凭据字符串。
- **`supervisor.rs` & `control.rs`**：在 `DaemonRuntime` 中初始化 `PluginHost`，启动网关前同步已启用插件到 `ExtensionStore`；新增 11 个 Control API 端点（`GET /api/plugins`、`POST /api/plugins/validate`、`POST /api/plugins/install`、`GET/POST /api/plugins/external-mcp`、`DELETE /api/plugins/external-mcp/{id}`、`POST /api/plugins/{id}/{enable,disable,update,rollback}`、`PATCH /api/plugins/{id}/config`、`DELETE /api/plugins/{id}`），变更广播 `"plugins.updated"`、`"middleware.updated"` 与 `"hooks.updated"` SSE 事件。

### 2.3 前端接入 (`app/`)
- 更新 `app/src/lib/api/{schema,client}.ts`、`app/src/data/types.ts`、`app/src/store/{serverSync,useQio}.ts`，接入全部 Plugin Host 与 External MCP 控制接口及实时 SSE 刷新。
- 在 `app/src/pages/Settings.tsx` 集成插件宿主管控面板、`InstallPluginSheet` 与 External MCP 纯配置编辑器；在 `app/src/pages/Traffic.tsx` 接入隔离渲染的 `traffic_analytics` UI Slot。

## 3. 验证结果

- **Rust Clippy 零警告门禁**：
  `RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` → **Exit 0（0 errors）**
- **Rust 全 Workspace 测试**：
  `RUSTC_WRAPPER= cargo test --workspace --offline` → **692 passed; 0 failed; 1 ignored**（较 Stage 06 新增 6 项 Stage 07 测试全部通过：`stage07_plugin_manifest_dto_serde_roundtrip`、4 项 `plugins::tests::*` 单测及 `stage07_plugin_lifecycle_permissions_rollback_and_external_mcp_end_to_end`）。
- **前端测试、类型检查与构建**：
  `cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build` → **`bun test` 10 pass / 0 fail（32 expect）；`tsc` 0 errors；`vite build` 生产构建成功**。
