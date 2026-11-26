import {
  checkHealth,
  decideApproval,
  executeTool,
  getCapabilitiesSnapshot,
  listApprovals,
  listExecutions,
  loadConfig,
  saveConfig,
} from "./lib/api.js";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultBlock,
  parseToolCallsFromText,
} from "./lib/protocol.js";

const SELECTION_KEY = "qioqio_extension_selected_v1";

const state = {
  config: { controlPort: 18082, token: "" },
  activeTabId: null,
  activeSite: null,
  snapshot: null,
  selectedToolIds: new Set(),
  selectedSkillIds: new Set(),
  searchQuery: "",
  detectedCalls: [],
  callResults: new Map(),
  pendingApprovals: [],
  history: [],
  activeTab: "capabilities",
};

const el = (id) => document.getElementById(id);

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

function sessionIdForActiveTab() {
  const domain = state.activeSite?.siteDomain || "manual";
  const tab = state.activeTabId || "0";
  return `ext:${domain}:${tab}`;
}

function callableTools() {
  return (state.snapshot?.tools || []).filter(
    (t) => t.hasHandler && t.callable && t.policyDecision !== "deny",
  );
}

function callableSkills() {
  return (state.snapshot?.skills || []).filter(
    (s) => s.callable && s.policyDecision !== "deny",
  );
}

async function saveSelection() {
  if (!chrome.storage?.local) return;
  await chrome.storage.local.set({
    [SELECTION_KEY]: {
      tools: Array.from(state.selectedToolIds),
      skills: Array.from(state.selectedSkillIds),
    },
  });
}

async function restoreSelection() {
  if (!chrome.storage?.local) return;
  const raw = await chrome.storage.local.get(SELECTION_KEY);
  const saved = raw?.[SELECTION_KEY];
  if (saved) {
    state.selectedToolIds = new Set(Array.isArray(saved.tools) ? saved.tools : []);
    state.selectedSkillIds = new Set(Array.isArray(saved.skills) ? saved.skills : []);
  }
}

function selectCommonDefaults() {
  const tools = callableTools();
  const nextTools = new Set();
  for (const t of tools) {
    if (
      t.name.startsWith("qioqio.skills.") ||
      t.name.startsWith("qioqio.tools.") ||
      t.origin === "mcp"
    ) {
      nextTools.add(t.id);
    }
    if (nextTools.size >= 12) break;
  }
  if (nextTools.size === 0) {
    for (const t of tools.slice(0, 8)) {
      nextTools.add(t.id);
    }
  }
  state.selectedToolIds = nextTools;
  state.selectedSkillIds = new Set(callableSkills().slice(0, 6).map((s) => s.id));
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
  daemonPill.className = `pill ${daemonOk ? "pill-ok" : "pill-err"}`;
}

function computeCurrentPreamble() {
  const tools = callableTools().filter((t) => state.selectedToolIds.has(t.id));
  const skills = callableSkills().filter((s) => state.selectedSkillIds.has(s.id));
  return buildCapabilityPreamble({
    tools,
    skills,
    revision: state.snapshot?.capabilityRevision ?? 1,
    siteName: state.activeSite?.label,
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
    empty.textContent = state.snapshot ? "无匹配的可用 Tool" : "请先连接本地 QioQio 服务";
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
      title.textContent = `${tool.name}${tool.policyDecision === "ask" ? " · 需审批" : ""}`;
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

function renderCalls() {
  const badge = el("calls-badge");
  const totalBadge = state.detectedCalls.length + state.pendingApprovals.length;
  if (totalBadge > 0) {
    badge.textContent = String(totalBadge);
    badge.classList.remove("hidden");
  } else {
    badge.classList.add("hidden");
  }

  // Approvals section
  const approvalsSec = el("approvals-section");
  const approvalsList = el("approvals-list");
  approvalsList.replaceChildren();
  if (state.pendingApprovals.length > 0) {
    approvalsSec.classList.remove("hidden");
    for (const ap of state.pendingApprovals) {
      const card = document.createElement("div");
      card.className = "card";
      const top = document.createElement("div");
      top.className = "card-top";
      const title = document.createElement("div");
      title.className = "card-title";
      title.textContent = `审批：${ap.capabilityName || ap.capabilityId}`;
      const pill = document.createElement("span");
      pill.className = "pill pill-warn";
      pill.textContent = ap.sideEffectsHint || "待确认";
      top.append(title, pill);

      const pre = document.createElement("pre");
      pre.className = "code-block";
      pre.textContent = ap.argumentsSummary || "{}";

      const actions = document.createElement("div");
      actions.className = "card-actions";
      for (const [decision, label, cls] of [
        ["allow_once", "允许一次", "btn btn-primary btn-xs"],
        ["allow_persist", "始终允许", "btn btn-xs"],
        ["deny_once", "拒绝", "btn btn-xs btn-ghost"],
      ]) {
        const b = document.createElement("button");
        b.className = cls;
        b.textContent = label;
        b.addEventListener("click", () => void handleApprovalDecision(ap.approvalId, decision));
        actions.appendChild(b);
      }

      card.append(top, pre, actions);
      approvalsList.appendChild(card);
    }
  } else {
    approvalsSec.classList.add("hidden");
  }

  // Tool calls section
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
    const key = `${call.id}::${call.name}`;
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

      const fillBtn = document.createElement("button");
      fillBtn.className = "btn btn-xs";
      fillBtn.textContent = "填入结果";
      fillBtn.disabled = !state.activeSite;
      fillBtn.addEventListener("click", () => void fillActiveTab(envelope, "结果已填入输入框"));

      const copyBtn = document.createElement("button");
      copyBtn.className = "btn btn-xs btn-ghost";
      copyBtn.textContent = "复制结果";
      copyBtn.addEventListener("click", () => void copyText(envelope, "结果已复制到剪贴板"));

      actions.append(fillBtn, copyBtn);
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

async function fillActiveTab(text, okMsg) {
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

async function scanActivePage() {
  if (!state.activeTabId || !state.activeSite) {
    state.detectedCalls = [];
    renderCalls();
    return;
  }
  try {
    const res = await chrome.tabs.sendMessage(state.activeTabId, { type: "QIOQIO_SCAN_PAGE" });
    if (res?.ok && res.text) {
      state.detectedCalls = parseToolCallsFromText(res.text);
      renderCalls();
    }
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
    showBanner("已提交审批决定", "ok");
  } catch (err) {
    showBanner(err.message, "err");
  }
}

async function handleExecuteCall(call) {
  const key = `${call.id}::${call.name}`;
  state.callResults.set(key, { running: true });
  renderCalls();

  // If tool policy requires approval, fetch pending approvals shortly after starting.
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
    renderTopStatus(false, "未连接");
    showBanner(err.message, "err");
    return;
  }

  if (!state.config.token) {
    renderTopStatus(false, "待配口令");
    el("settings-drawer").classList.remove("hidden");
    renderCapabilities();
    return;
  }

  try {
    const snap = await getCapabilitiesSnapshot(state.config);
    state.snapshot = snap;
    if (state.selectedToolIds.size === 0 && state.selectedSkillIds.size === 0) {
      selectCommonDefaults();
    }
    renderTopStatus(true, `已连接 · r${snap.capabilityRevision ?? 1}`);
    showBanner("");
    renderCapabilities();
    await Promise.all([refreshApprovals(), refreshHistory(), scanActivePage()]);
  } catch (err) {
    renderTopStatus(false, "鉴权失败");
    if (err.code === "unauthorized" || err.code === "missing_token") {
      el("settings-drawer").classList.remove("hidden");
    }
    showBanner(err.message, "err");
  }
}

async function syncActiveTab() {
  if (!chrome.tabs?.query) return;
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  state.activeTabId = tab?.id ?? null;
  state.activeSite = detectSiteFromUrl(tab?.url);
  renderTopStatus(Boolean(state.snapshot), state.snapshot ? `已连接 · r${state.snapshot.capabilityRevision ?? 1}` : "未连接");
  updateFooterSummary();
  await scanActivePage();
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
  el("btn-save-cfg").addEventListener("click", async () => {
    const saved = await saveConfig({
      controlPort: Number(el("cfg-port").value),
      token: el("cfg-token").value,
    });
    state.config = saved;
    await refreshAll();
    if (state.snapshot) {
      el("settings-drawer").classList.add("hidden");
      showBanner("连接成功，配置已保存", "ok");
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
      renderTopStatus(Boolean(state.snapshot), state.snapshot ? `已连接 · r${state.snapshot.capabilityRevision ?? 1}` : "未连接");
      updateFooterSummary();
      void scanActivePage();
    } else if (msg.type === "QIOQIO_PAGE_TOOL_CALLS" && msg.text) {
      const parsed = parseToolCallsFromText(msg.text);
      if (parsed.length > 0) {
        state.detectedCalls = parsed;
        renderCalls();
      }
    }
  });
}

async function init() {
  wireEvents();
  state.config = await loadConfig();
  el("cfg-port").value = String(state.config.controlPort);
  el("cfg-token").value = state.config.token;
  await restoreSelection();
  await syncActiveTab();
  await refreshAll();
}

void init();
