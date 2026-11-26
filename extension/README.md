# QioQio 浏览器能力协作侧栏扩展

用于在真实浏览器（Chrome / Edge / Arc / Brave）打开的 **DeepSeek、ChatGPT、Gemini** 网页对话中，以**人工主导（Human-in-the-loop）**方式安全协作调用本地 QioQio Tools、Skills 与 MCP 服务。

- 不劫持页面网络请求，不绕过站点的登录与人机校验；
- 所有能力声明、工具执行与结果回填均由你在侧边栏主动确认后触发。

## 安装步骤（加载未打包扩展）

1. 打开 Chrome / Edge 的扩展管理页面：`chrome://extensions/`（或 `edge://extensions/`）；
2. 打开右上角 **开发者模式**；
3. 点击 **加载已解压的扩展程序**，选择本仓库的 `extension/` 目录；
4. 点击浏览器工具栏的 QioQio 扩展图标打开侧边栏；
5. 打开 **QioQio 桌面端 → 能力中心 → 来源与连接**，点击 **复制连接口令**，粘贴到扩展右上角 **⚙ 连接设置** 中保存即可。
