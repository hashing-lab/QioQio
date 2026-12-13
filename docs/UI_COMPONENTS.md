# QioQio UI 组件规范

这是生产界面的实现入口。历史 M4 设计草案和主题演示不是生产组件清单。Desktop 以锁定的 GPUI Kit 为基础，Impeccable 只复核清晰度和视觉一致性。

| 用途 | 标准入口 |
| --- | --- |
| 文本命令、图标、带自定义内容的命令 | Desktop 的 action_button / icon_button / control_button；设置可访问名称，同语义只用同一个 tone、尺寸和状态。Primary 留给主要提交，Danger 留给不可逆操作。 |
| Composer 发送 | send_button；主和子会话共享外观与焦点，发送、排队、只读、草稿仍各自管理。 |
| 文本、勾选、开关 | Kit Input / Textarea / Checkbox / Switch；不要用点击 div 模拟。现有步进器带重置和输入焦点逻辑，保留唯一共用实现。 |
| 可关闭的工作区标签 / 页面导航 / 互斥选择 | 右栏用 Kit TabBar/Tab；允许换行的页内导航与项目分段用共享的 native Button 和显式选中状态，保留已有 ID。两者不是同一语义。 |
| 容器 | style_flat_section 用于平坦设置分组；style_surface_card 用于普通带细线分组/表格；style_floating_bubble 用于紧凑浮层；style_floating_panel 用于较大浮层；style_dialog_panel 用于应用仍自管生命周期的对话框。 |
| 菜单、下拉与搜索 | Kit 的菜单 / 搜索组件优先；旧右键菜单与补全保留自己的焦点 / 键盘 / 定位逻辑，但普通行共用 style_menu_row；内嵌编辑菜单保持系统原生。 |
| 状态和反馈 | status_label 用于圆点加文本；普通空态用 Kit Empty，告警用 Alert，危险确认用 AlertDialog。Toast 仍保留项目去重、优先级和复制动作，内部按钮走共用入口。 |
| 主题 | DesktopPalette 是颜色、字体与 ControlMetrics 的来源，投影到 Kit Theme。另用 modal_scrim / search_scrim / lightbox_scrim 区分任务模态、搜索和媒体。普通分组不复制背景、描边和圆角。 |

## 例外与防回退

- 保留业务呈现，包括消息与工具日志、长文本搜索/补全定位、终端画布、代码、Diff、文件树、图表及系统菜单。不把它们换成看似一致但行为缩水的假控件。图标品牌原色、代码语法、ANSI、图例数据色、主题样片和媒体衬底不是通用 UI 色。
- 不把所有元素变成同一圆角：小控件、表面、浮层各用语义尺寸；内嵌形状从外层扣除 inset，业务页面不要另造半径。普通控件需检查 hover、键盘焦点、禁用、选中；功能依赖时还要检查 Escape、焦点归还，及窄窗口和缩放。
- python3 scripts/check_ui_components.py 阻止普通页面再直接建 Button，以及增加裸色值或字面圆角。每文件基线保留现有例外和迁移欠账，**不是给新增例外的预算**。该检查不等同于完整 Rust AST 或无障碍审计；不要因测试通过就跳过视觉和键盘复核。若必须增补例外，应说明用途、维护者和退出条件。
- python3 scripts/sync_ui_tokens.py 从 Desktop Cream/Midnight 投影到 PWA、扩展弹窗、扩展 HUD、独立 DAG 导出；不要改手生成区域。CI 检查同步。各端保留原生控件、间距和响应布局，不引入 GPUI 到 Web 或 TUI。终端继续保留 ANSI/plain 和高对比度路径。图表的分类色与平台高对比配色不硬套桌面。
- 视觉验收复用生产控件矩阵及原生场景。至少取 Cream / Midnight，中 / 英，窄窗 / 常规。窗口架构、权限与业务交互的改动另开评审。

## 在 Desktop 里试用

「设置 → 高级」启用开发工具后，打开右侧栏的「＋ → 开发工具 → 组件预览」。可以试选中态、禁用、加载、键盘焦点、原生下拉、对话框、开关和步进器。预览随当前界面主题，不操作真实会话、计划或设置。原生控件截图直接复用这个生产视图。
