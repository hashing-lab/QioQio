# Stage 02 — Agent 管理、进程发现、Profiles 与 CLI Shim 实现报告

> 对应提示词：`02_AGENT_MANAGEMENT.md`
> 实现日期：2026-11-24
> 提交门禁：`cargo test --workspace --offline` (652 passed / 0 failed / 1 ignored)、`cargo clippy --workspace --all-targets --offline -- -D warnings` (通过)、`app/` `bun test` (10 pass) + `./node_modules/.bin/tsc --noEmit` (0 errors) + `pnpm build` (通过)。

---

## 一、架构设计与核心实体关系

本阶段在控制面、数据面、CLI 与前端四层同步补齐 Agent 生命周期管理，明确区分四个正交概念：

1. **Agent Definition（`StoredAgentDef` / `Agent`）**：长期身份实体，由 `stable_key`（`launch:` / `exec:` / `bundle:` / `signing:`）与派生 ID（`"app-" + sha1(stable_key)[:16]`）标识，持久化于 `<home>/config/agents.json`（`0600` 原子写），包含名称、类别（`cli` / `app` / `custom`）、接入来源（`ingressSources`）、配置来源/健康度（`configSource` / `configHealth`）、策略覆盖与绑定 Profile。
2. **Process Identity & Agent Instance（`TrackedInstance` / `AgentInstance`）**：瞬时进程实例，**以 `(pid, quantized_start_time_ms)` 为联合键**而非单独 PID。每次列表或观测流前调用 `reap_exited_instances(process_info)`，同时核验 `is_alive(pid)` 与 `matches_start_time(pid, recorded)`，彻底防止操作系统 PID 复用导致新进程继承旧 Agent 归属。
3. **Agent Adapter（`BUILTIN_ADAPTERS`）**：以声明式规格表解耦常用 CLI（`claude`、`codex`、`gemini`、`aider`、`opencode`、`pi`）与桌面端应用（`Cursor`、`Claude Desktop`、`Windsurf`、`Zed`、`ChatGPT`），不将 Agent 特例散落进 Gateway 核心路径；桌面端适配器显式附带 `accessNote`，如实披露系统代理场景下 Electron Helper 多进程、TLS Pinning 与 Socket 尽力归因的粒度限制。
4. **Observed Endpoint（`ObservedEndpoint`）**：记录某 Agent 实际访问过的主机、Endpoint ID、请求计数与最近时间，作为只读观测摘要暴露。

---

## 二、核心代码改动清单

### 1. 热更新策略平面（控制面与数据面唯一事实源）
- `crates/qioqio-gateway/src/policy.rs` / `lib.rs` / `frontend.rs` / `llm/mod.rs`：将 `PolicyPlane` 内部重构为 `Arc<RwLock<Arc<PolicySnapshot>>>`，在每次请求进入 `pre_tls_decision` 与 `request_decision_with_model` 时按单一 `Arc<PolicySnapshot>` 原子快照冻结，同时开放 `update_rules` / `update_bypass` / `update_endpoints` / `update_providers`，使运行期 PATCH Agent 策略 / 未知进程转正绕过 / Profile 切换无需重启即可对后续新请求生效。
- `crates/qioqio-daemon/src/supervisor.rs` / `control.rs`：移除 `DaemonRuntime` 上静态只读的 `sources`/`providers` 副本，`policy_snapshot`、`dry_run`、`provider_views` 统一直接读取 `rt.plane.snapshot()`。

### 2. 契约与进程发现 / 未知应用处置 / Profiles / Launch
- `crates/qioqio-contract/src/api.rs`：向后兼容扩展 `Agent`（`activeProfileId` / `configSource` / `configHealth` / `accessNote` / `instances` / `observedEndpoints`）与 `UnknownProcess`（`verificationLevel` / `attributionSource` / `processStartTime` / `parentPid` / `stableKey` / `evidence`），并新增 `AgentInstance`、`ObservedEndpoint`、`AgentProfile`。
- `crates/qioqio-daemon/src/agents.rs`、`paths.rs`、`requests.rs`：
  - 实现 `AgentRegistry`，持久化 `agents.json` 与 `agent-profiles.json`（`0600` 原子写）。
  - 诚实分级（`honest_verification_level`）：仅 `ConsoleLaunch` / `CliWrapper` / `NetworkExtension` 保持 `Authoritative`；`SocketAttribution`、手动登记及 `child_of_pid:<ppid>` 子进程归属最高标记为 `BestEffort`，绝不伪造高可信度。
  - 在 `FlowBridge::record` 挂接 `AgentFlowObserver`，实时回填 `RequestLog.agent_id` 与 SSE `request.completed` 的 `agentId` 字段。
  - 未知进程按合理应用键归并并保留 `seen_pids` 与验证依据，支持忽略/取消忽略、转正为 Agent、以及直接转正并设 Bypass。
  - 实现 Agent Profiles CRUD 与应用：切换 Profile **仅**更新目标 Agent 的路由策略规则（写入 `rules.json` 并热更新 `PolicyPlane`）与 `activeProfileId`，绝不修改 Provider Keychain 凭据或系统代理配置。
- `crates/qioqio-daemon/src/launch.rs`：
  - 实现 `LaunchManager`，优先从 `ports.launch_pool` (`[18100, 18199]`) 分配独立 loopback `FrontendServer`（带独立 `Proxy-Authorization` secret），池满回退临时端口并如实标记 `portSource = "ephemeral"`。
  - 直接经 `tokio::process::Command::new(&executable)`（无 shell）拉起目标进程，保留原参数、工作目录与用户环境，仅注入代理环境变量与可选 CA 证书路径；保存的 `LaunchSession.args` 自动对密钥参数脱敏。
  - 启动权限不足/文件不存在时立即关闭临时监听器、零端口泄漏；进程自然退出或显式 `stop` 后回收监听器并更新活跃实例。
- `crates/qioqio-daemon/src/control.rs`：解锁并实现 `GET /api/discovery`、`POST/GET/PATCH/DELETE /api/applications`、`POST /api/applications/{id}/profile`、`GET /api/agents/unknown`、`POST /api/agents/unknown/{id}/{ignore,convert}`、`GET/POST/DELETE /api/agents/profiles`、`GET/POST /api/launch`、`GET /api/launch/{id}`、`POST /api/launch/{id}/stop`。

### 3. Rust CLI `shim` & `launch` 与安装包装脚本
- `crates/qioqio-cli/src/shim.rs`、`main.rs`、`lib.rs`：
  - 新增 `qioqio shim install|uninstall|status|path-block [--dir DIR] [--rc-file FILE] [TOOLS...]`：默认安装至 `$QIOQIO_SHIM_DIR` 或 `~/.local/share/qioqio/bin`；凭 `# qioqio cli-integration shim` 文件头严格区分 QioQio wrapper 与用户既有二进制，存在外部文件时拒绝覆盖或删除；不静默改写 shell rc（仅在显式 `--rc-file` 时维护可逆 marker 块）；wrapper 经排除 shim 目录后的真实可执行 `exec "$REAL_BIN" "$@"`，完整保留参数、cwd、用户环境与退出码。
  - 新增 `qioqio launch [--proxy-url URL] [--] <cmd> [args...]`：直接拉起子进程并注入代理环境变量，透传子进程真实退出码。
- `packaging/install-cli-shim.sh`：移除 `[RETIRED]` 占位提示，恢复为定位 `qioqio` 二进制并转发执行 `qioqio shim` 的包装器。

### 4. 前端 UI 接入 (`app/src/`)
- `schema.ts` / `client.ts` / `adapters.ts` / `types.ts` / `serverSync.ts` / `useQio.ts`：完整接通手工创建/删除 Agent、未知进程验证等级与 `设为绕过`、Agent Profiles 保存/切换与 SSE 精准刷新。
- `Agents.tsx` / `AgentInspector.tsx`：未知进程展示 `已验证进程身份 / 启发式推断 / 无法识别` 标签与判断依据；详情抽屉展示桌面端 `accessNote` 边界说明、活跃进程实例列表与 Agent Profile 切换器。

---

## 三、验证结果与覆盖范围

- **Rust 单元测试与集成测试**：`RUSTC_WRAPPER= cargo test --workspace --offline` → **652 passed, 0 failed, 1 ignored**（`manual_real_machine_probe`，需真实 Redirector.app），新增测试覆盖：
  - `qioqio_daemon::agents::tests::pid_reuse_never_merges_into_old_process_instance`（注入 `FakeProcessInfo` 验证 PID 复用时旧实例立即失活、绝不串号）
  - `qioqio_daemon::agents::tests::child_process_inherits_agent_with_explicit_evidence_and_best_effort_only`（父子进程归因携带 `child_of_pid` 依据且诚实保持非 `Authoritative`）
  - `qioqio_daemon::agents::tests::process_exit_clears_running_and_pids`（进程退出后 `running=false` 与 `pids` 清空）
  - `qioqio_daemon::agents::tests::unknown_verification_levels_triage_and_profile_isolation`（未知进程核验等级防伪、忽略/转正/绕过、Profile 隔离）
  - `qioqio_daemon::tests::control_api::stage02_agents_unknown_triage_profiles_and_launch_lifecycle`（Control API 全链路 + 0644 权限拒绝 403 零泄漏 + 真实 `/bin/sh` Launch 会话脱敏与 Stop 清理）
  - `qioqio_cli::shim::tests::*`（拒绝覆盖非 QioQio 二进制；实际运行安装后的 shim 与 `launch_wrapper` 验证含空格参数、工作目录、用户环境变量、代理环境变量与非零退出码 `42`/`7` 完整保留；可逆 rc marker 块）
- **Clippy 静态检查**：`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` → **0 warnings / 0 errors**。
- **前端检查**：`app/` 下 `bun test`（10 pass, 0 fail）、`./node_modules/.bin/tsc --noEmit`（0 errors）、`pnpm build`（通过）。

---

## 四、已知边界与诚实披露

- 本阶段不涉及 Provider Keychain 写入与连接探测（Stage 03），也不接管真实 macOS 系统代理（Stage 08）。
- 在系统代理模式下，非受控进程目前仅按本机 Socket / 进程起止信息做尽力归因，无法提供像 `ConsoleLaunch` / `CLI Wrapper` 那样彻底跳过 Gateway 的单进程级 Bypass（会在策略评估中诚实降级为 `passthrough` 并写入 Trace 说明）。
