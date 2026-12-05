# QioQio 用户手册

面向 macOS 用户的安装、配置与日常操作指南。端口与行为以契约为准：
`docs/implementation/00-port-map.md`（端口唯一来源）与 `docs/implementation/00-api-contract.md`（API 契约）；架构语义见 `.qioqio-pack/QioQio_Implementation_Prompt_Pack/ARCHITECTURE_DECISIONS.md`。本文如与上述契约冲突，以契约为准。

---

## 1. QioQio 是什么

QioQio 是 macOS 本地 AI 网络控制与路由产品。它识别经过本地接入层的 LLM Endpoint，按你的策略选择**保持原模型**或**改写到指定模型/Provider**；普通网络流量和不支持的请求安全透传。

开始使用前，请了解三条边界（ARCHITECTURE_DECISIONS §8/§10）：

- **默认只观察，不改写**：首次接入默认策略为 `keep`（保持原模型、只记录），你明确配置 `route` 后才会改写模型/Provider。
- **只记录元数据**：不保存 Prompt、响应正文、Authorization、Cookie、Token。
- **不碰你的网络底座**：不修改 DNS、VPN、路由表或 Clash/Mihomo 配置。Clash 的 `127.0.0.1:7890` 只是可选的上游，**不是 QioQio 的端口**。

## 2. 端口速查

| 组件 | 默认地址 | 说明 |
|---|---|---|
| HTTP Proxy Frontend | `127.0.0.1:18080` | 系统代理 / CLI Shim 的 HTTP 入口 |
| Internal MITM | `127.0.0.1:18081` | 内部链路（仅 Frontend 携私有 token 访问），不对用户暴露、不可编辑 |
| Gateway | `127.0.0.1:8787` | 本地 LLM Gateway |
| Control API | `127.0.0.1:18082` | 控制面；除 `GET /api/health` 外均需本地 token |
| SOCKS5 Frontend | `127.0.0.1:18083` | 默认关闭（`socksEnabled=false` 时不监听） |
| Console Launch 端口池 | `18100–18199` | 每个 Launch Session 一个独立 loopback 入口 |
| Clash/Mihomo 上游 | `127.0.0.1:7890` | 你已有的服务，仅作上游，配置在 `upstream` 一栏 |

全部端口只绑定 `127.0.0.1`，可配置（设置页分项编辑 / `PATCH /api/config`，冲突返回 409）。唯一持久化位置：`~/Library/Application Support/QioQio/config.json`（0600）。本地 token 文件：`~/Library/Application Support/QioQio/state/control-api-token`（0600）。

## 3. 安装

**依赖**：macOS；`mitmdump`（`brew install mitmproxy`）、`python3`、`curl`、`openssl`、`networksetup`、`lsof`。

```bash
cd macos-agent-router-mvp
./scripts/install.sh          # 检查依赖、创建 .runtime/；不装根证书、不改代理/VPN
./scripts/install.sh --dev    # 另建 .venv 并安装 pytest（仅开发需要）
```

**启动 daemon**（默认 `services_only`：只起本地服务，**不动系统代理**）：

```bash
python -m router.control start     # 后台启动
python -m router.control status    # 健康状态
python -m router.control doctor    # 结构化体检（端口/依赖/journal/网络）
python -m router.control stop      # 停止
```

路由常用命令也可经 `./scripts/routerctl.sh`（`snapshot` / `takeover` / `restore` / `status` / `discovery` / `launch` / `sessions` / `recover` / `doctor` 等）。

## 4. 首次启动：7 步引导

首次打开 UI 会进入 7 步引导（每一步动画由真实检查结果驱动，无假进度）：

| 步 | 名称 | 实际发生的事 |
|---|---|---|
| 1 | 检查 macOS 环境 | 读取 macOS 版本、`networksetup` 可用性、现有代理/PAC 状态、五端口实时占用（`POST /api/onboarding/env-check`） |
| 2 | 检查 Daemon 与端口 | 连接 daemon（`GET /api/daemon/health`），分项显示 HTTP Frontend / SOCKS5 / MITM（只读）/ Gateway / Control API 五个端口与健康。Daemon 不可达时给出「启动 qioqiod 后点重试」提示 |
| 3 | 选择接入方式 | 四种接入方式**多选**开关（可并存；Network Extension 只读），PATCH 实时生效 |
| 4 | 保存原始代理配置 | 真实写入代理快照 + Recovery Journal（`POST /api/onboarding/backup`）；「快照已保存」只在成功后显示真实 `snapshotPath`。此步先于任何系统设置写入 |
| 5 | 配置第一个 Provider | 选择 Provider 预设、填 API Key；Key 随 `POST /api/onboarding/provider` 交后端写入 macOS Keychain，**提交后 UI 立即丢弃**，不落盘不回显 |
| 6 | 执行测试请求 | 经本地 Gateway 发真实探测请求（`POST /api/gateway/test-request`），显示首 Token 延迟与 marker；不触碰真实 Provider 凭据链路以外的外部服务 |
| 7 | 启用接管 | 完成时执行 `POST /api/takeover`。**这是第一个写入系统网络设置的步骤**，需要你确认（见 §8）。完成后所有 Agent 默认保持原模型（keep） |

点「稍后设置」可跳过引导，之后随时可在设置页重新执行各项。

## 5. 四种接入方式（可并存）

接入方式不是互斥单选，四个开关可同时开启（ARCHITECTURE_DECISIONS §3）。UI 在「Agent 与接入」页的「接入方式（可并存）」卡片中分别启停。

### 5.1 System Proxy（系统代理接管）

接管遵循 macOS 系统代理设置的应用。

1. 设置页 / 首页 Takeover 开关 → 先看冲突预览（`POST /api/takeover {"dryRun": true}`：端口冲突 + 应用预览）。
2. 确认后正式接管（`POST /api/takeover`）。事务流程：新快照 → Journal 落盘（先于任何写入）→ 逐服务 apply（HTTPS→HTTP→可选 SOCKS，任一失败自动回滚已应用部分）→ 验证 → active。
3. **接管会被拒绝的情况**：系统已启用 PAC/WPAD（effective 或所选服务级）；系统代理已指向 QioQio 自身（防代理环）。
4. 可选 SOCKS 接管：`POST /api/takeover {"takeoverSocks": true}`，SOCKS 入口（18083）必须已在运行，否则 409。**先启用 SOCKS 入口**：设置页当前没有 socksEnabled 开关（UI-API-5 如实修正）——编辑 `~/Library/Application Support/QioQio/config.json` 的 `ports.socksEnabled: true`（或 `PATCH /api/config` `ports.socksEnabled`，注意 client 类型已含该字段）后重启 daemon；UI 的 SOCKS 接管开关属产品化待办（后端已就绪）。
5. 停止/还原：`POST /api/proxy/restore`。只有当前系统配置仍等于 QioQio 接管值（lastAppliedSnapshot）时才自动恢复；若期间被你或别的程序改走，进入冲突流程（见 §7.5），**绝不覆盖你的修改**。

### 5.2 CLI Integration / PATH Shim（终端命令接管）

让终端里输入 `codex`、`claude` 等命令时自动经过 QioQio 启动器（为子进程注入代理环境）。

1. 预览（默认 dry-run，不写任何文件）：

   ```bash
   python -m router.cli shim install --agent codex
   ```

   输出会解析出真实二进制路径（跳过 shim 自身、跟随 symlink），并给出完整 shim 脚本与 PATH block。
2. 实际安装（`--yes` 只写入 QioQio 自己的 shim 目录，**真实二进制永不被覆盖**；拒写非 QioQio 标记文件）：

   ```bash
   python -m router.cli shim install --agent codex --yes
   ```
3. **PATH 修改由你手工完成**：工具会把 idempotent 的 PATH block（marker：`# >>> qioqio cli-integration >>>`）打印出来供你粘贴进 shell 配置；它绝不代写你的 shell 配置文件。若使用库函数写入，首写会自动备份为 `<rc>.qioqio-backup-<时间戳>`，可完整撤销。
4. 行为约定：QioQio 不可用时 shim **默认 fail**（结构化报错退出，绝不静默直连）；只有你显式传 `--on-unavailable direct` 才直连。
5. 状态与卸载：`shim status`（是否安装/是否 shadowing）；卸载 `shim uninstall --yes` 并删除 shell 配置里的 PATH block。

### 5.3 Console Launch（控制台启动）

从 QioQio 直接启动 Agent，创建 Launch Session 与**专属本地代理入口**（权威归因）。

- UI：「Agent 与接入」页 Console Launch 卡片（显示池端口、启动/停止）。
- CLI：`./scripts/routerctl.sh launch --name my-agent --cwd "$PWD" -- python3 agent.py`；CLI wrapper（attach-stdio）用 `python -m router.cli launch --agent codex`。
- 每会话从端口池 18100–18199 分配独立 loopback 端口并绑定 session secret（防本机其他进程冒用归因）；池满回退临时端口（会话中标注），显式禁用回退时返回 409 `launch_pool_exhausted`。
- attach 模式：stdin/stdout/stderr 继承，Ctrl-C 直达子进程，退出码透传，如同直接运行。
- 环境注入：`HTTP(S)_PROXY` 等四变量必注入；`NO_PROXY` 保留你的原值并追加 loopback；`ALL_PROXY` 默认不注入；TLS 相关变量只增不减，绝不关闭证书校验。

### 5.4 Network Extension / Local Capture（只读保留）

为不遵循系统代理、也无法通过启动器控制的应用保留的透明捕获路线。**本轮未重新实现**：UI 中该开关只读，尝试修改返回 409 `not_available`。涉及 mitmproxy Redirector 系统扩展的安装/移除需管理员授权（见 §8 补充）。

## 6. Provider Key 配置（Keychain，不回显）

位置：「模型与上游」页。

1. 新建 Provider（名称、Base URL、协议；不预填任何延迟/健康假数据，初始显示「未测试」）。
2. 输入 API Key 并提交：Key 经 `PUT /api/providers/{id}/key` 直接写入 **macOS Keychain**（`security add-generic-password`，Key 经 stdin，不进命令行参数、不落盘、不进日志），提交后 UI 内存即刻丢弃。
3. API 与 UI **永不回显 Key**：只返回 `keyStored` 布尔。真实 Keychain 下 `keyUpdatedAt` 可能显示为空——`security` CLI 不提供条目时间戳，QioQio 如实显示而不编造。
4. 连通性测试：Provider 卡片「测试」→ `POST /api/providers/{id}/test`（metadata-only 探测）。
5. 删除 Key：`DELETE /api/providers/{id}/key`，或稍后在「钥匙串访问」中删除 `QioQio.ProviderKeys` 条目。

Key 不写浏览器 localStorage、不进快照、不进任何日志——卸载时按 §9 清理即可彻底移除。

## 7. 日常操作

### 7.1 请求记录

「请求记录」页：应用 / 状态 / 仅改写 / 搜索为**服务端过滤**；游标「加载更多」分页。抽屉详情显示完整决策信息：

- LLM 请求：模型、Provider、策略、规则命中、延迟、Token 用量（标注 `usage.quality`：上游上报 vs 本地估算）。
- passthrough / tunnel 请求：独立「连接元数据 · 未解密」版块（主机/方法/字节/时长），不显示模型与 Token。
- 任何记录都不含 Prompt 正文或凭据。

### 7.2 路由规则（五种策略）

首页快捷策略与「路由规则」页是**同一套有序规则数据**。五种策略：

| 策略 | 语义 |
|---|---|
| `inherit` | 删除该 Agent 专属覆盖，继承默认规则（默认规则=keep） |
| `route` | 经过 Gateway 解析，按规则改写模型/Provider，可选 fallback |
| `keep` | 经过 Gateway 解析并记录模型/用量，保持原模型与原 Provider |
| `passthrough` | 仍经 QioQio 监控链、记录连接元数据；不加密解析、不解析请求、不改写 |
| `bypass` | 入口层完全绕过 QioQio，不进 Gateway，也不出现在普通请求记录 |

规则要点：

- 自定义规则有明确顺序；默认规则固定最后；**改动只影响新请求**（请求开始时冻结策略快照）。
- 改写前可在规则页「模拟匹配」验证：走后端唯一 PolicyEvaluator 的 dry-run，显示 decision/strategy/phase/逐条 trace，无副作用。
- **System Proxy 接入的应用不能应用级 `bypass`**（系统代理无法按进程豁免，API 返回 409 `bypass_unavailable_for_ingress` 并给原因）；改用 `passthrough` 或按 Endpoint/Host 绕过。CLI/Console Launch 接入的 Agent 才能真实离场。

### 7.3 网络诊断

「网络诊断」页：检查为后端**真实执行**（`POST /api/diagnostics/checks`）：端口冲突、依赖、Journal 状态、系统代理可读、上游可达、Internet 可达（独立一行）。断连时检查按钮禁用，不显示假结果。

- 当前系统代理 vs 接管前备份可对拍（`GET /api/proxy/current` vs `GET /api/proxy/backup`），快照缺失时如实显示不可用并给指引。
- Gateway / System Proxy / Upstream / Internet 健康在状态胶囊中**分开显示**。

### 7.4 恢复（Recovery）

- 任何系统代理写入前，QioQio 先把完整快照持久化到 Recovery Journal；崩溃、断电、重启后可用 `./scripts/routerctl.sh recover --force` 按 Journal 恢复。
- Watchdog 故障策略（独立于 UI 与主控制进程）：Frontend 挂 → 先重启（预算 2 次），耗尽才恢复你的原代理；Gateway 挂 → 只重启 Gateway，**绝不碰代理**，普通流量继续透传；上游连续 3 次不可达 → 恢复你的原代理配置（不是切直连）。
- 恢复后分别验证三项：原代理配置已还原、上游可达、Internet 可达（缺一不可，报告分开记录）。
- 恢复失败且系统代理仍指向 QioQio 时，Frontend 保持存活，避免断网。

### 7.5 冲突三选项

接管期间，若你或 Clash 等其他程序修改了系统代理，QioQio 检测到**外部变更**后让出所有权、不静默覆盖，UI 弹出冲突处理，三个选项：

| 选项 | 行为 |
|---|---|
| `keep-user` | 尊重外部修改：QioQio 停止接管、绝不回写 |
| `retake` | 基于当前新设置重新执行完整接管事务（新快照自动成为新备份） |
| `restore-backup` | 恢复到 QioQio 接管前的备份——**需二次确认**（`confirm: true`）才会覆盖 |

在冲突未解决时直接「停止」，QioQio 同样不会回写任何代理配置（Journal 进入 `external_change`，结果标记 `conflict: true`）。

## 8. 需要你亲自授权的操作

以下操作涉及系统级更改，QioQio 在开发/测试阶段从未自动执行，只有你明确操作才会发生：

| 操作 | 触发方式 | 说明 |
|---|---|---|
| **真实系统代理接管** | 首次启动第 7 步「启用接管」/ 首页 Takeover 开关 / `POST /api/takeover`（非 dryRun） | 唯一写入 macOS 网络设置的路径。所有自动化验证都只跑过 dry-run 与隔离环境；点开关前的任何时刻系统代理都不会被改动。还原随时可用（§7.4/§7.5） |
| **证书信任** | `scripts/trust-ca.sh`（opt-in） | 本地 MITM 链路的项目内 CA 需要**你**确认信任（脚本会显示证书指纹并打印明确的 `security add-trusted-cert` 命令，仅登录钥匙串用户级，不装系统级）。不信任时：走系统信任库的应用无法完成 TLS 拦截，未知/不支持流量仍安全透传，不影响普通上网 |
| **PATH 修改** | 你手工把 shim 安装时打印的 PATH block 粘贴进 shell 配置 | CLI Shim 安装只写 QioQio 自己的 shim 目录；工具绝不代改你的 shell 配置文件，也绝不修改系统 PATH |
| **launchd 安装** | 产品化阶段提供安装器时，由你确认 | 当前 MVP **未安装任何 launchd 服务**（Watchdog 以手动/子进程方式运行）；开机自启与 launchd plist 打包属后续产品化交付，提供时同样需要你显式授权 |

补充：mitmproxy Redirector 系统扩展的安装/卸载（Network Extension 保留路线）需**管理员授权**，且仅在你显式传 `--remove-redirector` 时执行（见 §9）。QioQio 自身不修改 DNS、VPN、路由表、Clash 配置，也不需要 sudo。

## 9. 卸载

按顺序执行，保证网络与密钥彻底清理：

1. **还原并停止服务**：

   ```bash
   ./scripts/routerctl.sh restore      # 系统代理仍指向 QioQio 时还原；有冲突先走 §7.5
   python -m router.control stop
   ```

2. **移除 CLI Shim**：`python -m router.cli shim uninstall --yes`，并删除 shell 配置中的 PATH block（粘贴时保留的备份 `<rc>.qioqio-backup-<时间戳>` 可用于核对）。
3. **删除 Provider Key**：删除 Key 前先经 UI 或 `DELETE /api/providers/{id}/key` 移除 Keychain 条目（或稍后手动在「钥匙串访问」删除 `QioQio.ProviderKeys`）。
4. **清理运行时**：

   ```bash
   ./scripts/uninstall.sh --purge-runtime --yes    # 停进程 + 删除 .runtime（日志与项目本地 CA）
   ```

   默认不带参数时**只停进程**。`--remove-redirector` 才会移除 Mitmproxy Redirector 应用与系统扩展（需管理员授权）。该脚本绝不触碰 Clash/Mihomo、系统代理设置、VPN 以及 `.runtime` 之外的证书。
5. **删除配置与数据**：移除 `~/Library/Application Support/QioQio/`（config.json、token、Journal、providers/settings 等全部本地状态）。
6. 核对：系统设置 → 网络 → 详细信息，确认 HTTP/HTTPS（及 SOCKS，若曾接管）代理已还原为你的原值；浏览器正常上网即卸载完成。

## 10. 当前实现状态与限制（如实声明）

- 后端为 MVP Python daemon（`macos-agent-router-mvp/`），Gateway 为本地 mock gateway：路由/策略/记录链路已实测，真实 Provider 的真实改写属产品化内容。
- Tauri 桌面壳仍为骨架：宿主桥未注入 token 时，UI 如实显示「后台服务未运行或不可达」，不会显示假绿灯。
- UI 的 SOCKS 接管开关、`addAgent`/`removeAgent`（当前如实提示「后端暂不支持」）、Network Extension 启用、launchd 安装器、shim 打包 runtime 为已知待办/契约缺口。
- 端口、端点与行为如与本文描述不符，以 `docs/implementation/00-port-map.md` 与 `docs/implementation/00-api-contract.md` 为准。

---

*依据：`docs/implementation/00-port-map.md`、`00-api-contract.md`、stage-1 至 stage-7 阶段报告、`.qioqio-pack/QioQio_Implementation_Prompt_Pack/ARCHITECTURE_DECISIONS.md`、`app/src/onboarding/Onboarding.tsx`（7 步定义）与 `macos-agent-router-mvp/scripts/{install,uninstall,trust-ca,routerctl}.sh`、`router/cli.py`、`router/shim.py`。*
