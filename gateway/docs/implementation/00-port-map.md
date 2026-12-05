# 00 — 端口契约（Stage 0，唯一来源）

本文档是 QioQio 全部服务端口的**唯一事实来源**（ARCHITECTURE_DECISIONS §9「端口必须统一配置、启动前冲突检测、只绑定 Loopback、数字是默认值不是硬编码」）。后续任何阶段需要端口数字时引用本文档，不得在代码里新造默认值。

## 1. 端口基线表

| 组件 | 默认地址 | 用途 | 现状（本轮实测） |
|---|---|---|---|
| HTTP Proxy Frontend | `127.0.0.1:18080` | System Proxy / CLI wrapper 的 HTTP 入口（HTTP 代理 + CONNECT） | 已实现：`router/frontend.py:119`（默认 18080）、`orchestrator.py:52`、`control.py:234`；README.md:120 |
| Internal MITM | `127.0.0.1:18081` | 仅允许 Frontend 携带私有 token 访问（llm_require_internal_token） | 已实现：`frontend.py:121`、`orchestrator.py:53`、`control.py:235`；token 门禁 `addons/llm_interceptor.py:449-461` |
| Gateway | `127.0.0.1:8787` | 本地 LLM Gateway（MVP 为 mock gateway） | 已实现：`gateway/mock_gateway.py:350`（默认 8787）、`orchestrator.py:54`、`control.py:236`；README.md:122 |
| Control API | `127.0.0.1:18082` | supervisor/控制面 | 已实现但**无认证**：`control.py:233`、`control.py:15`；正式 UI 接入前必须加本地认证（ARCH §9） |
| SOCKS5 Frontend | `127.0.0.1:18083` | 第一版仅 TCP CONNECT | **缺失**：全仓 grep `18083`（py/rs/ts/tsx）0 命中；MVP 拒绝 SOCKS 接管（`system_proxy.py:324-325`）；阶段 5 新建 |
| Clash/Mihomo upstream | `127.0.0.1:7890` | **用户已有服务，仅作上游**；不是 QioQio 端口，绝不写进 QioQio 监听配置 | MVP 仅作上游探测/显式 upstream（README.md:74,271；orchestrator.py:205-230）；**注意 UI 原型把 7890 当 Gateway 端口（mock.ts DEFAULT_SETTINGS.port、Onboarding.tsx:72）属必须迁移的错误** |
| Console Launch proxy | 动态端口 | 每个 Launch Session 独立 loopback 入口（权威归因） | 已实现为**临时端口**：`launch.py:52-56` `_free_port()` 绑 `127.0.0.1:0`；产品化改为受控端口池（见 §5） |

## 2. 绑定与冲突规则（硬性）

1. **只绑 loopback**：所有监听 host 固定 `127.0.0.1`；Control API 已有先例拒绝非 loopback 绑定（`control.py:267-269`），其余组件同样处理。
2. **启动前冲突检测**：Frontend/MITM/Gateway 端口启动前 `_port_free` 检查（`orchestrator.py:270-275`）；产品版检测范围扩大为 §1 全表 + 端口池区间。
3. **防代理环**：upstream 端口不得等于 listen/mitm 端口、listen ≠ mitm（`frontend.py:157-164` `_validate_ports`）；系统代理现指向本 router 时拒绝接管（`orchestrator.py:217-221`）。
4. **upstream 是用户的**：7890 只出现在 `upstream` 配置里；展示为「上游」不是「端口」。PAC/自动发现激活时拒绝自动推导 upstream（`orchestrator.py:224-229`）。
5. **MITM 不对用户暴露**：18081 仅 Frontend→addon 内部链路 + token；UI 与文档不提供修改入口（只读展示）。

## 3. 唯一配置来源（single source of truth）

```
crates/qioqio-core/src/ports.rs        # PortsConfig 类型 + 默认值 + 校验（阶段 1 落地）
        │ 序列化为
        ▼
~/Library/Application Support/QioQio/config.json   # 运行时唯一持久化位置（0600，atomic write）
        │ 注入
        ├─► Rust daemon 各服务（启动参数/环境）
        ├─► Control API  GET /api/config · PATCH /api/config（校验冲突后写回）
        ├─► Recovery Journal（expectedPort/listenHost/mitmPort/gatewayPort/controlPort，recovery.py:111-126 同形）
        └─► UI（只读展示 + 经 PATCH /api/config 修改；永不本地保存端口）
```

```ts
type PortsConfig = {
  frontend: number;        // 默认 18080
  mitm: number;            // 默认 18081（只读）
  gateway: number;         // 默认 8787
  control: number;         // 默认 18082（UI 不直连，见 §4）
  socks: number;           // 默认 18083；socksEnabled=false 时不监听
  launchPool: [number, number];  // 默认 [18100, 18199]；动态分配，见 §5
  upstream: string;        // 默认 "auto"；显式形如 http://127.0.0.1:7890；"none"=直连
};
```

校验规则（PATCH /api/config 时逐条执行，失败返回 409 + 冲突详情）：
- 五个服务端口互不相等、不落在 launchPool 区间；
- 不等于本机已知占用（实时探测）；
- upstream 端口 ≠ frontend/mitm/socks；
- 全部在 1024-65535；绑定 host 恒为 127.0.0.1（不可配置）。
- 兼容环境变量（迁移期）：MVP 的 `--proxy-port/--mitm-port/--gateway-port/--control-port`（control.py:233-236）与 `AGENT_ROUTER_*` 路径变量继续可读；产品版一律以 config.json 为准。

## 4. UI 如何安全访问 Control API（18082 的认证桥）

MVP 18082 无认证（control.py:15）。正式接入前建立桥接（阶段 1 交付，二选一，SSE/长连接场景优先 UDS）：

1. **UDS 桥（推荐）**：daemon 监听 `~/Library/Application Support/QioQio/control.sock`（0600），Tauri 主进程经 UDS 调 Control API，向 WebView 注入 typed client；loopback HTTP 仅保留给脚本/CLI 调试。
2. **token 桥**：daemon 启动生成随机 token 写 0600 文件（沿用 orchestrator.py:232-237 internal token 先例），Tauri 主进程读取后以 `Authorization: Bearer` 附加到 loopback 请求；18082 对无 token 请求只允许 GET /api/health。

无论哪种：WebView 前端永不直接持有 token 原文以外的网络权限；capabilities 保持最小；CSP 从 null 收紧（00-repository-audit.md §2.4）。

## 5. Console Launch 端口池

- 现状：`launch.py:52-56` 每次绑 `127.0.0.1:0`（OS 分配临时端口），已验证可用但不可预测、难审计。
- 契约：产品版从 `launchPool [18100,18199]` 顺序分配 + 冲突跳过；分配失败再回退临时端口并在 LaunchSession 里标记。端口写进 LaunchSession.proxyPort（launch.py:319 已有字段）与 Recovery Journal。池耗尽返回 409 `launch_pool_exhausted`。

## 6. UI 展示要求（对 00-ui-migration-map.md 的约束）

- 删除单一 `Settings.port` / Onboarding 端口选择（7890/7891/8899 选项，Onboarding.tsx:197）；设置页展示 §3 PortsConfig 分项端口（可编辑 frontend/gateway/socks/launchPool，mitm 只读，upstream 单独一栏）。
- Gateway 状态胶囊显示 `gateway` 与 `frontend` 分开的健康（RuntimeStatus 对应字段），不再共用一个「端口」。
- 诊断页冲突检查覆盖 §1 全表 + launchPool。
