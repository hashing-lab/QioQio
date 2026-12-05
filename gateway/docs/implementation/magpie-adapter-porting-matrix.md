# Magpie 适配器迁移矩阵与 Stage 11.0 双仓审计基线

> **审计日期**：2026-11-24  
> **QioQio 基线**：`main` / `9893218`（存在未跟踪根目录 `.plist`；工作区 Cargo lint `#![forbid(unsafe_code)]`、`unused_must_use = "deny"`）  
> **Magpie 参考仓**：`/Volumes/data/git/magpie`（只读参考，**零运行时依赖、零子进程调用、零 Go 代码直接复制**）

---

## 一、许可证与合规审计（Magpie & 第三方依赖）

1. **Magpie 自身许可证**：`/Volumes/data/git/magpie/LICENSE` 为 **MIT License**（`Copyright (c) 2026 yetone`）。允许参考协议流程、API 端点结构与测试逻辑进行独立 Rust 重写，但需在涉及直接移植思路/文档注释处保留版权来源说明。
2. **第三方依赖排查（`go.mod` 与 `THIRD_PARTY_NOTICES`）**：
   - Magpie 运行时内置 `github.com/MoeForge/moejs`（Apache-2.0）、Unicode CLDR/UCD（Unicode-3.0）、`modernc.org/sqlite` 等 Go 依赖；QioQio **不引入任何 Go 运行时、JS 插件虚拟机或以上二进制资产**，全部采用 QioQio 现有 Rust `tokio` / `hyper` / `sha2` / `base64` / `serde_json` 原生实现。
3. **安全与合规红线过滤**：
   - **禁止硬编码第三方 Client Secret**：Magpie `internal/provider/google.go` 中为 Gemini CLI / Antigravity 嵌入式安装的 `clientSecret` 字符串不得硬编码进 QioQio；相关适配器需支持用户显式配置或延后。
   - **禁止违背 ToS 的本地会话窃取/客户端逆向**：Magpie 源码中自身已标注风控/封号提示（`ClaudeRisk`、`AntigravityRisk`、`WorkBuddyRisk`）或依赖读取第三方桌面客户端本地 SQLite/加密凭证文件/CLI 登录态（`claude`, `kiro`, `cursor`, `zcode`, `workbuddy`, `grok`, `devin`, `qoder`, `zed`）的实现，**绝不作为 QioQio 生产适配器迁移**。
   - 仅迁移**官方公开或服务条款允许的标准 OAuth 2.0 PKCE / RFC 8628 Device Authorization Grant** 适配器。

---

## 二、QioQio Stage 11.0 生产接线与工程差距审计

| 子系统 | Stage 10 现状 | 差距分类 | Stage 11 处置目标 |
|---|---|---|---|
| **Daemon / Supervisor** | `qioqio-daemon` 已完成多路绑定与监督重启预算 | **部分接线**（`--takeover` 记诊断退回 `services_only`；未接真实 System Proxy / QUIC Relay） | 接入 `ScProxySystemProxyBackend`、`--takeover` 与 `QuicPassthroughRelay` 生命周期 |
| **System Proxy Backend** | `ScProxySystemProxyBackend`（`scproxy.swift` + `networksetup`）、`SystemProxyTransaction`、Recovery Journal v2、`SystemProxyWatchdog` 均已实现 | **真实实现但尚未接线**（`supervisor.rs` 生产路径 `backend = None`，返回 `501`） | 编译/加载内嵌 `scproxy` helper 并在 macOS 生产路径接线；保持测试路径 `FakeSystemProxyBackend` 隔离 |
| **QUIC Relay & Observer** | `QuicPassthroughRelay`、`QuicObserverRegistry`、`QuicInitialAssembler`（RFC 9001/9369 + JA4 `q`）已实现 | **真实实现但尚未接线**（`supervisor.rs` 未 bind UDP relay；`stop_listeners` 未清理） | 接入 `ListenerSet` 与 Daemon 启动/关机生命周期；补充 Control API 启停与真实 loopback UDP E2E |
| **进程归因性能** | `MacosSocketProcessResolver` 每次连接未命中即 spawn `/usr/sbin/lsof` + `/bin/ps`；`FrontendServer` 短连接高延迟（Stage 10 debug 压测 `P50 = 62.05 ms`, `61.5 req/s`） | **已实现但性能瓶颈明显** | 引入 `FrontendServer` 连接级缓存、`sysinfo` 原生进程查询（消除热路径 `/bin/ps`）、批量 `/usr/sbin/netstat` Socket 快照与 `(pid, start_time)` 二级缓存 |
| **Subscription 账号管理** | 具备 `SubscriptionStore`（通用 OAuth PKCE / Device Auth + `QioQio.SubscriptionTokens` Keychain + 基础单元测试） | **仅有通用框架，缺真实厂商适配器、并发刷新锁、模型发现与额度查询** | 新增 `adapters/` 架构与 Batch 1 三个适配器，补全并发刷新锁、模型发现、额度查询、Contract Tests 与 UI |
| **Provider / Model / Routing / Middleware / Plugin / Monitor** | Stage 01–09 闭环已完成并通过 707 项离线测试 | **已完成** | 保持架构连续性，仅在 `Settings.retries` / `concurrency` 接通真实消费者 |
| **Keychain / CA / Redirector / 安装卸载** | `SecurityCliKeychain`、`CaStorePaths`、`probe_redirector`、`install-daemon.sh` / `uninstall-daemon.sh` 已实现 | **自动化仅跑 Fake/Mock，缺本机只读/隔离实测记录** | 执行 macOS 安全实测（隔离 Keychain service、临时 `QIOQIO_HOME` CA、只读 `Redirector.app` 探针、安装卸载演练） |
| **工程质量收尾** | 无 `.github/workflows`；`cargo fmt` 有 32 文件差异；3 处 `unused_dependencies`；Tauri `csp: null`；`lib.rs` 含旧路径兜底；`settings.retries`/`concurrency` 无消费者 | **未收口** | 全部在 Stage 11.6 收口 |

---

## 三、Magpie 适配器全量盘点与迁移矩阵

> 说明：严格区分 **OAuth / Device Auth Subscription Account**、**已退休/迁移至外部 JS 插件的订阅**、**API Key 套餐/余额型 Provider**、**本地模型 Provider**、**协议转换器（Protocol Adapter）** 与 **Agent 适配器（Agent Adapter）**，绝不混为一谈。

### 3.1 总览表（按分类列出全部发现的 Magpie 适配器）

| Adapter | 认证方式 | 模型发现 | 额度查询 | Token Refresh | Magpie 测试 | QioQio 迁移优先级 |
|---|---|---|---|---|---|---|
| **A. Subscription OAuth / Device Auth（内置订阅适配器）** | | | | | | |
| `copilot`（GitHub Copilot，含 `<name>.ghe.com`） | Device Authorization Account（RFC 8628，无 secret；`github.com` / `<name>.ghe.com`）+ `/copilot_internal/v2/token` 会话交换 | 支持（`GET /models`，含 `supported_endpoints`、上下文窗口、`billing.token_prices`、policy/terms） | 支持（`GET /copilot_internal/user`，解析 `chat`/`completions`/`premium_interactions` 快照与 `reset_at`） | GitHub OAuth Token 长期有效 + 短期 Copilot Session Token 按 `expires_at` 刷新（401/403 标失效） | 16 个测试文件（`copilot_signin_test.go`, `copilot_usage_test.go`, `copilot_accounts_test.go`, `copilot_ghe_test.go` 等） | **P0 — Stage 11.1 第一批迁移** |
| `codex`（ChatGPT / Codex 订阅） | OAuth Subscription Account（PKCE S256）+ Device Authorization Account（`/api/accounts/deviceauth/*`） | 支持（`GET /backend-api/codex/models?client_version=...`，含 visibility、effort、context） | 支持（`GET /backend-api/wham/usage`，5h/7d 窗口百分比、`reset_at` 与独立 `credits` 余额） | 支持（`POST /oauth/token` 轮转 Refresh Token；文件锁防并发重放 `refresh_token_reused`） | 70+ 测试文件（`codex_device_signin_test.go`, `codex_models_test.go`, `codex_limits_test.go`, `codex_store_test.go` 等） | **P0 — Stage 11.1 第一批迁移** |
| `chatgpt-api`（Sign in with ChatGPT Direct API） | OAuth Subscription Account（PKCE S256 + `dynamic_agent_client` 动态注册 + ID Token `nonce`/`iss`/`aud` 校验） | 支持（`GET /v1/models` 解析可见模型、上下文、reasoning effort、input modalities） | 不支持（官方 API 不暴露额度，Magpie 明确提示查阅 `chatgpt.com/settings/usage`；QioQio 返回 `Unknown`） | 支持（`POST /api/accounts/oauth/token` 轮转 Refresh Token + `invalid_grant` 失效处理 + 登出撤销） | 3 个测试文件（`chatgpt_api_test.go`, `chatgpt_api_models_test.go`, `chatgpt_same_plan_test.go`） | **P0 — Stage 11.1 第一批迁移** |
| `mistral`（Mistral Vibe 浏览器授权换 Key） | OAuth Subscription / PKCE 浏览器轮询（`POST /api/vibe/sign-in` -> 轮询 -> `/exchange` 签发 API Key） | 借用常规 Mistral Provider `/v1/models` + `models.dev` catalog | 支持（`GET /v1/billing/budget` + `GET /v1/billing/subscription` + `/api/vibe/whoami`） | 不适用（换发持久 API Key） | `mistral_signin_test.go`, `mistral_plan_test.go` | **P1 — 后续批次**（流程较独特且产出为 Key，优先先完成纯 OAuth 会话适配器） |
| `gemini`（Google Gemini CLI） | OAuth Subscription Account（PKCE S256，源码硬编码 CLI `clientSecret`，需 Code Assist 项目 ID） | 混合（`loadCodeAssist` + `fetchAvailableModels` 实验标记映射 + 静态列表兜底） | 支持（`v1internal:retrieveUserQuota` 按模型桶返回 `remainingFraction` 与 `resetTime`） | 支持（Google `oauth2.googleapis.com/token` `refresh_token`） | `google_test.go`, `google_import_test.go`, `google_env_comment_test.go` | **P2 — 延后**（硬编码 `clientSecret` 且需专有 Code Assist信封协议，需用户自供 Client 配置后再接） |
| `antigravity`（Google Antigravity） | OAuth Subscription Account（PKCE S256，硬编码 `clientSecret`，读取系统 keyring） | 支持（`v1internal:fetchAvailableModels` + tier/effort 变体拆分） | 支持（模型桶 + `retrieveUserQuotaSummary` 共享池） | 支持（Google OAuth2 refresh） | `antigravity_*_test.go`（7 个） | **不迁移（延后/高风险）**（源码明确标注 `AntigravityRisk` 封号风险及硬编码 secret） |
| `claude`（Claude Code 订阅） | 外部 CLI 驱动（调用 `claude auth login`，读取 `~/.claude` 或钥匙串） | 静态 catalog + `claude` CLI 探测 | 外部 CLI / 私有 `/usage` 读取与响应头嗅探 | 依赖外部 `claude` CLI 自身刷新 | `claude_*_test.go`（35+ 个） | **不迁移**（违反禁止包装外部客户端与 ToS 红线，源码含 `ClaudeRisk` 封号警告） |
| **B. Magpie 已退休 / 迁移至外部 JS 插件的订阅适配器** | | | | | | |
| `cursor` | 已退休内置（读取 `cursor-agent` 本地凭证；现归外部 JS 插件 `@magpie-community/opencode-cursor-auth`） | 外部插件 | 外部插件 | 外部插件 | `cursor_test.go` 等（4 个） | **不迁移**（依赖逆向/外部 JS 插件与本地客户端会话） |
| `grok` | 已退休内置（调用 `grok login` CLI；现归外部 JS 插件） | 外部插件 + 静态 | 外部插件 | 外部插件 | `grok_test.go` 等（3 个） | **不迁移**（依赖外部 CLI 与 JS 插件） |
| `devin` | 已退休内置（读取 `devin` CLI 本地状态；现归外部 JS 插件） | 外部插件 | 外部插件 | 外部插件 | `devin_test.go` 等（4 个） | **不迁移**（依赖外部 CLI 与 JS 插件） |
| `kiro` | 已迁移至外部插件（读 `kiro-cli` SQLite 或 `~/.aws/sso/cache` BuilderID；亦支持 `ksk_` Key） | 外部插件 / 私有网关 | 外部插件 | 外部插件 / `kiro-cli` | `kiro_test.go`, `kiro_builderid_test.go` 等（4 个） | **P2 — 延后**（若未来仅做官方 AWS Builder ID Device Auth 可评估，绝不读第三方 SQLite） |
| `zcode` | 已退休内置（AES-GCM 解密 `~/.zcode/v2/credentials.json` + Device Flow；现归外部插件） | 外部插件 | 外部插件 | 外部插件 | `zcode_test.go`, `zcode_team_test.go` | **不迁移**（依赖逆向本地加密文件与外部 JS 插件） |
| `workbuddy` / `workbuddy-ai` | 已退休内置（读取桌面端 `workbuddy-desktop.info`；源码含 `WorkBuddyRisk` 封号提示） | 外部插件 | 外部插件 + 每日签到 | 外部插件 | `workbuddy_*_test.go`（4 个） | **不迁移**（存在明确 `WorkBuddyRisk` 封号风险） |
| `qoder` / `qoder-cn` / `zed` / `factory` / `mimo` / `commandcode-plan` | 已退休内置（读取各自桌面/CLI 本地配置文件，均已迁移至 `@magpie-community/opencode-*-auth`） | 外部插件 | 外部插件 | 外部插件 | 各 1–4 个迁移/兼容测试 | **不迁移**（依赖第三方客户端本地文件与 JS 插件生态） |
| **C. API Key Provider（含套餐额度 / 钱包余额查询）** | | | | | | |
| `zhipu` / `zai`（智谱 GLM / Coding Plan） | 普通 API Key Provider（Bearer / 专有 Coding Plan 端点 `/api/coding/paas/v4`） | `/models` + `models.dev` catalog | 支持（`GET /api/monitor/usage/quota/limit`，解析 5h / 7d `TOKENS_LIMIT` 与 `TIME_LIMIT`） | 无（静态 Key） | `zhipu_coding_test.go`, `zhipu_balance_test.go`, `zhipu_envelope_test.go` 等（7 个） | **P1 — 后续增强 Provider Probe/Quota**（属 Key Provider 扩展，不混入 OAuth Subscription） |
| `kimi-code` / `moonshot` | 普通 API Key Provider（Kimi Code 会员 Key + Moonshot PAYG Key） | `/v1/models` | 支持（Kimi Code `/usages`；Moonshot `/v1/users/me/balance`） | 无 | `planquota_test.go`, `balance_test.go` | **P1 — 后续增强 Provider Balance** |
| `minimax`（Coding / Token Plan） | 普通 API Key Provider（`sk-cp-` 套餐 Key） | `models.dev` + 静态 | 支持（`GET /v1/token_plan/remains`） | 无 | `planquota_test.go`, `minimax_checkin_test.go` | **P1 — 后续增强 Provider Quota** |
| `opencode-go` / `opencode-zen` | 普通 API Key Provider（Zen 免费层可选无 Key） | `models.dev` catalog | Go 支持（`GET /zen/go/v1/usage`） | 无 | `planquota_test.go`, `opencode_balance_test.go` | **P2** |
| `ollama-cloud` | 普通 API Key Provider | `/api/tags` / `/v1/models` | 支持（`GET https://ollama.com/api/balance`） | 无 | `ollama_usage_test.go`, `ollama_decide_test.go` | **P1** |
| `deepseek` / `openrouter` / `stepfun` / `aihubmix` / `sub2api` / `new-api` | 普通 API Key Provider / Relay（部分余额查询可选 Panel JWT） | `/v1/models` | 支持（各自余额查询端点，见 `balance.go`） | 无 | `balance_test.go`, `balance_probe_test.go`, `sub2api_usage.go` | **P1 — 后续统一入 Provider Balance 接口** |
| `volcengine` / `tencent-cloud` / `alibaba`（Token Plan） | API Key（推理）+ 独立云厂商 AccessKey/Secret（HMAC-SHA256 / TC3 签名查额度） | 静态文档列表 + PAYG `/models` | 支持（各自云签名 Console API） | 无 | `volcengine_usage_test.go`, `tencent_usage_test.go`, `alibaba_usage_test.go` | **P2 — 延后**（需独立 AK/SK 签名凭据模型） |
| `vertex` / `bedrock` / `azure` | 云厂商凭据（GCP ADC JSON/JWT/API Key；AWS Bedrock Key；Azure `api-key` Header） | Azure `/openai/v1/models`；Vertex/Bedrock 无列表用预设列表 | 不支持 | GCP ADC 支持 JWT/Refresh 换 Access Token | `vertex_test.go`, `vertex_express_test.go`, `azure_test.go` | **P2 — 延后** |
| **D. 本地模型 Provider（Local Model Provider）** | | | | | | |
| `ollama` / `lmstudio` / `omlx` / `gpustack` / `mlx-serve` | 本地模型 Provider（默认无 Key，GPUStack 可选 Key） | `/v1/models` + Ollama `/api/tags`（识别 `decision` 能力） | 无 | 无 | `ollama_context_test.go`, `ollama_decide_test.go` | **已兼容**（QioQio 已有本地探测与自定义 Provider，可在 Stage 11+ 增补 preset） |
| **E. Provider Protocol Adapters（协议转换层，非账号适配器）** | | | | | | |
| `chat` / `responses` / `anthropic` / `gemini` / `codeassist` / `kiro` / `responses_ws` / `draw_*` / `speech_*` / `video_*` | 属协议转换层（`internal/gateway/*.go`） | — | — | — | `internal/gateway/*_test.go` | **保持职责分离**：QioQio 已有 `qioqio-gateway::llm`（OpenAI Chat/Responses + Anthropic Messages），认证与协议转换严格解耦 |
| **F. Agent Adapters（客户端应用接入层，非模型供应适配器）** | | | | | | |
| `claude`, `codex`, `cursor`, `goose`, `gemini`, `opencode`, `pi`, `vscode`, `zed`, `windsurf/workbuddy` 等（`internal/agent/*.go`） | 属 Agent 配置改写/启动/归因适配（对应 QioQio `agents.rs` / `launch.rs` / `shim.rs`） | — | — | — | `internal/agent/*_test.go` | **不混入 Subscription Adapter**（QioQio 已在 Stage 02 单独实现 Agent Registry） |

---

## 四、Stage 11.1 第一批迁移对象与设计摘要

综合“官方支持与 ToS 合规性、认证流程完整度、模型发现与额度查询价值、Magpie 测试覆盖率、无需硬编码第三方秘密”五项维度，Stage 11.1 选定以下 **3 个最具代表性的原生 Subscription Adapter** 迁移到 QioQio（Rust 原生重写）：

1. **`github_copilot`（对应 Magpie `copilot_signin.go` / `copilot_accounts.go` / `copilot_ghe.go` / `subscription_usage.go`）**
   - **注册入口**：`AdapterRegistry` (`adapterId = "github_copilot"`, `providerId = "copilot"`)。
   - **配置结构**：`clientId`（用户配置，提供默认值策略或配置项）、`enterpriseHost`（可选 `<name>.ghe.com` 严格域名校验，防止令牌泄露到任意第三方域名）、可测试覆写的 `authBaseUrl` / `apiBaseUrl` / `copilotApiBaseUrl`。
   - **认证与刷新**：RFC 8628 Device Flow（`POST /login/device/code` + `POST /login/oauth/access_token`，完整处理 `authorization_pending` / `slow_down` / `expired_token` / `access_denied`）；随后通过 GitHub OAuth Token 向 `GET /copilot_internal/v2/token` 换取带 `expires_at` 与 `endpoints.api` 的 Copilot Session Token（401 标 `reauth_required` / `revoked`）。
   - **模型发现**：`GET <api_base>/models`（携带 `X-GitHub-Api-Version: 2026-08-01`），过滤内部系统模型，提取上下文上限（`capabilities.limits.max_prompt_tokens`）、支持端点与能力（仅可靠字段写入，不伪造）。
   - **额度查询**：`GET <api_host>/copilot_internal/user`，精确区分 `chat`、`completions`、`premium_interactions` 三个快照，兼容数字及字符串编码的 `entitlement` / `quota_remaining`，支持 `unlimited` 与 `has_quota = false` 组织配额耗尽判定，按 `quota_reset_date_utc` / `quota_reset_date` / `quota_reset_at` 解析重置时间。

2. **`openai_chatgpt`（对应 Magpie `signin.go` / `account.go` / `codex_device_signin.go` / `codex_models.go` / `subscription_usage.go`）**
   - **注册入口**：`AdapterRegistry` (`adapterId = "openai_chatgpt"`, `providerId = "openai"`)。
   - **配置结构**：`clientId`、`clientVersion`、`issuerUrl`、`backendBaseUrl`、`scopes`。
   - **认证与刷新**：同时支持 **OAuth 2.0 Authorization Code + PKCE S256**（严格校验 `state` CSRF 与 `code_verifier`）以及 **Codex Device Authorization**（`POST /api/accounts/deviceauth/usercode` + 轮询 `/api/accounts/deviceauth/token` 处理 403/404 pending 后换 `/oauth/token`）；解析 JWT payload 提取 `email`、`sub`、`chatgpt_plan_type`（不输出原始 Token 至日志）；支持 `refresh_token` 轮转与并发刷新互斥锁，识别 `invalid_grant` / `refresh_token_reused` / `refresh_token_expired` 等错误转为 `reauth_required` 或 `revoked`。
   - **模型发现**：`GET <backend_base>/models?client_version=...`，解析 `slug`、`display_name`、`visibility`、`context_window`、`input_modalities`、`supported_reasoning_levels`；对 `visibility == "hide"` 过滤并去重。
   - **额度查询**：`GET <backend_root>/wham/usage`，分别解析 `rate_limit.primary_window`（5h，`percent` 单位）、`secondary_window`（7d，`percent` 单位）以及独立 `credits` 窗口（`credits` 单位，绝不与百分比混用）。

3. **`openai_siwc`（对应 Magpie `chatgpt_api.go` — Sign in with ChatGPT Direct API）**
   - **注册入口**：`AdapterRegistry` (`adapterId = "openai_siwc"`, `providerId = "openai"`)。
   - **配置结构**：`clientId`（支持动态客户端回传更新）、`issuerUrl`、`apiBaseUrl`、`extAgentHostId`。
   - **认证与刷新**：OAuth 2.0 PKCE S256 + `nonce` / ID Token（`iss` / `aud` / `exp` / `sub`）严格校验 + `refresh_token` 轮转 + 可选 OIDC discovery 撤销端点。
   - **模型发现**：`GET <api_base>/models`，解析模型 ID 与可用能力。
   - **额度查询**：诚实返回 `known = false`（`source = "unavailable"`），明确提示官方直连 API 不提供 ChatGPT 套餐额度，绝不影响账号正常认证状态。
