# QioQio Zero-Knowledge E2EE Relay (`qioqio-relay`) 自部署指南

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
