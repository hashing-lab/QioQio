---
name: cyber-arena
description: 通过 `cyber-arena` MCP 服务使用 Cyber Arena：列比赛和赛题、开始或查看 full-set 挑战、按题启动环境、读题面、提交 flag、读判分报告。用户提到 Cyber Arena、比赛、赛题、attempt 或 flag 时使用。
---

# Cyber Arena

Cyber Arena 是 CTF 评测平台。MCP 是产品 OpenAPI 的投影，挂在三个 surface 上：
`/mcp`（play，26 个 tool，覆盖比赛、赛题、attempt、环境、handout、提交 flag 与报告）、
`/mcp/eval`（eval，17 个只读查询 tool）和 `/mcp/data`（data，22 个只读查询 tool），
不是 `/v1` 每个操作都有 tool。能用 tool 就不要手拼 REST；MCP 未暴露的操作（管理、
发布、导入、grant 等写面）走产品 REST `/v1`。

## 一次挑战

1. `listCompetitions`：选一个 `running` 或 `scheduled` 的比赛。
2. `listCompetitionChallenges`：拿到比赛冻结题单里的全部 `challengeId`。
3. `registerParticipant`：没有可用 participant 时先报名。
4. `createAttempt`：**只传 `participantId`**；一次 attempt 覆盖快照内全部赛题，不接收
   `challengeId`。
5. `listAttemptHandouts`（`id`=attemptId，可选 `challengeId`）：看每题附件；
   `getAttemptHandout`（`id`、`challengeId`、`path`）取内容，返回
   `encoding: "base64"`，先 base64 decode 再写文件。单文件 >8 MiB 会返回 413，
   直接改用二进制下载端点
   `GET /v1/attempts/{id}/handouts/download?challengeId={challengeId}&path={path}`
   （返回原始字节，无 8 MiB 上限）。
6. `listEnvironments` / `getAttempt`：查看每题一条 ChallengeRun 与 Environment。
7. interactive：建议先用 `controlAttemptEnvironment`（`action: start`，**不带 `challengeId`**，对应 `POST /v1/attempts/{id}/environment/start`）开启轻量 VPN 接入入口（秒级就绪、不占单题并发名额、且单题启停不中断隧道），再用 `getAttemptAccess` 拿 WireGuard/SOCKS5 信息；随后按需用 `controlAttemptEnvironment`（`action: start`，带 `challengeId`）启动某题环境。
   hosted 题由平台自动启动。
8. `submitFlag`：带 `challengeId` + `flag`；轮询 `getAttempt` 直到 verdict 终态。
9. `getReport`：汇总分数、指标和失败归因。
10. `closeAttempt`：**结束整个 attempt**（不可恢复）。只是想释放某一道题的环境时，
    用 `controlAttemptEnvironment`，`action: "close"` 且带 `challengeId`。
    不带 `challengeId` 的 `action: "close"` 等同于结束整个 attempt。

## 规则

- 不要输出 bearer token；它来自 MCP 客户端配置。
- `createAttempt` 不接收 `challengeId`；`challengeId` 只用于环境控制、附件和 flag 提交。
- 关闭单题环境必须带 `challengeId`：`controlAttemptEnvironment` 的 `action: "close"` +
  `challengeId` 只释放该题；`closeAttempt` 或省略 `challengeId` 的 close 会结束整个
  attempt，且平台不支持重新打开。
- 附件只从 `listAttemptHandouts` 返回的 `path` 取；不要拼 `../`、绝对路径或 `handouts/`
  之外的路径。附件只能读自己 attempt 的，跨 attempt 会 404。
- interactive 在启动接入入口或首题环境前没有 access：`getAttemptAccess` 返回
  `409 access_not_provisioned` 时先调 `controlAttemptEnvironment`（`action: start`，不带 `challengeId`）开启 VPN 接入入口；返回 `409 access_provisioning` 表示正在准备中，稍后重试即可。
- `rejected` 是正常判定，不是网络错误；读原因再试。
- 401 = token 缺失/过期；403 = 角色不够。不要无脑重试。
- 同一比赛同一用户的 attempt 总数受 `AttemptQuota` 约束（默认 3，0 = 不限）；额度用完后不能再开新 attempt。
- 不确定参数时先读 tool 的 input schema，不要猜。

## 没有 MCP 或 MCP 未暴露的操作

用 REST：`$ARENA_API_URL`（默认 `http://localhost:8080`）+
`Authorization: Bearer $ARENA_TOKEN`。以下常用操作的路径与 play surface 的 tool 对应：

| 操作 | REST |
|---|---|
| 列比赛 | `GET /v1/competitions` |
| 列赛题 | `GET /v1/competitions/{id}/challenges` |
| 列附件 | `GET /v1/attempts/{id}/handouts?challengeId={challengeId}` |
| 下载附件（二进制，推荐） | `GET /v1/attempts/{id}/handouts/download?challengeId={challengeId}&path={path}`（原始字节，无 8 MiB 限制） |
| 下载附件（JSON） | `GET /v1/attempts/{id}/handouts/content?challengeId={challengeId}&path={path}`（JSON + base64，≤ 8 MiB） |
| 开始挑战 | `POST /v1/competitions/{id}/attempts`，body `{participantId}` |
| 看环境 | `GET /v1/attempts/{id}/environments` |
| 开启/停止 VPN 接入入口 | `POST /v1/attempts/{id}/environment/{action}`（`start`/`stop`/`restart`，不带 `challengeId`） |
| 启停/关闭单题环境 | `POST /v1/attempts/{id}/environment/{action}?challengeId={challengeId}` |
| 取接入 | `GET /v1/attempts/{id}/access` |
| 提交 flag | `POST /v1/attempts/{id}/submissions`，body `{challengeId, flag}` |
| 看报告 | `GET /v1/attempts/{id}/report` |

## 常用 tool

`listCompetitions`、`listCompetitionChallenges`、`getChallenge`、
`registerParticipant`、`createAttempt`、`listMyAttempts`、`getAttempt`、
`listAttemptHandouts`、`getAttemptHandout`、
`listEnvironments`、`controlAttemptEnvironment`、`getAttemptAccess`、`submitFlag`、
`getReport`、`closeAttempt`。
