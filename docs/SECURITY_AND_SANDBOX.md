# 安全护栏、HITL 与沙箱运维手册（SECURITY_AND_SANDBOX）

本文档严格对应 `crates/plugins/src/m10_safety_guard.rs`、`crates/plugins/src/m06_sandbox_isolation.rs`、`crates/sandbox/src/{local,worktree,docker}.rs` 与 `crates/cli/src/{policy,wiring}.rs`。

---

## 一、`M10` 与 `RuntimePolicyPlugin` Fail-Closed 防护机制

### 1.1 代码级 Scope 防火墙

- **网络 Scope 白名单（`safety.allowed_cidrs` / `safety.allowed_domains`）与 `bash_pty` 命令/域名区分边界**：
  - 当 `safety.fail_closed = true` 时，配置校验禁止 `network_mode = "unrestricted"`；若启用 `sandbox.network_allowed = true` 或 `safety.network_mode = "scoped_whitelist"`，必须配置至少一条合法 CIDR（`ipnet::IpNet`）或域名模式。
  - `M10` 在 `wrap_tool_call` 中对命令行及工具参数提取目标 IP/域名/URL，未命中白名单即返回 `CoreError::SafetyViolation`（Fail-Closed）。
  - **本地研发命令与扩展名豁免边界**：`is_vetted_local_bin` 放行本地研发常用命令（`cargo`/`rustc`/`rustfmt`/`clippy`/`git`/`pytest`/只读文件与文本工具）；`python3` 仅放行严格词法检查的 `python3 -c "<safe_inline>"` 与受控测试运行器 `python3 -m unittest ...` / `python3 -m pytest ...`（继续 Fail-Closed 拦截 `-m http.server`、任意脚本执行 `python3 script.py`、参数展开以及测试参数中携带显式 URL/IP）；`is_non_domain_file_extension` 豁免常见源码/配置/产物后缀（如 `.rs`、`.py`、`.toml`、`.js`/`.ts`、`.go`/`.mod`、`.json`/`.yaml`、`.graphql`、`.tf`、`.log` 等），使其在普通命令中不被误判为外网域名，但对显式 URL（`curl https://example.com`）、`curl evil.rs`、`domain:port`、敏感文件、高危命令与 `docker.sock` 仍保持 100% 硬拦截。
- **路径白名单与写边界（`safety.allowed_paths` / `sandbox.writable_paths`）**：
  - `RuntimePolicyPlugin` 与 `M06` 对 `write`、`hashline_edit`、`apply_patch` 做路径规范化与符号链接逐段解析，阻止 `..` 或软链接逃逸出工作区或 `writable_paths`。
  - 当 `writable_paths` 为空，或设置了子路径（未覆盖整个工作区根 `.`）时，**直接禁止 `bash_pty`**（因为 Shell 命令可绕过单文件路径检查写入任意位置）。
  - 外部执行器（`acp` / `generic_cli`）额外受 `validate_external_sandbox_policy` 约束：`sandbox.kind = "docker"` 始终 Fail-Closed 拦截；`local` / `git_worktree` 要求 `writable_paths` 覆盖工作区根目录，**唯一例外**是只读外部 ACP 审计模式（`executor = "acp"`、`sandbox.writable_paths = []` 且显式配置 `acp_permission_policy` 为 `"approve_safe_only"` 或 `"deny_all"`，此时 `build_external_sandbox_spec` 强制开启 `read_only_rootfs = true`）。其余 `generic_cli`、部分子路径或未显式声明只读策略的外部执行仍 Fail-Closed 拦截并记录 `HookDecision::Block`。此外，`AcpPolicyGuard` 在 `approve_blackboard_and_workspace` 与 `delegate_hitl` 下对外部 ACP 权限请求执行同等 `M10` 硬拦截。

### 1.2 敏感文件禁读与密钥脱敏

- **内置敏感文件模式**：`M10` 默认加载 `default_sensitive_file_globs()`（含 `**/.env`、`**/.env.*`、`**/*.pem`、`**/*.key`、`**/*.p12`、`**/*.pfx`、`**/id_rsa*`、`**/id_ed25519*`、`**/id_ecdsa*`、`**/.ssh/**`、`**/.aws/credentials`、`**/.netrc`、`**/.npmrc`、`**/.pypirc`、`**/credentials.json`、`**/secrets.*`、`/etc/shadow`、`/etc/sudoers`），并与 `safety.denied_paths`、`sandbox.denied_paths` 合并拦截。
- **`.env` 密钥提取与全链路脱敏**：
  - 启动 `run` 时，`collect_workspace_env_secrets` 读取工作区根目录下 `.env` / `.env.*`（跳过 `.env.example`、`.env.template`）中长度 `>= 8` 的变量值（排除 `true`/`false`/`localhost`/`127.0.0.1`/`development`/`production`）。
  - 配合内置正则（匹配 `sk-...`、`sk-ant-...`、`ghp_...`、`AKIA...`、`AIza...`、`BEGIN ... PRIVATE KEY`、`Authorization: Bearer ...` 等），在以下 3 处自动脱敏：
    1. `M10` 工具输出与子进程环境清洗（`SafetyGuardPlugin::redact_string` 替换为 `[REDACTED_SECRET]`）；
    2. `RuntimePolicyPlugin::after_model` 中的 `LlmResponse.content`、`reasoning_content` 与 `tool_calls` 参数（`SecretRedactor` 替换为 `[REDACTED]`）；
    3. `EventEnrichingSession::append_event` 写入 `events.jsonl` 前的所有模型/工具/钩子/压缩事件（`SecretRedactor` 替换为 `[REDACTED]`）。

### 1.3 预算硬熔断

`HarnessEngine` 在每轮迭代与工具执行前检查 `[safety.budget]`：
- `max_steps`（默认 `64`）
- `max_tokens`（默认 `500000`）
- `max_wall_secs`（默认 `600`）
任一超限即终止运行并返回 `RunTermination::BudgetExceeded { reason }`。

---

## 二、3 层沙箱隔离后端与配置矩阵

| 层级 | `sandbox.kind` | 核心机制（`crates/sandbox`） | 安全特性与适用场景 |
|---|---|---|---|
| Layer 1 | `"local"` | `LocalProcessProvider` | `env_clear()` 后仅透传 `env_allowlist`（默认 `PATH/HOME/TERM/LANG`）；`cwd` 符号链接越界与 `denied_paths` 拦截。适合只读审计或单机轻量任务。 |
| Layer 2 | `"git_worktree"`（别名 `"worktree"`） | `GitWorktreeProvider` + `WorktreeMergeQueue` | 为每次执行创建独立 branch 与 worktree（置于 `.qioqio-worktrees/`）；结束后经 `AutoCommitWorktreeQueue` 提交并串行检测冲突与 Rebase 合并。适合 `software-dev` 并发写代码。 |
| Layer 3 | `"docker"` | `DockerProvider` | 自动注入 `--cap-drop=ALL`、`--security-opt=no-new-privileges`、`--pids-limit=256`、`--network=none\|bridge\|<custom>`、`--cpus`、`--memory`、`--read-only`（当 `read_only_rootfs = true`）；多轮 URL 解码 + 符号链接/父目录校验**严禁挂载 `docker.sock`**。适合高风险 `pentest-ctf`。 |

> `SnapshotCapable` Trait（`crates/core/src/sandbox.rs` 与 `crates/sandbox/src/snapshot.rs`）已预留分支级快照接口（`fork_snapshot` / `restore_snapshot` / `discard_snapshot`），当前基于 Git Worktree 实现，后续可扩展 OverlayFS / Firecracker。

---

## 三、交互终端 vs 无头 CI/CD 的 HITL 策略指南

### 3.1 `StdinHitlApprover` 默认行为（`crates/cli/src/policy.rs`）

CLI 通过 `StdinHitlApprover` 向 `SafetyGuardPlugin` 注入人工审批实现：
- **工具审批（`request_approval`）**：读取 `stdin` 一行，仅当输入（忽略大小写）为 `y`、`yes` 或 `approve` 时放行；输入其他内容、读取失败或 **EOF（无交互管道/CI 环境）一律按 Fail-Closed 拒绝**。
- **用户提问（`ask_user`）**：若 `stdin` 无输入或 EOF，且工具参数未提供 `default_option`，同样按 Fail-Closed 返回未回答。

### 3.2 触发与配置差异说明

- `SafetyGuardPlugin` 在 `wrap_tool_call` 中对以下两类规则进行分层处置：
  1. **硬拦截（不受 `require_hitl_for_high_risk` 豁免）**：`[safety].denied_commands` 经 `wiring.rs` 转义写入 `denied_command_patterns`（Step 2b 直接返回 `CoreError::SafetyViolation`），以及敏感文件禁读、路径白名单、`allowed_cidrs`/`allowed_domains` 网络 Scope、`docker.sock`、env-dump 与预算熔断；上述规则在 `AcpPolicyGuard` 中同样生效。
  2. **HITL 人工确认（受 `m10_safety_guard.require_hitl_for_high_risk` 控制）**：触发来源包括内置 `high_risk_command_patterns`（如 `rm -rf`、`git push --force`、`mkfs`、`dd if=`）与 `safety.hitl_required_actions` 类别映射（`"file_write"` -> `write`/`hashline_edit`/`apply_patch`；`"shell_exec"` -> `bash_pty`；`"destructive_write"` -> `apply_patch` 文件删除与命令候选中的 `rm`/`rmdir`/`shred`/`truncate`/`git clean`/`git reset --hard`/`mkfs`/`dd if=`，不误伤普通文件写入与文档内容；`"network_scan"`/`"exploit_exec"`/`"credential_use"` -> 命令正则；其余字面名 -> 工具名）。
- **无头 CI/CD 与细粒度开关**：
  1. **无人值守 CI/CD**：显式设置 `[plugins.config.m10_safety_guard] require_hitl_for_high_risk = false` 可跳过 `HitlApprover` 交互审批不阻塞流水线，同时全部第 1 类硬安全围栏继续保持有效；
  2. **`ask_user` 工具开关**：`[plugins.config.m10_safety_guard] enable_ask_user`（默认 `true`）控制 `SafetyGuardPlugin::tools()` 是否注册暴露 `ask_user`；
  3. **只读审计任务**：使用 `code-audit` 或设置 `sandbox.writable_paths = []`（外部 ACP 配合 `acp_permission_policy = "approve_safe_only"` 或 `"deny_all"`），从源头隔离写与命令执行；
  4. **外部 ACP `delegate_hitl`**：当外部角色设置 `acp_permission_policy = "delegate_hitl"` 时，未知/写/命令/`bb_*` 变更请求在通过硬拦截与边界检查后交由 `StdinHitlApprover` 确认，无交互 `stdin` EOF 时 Fail-Closed 拒绝。

---

## 四、`qioqio-pentest-sandbox:latest` 容器镜像构建参考清单

`profiles/scenarios/pentest-ctf.toml` 默认指定 `docker_image = "qioqio-pentest-sandbox:latest"` 且 `read_only_rootfs = true`。自行构建该镜像时，请核对以下 `DockerProvider` 运行兼容性要求：

1. **入口与保活命令**：`DockerProvider` 启动容器时会追加 `sleep infinity`，因此镜像**不得**使用不接受参数的不可覆盖 `ENTRYPOINT`，确保 `sleep infinity` 能正常常驻。
2. **非 root 用户运行**：在 Dockerfile 中创建专用低权限用户（如 `USER qioqio`）并预设 `/workspace` 权限；运行时会配合 `--cap-drop=ALL` 与 `--security-opt=no-new-privileges`。
3. **只读根文件系统（`--read-only`）兼容性**：
   - 工具缓存/临时目录应指向容器外挂可写目录或确认 `TMPDIR` 处理（如 `PYTHONDONTWRITEBYTECODE=1`）；
   - 需要写入的靶场脚本或报告目录应位于 `/workspace`（对应宿主机 `writable_paths` 挂载为 `:rw`）。
4. **最小必要工具集**：按需预装 `python3`、`pytest`、`curl`、`iputils-ping`、`nmap` 等受控工具，**严禁**在镜像内安装 Docker CLI 或尝试挂载 `/var/run/docker.sock`。

参考最小 `Dockerfile` 骨架：
```dockerfile
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl iputils-ping python3 python3-pytest \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 qioqio \
    && mkdir -p /workspace && chown qioqio:qioqio /workspace
ENV PYTHONDONTWRITEBYTECODE=1
WORKDIR /workspace
USER qioqio
```
构建命令：`docker build -t qioqio-pentest-sandbox:latest -f Dockerfile.pentest .`
