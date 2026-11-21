# packaging/ — 阶段 8 产品化脚本

依据 `.qioqio-pack/.../prompts/09_STAGE_8_PRODUCTIZATION_AND_FINAL_ACCEPTANCE.md` A/B/C 节。
**本目录所有安装类脚本默认 dry-run；本轮（2026-11-21，无人值守）从未真实安装、签名、公证或修改系统。**

## 脚本一览

| 脚本 | 作用 | 默认行为 | 本轮实测 |
|---|---|---|---|
| `build-app.sh` | Tauri 桌面壳构建（arm64 优先，`--universal` 可选）；无证书即 unsigned dev build，写 `BUILD-INFO.txt` 标注，产物过 `verify-bundle.sh` 红线检查 | 构建 | 走 `pnpm tauri build` 验证：`.app` 产物成功（51.44s，7.1MB）且过红线校验；DMG 步骤因 Finder AppleScript 超时失败（见 stage-8 报告 §D） |
| `build-release.sh` | release 管线骨架：测试门 → build → （可选公证，需用户凭据）→ verify → checksums | 本地 unsigned 流程 | 未执行（走 build-app.sh 验证） |
| `verify-bundle.sh` | bundle 红线：①无 CA 私钥材料 ②无 Network Extension entitlement ③签名状态如实报告 | 只读检查 | 阴性 PASS / 阳性（种私钥+NE entitlement）FAIL 实测通过 |
| `entitlements/com.qioqio.desktop.plist` | 最小 entitlements：仅 `allow-jit`（WKWebView/Hardened Runtime）；无 App Sandbox、**无** network-extension | — | 模板人工核查 |
| `launchd/com.qioqio.daemon.plist.template` | LaunchAgent 模板（`--no-takeover`、KeepAlive、无秘密、gui 域） | 由 install-daemon.sh 渲染 | 渲染 + `plutil -lint` OK 实测 |
| `install-daemon.sh` | 渲染 plist → `~/Library/LaunchAgents/` → launchctl bootstrap；**升级绝不改写用户配置文件**；外部创建/内容漂移的 plist → CONFLICT 拒绝 | **dry-run**（`--yes` 才安装） | dry-run PASS，未安装 |
| `uninstall-daemon.sh` | 固定顺序：①先恢复系统代理（Control API → CLI/journal）②删自己 plist ③PATH block 只删 marker 块（外部修改 → 冲突退出 3）④可选 `--remove-shims/--remove-ca/--purge-user-config/--remove-provider-keys`；绝不碰用户证书/Clash/其他代理 | **dry-run**（`--yes` 才执行） | dry-run PASS（隔离环境；冲突用例 rc=3 PASS；--force-path 移除+备份 PASS） |
| `install-cli-shim.sh` | CLI PATH shim 安装器（复用 `router/shim.py`，真实二进制永不被覆盖）；`--rc <file>` 幂等写 PATH block（带时间戳备份） | **dry-run**（`--apply` 才安装） | dry-run PASS（隔离 shim 目录，零写入） |
| `migrate-config.sh` | 配置迁移入口（`router/migration.py`）：schemaVersion 迁移、未知字段保留、损坏隔离、0600 权限、Keychain 只读探测 | **dry-run**（`--apply` 才写） | dry-run PASS（v0 7890 如实丢弃不映射；文件零改动经 cat 复核） |

## 边界与不变量

1. **升级保留**：安装/升级脚本只新增属于 QioQio 的文件；`~/Library/Application Support/QioQio/` 下已有内容（config.json / settings.json / providers.json）原样保留，迁移显式走 `migrate-config.sh`。
2. **卸载顺序即安全**：任何删除动作之前系统代理必须已恢复；遇外部修改冲突（plist 内容漂移、PATH block 被改）一律先提示，不得强制覆盖。
3. **只删自己创建的**：LaunchAgent 靠归属标记（`installed-by=packaging/install-daemon.sh`）、PATH block 靠 marker 定界、CA 只删与本项目 CA 证书 SHA-1 匹配的钥匙串项（CA 文件已丢时宁可跳过）。
4. **CA 私钥不进应用包**：`verify-bundle.sh` 在构建管线内强制执行。
5. **entitlement 最小化**：不申请未使用的 Network Extension entitlement；不使用 App Sandbox。
6. `python3 -I`（隔离模式）忽略 `PYTHONPATH`，脚本统一用 `sys.path.insert` 注入 daemon 根目录。
7. macOS 自带 bash 3.2 兼容：空数组展开用 `${ARR[@]+"${ARR[@]}"}`；变量后紧跟全角字符处一律 `${VAR}` 花括号。

## 相关文档

- 阶段报告：`docs/implementation/stage-8-productization.md`
- Release 清单：`docs/implementation/RELEASE-CHECKLIST.md`（并行产出）
- 端口/配置契约：`docs/implementation/00-port-map.md`
