# QioQio UI Quality Lab

对 `qioqio-desktop`（GPUI 桌面端）的全量 UI 质量巡检资产：无头自动化测试、离屏 GPU 截图矩阵、缺陷证据与可复用回归工具。

**测试目标**：commit `192dd91`（main）。**生产代码 diff = 0**——本目录与 `crates/desktop/tests/qa_*` 全部为新增测试资产。

## 快速开始

```bash
qa/run-qa.sh smoke        # ~1 分钟：导航审计
qa/run-qa.sh standard     # ~7 分钟：12 个审计套件（111 用例，clippy -D warnings 干净）
qa/run-qa.sh baseline     # 既有仓库套件（ui_interactions / wiring / persistence）
qa/run-qa.sh screenshots  # ~12 分钟：离屏 GPU 截图矩阵（166 张）
qa/run-qa.sh extended     # standard + baseline
qa/run-qa.sh all          # 全部

python3 qa/generate-report.py           # 汇总 qa-output/ 下的 JSON/CSV/MD/HTML 报告
```

真实网络（需 `$HOME/.qioqio/test-openrouter.env` 或环境变量；走 `openrouter/free` $0 路由）：

```bash
cargo test -p qioqio-desktop --test ui_live_openrouter -- --nocapture   # 全链路 UI E2E
cargo test -p qioqio-desktop --test qa_live_network                     # 401/Stop/记账
```

单跑一个用例：

```bash
cargo test -p qioqio-desktop --test qa_audit_navigation qa_nav_escape
QIOQIO_QA_SHOTS=model_picker_open qa/run-screenshots.sh   # 截图矩阵支持场景过滤
```

## 资产结构

```text
qa/
├── README.md                  # 本文件
├── run-qa.sh                  # 统一入口（smoke|standard|extended|screenshots|baseline|all）
├── run-screenshots.sh         # 截图矩阵入口（支持场景过滤）
├── generate-report.py         # 从 JSONL 汇总生成报告与 Dashboard
└── manifests/defects.json     # 缺陷登记（含复现步骤/影响矩阵/根因假设/修复建议）

crates/desktop/tests/
├── qa_harness/mod.rs          # 共享 QA 设施：JSONL 结果记录（QaCase 自动 PASS/FAIL）、
│                              #   视口/重叠断言、RSS 读取、边界字符串 fixtures
├── qa_audit_navigation.rs     # 16 用例：rail 模式/子标签/前进后退/面板/停靠栏/覆盖层
├── qa_audit_layout.rs         # 10 用例：6 窗口尺寸 × 4 主题 × 字号极值的 bounds 矩阵
├── qa_audit_composer.rs       # 12 用例：Composer 工具栏/输入/发送/停止/选择器/上下文环
├── qa_audit_sessions.rs       # 10 用例：会话列表增删改/置顶/过滤/搜索/100 线程/状态点
├── qa_audit_timeline.rs       # 10 用例：回合卡片/Markdown 压力/回退/审批/AskUser/检查点/滚动
├── qa_audit_boundary.rs       # 11 用例：空态/极值标题/Toast 溢出/无 Provider/断连/快速churn
├── qa_audit_perf.rs           # 7 用例：启动/切换/选择器/Markdown/搜索/RSS 性能基线
├── qa_audit_i18n.rs           # 6 用例：EN/ZH 切换、zh 布局适配、key 泄漏、双语 preset
├── qa_audit_keyboard.rs       # 9 用例：Enter 发送/Shift+Enter/全局快捷键×焦点矩阵/Esc 层级
├── qa_audit_overlays.rs       # 8 用例：欢迎引导/Diff 面板交互/Git 模态/高危审批/移交卡
├── qa_audit_terminal.rs       # 6 用例：终端抽屉 tab/控制/分栏/PTY 限制/会话树与黑板面板
├── qa_audit_provider_modal.rs # 6 用例：模态三 Tab/空提交校验/模板 chips/Antigravity 反滥用红线
├── qa_live_network.rs         # 3 真实网络用例（需密钥）：401 传播/流式 Stop/token 记账契约
└── qa_screenshot_matrix.rs    # ignored 测试：29 场景 × 4 主题 × 2 语言 × 6 尺寸 × 4 字号

qa-output/                     # 生成产物（不入库）
├── qa-results.jsonl           # 每用例一条记录 PASS/FAIL/NOTE/PERF（含证据明细）
├── screenshots/<theme>/       # 166 张 PNG + screenshot-manifest.jsonl
├── report.html                # 离线静态 Dashboard（筛选 + 截图画廊，相对路径）
└── …(全部交付文档)
```

## 结果语义

`PASS` / `FAIL`（缺陷证据，不计入测试失败）/ `NOTE`（观察项、Testability 记录、性能数字）/ `BLOCKED` / `SKIP`。
FAIL **不**让 cargo 测试失败——每个 FAIL 都有对应可复现的 `#[gpui_kit::test]`，缺陷修复后该断言路径即可翻绿。

## 环境要求

- Rust toolchain（仓库 `rust-toolchain.toml`）；`cargo test --locked -p qioqio-desktop` 已含全部依赖。
- 截图矩阵需要 WGPU 离屏渲染（Linux Vulkan）；无显示器要求。
- `persistence_regressions`（baseline 模式）需要 `qioqio-harness` 二进制：先 `cargo build --locked -p qioqio-cli --bin qioqio-harness`，或显式 `QIOQIO_HARNESS_BIN=…`（否则可能静默拾取过期二进制——见 QA-0005）。

## 已知约束

- 展示型元素（气泡/标题头等）未接 `.test_support()`，无头不可见——自动化锚定可交互后代（详见 TESTABILITY_GAPS.md）。
- IME 组合态、macOS/Windows 行为无法在本环境覆盖（MANUAL_TEST_CHECKLIST.md）。
