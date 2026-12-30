# Desktop UI Microcopy & Documentation De-AI-ifying Guide

Synthesized from `taste-copywriting`, `gpui-kit-design-guides`, and `blader/humanizer`,
tailored for QioQio Desktop's bilingual (`en-US` / `zh-CN`) interface and repository docs.

---

## 1. Core Principles (EN & 中文)

- **Plain, concrete language**: State what the control or panel actually does using everyday verbs.
- **Zero marketing / AI cheerleading**: Never write slogans, fake enthusiasm, or inflated filler:
  - Avoid EN: *"Unlock…"*, *"Seamlessly…"*, *"Supercharge…"*, *"Effortlessly…"*, *"Next-generation…"*, *"Oops!"*, *"Let's get started!"*
  - Avoid ZH: *"一键开启智能之旅"*, *"全面赋能"*, *"无缝体验"*, *"极致流畅"*, *"强大的…"*, *"哎呀，出错了！"*
- **No blame, no guessing**: Never blame the user (`"Invalid input"`, `"Illegal argument"`), and never fabricate success or unknown root causes.
- **Keep it scannable**: UI helper descriptions stay to **1 short sentence** (at most 1 compact paragraph for complex settings).

---

## 2. Navigation, Tabs & Headings

- **Scheme A Single-Concept Labels**: Keep sidebar items, tabs, and settings entries to one crisp noun (`Models`, `Skills`, `Extensions`, `Modules`, `Network`, `Security`; 中文：`模型`、`技能`、`扩展`、`模块`、`网络`、`安全`). Avoid compound titles like `Models & Providers` or `外观与语言配置`.
- **English Sentence Case by Default**: Use sentence case for headings, buttons, labels, and menu items (`Reset layout`, `Copy command`, `Enable sandbox`) — preserve proper nouns and acronyms (`MCP`, `ACP`, `SSH`, `TOML`, `SQLite`, `QioQio`).
- **ALL CAPS Restraint**: Never scream full headings or buttons in ALL CAPS. Use tiny uppercase only when genuinely needed for short code-like identifiers/acronyms.
- **3-Second Subject Test**: A panel header must name the subject immediately without narrative setup questions (*"Ready to configure your workspace?"* -> *"Workspace routing"*).

---

## 3. Buttons & Confirmations

- **2–4 Words (`Action + Object`)**: Make the outcome clear before clicking:
  - Good: `Save changes` / `保存更改`, `Delete thread` / `删除会话`, `Retry daemon` / `重连服务`, `Reset font size` / `重置字号`
  - Bad: `Submit` / `提交`, `OK` / `确定`, `Go`, `Process`, `Yes`
- **Literal Labels**: Every verb must match what actually runs — `Send` must send, `Delete` must delete, `Disconnect` must disconnect.
- **Keep Metadata Outside the Button**: Put counts, limits, or shortcut hints beside or below the button rather than cramming them into the button label (except compact stacked clears like `Clear all (N)`).
- **Destructive Confirm Dialogs**: Explicitly name the affected object in both title and confirm button:
  - Good: Title `Delete "Roadmap"?` · Confirm `Delete thread` · Cancel `Cancel`
  - Bad: Title `Are you sure?` · Confirm `OK` · Cancel `No`

---

## 4. Empty States

Use `controls::empty_state(...)` for embedded lists/tables; reserve action buttons for product entry points.
Follow the concise 3-part structure (1–2 lines total):
1. **What belongs here**: *"No scheduled tasks."* / *"暂无定时任务。"*
2. **Brief purpose (only if non-obvious)**: *"Schedules run prompts automatically on a timer or cron."*
3. **At most one concrete next step**: Button `New schedule` / `新建定时任务` (no row of 4 capsule buttons).

Never add cute jokes (*"Nothing to see here yet ✨"*) or vague filler.

---

## 5. Error Messages (3-Part Formula)

Every actionable error state or toast should cover:
1. **What happened** (concrete fact): *"Could not connect to `qioqiod` on port 7432."*
2. **Why it happened** *(only if verified; if unknown, say so honestly)*: *"Connection refused — local daemon is not running."*
3. **Smallest next fix** (action-first when immediate): *"Start the local daemon or check `Network` settings."* + specific retry button (`Retry daemon`, not vague `Retry`).

Avoid generic `"Failed"`, `"Error occurred"`, `"Invalid"`, `"Unknown error"` without context or next step.

---

## 6. Long-Form Docs, Tooltips & Release Notes (`humanizer` Rules)

When writing README sections, onboarding guides, changelog entries, or multi-sentence setting explanations:
- Cut **"Not X, but Y"** framing (*"It's not just a sidebar, it's a command center"* / *"这不仅仅是一个……而是……"*).
- Cut **forced rules of three** (padding a 2-item list with a vague 3rd noun just for cadence).
- Cut **staged openers & dramatic closers** (*"Here's the thing:"*, *"In today's fast-paced…"*, *"Let that sink in."*).
- Reduce **em-dash (`—`) overuse** and stacked abstract adjectives; prefer plain verbs and direct sentences.
- **Strict Preservation**: Never alter technical identifiers, CLI flags, file paths, numbers, code blocks, or factual constraints while tightening prose.
