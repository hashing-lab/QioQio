# QioQio Zero-Knowledge E2EE Relay & Cloud Web Worker Broker 自部署指南

`qioqio-relay` 是无状态、零知识的公网中继服务，单端口同时提供：
- 静态 Mobile / Web Companion PWA 壳（`GET /`、`/app.js`、`/e2ee.js`、`/sw.js`、`/manifest.webmanifest`），不含任何用户数据或密钥；
- 多设备单播密文转发（`wss://<domain>/relay/v2/<host_id>`），使用 `SHA-256(host_secret)` 防止 Host 房间抢占；
- 健康检查端点（`GET /api/relay/health`）。

> 安全属性：配对引导密钥与对话内容全部在 Desktop 与手机浏览器之间通过 **X25519 + HKDF-SHA256(PSK) + AES-256-GCM** 端到端加密；二维码链接把一次性引导密钥放在 URL `#fragment` 中，浏览器不会将其发给中继服务器。

## 方式一：二进制 + Caddy（推荐，5 分钟上线）

1. 在服务器上编译或上传 `qioqio-harness` 到 `/usr/local/bin/qioqio-harness`。
2. 安装 systemd 服务（仅监听本机 `127.0.0.1:9443`，由 Caddy 终结 HTTPS/WSS）：
   ```bash
   sudo useradd -r -s /usr/sbin/nologin qioqio || true
   sudo cp infra/relay/qioqio-relay.service /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now qioqio-relay.service
   ```
3. 将 `infra/relay/Caddyfile` 中的 `relay.example.com` 改为你的域名并启动 Caddy：
   ```bash
   sudo cp infra/relay/Caddyfile /etc/caddy/Caddyfile
   sudo systemctl reload caddy
   ```
4. 验证健康检查：
   ```bash
   curl https://relay.example.com/api/relay/health
   ```

## 方式二：Docker 运行

```bash
docker build -f infra/relay/Dockerfile -t qioqio-relay:latest .
docker run -d --name qioqio-relay --restart unless-stopped \
  -p 127.0.0.1:9443:9443 qioqio-relay:latest
```

## 桌面端与手机扫码连接

1. 打开 **QioQio Desktop → 设置 → 网络 → 移动端与浏览器伴侣中心**，点击「开启中心」。
2. 在「零知识 E2EE 公网中继」输入框填入 `https://relay.example.com`，点击「连接中继」，等待状态变为 `E2EE 中继在线`。
3. 点击「生成配对码」，用手机相机扫描桌面端显示的二维码。
4. 核对桌面端与手机端的 **6 位确认码**，选择角色（`Admin` / `Operator` / `Viewer`）点击批准即可开始远程查看、追问、审查 Diff 与审批操作。

## 可选 CLI 参数

```bash
qioqio-harness remote relay \
  --bind 127.0.0.1:9443 \
  --max-rooms 512 \
  --max-clients-per-room 16
# 如静态前端改由外部 CDN 托管，可追加 --no-pwa
```

---

## Cloud Web Worker Broker 公网暴露（`127.0.0.1:18086`）

`qioqio-cloud-worker` 监听独立的隔离端口 `127.0.0.1:18086`，供外部云端 AI 个人助理通过 MCP（Streamable HTTP `/mcp` 与 Legacy SSE `/sse` + `/messages`）以及短期票据通道（`/artifacts/download/*`、`/artifacts/upload/*`）反向领单与回传产物。

### 安全边界（必读）
- **严禁暴露本机 Control API `:18082`**：Caddy 仅允许 `/health`、`/mcp`、`/sse`、`/messages`、`/w/*`、`/artifacts/*` 转发到 `127.0.0.1:18086`，其余路径（包括 `/admin/v1/*` 与 `/api/*`）在公网反代层直接返回 `404`。
- 管理端操作（`qioqio-harness worker ...` / `worker sync`）应仅通过本机回环或 SSH / Tailscale 内网访问 `/admin/v1/*`，并配合独立的 `admin_token`（与云端 `worker_token` 严格分域）。
- 若某个第三方云端助理不支持自定义 HTTP Header，可仅对该 Worker 显式启用 `allow_path_token`（使用 `/w/<worker_token>/{mcp,sse,messages}`），反代与日志层必须脱敏路径令牌。

### 独立 VPS 部署步骤
1. 安装 `infra/relay/qioqio-worker-broker.service` 并修改 `--public-base-url` 为你的域名（如 `https://worker.example.com`）：
   ```bash
   sudo cp infra/relay/qioqio-worker-broker.service /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl enable --now qioqio-worker-broker.service
   ```
2. 使用 `infra/relay/Caddyfile` 中的 `worker.example.com` 块终结 HTTPS（已配置 `flush_interval -1` 以支持 SSE 长连接）：
   ```bash
   curl https://worker.example.com/health
   # {"ok":true}
   ```
3. 本地接入 `qioqiod`（模式 A）时，同样可直接通过 Cloudflare Tunnel / Tailscale Funnel / frp 将 `https://worker.example.com` 指向 `127.0.0.1:18086`，切勿指向 `127.0.0.1:18082`。
