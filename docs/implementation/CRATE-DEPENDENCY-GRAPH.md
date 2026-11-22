# CRATE-DEPENDENCY-GRAPH — Rust workspace 依赖图（Stage 9 实测）

> 依据：本文件所有边均以 `grep 'qioqio' crates/*/Cargo.toml app/src-tauri/Cargo.toml`
> 与 `cargo tree -p <crate> -e normal --depth 1` 实测为准（2026-11-22，rustc 1.93，
> workspace MSRV 1.93）。计划书 `stage-9-rust-migration-plan.md` §4.2 的**计划边**与
> **实测边**的差异全部显式列在 §3，供 CI/审查对拍。

## 1. 实测依赖边（normal deps，来自 Cargo.toml + cargo tree）

```text
qioqio-contract   （叶子：无内部依赖；serde/serde_json/thiserror）
qioqio-core       （叶子：无内部依赖；serde/thiserror）

qioqio-platform   → qioqio-contract          （ports 常量）
qioqio-policy     → qioqio-contract
                  → qioqio-core
qioqio-gateway    → qioqio-contract
                  → qioqio-policy
                  → qioqio-platform          （仅 CaStorePaths 0600 CA 路径语义）
qioqio-capture    → qioqio-contract          （serde 形状复用；feature `mitmproxy-native` 默认关）

qioqio-cli        → qioqio-contract
                  → qioqio-core
                  → qioqio-platform
                  （刻意【不依赖】qioqio-daemon —— plan §4.2 边界保持）

qioqio-daemon     → qioqio-contract
                  → qioqio-core
                  → qioqio-policy
                  → qioqio-platform
                  → qioqio-gateway

app (qioqio-app)  → qioqio-contract
                  → qioqio-core
                  （桌面壳仅此两条内部边；不依赖 daemon/gateway/policy/platform）
```

## 2. cargo tree 实测摘录

`cargo tree -p qioqio-app -e normal`（完整输出 561 行，其中含 "qioqio" 的行仅 3 行
= 自身 + 两条内部边；桌面壳不传递引入任何后端 crate）：

```text
qioqio-app v0.1.0 (/Volumes/data/git/qioqio/app/src-tauri)
├── log v0.4.35
├── qioqio-contract v0.1.0 (/Volumes/data/git/qioqio/crates/qioqio-contract)
│   ├── serde v1.0.229
...
├── qioqio-core v0.1.0 (/Volumes/data/git/qioqio/crates/qioqio-core)
...
└── tauri-plugin-log v2.10.2
```

`cargo tree -p qioqio-daemon -e normal --depth 1`（内部边全量）：

```text
qioqio-daemon v0.1.0
├── qioqio-contract
├── qioqio-core
├── qioqio-gateway
├── qioqio-platform
└── qioqio-policy
（外部：tokio/hyper/hyper-util/http/http-body[-util]/bytes/fs2/rcgen/serde/
 serde_json/thiserror/uuid）
```

其余 crate 的 `--depth 1` 实测（2026-11-22）：

| crate | 内部依赖 | 关键外部依赖 |
|---|---|---|
| qioqio-contract | — | serde, serde_json, thiserror |
| qioqio-core | — | serde, thiserror |
| qioqio-platform | contract | fs2, serde, serde_json, thiserror |
| qioqio-policy | contract, core | sha1, regex, serde, serde_json, thiserror |
| qioqio-gateway | contract, platform, policy | hyper(+util), tokio, tokio-rustls, rustls(+native-certs, pki-types), rcgen, base64, bytes, http(+body[-util]), sha1, time, uuid |
| qioqio-capture | contract | tokio, serde；（feature mitmproxy-native: git dep `mitmproxy`@07dae2c9） |
| qioqio-cli | contract, core, platform | rcgen, serde_json, thiserror |

## 3. 与计划书 §4.2 的差异（如实记录，全部为实测推翻/收紧）

| 计划边 | 实测 | 原因 / 影响 |
|---|---|---|
| platform → core（§4.2 列有） | **不存在** | platform 现无需要 core 共享物；journal/recovery 所需的只有 contract 的 ports 常量。若 CI 有 `cargo tree` 断言引用此边需更新断言 |
| capture → core（§4.2 列有） | **不存在** | 旧 CaptureEvent 曾用 core 的 Result；重写后无需求，且无任何下游消费 capture 的旧导出（grep 验证）。CI cargo tree 断言需同步 |
| gateway → core（§4.2 隐含，旧骨架有） | **已移除** | gateway Cargo.toml 有意移除 qioqio-core（旧 RouteTable 骨架无消费方）。CI 若有 gateway→core 断言需同步 |
| gateway → platform（§4.2 未列） | **存在** | 仅 CaStorePaths 0600 CA 路径语义（任务书明确要求 CA 绝不进 .app bundle）。计划矩阵漏列，本文件为准 |
| policy → core（§4.2 未列） | **存在** | core 提供 LogLevel 等共享类型 |
| qioqio-proxy / qioqio-net / qioqio-recovery / qioqio-launch（§4.2 计划的新 crate） | **未建独立 crate** | frontend+MITM 并入 `qioqio-gateway`（API 按可独立 spawn 设计）；journal/恢复/事务/watchdog 语义并入 `qioqio-platform`（journal.rs/transaction.rs/recover.rs/restore.rs/scproxy.rs/keychain.rs/process.rs）；CLI 为 `qioqio ca init` 直接依赖 rcgen（记录在案的偏差）。如 CI 断言引用旧 crate 名需更新 |
| app → contract+core（§4.2 一致） | **一致** | 实测 cargo tree 仅有这两条内部边 |

## 4. 不变式（审查/CI 可断言）

1. **无环**：contract/core 为叶子；所有边指向更底层。`cargo tree` 无 cyclic 报错。
2. **CLI 不链接 daemon**：qioqio-cli 的 normal deps 无 qioqio-daemon/gateway/policy。
3. **桌面壳不传递引入后端 crate**：`cargo tree -p qioqio-app -e normal` 含 "qioqio"
   的行恰为 3（自身 + contract + core）。
4. **端口字面量唯一来源**：除 `qioqio-contract::ports` 外，任何 crate/脚本不得新写
   18080/18081/18082 默认值（packaging/uninstall-daemon.sh 的探测端口列表是
   「检测」不是「监听」，已注释声明来源）。
5. **`unsafe` 全 workspace 禁止**：根 Cargo.toml `[workspace.lints.rust]
   unsafe_code = "forbid"`；本图所有 crate 继承。
6. **capture 的 mitmproxy git dep 是 opt-in**：feature `mitmproxy-native` 默认关闭；
   默认构建不拉入 mitmproxy_rs（`[patch.crates-io]` boringtun 全局存在但无默认消费方）。

## 5. 复现命令

```bash
grep 'qioqio' crates/*/Cargo.toml app/src-tauri/Cargo.toml   # 静态边
cargo tree -p qioqio-app -e normal                           # 桌面壳全图
cargo tree -p qioqio-daemon -e normal --depth 1              # daemon 内部边
for p in qioqio-contract qioqio-core qioqio-platform qioqio-policy \
         qioqio-gateway qioqio-capture qioqio-cli qioqio-daemon; do
  cargo tree -p "$p" -e normal --depth 1
done
```
