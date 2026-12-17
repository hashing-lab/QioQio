import {
  checkHealth,
  clearToken,
  decideApproval,
  DEFAULT_RESEARCH_PREFS,
  executeTool,
  getCapabilitiesSnapshot,
  listApprovals,
  listExecutions,
  loadConfig,
  loadPrefs,
  loadResearchPrefs,
  loadSelection,
  normalizeResearchPrefs,
  saveConfig,
  saveSelectionData,
} from "./lib/api.js";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultBlock,
  normalizeExtensionPrefs,
  parseToolCallsFromText,
  selectDefaultSkillIds,
  selectDefaultToolIds,
} from "./lib/protocol.js";

const state = {
  config: { controlPort: 18082, token: "" },
  prefs: normalizeExtensionPrefs(),
  activeTabId: null,
  activeSite: null,
  activeWorkspace: "",
  snapshot: null,
  selectedToolIds: new Set(),
  selectedSkillIds: new Set(),
  searchQuery: "",
  detectedCalls: [],
  callResults: new Map(),
  autoExecutedKeys: new Set(),
  pendingApprovals: [],
  runState: { active: false, runningTool: "", steps: [] },
  siteGenerating: false,
  approvalTimerId: null,
  history: [],
  activeTab: "capabilities",
  pairing: null, // { active, pairId, loginUri, expiresAt, status, error }
  pairingTicker: null,
  researchPrefs: { ...DEFAULT_RESEARCH_PREFS },
  researchState: { enabled: false, polling: false, online: false, activeTasks: 0, lastError: "" },
};

const el = (id) => document.getElementById(id);

function detectBrowserHint() {
  const ua = navigator.userAgent || "";
  if (ua.includes("Edg/")) return "Microsoft Edge";
  if (ua.includes("Firefox/")) return "Firefox";
  if (ua.includes("Chrome/")) return "Chrome / Chromium";
  return "Browser";
}

function showBanner(msg, tone = "info") {
  const box = el("banner");
  if (!msg) {
    box.className = "banner hidden";
    box.textContent = "";
    return;
  }
  box.textContent = msg;
  box.className = `banner ${tone === "err" ? "banner-err" : tone === "ok" ? "banner-ok" : ""}`;
}

function setLoggedInMode(loggedIn) {
  el("login-view").classList.toggle("hidden", loggedIn);
  el("main-app").classList.toggle("hidden", !loggedIn);
}

function updatePairingView() {
  const active = Boolean(state.pairing?.active);
  el("login-idle-actions").classList.toggle("hidden", active);
  el("login-waiting").classList.toggle("hidden", !active);
  if (active && state.pairing?.expiresAt) {
    const secs = Math.max(0, Math.ceil((state.pairing.expiresAt - Date.now()) / 1000));
    el("waiting-countdown").textContent = `等待确认（剩余 ${secs} 秒）`;
  } else {
    el("waiting-countdown").textContent = "";
  }
}

function stopPairingUiTicker() {
  if (state.pairingTicker) {
    clearInterval(state.pairingTicker);
    state.pairingTicker = null;
  }
}

function applyBackgroundPairingState(pairing) {
  state.pairing = pairing?.active ? pairing : null;
  updatePairingView();
  if (state.pairing?.active) {
    renderTopStatus(false, "等待桌面端授权");
    if (!state.pairingTicker) {
      state.pairingTicker = setInterval(() => {
        if (!state.pairing?.active) {
          stopPairingUiTicker();
          return;
        }
        updatePairingView();
      }, 1000);
    }
    return;
  }

  stopPairingUiTicker();
  if (pairing?.status === "approved") {
    void loadConfig().then(async (saved) => {
      state.config = saved;
      el("cfg-port").value = String(saved.controlPort);
      el("login-port").value = String(saved.controlPort);
      showBanner("已通过桌面端完成登录", "ok");
      await refreshAll();
    });
  } else if (pairing?.status === "rejected" || pairing?.status === "expired") {
    renderTopStatus(false, "未登录");
    if (pairing.error) {
      showBanner(pairing.error, "err");
    }
  }
}

async function startOneClickLogin() {
  showBanner("");
  try {
    const res = await chrome.runtime.sendMessage({
      type: "QIOQIO_PAIRING_START",
      browserHint: detectBrowserHint(),
    });
    if (!res?.ok) {
      throw new Error(res?.error || "发起授权失败");
    }
    applyBackgroundPairingState(res.pairing);
  } catch (err) {
    renderTopStatus(false, "未连接");
    showBanner(err.message, "err");
  }
}

function sessionIdForActiveTab() {
  const domain = state.activeSite?.siteDomain || "manual";
  const tab = state.activeTabId || "0";
  return `ext:${domain}:${tab}`;
}

function effectiveToolPolicy(tool) {
  return tool.effectivePolicy || tool.policyDecision || "ask";
}

function callableTools() {
  return (state.snapshot?.tools || []).filter(
    (t) => t.hasHandler && t.callable && effectiveToolPolicy(t) !== "deny",
  );
}

function callableSkills() {
  return (state.snapshot?.skills || []).filter(
    (s) => s.callable && (s.effectivePolicy || s.policyDecision) !== "deny",
  );
}

function applyPrefsToInputs(prefs) {
  state.prefs = normalizeExtensionPrefs(prefs);
}

function shortToolName(id) {
  return String(id || "").replace(/^qioqio\./, "");
}

function compactApprovalArgs(raw) {
  const clean = String(raw || "").trim();
  if (!clean) return "";
  const stripped = clean.replace(/^目录:\s*\(默认工作区\)\s*\n?/, "").trim();
  return stripped || clean;
}

function notifyBackgroundSync() {
  chrome.runtime?.sendMessage({ type: "QIOQIO_SYNC_BROADCAST" }).catch(() => {});
}

async function saveSelection() {
  await saveSelectionData({
    tools: Array.from(state.selectedToolIds),
    skills: Array.from(state.selectedSkillIds),
  });
  notifyBackgroundSync();
}

async function restoreSelection() {
  const [selection, prefs] = await Promise.all([loadSelection(), loadPrefs()]);
  if (selection.initialized) {
    state.selectedToolIds = new Set(selection.tools);
    state.selectedSkillIds = new Set(selection.skills);
  }
  applyPrefsToInputs(prefs);
}

function selectCommonDefaults() {
  state.selectedToolIds = new Set(selectDefaultToolIds(callableTools()));
  state.selectedSkillIds = new Set(selectDefaultSkillIds(callableSkills()));
}

function renderTopStatus(daemonOk, daemonText) {
  const sitePill = el("site-pill");
  if (state.activeSite) {
    sitePill.textContent = state.activeSite.label;
    sitePill.className = "pill pill-ok";
  } else {
    sitePill.textContent = "未在支持站点";
    sitePill.className = "pill pill-warn";
  }

  const daemonPill = el("daemon-pill");
  daemonPill.textContent = daemonText;
  daemonPill.className = `pill ${daemonOk ? "pill-ok" : state.pairing ? "pill-warn" : "pill-err"}`;
  renderWorkspaceBar();
}

function shortWorkspaceName(dir) {
  const clean = String(dir || "").trim().replace(/\/+$/, "");
  if (!clean) return "";
  const parts = clean.split("/").filter(Boolean);
  return parts[parts.length - 1] || clean;
}

function renderWorkspaceBar() {
  const lbl = el("workspace-label");
  const btn = el("btn-pick-workspace");
  if (!lbl) return;
  const dir = state.activeWorkspace || "";
  if (dir) {
    lbl.textContent = shortWorkspaceName(dir);
    lbl.title = dir;
    if (btn && !btn.disabled) btn.textContent = "切换";
  } else {
    lbl.textContent = "未选择";
    lbl.title = "未绑定工作目录";
    if (btn && !btn.disabled) btn.textContent = "选择目录";
  }
}

async function refreshActiveWorkspace() {
  if (!chrome.runtime?.sendMessage) return;
  try {
    const ctx = await chrome.runtime.sendMessage({
      type: "QIOQIO_GET_PAGE_CONTEXT",
      tabId: state.activeTabId,
      siteLabel: state.activeSite?.label,
    });
    if (ctx && typeof ctx === "object") {
      state.activeWorkspace = ctx.activeWorkspace || "";
      renderWorkspaceBar();
    }
  } catch {
    // Ignore transient context errors
  }
}

function renderResearchBar() {
  const toggle = el("toggle-research-enabled");
  const webAiToggle = el("toggle-research-web-ai");
  const subRow = el("research-sub-row");
  const pill = el("research-status-pill");
  const subMeta = el("research-sub-meta");
  if (!toggle || !pill) return;

  const enabled = Boolean(state.researchPrefs?.enabled);
  toggle.checked = enabled;
  if (webAiToggle) {
    webAiToggle.checked = Boolean(state.researchPrefs?.allowWebAi);
  }
  subRow?.classList.toggle("hidden", !enabled);

  if (!enabled) {
    pill.textContent = "未开启";
    pill.className = "pill";
  } else if (state.researchState?.activeTasks > 0) {
    pill.textContent = `检索中 (${state.researchState.activeTasks})`;
    pill.className = "pill pill-ok";
  } else if (state.researchState?.online) {
    pill.textContent = "在线轮询";
    pill.className = "pill pill-ok";
  } else if (state.researchState?.lastError) {
    pill.textContent = "连接异常";
    pill.className = "pill pill-err";
  } else if (state.researchState?.polling) {
    pill.textContent = "连接中…";
    pill.className = "pill pill-warn";
  } else {
    pill.textContent = "已启用";
    pill.className = "pill pill-warn";
  }

  if (subMeta) {
    subMeta.textContent = state.researchState?.lastError
      ? state.researchState.lastError
      : "后台折叠标签组";
    subMeta.title = subMeta.textContent;
  }
}

async function refreshResearchState() {
  try {
    const res = await chrome.runtime?.sendMessage({ type: "QIOQIO_RESEARCH_GET_STATE" });
    if (res?.ok) {
      state.researchPrefs = normalizeResearchPrefs(res.prefs);
      state.researchState = { ...state.researchState, ...(res.state || {}) };
    } else {
      state.researchPrefs = await loadResearchPrefs();
    }
  } catch {
    state.researchPrefs = await loadResearchPrefs();
  }
  renderResearchBar();
}

async function requestResearchHostPermissions() {
  const perms = { origins: ["https://*/*", "http://*/*"] };
  if (!chrome.permissions?.contains || !chrome.permissions?.request) {
    return true;
  }
  const already = await chrome.permissions.contains(perms).catch(() => false);
  if (already) return true;
  return Boolean(await chrome.permissions.request(perms).catch(() => false));
}

function computeCurrentPreamble() {
  const tools = callableTools().filter((t) => state.selectedToolIds.has(t.id));
  const skills = callableSkills().filter((s) => state.selectedSkillIds.has(s.id));
  return buildCapabilityPreamble({
    tools,
    skills,
    revision: state.snapshot?.capabilityRevision ?? 1,
    siteName: state.activeSite?.label,
    defaultWorkspace: state.activeWorkspace,
  });
}

function renderCapabilities() {
  const q = state.searchQuery.trim().toLowerCase();
  const tools = callableTools().filter((t) => {
    if (!q) return true;
    return `${t.name} ${t.description || ""} ${t.source || ""}`.toLowerCase().includes(q);
  });
  const skills = callableSkills().filter((s) => {
    if (!q) return true;
    return `${s.name} ${s.id} ${s.description || ""}`.toLowerCase().includes(q);
  });

  el("tools-count").textContent = String(tools.length);
  el("skills-count").textContent = String(skills.length);

  const toolsContainer = el("tools-list");
  toolsContainer.replaceChildren();
  if (tools.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = state.snapshot ? "无匹配的可用 Tool" : "请先登录本地 QioQio 服务";
    toolsContainer.appendChild(empty);
  } else {
    for (const tool of tools) {
      const label = document.createElement("label");
      label.className = "check-item";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = state.selectedToolIds.has(tool.id);
      cb.addEventListener("change", () => {
        if (cb.checked) state.selectedToolIds.add(tool.id);
        else state.selectedToolIds.delete(tool.id);
        void saveSelection();
        updateFooterSummary();
      });

      const main = document.createElement("div");
      main.className = "check-main";
      const title = document.createElement("div");
      title.className = "check-title";
      const rawCfgMode = state.snapshot?.governance?.toolPolicies?.[tool.id];
      const badgeText = tool.requiresApproval || effectiveToolPolicy(tool) === "ask"
        ? " · 需审批"
        : rawCfgMode === "always_allow"
          ? " · 始终允许"
          : rawCfgMode === "auto" || state.snapshot?.governance?.policies?.global?.defaultToolPolicy === "auto"
            ? " · 自动放行"
            : "";
      title.textContent = `${tool.name}${badgeText}`;
      const sub = document.createElement("div");
      sub.className = "check-sub";
      sub.textContent = tool.description || tool.sourceLabel || tool.source;

      main.append(title, sub);
      label.append(cb, main);
      toolsContainer.appendChild(label);
    }
  }

  const skillsContainer = el("skills-list");
  skillsContainer.replaceChildren();
  if (skills.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = state.snapshot ? "无匹配的按需 Skill" : "—";
    skillsContainer.appendChild(empty);
  } else {
    for (const skill of skills) {
      const label = document.createElement("label");
      label.className = "check-item";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = state.selectedSkillIds.has(skill.id);
      cb.addEventListener("change", () => {
        if (cb.checked) state.selectedSkillIds.add(skill.id);
        else state.selectedSkillIds.delete(skill.id);
        void saveSelection();
        updateFooterSummary();
      });

      const main = document.createElement("div");
      main.className = "check-main";
      const title = document.createElement("div");
      title.className = "check-title";
      title.textContent = skill.name;
      const sub = document.createElement("div");
      sub.className = "check-sub";
      sub.textContent = skill.description || skill.id;

      main.append(title, sub);
      label.append(cb, main);
      skillsContainer.appendChild(label);
    }
  }

  updateFooterSummary();
}

function updateFooterSummary() {
  const count = state.selectedToolIds.size + state.selectedSkillIds.size;
  el("selected-summary").textContent = `已选 ${count} 项`;
  const text = computeCurrentPreamble();
  el("preamble-chars").textContent = `约 ${text.length} 字`;
  el("btn-fill-preamble").disabled = !state.activeSite || count === 0;
  el("btn-copy-preamble").disabled = count === 0;
}

function syncStopControls() {
  const canStop =
    Boolean(state.runState?.active) ||
    state.pendingApprovals.length > 0 ||
    Boolean(state.siteGenerating);
  el("btn-stop-agent")?.classList.toggle("hidden", !canStop);

  const progressSec = el("run-progress-section");
  const stepsList = el("run-steps-list");
  if (!progressSec || !stepsList) return;
  const steps = Array.isArray(state.runState?.steps) ? state.runState.steps : [];
  stepsList.replaceChildren();
  if (steps.length === 0) {
    progressSec.classList.add("hidden");
    return;
  }
  progressSec.classList.remove("hidden");
  el("btn-stop-agent-inline")?.classList.toggle("hidden", !canStop);

  for (const step of steps) {
    const row = document.createElement("div");
    row.className = "step-row";
    const main = document.createElement("div");
    main.className = "step-main";
    const name = document.createElement("div");
    name.className = "step-name";
    name.textContent = step.name;
    main.appendChild(name);
    if (step.argsSummary) {
      const arg = document.createElement("div");
      arg.className = "step-arg";
      arg.textContent = step.argsSummary;
      main.appendChild(arg);
    }
    const pill = document.createElement("span");
    if (step.status === "ok") {
      pill.className = "pill pill-ok";
      pill.textContent = step.durationMs ? `完成 · ${step.durationMs}ms` : "完成";
    } else if (step.status === "running") {
      pill.className = "pill pill-warn";
      pill.textContent = "执行中…";
    } else if (step.status === "stopped") {
      pill.className = "pill";
      pill.textContent = "已停止";
    } else if (step.status === "error") {
      pill.className = "pill pill-err";
      pill.textContent = "失败";
    } else {
      pill.className = "pill";
      pill.textContent = "等待中";
    }
    row.append(main, pill);
    stepsList.appendChild(row);
  }
}

function updatePopupApprovalCountdowns() {
  const list = el("approvals-list");
  if (!list) return;
  const now = Date.now();
  list.querySelectorAll("[data-approval-expires-at]").forEach((node) => {
    const exp = Number(node.getAttribute("data-approval-expires-at"));
    if (Number.isFinite(exp) && exp > 0) {
      node.textContent = `${Math.max(0, Math.ceil((exp - now) / 1000))}s`;
    }
  });
}

function ensureApprovalTicker() {
  if (state.pendingApprovals.length > 0) {
    if (!state.approvalTimerId) {
      state.approvalTimerId = setInterval(() => {
        if (state.pendingApprovals.length === 0) {
          clearInterval(state.approvalTimerId);
          state.approvalTimerId = null;
          return;
        }
        updatePopupApprovalCountdowns();
      }, 1000);
    }
  } else if (state.approvalTimerId) {
    clearInterval(state.approvalTimerId);
    state.approvalTimerId = null;
  }
}

async function handleStopAgent() {
  try {
    const res = await chrome.runtime.sendMessage({
      type: "QIOQIO_STOP_AGENT",
      tabId: state.activeTabId,
      siteDomain: state.activeSite?.siteDomain,
    });
    if (res?.pendingApprovals) {
      state.pendingApprovals = res.pendingApprovals;
    }
    state.runState = {
      active: false,
      runningTool: "",
      steps: (state.runState.steps || []).map((s) =>
        s.status === "pending" || s.status === "running" ? { ...s, status: "stopped" } : s,
      ),
    };
    state.siteGenerating = false;
    renderCalls();
    showBanner("已停止当前对话的 Agent", "info");
  } catch (err) {
    showBanner(err?.message || "停止失败", "err");
  }
}

function renderCalls() {
  syncStopControls();
  ensureApprovalTicker();

  const badge = el("calls-badge");
  const totalBadge = state.detectedCalls.length + state.pendingApprovals.length;
  if (totalBadge > 0) {
    badge.textContent = String(totalBadge);
    badge.classList.remove("hidden");
  } else {
    badge.classList.add("hidden");
  }

  const approvalsSec = el("approvals-section");
  const approvalsList = el("approvals-list");
  approvalsList.replaceChildren();
  if (state.pendingApprovals.length > 0) {
    approvalsSec.classList.remove("hidden");
    const now = Date.now();
    for (const ap of state.pendingApprovals) {
      const isWorkspaceGrant = ap.capabilityKind === "workspace_root";
      const remainingSec = ap.expiresAt ? Math.max(0, Math.ceil((ap.expiresAt - now) / 1000)) : null;

      const card = document.createElement("div");
      card.className = "card";
      const top = document.createElement("div");
      top.className = "card-top";
      const title = document.createElement("div");
      title.className = "card-title";
      const rawLabel = ap.capabilityName || shortToolName(ap.capabilityId);
      title.textContent = isWorkspaceGrant ? "允许访问目录" : `确认 · ${shortToolName(rawLabel)}`;
      title.title = [ap.capabilityId, ap.sideEffectsHint].filter(Boolean).join(" — ");
      const pill = document.createElement("span");
      pill.className = "pill pill-warn";
      if (remainingSec !== null) {
        pill.setAttribute("data-approval-expires-at", String(ap.expiresAt));
        pill.textContent = `${remainingSec}s`;
      } else {
        pill.textContent = "待确认";
      }
      top.append(title, pill);
      card.appendChild(top);

      const compactArgs = compactApprovalArgs(ap.argumentsSummary);
      if (compactArgs) {
        const pre = document.createElement("pre");
        pre.className = "code-block";
        pre.textContent = compactArgs;
        card.appendChild(pre);
      }

      const actions = document.createElement("div");
      actions.className = "card-actions";
      const buttons = isWorkspaceGrant
        ? [
            ["allow_persist", "加入白名单", "btn btn-primary btn-xs"],
            ["allow_session", "本对话", "btn btn-xs"],
            ["allow_once", "本次", "btn btn-xs btn-ghost"],
            ["deny_once", "拒绝", "btn btn-xs btn-ghost"],
          ]
        : [
            ["allow_once", "本次", "btn btn-primary btn-xs"],
            ["allow_session", "本对话", "btn btn-xs"],
            ["allow_persist", "始终", "btn btn-xs"],
            ["deny_once", "拒绝", "btn btn-xs btn-ghost"],
          ];
      for (const [decision, label, cls] of buttons) {
        const b = document.createElement("button");
        b.className = cls;
        b.textContent = label;
        b.addEventListener("click", () => {
          b.textContent = "处理中…";
          actions.querySelectorAll("button").forEach((btn) => {
            btn.disabled = true;
          });
          void handleApprovalDecision(ap.approvalId, decision);
        });
        actions.appendChild(b);
      }

      card.appendChild(actions);
      approvalsList.appendChild(card);
    }
  } else {
    approvalsSec.classList.add("hidden");
  }

  const callsList = el("calls-list");
  callsList.replaceChildren();
  if (state.detectedCalls.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = "暂未检测到 <<<QIOQIO_TOOL_CALL>>> 调用块。将能力声明填入对话后，等待模型回复即可。";
    callsList.appendChild(empty);
    return;
  }

  for (const call of state.detectedCalls) {
    const key = callDedupeKey(call);
    const resState = state.callResults.get(key);

    const card = document.createElement("div");
    card.className = "card";

    const top = document.createElement("div");
    top.className = "card-top";
    const title = document.createElement("div");
    title.className = "card-title";
    title.textContent = `${call.name} (${call.id})`;
    const statusPill = document.createElement("span");
    if (resState?.running) {
      statusPill.className = "pill pill-warn";
      statusPill.textContent = "执行中";
    } else if (resState?.result) {
      statusPill.className = `pill ${resState.result.ok ? "pill-ok" : "pill-err"}`;
      statusPill.textContent = resState.result.ok ? "已完成" : "失败";
    } else if (resState?.error) {
      statusPill.className = "pill pill-err";
      statusPill.textContent = "错误";
    } else {
      statusPill.className = "pill";
      statusPill.textContent = "待确认";
    }
    top.append(title, statusPill);

    const argsPre = document.createElement("pre");
    argsPre.className = "code-block";
    argsPre.textContent = JSON.stringify(call.arguments, null, 2);

    const actions = document.createElement("div");
    actions.className = "card-actions";
    const runBtn = document.createElement("button");
    runBtn.className = "btn btn-primary btn-xs";
    runBtn.textContent = resState?.result ? "重新执行" : "确认执行";
    runBtn.disabled = Boolean(resState?.running);
    runBtn.addEventListener("click", () => void handleExecuteCall(call));
    actions.appendChild(runBtn);

    card.append(top, argsPre);

    if (resState?.error) {
      const errDiv = document.createElement("div");
      errDiv.className = "banner banner-err";
      errDiv.textContent = resState.error;
      card.appendChild(errDiv);
    }

    if (resState?.result) {
      const envelope = formatToolResultBlock(call, resState.result);
      const outPre = document.createElement("pre");
      outPre.className = "code-block";
      outPre.textContent =
        resState.result.error ||
        (typeof resState.result.output === "string"
          ? resState.result.output
          : JSON.stringify(resState.result.output, null, 2));

      const sendBtn = document.createElement("button");
      sendBtn.className = "btn btn-xs btn-primary";
      sendBtn.textContent = "填入并发送";
      sendBtn.disabled = !state.activeSite;
      sendBtn.addEventListener("click", () =>
        void fillActiveTab(envelope, "结果已填入并发送", { autoSend: true }),
      );

      const fillBtn = document.createElement("button");
      fillBtn.className = "btn btn-xs";
      fillBtn.textContent = "仅填入";
      fillBtn.disabled = !state.activeSite;
      fillBtn.addEventListener("click", () =>
        void fillActiveTab(envelope, "结果已填入输入框", { autoSend: false }),
      );

      const copyBtn = document.createElement("button");
      copyBtn.className = "btn btn-xs btn-ghost";
      copyBtn.textContent = "复制";
      copyBtn.addEventListener("click", () => void copyText(envelope, "结果已复制到剪贴板"));

      actions.append(sendBtn, fillBtn, copyBtn);
      card.append(outPre);
    }

    card.append(actions);
    callsList.appendChild(card);
  }
}

function renderHistory() {
  const list = el("history-list");
  list.replaceChildren();
  if (state.history.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = "暂无执行记录";
    list.appendChild(empty);
    return;
  }
  for (const item of state.history) {
    const card = document.createElement("div");
    card.className = "card";
    const top = document.createElement("div");
    top.className = "card-top";
    const title = document.createElement("div");
    title.className = "card-title";
    title.textContent = item.toolName || item.toolId;
    const pill = document.createElement("span");
    pill.className = `pill ${item.ok ? "pill-ok" : "pill-err"}`;
    pill.textContent = `${item.ok ? "成功" : item.status || "失败"} · ${item.durationMs ?? 0}ms`;
    top.append(title, pill);
    card.appendChild(top);
    if (item.error) {
      const errPre = document.createElement("pre");
      errPre.className = "code-block";
      errPre.textContent = item.error;
      card.appendChild(errPre);
    }
    list.appendChild(card);
  }
}

async function copyText(text, okMsg) {
  await navigator.clipboard.writeText(text);
  showBanner(okMsg, "ok");
}

async function fillActiveTab(text, okMsg, opts = {}) {
  if (!state.activeTabId) {
    showBanner("未定位到标签页，已自动复制到剪贴板", "info");
    await navigator.clipboard.writeText(text);
    return;
  }
  try {
    const res = await chrome.tabs.sendMessage(state.activeTabId, {
      type: "QIOQIO_FILL_COMPOSER",
      text,
      append: true,
      autoSend: Boolean(opts.autoSend),
    });
    if (res?.ok) {
      showBanner(okMsg, "ok");
    } else {
      await navigator.clipboard.writeText(text);
      showBanner(`${res?.reason || "填入失败"}，已复制到剪贴板`, "info");
    }
  } catch {
    await navigator.clipboard.writeText(text);
    showBanner("页面未就绪或非支持站点，已复制到剪贴板", "info");
  }
}

function callDedupeKey(call) {
  return `${call.id}::${call.name}::${JSON.stringify(call.arguments || {})}`;
}

function maybeAutoExecuteCalls(calls) {
  if (!state.prefs.autoExecuteCalls || !state.config.token || !Array.isArray(calls)) return;
  const tools = callableTools();
  for (const call of calls) {
    const key = callDedupeKey(call);
    if (state.autoExecutedKeys.has(key) || state.callResults.has(key)) continue;
    const matched = tools.find((t) => t.name === call.name || t.id === call.name);
    const eff = matched ? effectiveToolPolicy(matched) : "ask";
    if (matched && eff === "allow" && !matched.requiresApproval) {
      state.autoExecutedKeys.add(key);
      void handleExecuteCall(call);
    }
  }
}

async function scanActivePage() {
  if (!state.activeTabId || !state.activeSite) {
    state.detectedCalls = [];
    renderCalls();
    return;
  }
  try {
    const res = await chrome.tabs.sendMessage(state.activeTabId, { type: "QIOQIO_SCAN_PAGE" });
    state.siteGenerating = Boolean(res?.isGenerating);
    if (res?.ok && res.text) {
      state.detectedCalls = parseToolCallsFromText(res.text);
      maybeAutoExecuteCalls(state.detectedCalls);
    }
    const runSnap = await chrome.runtime
      .sendMessage({ type: "QIOQIO_GET_TAB_RUN_STATE", tabId: state.activeTabId })
      .catch(() => null);
    if (runSnap?.ok) {
      state.runState = {
        active: Boolean(runSnap.active),
        runningTool: runSnap.runningTool || "",
        steps: Array.isArray(runSnap.steps) ? runSnap.steps : [],
      };
    }
    renderCalls();
  } catch {
    // Content script might not be injected yet on a stale tab
  }
}

async function refreshApprovals() {
  if (!state.config.token) return;
  try {
    const snap = await listApprovals(state.config);
    state.pendingApprovals = Array.isArray(snap?.pending) ? snap.pending : [];
    renderCalls();
  } catch {
    // Ignore transient errors
  }
}

async function refreshHistory() {
  if (!state.config.token) return;
  try {
    const data = await listExecutions(state.config, 25);
    state.history = Array.isArray(data?.recent) ? data.recent : [];
    renderHistory();
  } catch (err) {
    showBanner(err.message, "err");
  }
}

async function handleApprovalDecision(approvalId, decision) {
  try {
    await decideApproval(state.config, approvalId, decision);
    await refreshApprovals();
    notifyBackgroundSync();
    showBanner("已提交审批决定", "ok");
  } catch (err) {
    showBanner(err.message, "err");
  }
}

async function handleExecuteCall(call) {
  const key = callDedupeKey(call);
  state.callResults.set(key, { running: true });
  renderCalls();

  const pollTimer = setTimeout(() => {
    void refreshApprovals();
  }, 350);

  try {
    const resp = await executeTool(state.config, {
      toolId: call.name,
      args: call.arguments,
      sessionId: sessionIdForActiveTab(),
      siteDomain: state.activeSite?.siteDomain,
      waitForApproval: true,
    });
    state.callResults.set(key, { running: false, result: resp?.result });
    showBanner(`执行完成：${call.name}`, resp?.result?.ok ? "ok" : "err");
    void refreshApprovals();
    void refreshHistory();
  } catch (err) {
    state.callResults.set(key, { running: false, error: err.message });
    showBanner(err.message, "err");
  } finally {
    clearTimeout(pollTimer);
    renderCalls();
  }
}

async function refreshAll() {
  try {
    await checkHealth(state.config);
  } catch (err) {
    setLoggedInMode(Boolean(state.config.token));
    renderTopStatus(false, "未连接");
    showBanner(err.message, "err");
    return;
  }

  if (!state.config.token) {
    state.snapshot = null;
    setLoggedInMode(false);
    renderTopStatus(false, state.pairing ? "等待桌面端授权" : "未登录");
    return;
  }

  try {
    const snap = await getCapabilitiesSnapshot(state.config);
    state.snapshot = snap;
    setLoggedInMode(true);
    if (state.selectedToolIds.size === 0 && state.selectedSkillIds.size === 0) {
      selectCommonDefaults();
      await saveSelection();
    } else {
      notifyBackgroundSync();
    }
    renderTopStatus(true, `已连接 · r${snap.capabilityRevision ?? 1}`);
    renderCapabilities();
    await Promise.all([
      refreshApprovals(),
      refreshHistory(),
      refreshActiveWorkspace(),
      refreshResearchState(),
      scanActivePage(),
    ]);
  } catch (err) {
    if (err.code === "unauthorized" || err.code === "missing_token") {
      state.config = await clearToken();
      state.snapshot = null;
      setLoggedInMode(false);
      renderTopStatus(false, "未登录");
    } else {
      renderTopStatus(false, "连接异常");
    }
    showBanner(err.message, "err");
  }
}

async function syncActiveTab() {
  if (!chrome.tabs?.query) return;
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  state.activeTabId = tab?.id ?? null;
  state.activeSite = detectSiteFromUrl(tab?.url);
  renderTopStatus(
    Boolean(state.snapshot),
    state.snapshot ? `已连接 · r${state.snapshot.capabilityRevision ?? 1}` : state.pairing ? "等待桌面端授权" : "未登录",
  );
  updateFooterSummary();
  await Promise.all([refreshActiveWorkspace(), scanActivePage()]);
}

function wireEvents() {
  document.querySelectorAll(".tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      state.activeTab = target;
      document.querySelectorAll(".tab").forEach((b) => {
        b.classList.toggle("active", b.dataset.tab === target);
        b.setAttribute("aria-selected", String(b.dataset.tab === target));
      });
      document.querySelectorAll(".panel").forEach((p) => {
        p.classList.toggle("active", p.id === `panel-${target}`);
      });
      if (target === "history") void refreshHistory();
      if (target === "calls") void refreshApprovals();
    });
  });

  el("btn-settings").addEventListener("click", () => {
    el("settings-drawer").classList.toggle("hidden");
  });
  el("btn-close-cfg").addEventListener("click", () => {
    el("settings-drawer").classList.add("hidden");
  });

  el("btn-save-port").addEventListener("click", async () => {
    const saved = await saveConfig({
      controlPort: Number(el("cfg-port").value),
      token: state.config.token,
    });
    state.config = saved;
    el("login-port").value = String(saved.controlPort);
    el("settings-drawer").classList.add("hidden");
    showBanner(`已保存端口 ${saved.controlPort}`, "ok");
    await refreshAll();
  });

  el("btn-login-port-save").addEventListener("click", async () => {
    const saved = await saveConfig({
      controlPort: Number(el("login-port").value),
      token: state.config.token,
    });
    state.config = saved;
    el("cfg-port").value = String(saved.controlPort);
    showBanner(`已保存端口 ${saved.controlPort}`, "ok");
    await refreshAll();
  });

  el("btn-logout").addEventListener("click", async () => {
    await chrome.runtime.sendMessage({ type: "QIOQIO_PAIRING_CANCEL" }).catch(() => {});
    await chrome.runtime.sendMessage({ type: "QIOQIO_RESEARCH_STOP" }).catch(() => {});
    stopPairingUiTicker();
    state.pairing = null;
    state.config = await clearToken();
    state.snapshot = null;
    notifyBackgroundSync();
    el("settings-drawer").classList.add("hidden");
    setLoggedInMode(false);
    updatePairingView();
    renderTopStatus(false, "未登录");
    showBanner("已退出登录");
  });

  el("btn-oneclick-login").addEventListener("click", () => void startOneClickLogin());
  el("btn-reopen-uri").addEventListener("click", () => {
    void chrome.runtime.sendMessage({ type: "QIOQIO_PAIRING_REOPEN" }).then((res) => {
      if (res && !res.ok && res.error) showBanner(res.error, "err");
    });
  });
  el("btn-cancel-login").addEventListener("click", () => {
    void chrome.runtime.sendMessage({ type: "QIOQIO_PAIRING_CANCEL" }).then(() => {
      stopPairingUiTicker();
      state.pairing = null;
      updatePairingView();
      renderTopStatus(false, "未登录");
      showBanner("已取消登录授权");
    });
  });

  el("btn-stop-agent")?.addEventListener("click", () => void handleStopAgent());
  el("btn-stop-agent-inline")?.addEventListener("click", () => void handleStopAgent());
  el("btn-pick-workspace")?.addEventListener("click", async () => {
    const btn = el("btn-pick-workspace");
    if (btn) {
      btn.disabled = true;
      btn.textContent = "选择中…";
    }
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_PICK_WORKSPACE",
        tabId: state.activeTabId,
        siteDomain: state.activeSite?.siteDomain,
        prompt: "选择本对话的工作目录",
      });
      if (res?.ok && res.path) {
        state.activeWorkspace = res.path;
        renderWorkspaceBar();
        showBanner(`已设置本对话工作目录：${res.path}`, "ok");
      } else if (res && !res.cancelled && !res.ok) {
        showBanner(res.error || "选择工作目录失败", "err");
      }
    } catch (err) {
      showBanner(err?.message || "选择工作目录失败", "err");
    } finally {
      if (btn) btn.disabled = false;
      renderWorkspaceBar();
    }
  });
  el("toggle-research-enabled")?.addEventListener("change", async (e) => {
    const checked = Boolean(e.target.checked);
    if (checked) {
      const granted = await requestResearchHostPermissions();
      if (!granted) {
        e.target.checked = false;
        showBanner("未授予网页访问权限，无法开启研究辅助检索", "err");
        return;
      }
    }
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_RESEARCH_UPDATE_PREFS",
        prefs: { enabled: checked },
      });
      if (res?.ok) {
        state.researchPrefs = normalizeResearchPrefs(res.prefs);
        state.researchState = { ...state.researchState, ...(res.state || {}) };
        renderResearchBar();
        showBanner(
          checked ? "已开启研究辅助检索（后台折叠标签组）" : "已关闭研究辅助检索",
          checked ? "ok" : "info",
        );
      } else {
        e.target.checked = !checked;
        showBanner(res?.error || "更新研究辅助状态失败", "err");
      }
    } catch (err) {
      e.target.checked = !checked;
      showBanner(err?.message || "更新研究辅助状态失败", "err");
    }
  });

  el("toggle-research-web-ai")?.addEventListener("change", async (e) => {
    const checked = Boolean(e.target.checked);
    try {
      const res = await chrome.runtime.sendMessage({
        type: "QIOQIO_RESEARCH_UPDATE_PREFS",
        prefs: { allowWebAi: checked },
      });
      if (res?.ok) {
        state.researchPrefs = normalizeResearchPrefs(res.prefs);
        state.researchState = { ...state.researchState, ...(res.state || {}) };
        renderResearchBar();
      }
    } catch (err) {
      e.target.checked = !checked;
      showBanner(err?.message || "更新网页端 AI 协同开关失败", "err");
    }
  });

  el("btn-refresh").addEventListener("click", () => void refreshAll());
  el("cap-search").addEventListener("input", (e) => {
    state.searchQuery = e.target.value || "";
    renderCapabilities();
  });
  el("btn-select-common").addEventListener("click", () => {
    selectCommonDefaults();
    void saveSelection();
    renderCapabilities();
  });
  el("btn-clear-selection").addEventListener("click", () => {
    state.selectedToolIds.clear();
    state.selectedSkillIds.clear();
    void saveSelection();
    renderCapabilities();
  });
  el("btn-fill-preamble").addEventListener("click", () => {
    void fillActiveTab(computeCurrentPreamble(), "能力声明已填入输入框，你可以补充问题后发送");
  });
  el("btn-copy-preamble").addEventListener("click", () => {
    void copyText(computeCurrentPreamble(), "能力声明已复制到剪贴板");
  });
  el("btn-rescan").addEventListener("click", () => void scanActivePage());
  el("btn-refresh-history").addEventListener("click", () => void refreshHistory());
  el("btn-parse-manual").addEventListener("click", () => {
    const raw = el("manual-call-input").value || "";
    const parsed = parseToolCallsFromText(raw);
    if (parsed.length === 0) {
      showBanner("未在粘贴内容中识别到有效的 <<<QIOQIO_TOOL_CALL>>> 块", "err");
      return;
    }
    state.detectedCalls = parsed;
    showBanner(`识别到 ${parsed.length} 个工具调用`, "ok");
    renderCalls();
  });

  chrome.runtime.onMessage.addListener((msg) => {
    if (!msg || typeof msg !== "object") return;
    if (msg.type === "QIOQIO_ACTIVE_TAB_CHANGED") {
      state.activeTabId = msg.tabId;
      state.activeSite = msg.site;
      renderTopStatus(
        Boolean(state.snapshot),
        state.snapshot ? `已连接 · r${state.snapshot.capabilityRevision ?? 1}` : state.pairing ? "等待桌面端授权" : "未登录",
      );
      updateFooterSummary();
      void refreshActiveWorkspace();
      void scanActivePage();
    } else if (msg.type === "QIOQIO_CONTEXT_UPDATED" && msg.context) {
      if (!msg.tabId || msg.tabId === state.activeTabId) {
        state.activeWorkspace = msg.context.activeWorkspace || "";
        renderWorkspaceBar();
      }
    } else if (msg.type === "QIOQIO_WORKSPACE_UPDATED") {
      if (!msg.tabId || msg.tabId === state.activeTabId) {
        state.activeWorkspace = msg.path || "";
        renderWorkspaceBar();
      }
    } else if (msg.type === "QIOQIO_PAGE_TOOL_CALLS") {
      const parsed = Array.isArray(msg.calls) ? msg.calls : parseToolCallsFromText(msg.text || "");
      if (parsed.length > 0) {
        state.detectedCalls = parsed;
        renderCalls();
        maybeAutoExecuteCalls(parsed);
      }
    } else if (msg.type === "QIOQIO_APPROVALS_UPDATED" && Array.isArray(msg.pending)) {
      state.pendingApprovals = msg.pending;
      renderCalls();
    } else if (msg.type === "QIOQIO_RUN_STATE" && msg.tabId === state.activeTabId) {
      state.runState = {
        active: Boolean(msg.active),
        runningTool: msg.runningTool || "",
        steps: Array.isArray(msg.steps) ? msg.steps : [],
      };
      renderCalls();
    } else if (msg.type === "QIOQIO_EXECUTION_COMPLETED" && Array.isArray(msg.results)) {
      for (const item of msg.results) {
        if (item?.call) {
          state.callResults.set(callDedupeKey(item.call), { running: false, result: item.result });
        }
      }
      renderCalls();
      void refreshHistory();
    } else if (msg.type === "QIOQIO_PREFS_UPDATED" && msg.prefs) {
      applyPrefsToInputs(msg.prefs);
    } else if (msg.type === "QIOQIO_RESEARCH_STATE") {
      if (msg.prefs) state.researchPrefs = normalizeResearchPrefs(msg.prefs);
      if (msg.state) state.researchState = { ...state.researchState, ...msg.state };
      renderResearchBar();
    } else if (msg.type === "QIOQIO_PAIRING_STATE" && msg.pairing) {
      applyBackgroundPairingState(msg.pairing);
    } else if (msg.type === "QIOQIO_CONFIG_UPDATED" && msg.config) {
      state.config = msg.config;
      el("cfg-port").value = String(msg.config.controlPort);
      el("login-port").value = String(msg.config.controlPort);
      void refreshAll();
    }
  });
}

async function init() {
  wireEvents();
  state.config = await loadConfig();
  el("cfg-port").value = String(state.config.controlPort);
  el("login-port").value = String(state.config.controlPort);
  setLoggedInMode(Boolean(state.config.token));
  if (!state.config.token) {
    const pairing = await chrome.runtime
      .sendMessage({ type: "QIOQIO_PAIRING_STATUS" })
      .catch(() => null);
    if (pairing) {
      applyBackgroundPairingState(pairing);
    }
  }
  await restoreSelection();
  await syncActiveTab();
  await refreshAll();
}

void init();
