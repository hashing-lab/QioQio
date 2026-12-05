# 本地 CLI Agent 入站 TLS 指纹真实样本与碰撞分析

本文档记录在隔离临时 `QIOQIO_HOME` 下，使用 [`scripts/sample-local-agents.sh`](../scripts/sample-local-agents.sh) 启动全新 `qioqio-daemon`（仅对受测子进程注入 `HTTPS_PROXY` / `NODE_EXTRA_CA_CERTS` / `SSL_CERT_FILE`，不修改全局系统代理、Keychain 或外部网络配置），对本机真实安装的 Agent CLI 进行多次独立进程实测采集，并单独列出解析对照客户端（`curl`、`node`）的实测结果。

> [!NOTE]
> 本文档不包含任何 API Key、Token、原始 ClientHello 字节或用户提示词正文；路径中的用户主目录已统一脱敏为 `$HOME`。

---

## 1. 测试环境与运行时栈

| 类别 | 组件 | 实测版本 / 路径 | TLS / HTTP 实现栈 | 备注 |
| --- | --- | --- | --- | --- |
| 真实 Agent CLI | `claude` | `2.1.311 (Claude Code)`（ARM64 原生 Mach-O，`/opt/homebrew/bin/claude`） | Bun / BoringSSL，`http/1.1` ALPN | 本机默认配置上游 `open.bigmodel.cn/api/anthropic` |
| 真实 Agent CLI | `pi` | `1.6.0`（`$HOME/.bun/bin/pi` -> `@earendil-works/pi-coding-agent` via `#!/usr/bin/env node`） | Node.js `v26.13.1` / OpenSSL，`http/1.1` ALPN | 本机默认配置上游 `open.bigmodel.cn/api/coding/paas/v4` |
| 解析对照组 | `curl` | `curl 8.7.1 (x86_64-apple-darwin24.0)` | LibreSSL/3.3.6 + nghttp2/1.64.0，`h2` ALPN | 非 Agent；用于多 ALPN / 多扩展对比 |
| 解析对照组 | `node` | `v26.13.1`（`/opt/homebrew/bin/node`） | Node.js OpenSSL TLS 客户端，`http/1.1` ALPN | 非 Agent；用于验证同运行时 TLS 栈碰撞 |

**抓包与拓扑说明**：
- 隔离环境使用临时目录 `mktemp -d`，开启 `qioqio-daemon serve` 随机绑定本地 Frontend / MITM / Control API 端口（未动用系统 18080/18082 常驻实例）。
- `claude` 与 `pi` 均按其本机默认上游域名（`open.bigmodel.cn:443`）直连本次隔离测试的 `QioQio Frontend -> MITM` 链路，中间**未再经由另一层 Router 二级代理**。
- 每个样本均通过 `scripts/sample-local-agents.sh` 轮询 `lsof -iTCP -sTCP:ESTABLISHED -nP` 记录前端连接与子进程 PID 对照（共采集 `261` 条 socket-PID 观察事件），并与 `/api/requests` 返回的 `ingressTls` 逐条交叉核验。

---

## 2. 真实 Agent CLI 样本数据（各 3 次独立进程）

### 2.1 `claude`（`2.1.311 (Claude Code)`）

| Run | PID | Request ID | 方法与目标路径 | HTTP 状态 | `capturePoint` / `status` | TLS / ALPN / SNI | JA4 | JA3 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `35870` | `req-5` | `POST open.bigmodel.cn/api/anthropic/v1/messages` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d1713h1_5b57614c22b0_7f527383e249` | `1523504b38f0fae0d881d4b6554aac1b` |
| 2 | `36137` | `req-6` | `POST open.bigmodel.cn/api/anthropic/v1/messages` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d1713h1_5b57614c22b0_7f527383e249` | `1523504b38f0fae0d881d4b6554aac1b` |
| 3 | `36424` | `req-7` | `POST open.bigmodel.cn/api/anthropic/v1/messages` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d1713h1_5b57614c22b0_7f527383e249` | `1523504b38f0fae0d881d4b6554aac1b` |

- `ja3Raw`：
  `771,4865-4866-4867-49195-49199-49196-49200-52393-52392-49161-49171-49162-49172-156-157-47-53,0-23-65281-10-11-35-16-5-13-18-51-45-43,4588-29-23-24,0`
- `parserVersion`：`qioqio-tls-fp/1`
- 一致性：3 次独立进程重启后，JA4 与 JA3 **100% 一致**。

### 2.2 `pi`（`1.6.0` on Node `v26.13.1`）

| Run | PID | Socket `lsof` 进程名 | Request ID | 方法与目标路径 | HTTP 状态 | `capturePoint` / `status` | TLS / ALPN / SNI | JA4 | JA3 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `36700` | `node` | `req-8` | `POST open.bigmodel.cn/api/coding/paas/v4/chat/completions` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d5212h1_b262b3658495_e44827223d20` | `209633c917b89d87ebf00565d15105b5` |
| 2 | `36806` | `node` | `req-9` | `POST open.bigmodel.cn/api/coding/paas/v4/chat/completions` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d5212h1_b262b3658495_e44827223d20` | `209633c917b89d87ebf00565d15105b5` |
| 3 | `36931` | `node` | `req-10` | `POST open.bigmodel.cn/api/coding/paas/v4/chat/completions` | `200` | `frontend_connect_mitm` / `captured` | `TLS 1.3` / `http/1.1` / `true` | `t13d5212h1_b262b3658495_e44827223d20` | `209633c917b89d87ebf00565d15105b5` |

- `ja3Raw`：
  `771,4866-4867-4865-49199-49195-49200-49196-158-49191-103-49192-107-163-159-52393-52392-52394-49325-49311-49245-49249-49239-49235-162-49324-49310-49244-49248-49238-49234-49188-106-49187-64-49162-49172-57-56-49161-49171-51-50-157-49309-49233-156-49308-49232-61-60-53-47,65281-11-10-35-22-23-13-43-45-51-0-16,4588-4587-4590-29-23-30-24-25-41-256-257,0`
- `parserVersion`：`qioqio-tls-fp/1`
- 一致性：3 次独立进程重启后，JA4 与 JA3 **100% 一致**。

---

## 3. 解析对照客户端样本（非 Agent，仅用于解析与碰撞对照）

| 对照工具 | Run | PID | Request ID | 目标请求 | HTTP 状态 | TLS / ALPN | JA4 | JA3 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `curl` (`8.7.1`) | 1 | `35281` | `req-1` | `GET api.anthropic.com/v1/messages` | `400` | `TLS 1.3` / `h2` | `t13d4907h2_0d8feac7bc37_7395dae3b2f3` | `375c6162a492dfbf2795909110ce8424` |
| `curl` (`8.7.1`) | 2 | `35388` | `req-2` | `GET api.anthropic.com/v1/messages` | `400` | `TLS 1.3` / `h2` | `t13d4907h2_0d8feac7bc37_7395dae3b2f3` | `375c6162a492dfbf2795909110ce8424` |
| `node` (`v26.13.1`) | 1 | `35501` | `req-3` | `GET api.anthropic.com/v1/messages` | `405` | `TLS 1.3` / `http/1.1` | `t13d5212h1_b262b3658495_e44827223d20` | `209633c917b89d87ebf00565d15105b5` |
| `node` (`v26.13.1`) | 2 | `35646` | `req-4` | `GET api.anthropic.com/v1/messages` | `405` | `TLS 1.3` / `http/1.1` | `t13d5212h1_b262b3658495_e44827223d20` | `209633c917b89d87ebf00565d15105b5` |

---

## 4. 指纹碰撞分析与架构结论

1. **`claude` vs `pi` 未发生碰撞**：
   - `claude`（`2.1.311`）使用内嵌 Bun/BoringSSL（17 cipher / 13 ext，JA4 `t13d1713h1_5b57614c22b0_7f527383e249`）。
   - `pi`（`1.6.0`）基于系统 `/opt/homebrew/bin/node v26.13.1`（OpenSSL，52 cipher / 12 ext，JA4 `t13d5212h1_b262b3658495_e44827223d20`）。
   - 两者在 cipher 列表、扩展数量（含 GREASE 后 `ja4` raw 排序）及扩展列表哈希上均完全不同，可清晰区分。
2. **`pi` vs 通用 `node v26.13.1` 发生精确 TLS 栈碰撞**：
   - 对比 `req-3` / `req-4`（裸 `node` 发送 HTTP GET）与 `req-8` / `req-9` / `req-10`（`pi` 发送模型对话 POST），两者 **JA4（`t13d5212h1_b262b3658495_e44827223d20`）与 JA3（`209633c917b89d87ebf00565d15105b5`）完全相同**，且连接级 `lsof` 的进程短名均为 `node`。
   - 这直接验证了设计原则：
     1. 必须优先依赖 **本机 Socket->PID + 完整 `ps` 命令行识别**（从命令行区分 `node .../@earendil-works/pi-coding-agent/...` 与普通 `node` 脚本），而非只看 `COMM` 短名或 TLS 指纹。
     2. 对于多个运行时共享的 TLS 指纹，画像存储必须标记 `collision: true` / `ambiguous`，**绝不能单独凭借 JA3/JA4 升权写入 `AppIdentity.stable_key` 或触发策略路由/免检**。

---

## 5. Phase E+F 落地后实机端到端全链路复验（`MacosSocketProcessResolver` + 融合画像）

在 Phase E/F 编译完成后的隔离实机复验（`bash scripts/sample-local-agents.sh`）中：
- `curl 8.7.1`（PID `43087` / `43215`）：`agentLabel = "curl"`, `applicationAttribution = { appName: "curl", attributionSource: "authoritative", confidence: "best_effort", ambiguous: false }`；
- `node v26.13.1`（PID `43352` / `43501`）：`agentLabel = "node"`, `applicationAttribution = { appName: "node", attributionSource: "authoritative", ambiguous: false }`（首两次观测）；
- `claude 2.1.311`（PID `43644` / `43954` / `44080`）：`agentLabel = "claude"`, `applicationAttribution = { appName: "claude", attributionSource: "authoritative", ambiguous: false, ja4: "t13d1713h1_5b57614c22b0_7f527383e249" }`；
- `pi 1.6.0`（PID `44183` / `44293` / `44409`，`lsof` 短名为 `node`）：`MacosSocketProcessResolver` 从 `ps` 入口参数准确识别 `pi`，`agentLabel = "pi"`, `applicationAttribution = { appName: "pi", attributionSource: "authoritative", ambiguous: true, candidateApps: ["node", "pi"], ja4: "t13d5212h1_b262b3658495_e44827223d20" }`。
- `/api/fingerprints/profiles` 如实汇总了 3 条画像（其中 `t13d5212h1_b262b3658495_e44827223d20` 标记 `ambiguous: true`, `observedApps: ["node", "pi"]`, `totalObservations: 5`）及 `quicCapability.status == "unobservable"`。

---

## 6. 可复现采样命令

在仓库根目录（已完成 `cargo build --bin qioqio-daemon --offline`）执行：

```bash
bash scripts/sample-local-agents.sh
```
