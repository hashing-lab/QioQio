# 安全护栏、HITL 与沙箱运维手册（SECURITY_AND_SANDBOX）

本文档严格对应 `crates/sandbox/src/{os_sandbox,net_proxy,net_proxy_guard,local,worktree,docker}.rs`、`crates/plugins/src/m10_safety_guard/{mod,path_guard,hitl,redaction}.rs`、`crates/plugins/src/m07_deterministic_verifier/{mod,runner,anti_hallucination,types}.rs`、`crates/plugins/src/m06_sandbox_isolation.rs`、`crates/tools/src/codemode.rs` 与 `crates/cli/src/{policy/,wiring/,auth/,interactive/{hitl,interception,distill,bang_exec}.rs}`。

---

## 一、路线 B1：跨三端 OS 原生沙箱与宿主网络代理

`qioqio-harness` 将本地文件系统与网络出站隔离统一下沉至操作系统内核层与宿主本地白名单代理，彻底替代过去在 M10 中静态猜测 Shell 字符串的反模式：

### 1.1 跨平台 OS 原生沙箱（`rightkit-sandbox 0.6.6`，MIT OR Apache-2.0）

`LocalProcessProvider`、`GitWorktreeProvider`、`bash_pty`（`crates/tools/src/bash_pty.rs`）、`M07` 验证命令（`crates/plugins/src/m07_deterministic_verifier/`）与 `GenericCliAdapter` 均统一经 `crates/sandbox/src/os_sandbox.rs` 进入 OS 原生受限沙箱：

- **macOS（Seatbelt）**：
  - 仅授予工作区根目录（按 `writable_paths` 区分读写或只读）、安全探测到的工具链/解释器目录（`pin_read_roots`）及每次运行独占临时目录（`ScopedSandboxTempDir`，`0700`）；**默认不授予整个 `$HOME` 读权限**，从内核层物理阻断读取 `~/.ssh`、`~/.aws` 等宿主机目录。
  - 仅在 `rightkit_sandbox::deny_read_enforced() == true`（macOS）时下发 `SandboxPolicy::deny_read` / `deny_read_glob`，阻断工作区内 `.env`、`*.key` 等敏感模式。
- **Linux（Landlock + `SeccompMode::NetworkOnly` + 可选 `bwrap` 覆盖）**：
  - 使用 Landlock 对读写目录施加窄根限制，并采用 `SeccompMode::NetworkOnly`（仅允许 `AF_UNIX`，拦截公网 Socket 与 `io_uring_*` 绕过，同时兼容 `bash`/解释器工作）。
  - 若宿主机存在可用 `bwrap`（`bubblewrap`）且工作区内存在匹配 `denied_paths` 的单文件（如 `.env`），自动以 `--ro-bind /dev/null <file>` 进行只读空遮蔽；宿主机未安装 `bwrap` 或无匹配文件时平滑退回纯 Landlock 策略，绝不阻塞常规运行。
- **Windows（AppContainer + Kill-on-Close Job Object）**：
  - 不盲调 `deny_read`（规避 `SandboxError::Unsupported`），在 `NetworkPolicy::Allow` 时配置 `LoopbackPolicy::Exempt` 以便连接宿主本地代理。
  - `run_local_sandboxed_pty` 在捕获 `SandboxError::Unsupported`（如 Windows 暂不支持受限 PTY）时自动无缝降级为同策略下的 `Sandbox::spawn_piped` / `Sandbox::spawn`。
- **Fail-Closed 铁律**：当 `safety.fail_closed = true` 且宿主机不具备所需 OS 沙箱能力（例如老旧内核无 Landlock）或策略非法时，`ensure_os_sandbox_supported` 直接返回 `CoreError::SafetyViolation` 拒绝裸跑，严禁静默降级为无保护裸进程。

### 1.2 本地白名单网络代理（`crates/sandbox/src/{net_proxy,net_proxy_guard}.rs`）

- **离线模式（`safety.network_mode = "offline"` 或 `sandbox.network_allowed = false`）**：在 `rightkit-sandbox` 策略中直接下发 `NetworkPolicy::Deny`，从内核层面物理断网。
- **白名单模式（`safety.network_mode = "scoped_whitelist"` 且 `sandbox.network_allowed = true`）**：
  - 本仓采用纯 Rust Tokio 实现的 `ScopedNetProxy`（因评估 `nono-proxy 0.82.0` 时发现其仅含 `system-keyring` feature 且无条件拉入 `aws-lc-rs`/`aws-lc-sys` 与 ~360 个云 SDK 依赖并缺少 IP/CIDR 过滤）。
  - 监听 `127.0.0.1:0` 随机端口并生成会话级随机 Token（无正确 `Proxy-Authorization` 直接返回 `407 Proxy Authentication Required`），通过 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 注入受限子进程；`NO_PROXY` 清空，强制流量经由代理。
  - 代理在建连前执行 **DNS 解析一次**：严格核验 `safety.allowed_domains`（含 `Arc<RwLock<ScopedNetworkPolicy>>` 支撑的运行期动态 `add_allowed_domain` / `add_allowed_domain_once`）与解析后全部 IP 的 `safety.allowed_cidrs`，并硬编码阻断云元数据端点（`169.254.0.0/16`、`fe80::/10`、`::ffff:169.254.0.0/112`、`fd00:ec2::254`、`metadata.google.internal` 等）以防 DNS 重绑定。
  - **防绕过语义头（`[HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]`）**：代理拒绝与 `M10` / HITL 平台策略拒绝统一附加固定前缀 `[HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]` 与 `HARNESS_POLICY_BLOCK_NOTE` 说明，明确告知模型该拦截来自 Harness 平台边界而非目标服务器/WAF 报错，严禁尝试绕过。
  - **按域名速率整形（`DomainRateLimiter`）**：当配置 `ScopedNetProxyConfig::{qps_limit, qps_burst}` 时按规范化域名维持令牌桶平滑限速；等待超出 `30s` 上限直接返回 `429 Too Many Requests`。
  - **目标活性熔断（`TargetCircuitBreaker`）**：按 `(host, port)` 统计连续上游建连失败/超时或 HTTP `502` 响应，达到 `circuit_breaker_threshold` 后触发冷却熔断（默认 `30000ms`），期间快速返回 `[HARNESS_CIRCUIT_BREAKER_OPEN]` 防止扫描误报，冷却期满进入单次半开探测。
  - **可审计会话打标（`X-Harness-Session`）**：配置 `session_header_value` 时，在转发明文 HTTP 请求前剥离 hop-by-hop 头（`Proxy-Authorization` / `Proxy-Connection`）及外部伪造值，并注入单一净化后的 `X-Harness-Session` 请求头。
  - **可操作拦截横幅（`crates/cli/src/interactive/interception.rs`）**：通过 `ScopedNetProxy::subscribe_blocked()` 订阅 `BlockedNetEvent`，在 `chat` TUI 底部横幅 / Plain `[1]/[2]/[3]` 提示用户实时处置：`[1]` 单次放行、`[2]` 加入会话及项目/用户配置白名单（`.qioqio/profile.toml` `$append` 或 `$QIOQIO_HOME/config.toml`）、`[3]` 保持拦截；严格解析 IPv6 目标（含 `[ipv6]:port` 与 `ipv6:port`）并 Fail-Closed 拒绝通配符 `*` 与云元数据端点，全部拦截与处置均落盘 `EventPayload::HookDecision` 审计事件，**绝不放宽 `os_sandbox.rs` 对 `$HOME` 的内核封锁**。`M10` `HookDecision::Block` 横幅仅作通知与 `/settings` 跳转提示，同样严禁绕过任何硬边界。

---

## 二、`M10` 模块化语义治理与 `M07` 防口嗨验证边界

原 ~14,000 行手写 Bash 词法猜测代码已彻底删除，重写为模块化薄插件 `crates/plugins/src/m10_safety_guard/`：

| 子模块 | 职责边界 |
|---|---|
| `mod.rs` | `SafetyGuardPlugin` 挂载、`enable_ask_user` 工具门控、步骤/Token 预算熔断、`.env` 密钥注入 `before_agent`、工具输出与 `after_model` 响应全链路脱敏 |
| `path_guard.rs` | **仅针对宿主 Rust 进程内结构化文件工具**（`read`、`write`、`hashline_edit`、`apply_patch`、`audited_rg`、`ast_grep_wrapper`）校验 JSON 路径参数（`canonicalize_with_nonexistent_tail` 防 `..`/软链逃逸 + `writable_paths` 写范围控制 + `denied_paths` 敏感 glob 阻断 `.env`/`*.key`） |
| `hitl.rs` | 防误删工作区语义护栏：10 条内置高危破坏正则（如 `rm -rf`、`git reset --hard`、`git push --force`、`mkfs`、`dd if=`）、`apply_patch` 删除检查及 `safety.hitl_required_actions`，受 `require_hitl_for_high_risk` 控制；`safety.denied_commands` 与 `docker.sock` 保持无条件硬拦截 |
| `redaction.rs` | 提取工作区 `.env`/`.env.*`（排除 `.env.example`/`.env.template`）敏感值，并对工具输出、`LlmResponse`（`after_model`）及 `events.jsonl` 统一替换为 `[REDACTED]` |

### `code_mode` / `code_mode_batch` 洋葱链强制贯通

- `HarnessEngine` 将 `PluginManager::wrapped_tool_runner` 绑定到 `ToolContext.tool_runner`；
- `CodeModeTool`（`crates/tools/src/codemode.rs`）与 `DeferredToolsPlugin` 的 `code_mode_batch`（`crates/plugins/src/m03_deferred_tools.rs`）中**每一个子步骤**都必须通过 `ctx.tool_runner` 完整走过 `wrap_tool_call` 洋葱链（含 `M10` `path_guard` / `hitl` / `[REDACTED]` 脱敏与 `RuntimePolicyPlugin` `visible_tool_mask`），严禁裸调底层 `tool.execute(...)`；缺少 `tool_runner` 时 `code_mode_batch` 按 Fail-Closed 返回 `SafetyViolation`，同时禁止 `code_mode` 与 `code_mode_batch` 互相嵌套递归。

### `M07` `on_stop` 工具真实退出码防口嗨核对（`crates/plugins/src/m07_deterministic_verifier/anti_hallucination.rs`）

- 当 `DeterministicVerifierOptions::anti_hallucination_audit = true`（默认开启）时，若模型在最终回复中命中“测试/验证已通过”等断言短语（如 `all tests passed` / `全部测试通过`，排除否定上下文），`audit_stop_lineage` 会沿着 `events.jsonl` 当前活跃分支追溯真实工具调用谱系；
- 核对是否存在对应的验证命令执行记录（`deterministic_verify`、`bash_pty` / `mux_session` 运行 `cargo test` / `pytest` / `jest` / `forge test` / `go test` 等，或 `code_mode` 验证步骤），且其真实返回为 **`is_error == false`（退出码 `0`）与非空验证输出**（当 `require_non_empty_verification_output = true`）；若未执行、命令失败或输出为空，则直接在 `on_stop` 返回 `HookDecision::Retry` 拦截“口嗨通过”。

### 外部 ACP 只读审计权限档位

- `validate_external_sandbox_policy` 在 `sandbox.kind = "docker"` 时始终拒绝外部执行器；在 `sandbox.kind = "local"` 或 `"git_worktree"` 且 `writable_paths = []` 时，放行配置了 `acp_permission_policy` 为 `"approve_safe_only"`、`"approve_safe_and_blackboard"` 或 `"deny_all"` 的只读外部 ACP 审计角色（其中 `approve_safe_and_blackboard` 允许只读文件/搜索与全部合法 `bb_*` 黑板协调工具，同时拒绝工作区写文件与命令执行）。

---

## 三、3 层沙箱隔离后端与配置矩阵

| 层级 | `sandbox.kind` | 核心机制（`crates/sandbox`） | 安全特性与适用场景 |
|---|---|---|---|
| Layer 1 | `"local"` | `LocalProcessProvider` -> `os_sandbox` + `ScopedNetProxy` | OS 原生目录/网络内核隔离 + `ScopedSandboxTempDir` + 本地白名单代理；支持只读审计与常规单机任务 |
| Layer 2 | `"git_worktree"`（别名 `"worktree"`） | `GitWorktreeProvider` + `WorktreeMergeQueue` -> `os_sandbox` | 独立 branch/worktree（仅授予 worktree 读写与 `.git` 必要读权限）+ `AutoCommitWorktreeQueue` 串行合并 |
| Layer 3 | `"docker"` | `DockerProvider` | `--cap-drop=ALL`、`--security-opt=no-new-privileges`、`--pids-limit=256`、`--read-only`；**严禁挂载 `docker.sock`** |

> `SnapshotCapable`（`crates/core/src/sandbox.rs`、`crates/sandbox/src/snapshot.rs`）保留分支级快照能力。

---

## 四、交互终端 vs 无头 CI/CD 与 Docker 参考清单

- **无头 CI/CD**：设置 `[plugins.config.m10_safety_guard] require_hitl_for_high_risk = false` 跳过 `StdinHitlApprover` 交互确认，同时保留 OS 沙箱边界、`ScopedNetProxy`、结构化 `path_guard`、`denied_commands`、`docker.sock` 禁令与 `[REDACTED]` 脱敏。`enable_ask_user` 控制是否向工具集暴露 `ask_user`。
- **ACP `delegate_hitl`**：先校验 `M10` 结构化路径/敏感文件/禁令与黑板完整性，再由 `StdinHitlApprover` 交互确认（`stdin` EOF 时 Fail-Closed 拒绝）。
- **`qioqio-pentest-sandbox:latest`**：如需使用 `sandbox.kind = "docker"`，镜像须支持附加 `sleep infinity`、使用非 root 用户（如 `qioqio`）并适配 `--read-only` 与 `--cap-drop=ALL`，严禁安装 Docker CLI 或挂载 `/var/run/docker.sock`。

---

## 五、宿主侧独占凭据隔离、`/distill` 与 `!` / `!!` 沙箱边界

- **跨 Agent 凭据扫描与 `0600` 存储（`crates/cli/src/auth/scanner*.rs`、`store.rs`）**：仅在**宿主进程**只读扫描已安装的外部 Agent 配置（`~/.pi`、`~/.claude`、`~/.codex`、`~/.gemini`、`~/.config/opencode`、`~/.aider.conf.yml` 等）并支持通过 `external_ref` 原位引用或导入至 `$QIOQIO_HOME/credentials.toml`（目录 `0700`、文件 `0600`）。受限沙箱子进程通过 `os_sandbox.rs` 物理隔离 `$HOME`，完全无法读取上述凭据文件。
- **全链路脱敏同步**：加载/写入或 `/login`、`/seed` 新增的密钥（含 `external_ref` 解析出的真实值与 4–7 字符短口令/短 Cookie）通过 `register_explicit_secrets` 实时注册到 `SecretRedactor`、`SafetyGuardPlugin::redactor()` 与 `M10OutboundRedactor`（对工具输出、模型响应、`events.jsonl`、`daemon` 帧与 `/distill` 统一替换为 `[REDACTED]`，同时自动忽略 `true`/`false`/`null`/`none`）。
- **`/distill` 宿主独占写入**：`/distill` 仅在宿主控制器中写 `<workdir>/.agents/skills/<skill-name>/SKILL.md`（带单级目录名校验与软链逃逸检查），沙箱子进程无法越权修改宿主 `~/.qioqio` 或任意路径。
- **`--untrusted-repo` 防投毒与 M10 测试文件防篡改全链路**：将不可信来源显式分为不可绕过的 `explicit_untrusted`（`run/chat/daemon --untrusted-repo`、`QIOQIO_UNTRUSTED_REPO=1`、`[ux].untrusted_repo = true`）与随活跃场景动态推导的 `profile_implied_untrusted`（`code-audit`、`pentest-ctf`），统一计算 `effective_untrusted` 并同步至 `M02`（屏蔽工作区恶意 `AGENTS.md` / `CLAUDE.md` / `.cursor/rules` / `.qioqio/MEMORY.md` / `.mcp.json`，同时保留内置只读 `skills/`）、`InteractiveHistoryPlugin`（跳过 `.qioqio/MEMORY.md`）与 `M10`（强制执行 `.aiignore`/`.claudeignore` 边界与 `protect_existing_tests` 防篡改锁）；非显式锁定时从 `code-audit` 切回 `software-dev` 即刻恢复受信加载。
- **Daemon 出站全链路脱敏（`M10OutboundRedactor`）**：`crates/cli/src/wiring/daemon_bridge.rs` 将工作区 `.env*`、凭据库明文及 `DefaultSecretRedactor` 共同注入 `qioqio_daemon::OutboundRedactor`，防止密钥经本地 Socket / stdio / WebSocket / Webhook 泄漏。
- **`!` / `!!` Shell 转义隔离（`crates/cli/src/interactive/bang_exec.rs`）**：所有 `!<cmd>` 与 `!!<cmd>` 均复用 `PersistentSandboxPlugin` / `SandboxProvider` 在受限沙箱内执行（保留 `$HOME` 阻断与 `ScopedNetProxy`），输出经 `SecretRedactor` 脱敏后再展示或排队注入下一轮上下文。

---

## Known Limitations

以下低风险边界已在自举审计（Dogfooding A & B）中复核确认，按 `R0.1` 工程纪律记录其边界而不堆砌用户态启发式补丁：

1. **`OsNetworkMode::ScopedWhitelist` 代理与原始 TCP 出站边界**：`ScopedNetProxy` 通过 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 对遵循代理协议的请求强制执行域名、CIDR 与云元数据阻断；为允许受限子进程连接本地回环代理（`127.0.0.1:0`），`ScopedWhitelist` 模式下内核不禁用全部非代理 Socket，不遵循代理环境变量的直连原始 TCP/UDP 流量需通过 `safety.network_mode = "offline"`（内核级 `NetworkPolicy::Deny`）或 Layer 3 `DockerProvider` 强隔离。
2. **Linux Landlock v1–v5 `deny_read` 与 `bwrap` 深度 6 静态扫描限制**：在 `rightkit_sandbox::deny_read_enforced() == false` 的 Linux 内核（Landlock ABI v1–v5）上，单文件读遮蔽依赖宿主机可用的 `bwrap`；`linux_bwrap::collect_denied_files` 在启动前以最大深度 `6`（`depth > 6`）静态扫描工作区（跳过 `.git`、`target`、`node_modules`），宿主机无 `bwrap` 时退回纯 Landlock。超过 6 层子目录或在子进程启动后动态创建的敏感文件不会被 `bwrap` 启动前遮蔽，仍受结构化 `path_guard` 与 `M10` 脱敏保护。
3. **`run_local_sandboxed_pty` 在 `ctx.sandbox == None` 时的默认配置**：正常经由 `HarnessEngine` 运行时，`ToolContext.sandbox` 始终挂载当前 Profile 的 `SandboxProvider`（含完整 `network_mode` 与 `fail_closed` 配置）；若在脱离引擎的裸调用或单元测试中 `ctx.sandbox` 为 `None`，`BashPtyTool` 会使用 `LocalSandboxConfig::default()` 调用 `run_local_sandboxed_pty`。
4. **`path_guard` TOCTOU 与标量键作用域**：`crates/plugins/src/m10_safety_guard/path_guard.rs` 仅针对结构化文件工具的标量路径键（`path`、`file_path`、`cwd`、`dir`）及 `apply_patch` 补丁头执行前置校验；用户态 `canonicalize_with_nonexistent_tail` 与实际系统调用之间存在固有 TOCTOU 窗口，由底层 OS 沙箱目录写/读边界兜底防逃逸。
5. **`M10` 分层脱敏阈值（`.env* >= 8` vs 显式高置信秘密 `>= 4`）**：`collect_workspace_env_secrets` 与 `add_literals` 对 `.env*`/环境自动猜测保留 `>= 8` 字符阈值以避免误报，而 `/seed`、`/login` 与 `credentials.toml` 等显式高置信来源经 `register_explicit_secrets` 支持 `>= 4` 字符短秘密脱敏（排除 `true`/`false`/`null`/`none`）。

---

## 六、合规与反滥用红线（Anti-Abuse Redlines）

QioQio 明确拒绝任何官方服务条款（ToS）明文禁止或明确认定为滥用/封号风险的反代、伪装与凭证提取机制。以下红线对 Gateway、Harness 与 Desktop 全仓强制生效，不得以任何开关、插件或“实验模式”绕过：

### 6.1 官方明确认定为滥用的禁止情形

| 类别 | 明确禁止的行为 | 官方滥用/风控性质 | 合规替代方案 |
|---|---|---|---|
| **Antigravity 反代（绝对禁止）** | 反代 Antigravity 私有端点（如 `v1internal:*`）、硬编码官方嵌入式 `clientSecret`、提取 `~/.gemini/antigravity*` 或系统 Keyring 中的私有 OAuth Token 对外暴露为通用 API 中转 | 官方明确认定为滥用并触发账号封禁（ToS 违规 + 非法客户端冒充） | 仅通过官方公开协议 `agy acp`（`acp:antigravity`）本地直连官方 CLI |
| **订阅账号转 API 反代 / 号池** | 将 Claude Code 个人订阅 OAuth、ChatGPT/Antigravity 等个人订阅额度通过反代包装成第三方 API 端点、多用户共享池或商业转售通道 | 违反各厂商订阅条款与自动化滥用政策，存在封号风险 | 使用官方 API Key（如 Anthropic/OpenAI/Gemini/BigModel 官方 API）或厂商明确允许的标准授权方式 |
| **第三方客户端本地凭证窃取** | 解析/解密 Cursor、ZCode、WorkBuddy、Claude CLI 等第三方客户端本地 SQLite、加密凭证文件或私有会话缓存用于绕过官方客户端重放请求 | 违背 ToS 的未授权凭据提取与客户端逆向重放 | 使用厂商官方开放协议（ACP / 官方 API Key） |
| **伪造官方客户端与认证劫持** | 伪造官方桌面端/CLI 请求头与 TLS 指纹以绕过调用限制，或 MITM 篡改官方登录授权流 | 明确的反风控绕过与协议滥用行为 | 严格保持官方客户端原生通信链路 |

### 6.2 Desktop UI 强制约束

- 在 `qioqio-desktop` 的 **Resources → Providers & Accounts**（包含 `Add Provider` 模板栏与 `Subscription Accounts` 受限项列表）中，Antigravity 反代及其他官方明确认定为滥用的订阅反代项**保留入口可见，但强制处于 `disabled` 状态**。
- 鼠标悬停（hover）时统一提示：**`QioQio 不支持滥用`**，且不提供任何启用、配置或绕过按钮。
- 合法的本地官方协议通道（如 `Integrations → ACP Coding Agents` 中的 `Antigravity ACP` / `agy acp`）与上述反代红线严格区隔，保持正常可用。
