# qioqio — Rust workspace

本地 agent 流量路由工具。Rust 多 crate workspace + Tauri 桌面端。
Python 验证阶段的代码在 [`macos-agent-router-mvp/`](./macos-agent-router-mvp)。

## 目录结构

```
├── Cargo.toml               # workspace 根：统一版本 / 依赖 / lint
├── crates/
│   ├── qioqio-core/         # 公共类型：AppConfig、Error、常量（无 UI 依赖）
│   ├── qioqio-capture/      # 流量捕获（对应 MVP capture/）
│   ├── qioqio-gateway/      # 本地网关与路由表（对应 MVP gateway/）
│   └── qioqio-cli/          # 命令行入口，无 GUI 调试用
└── app/                     # Tauri 桌面端
    ├── src/                 # React + TS 前端（Vite）
    ├── package.json         # 前端依赖（pnpm）
    └── src-tauri/           # Tauri 壳（workspace 成员 qioqio-app）
```

依赖方向：`src-tauri / cli → capture / gateway → core`，UI 不进业务 crate。

## 常用命令

在仓库根目录：

```bash
cargo check --workspace       # 编译检查（含 tauri 壳）
cargo test --workspace        # 单元测试
cargo run -p qioqio-cli -- --print-config
```

桌面端开发：

```bash
cd app
pnpm install                  # 首次
pnpm tauri dev                # 启动桌面窗口（vite + cargo 联动）
pnpm tauri build              # 发布打包（.app / .dmg）
```

## 约定

- 依赖版本收敛在根 `Cargo.toml` 的 `[workspace.dependencies]`，子 crate 一律 `xxx.workspace = true`。
- workspace 统一 lint：`unsafe_code = "forbid"`、`unused_must_use = "deny"`。
- 前端命令调用后端：`src-tauri/src/lib.rs` 里的 `#[tauri::command]`，注意与 `generate_handler!`
  同模块时不要加 `pub`（隐藏宏重导入会冲突）。
- 前端固定 5173 端口，与 `app/src-tauri/tauri.conf.json` 的 `devUrl` 对齐。
