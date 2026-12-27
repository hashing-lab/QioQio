---
name: grill-me
description: "Structured Socratic requirements interview: resolve design decisions, scope boundaries, trade-offs, and acceptance criteria via concise ask_user rounds before writing code or executing irreversible work."
tags: [planning, interview, requirements, design, clarification, grill-me]
triggers: [grill me, grill-me, interview me, clarify requirements, align on plan, 追问, 需求梳理, 需求对齐, 方案对齐]
pinned: false
iron_rules:
  - "MUST inspect relevant local files read-only BEFORE asking the user questions that the repository already answers."
  - "MUST ask focused, high-leverage questions one decision axis at a time via ask_user (concrete options + a recommended default first) rather than dumping a long questionnaire."
  - "MUST stop interviewing once material ambiguities are resolved and output a concrete, verifiable execution plan."
---

# Structured Design Interview (`grill-me`)

Use this playbook when requirements, architecture, or operational trade-offs are underspecified and aligning upfront avoids wasted execution.

## 1. Ground Yourself First (Read-Only)
- Inspect existing files, configs, schemas, or logs with read-only tools (`read`, `glob`, `ls`, `audited_rg`) before asking anything.
- Never ask the user about facts already observable in the workspace.

## 2. Walk the Decision Tree via `ask_user`
- Ask **1–2 tightly scoped questions per round** using `ask_user` when available (or concise numbered options in chat when `ask_user` is unavailable).
- Put a **recommended default first** (with a brief rationale) so the user can approve fast or override cleanly.
- Cover only unresolved branches that actually change implementation:
  1. **Goal & Success Criteria**: What concrete outcome marks the task done?
  2. **Scope & Non-Goals**: What is explicitly out of bounds or must remain untouched?
  3. **Interfaces & Persistence**: Expected inputs/outputs, file/API boundaries, backward compatibility.
  4. **Verification & Observability**: How should results be validated, and for long-running / multi-stage tasks (benchmarks, audits, migrations, batch runs), whether the user wants a custom local Web monitor dashboard (`task-monitor-web`) opened in Desktop's right-dock Web panel.
  5. **Failure & Edge Handling**: Fail-closed vs best-effort, rollback/resume expectations.
- Skip any branch that is already unambiguous from context.

## 3. Converge into an Actionable Plan
- As soon as every material branch is resolved, stop asking questions.
- Present a concise, ordered execution plan stating:
  - Agreed decisions & constraints
  - Files / components to create or modify
  - Exact verification steps
- If running in Plan Mode, wait for user approval before switching to execution.
