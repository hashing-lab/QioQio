import {
  cancelSession,
  claimResearchTask,
  completeResearchTask,
  decideApproval,
  ensureWebAgentRegistered,
  executeTool,
  getCapabilitiesSnapshot,
  listApprovals,
  loadConfig,
  loadPrefs,
  loadResearchPrefs,
  loadSelection,
  pickWorkspaceDirectory,
  pollExtensionPair,
  saveConfig,
  savePrefs,
  saveResearchPrefs,
  saveSelectionData,
  setSessionWorkspace,
  startExtensionPair,
} from "./lib/api.js";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultsBatchWithMeta,
  getSiteMaxInputChars,
  getSiteSpec,
  normalizeExtensionLoginUri,
  selectDefaultSkillIds,
  selectDefaultToolIds,
} from "./lib/protocol.js";
import {
  executeResearchTask,
  formatResearchCompletionPayload,
  isForbiddenWebAiSite,
  MAX_RESEARCH_TABS,
  TabPoolManager,
} from "./lib/research.js";

const SNAPSHOT_TTL_MS = 10_000;
const RESEARCH_ALARM_NAME = "qioqio_research_keepalive";
const RESEARCH_POLL_WAIT_MS = 20_000;
let snapshotCache = { at: 0, token: "", port: 0, snapshot: null };
const inFlightTurns = new Set();
const activeTabRuns = new Map(); // tabId -> { sessionId, turnKey, aborted, runningTool, steps }
const registeredSiteDomains = new Set();
const tabWorkspaces = new Map(); // tabId -> string

const researchTabPool = new TabPoolManager({ maxConcurrency: MAX_RESEARCH_TABS });
let researchLoopRunning = false;
let researchAbortController = null;
let researchRuntimeState = {
  enabled: false,
  polling: false,
  online: false,
  lastHeartbeatAt: 0,
  lastError: "",
  activeTasks: 0,
};

// Background pairing state survives popup auto-close when QioQio Desktop takes focus
let activePairing = null; // { pairId, pollSecret, loginUri, expiresAt, helperTabId, timerId, status, error }

function updateActionBadge(pendingCount = 0, isRunning = false) {
  if (!chrome.action?.setBadgeText) return;
  if (pendingCount > 0) {
    chrome.action.setBadgeText({ text: String(pendingCount) }).catch(() => {});
    chrome.action.setBadgeBackgroundColor({ color: "#b4690e" }).catch(() => {});
  } else if (isRunning) {
    chrome.action.setBadgeText({ text: "…" }).catch(() => {});
    chrome.action.setBadgeBackgroundColor({ color: "#3a73a8" }).catch(() => {});
  } else {
    chrome.action.setBadgeText({ text: "" }).catch(() => {});
  }
}

function sanitizedPairingState(override = {}) {
  if (!activePairing && !override.status) {
    return { active: false, status: "idle", error: "" };
  }
  return {
    active: Boolean(activePairing),
    pairId: activePairing?.pairId || "",
    loginUri: activePairing?.loginUri || "",
    expiresAt: activePairing?.expiresAt || 0,
    status: override.status || activePairing?.status || "waiting",
    error: override.error || activePairing?.error || "",
  };
}

function broadcastPairingState(override = {}) {
  chrome.runtime
    .sendMessage({
      type: "QIOQIO_PAIRING_STATE",
      pairing: sanitizedPairingState(override),
    })
    .catch(() => {});
}

function stopBackgroundPairing({ closeHelperTab = false, finalStatus = "idle", error = "" } = {}) {
  const cur = activePairing;
  if (cur?.timerId) {
    clearTimeout(cur.timerId);
  }
  if (closeHelperTab && cur?.helperTabId && chrome.tabs?.remove) {
    chrome.tabs.remove(cur.helperTabId).catch(() => {});
  }
  activePairing = null;
  broadcastPairingState({ status: finalStatus, error });
}

async function openHelperTabForUri(loginUri) {
  const normalized = normalizeExtensionLoginUri(loginUri);
  if (!normalized) {
    throw new Error("无效的桌面端登录链接");
  }
  if (!chrome.tabs?.create) return null;
  const tab = await chrome.tabs.create({ url: normalized, active: true });
  const helperTabId = tab?.id ?? null;
  if (helperTabId && chrome.tabs?.remove) {
    setTimeout(() => {
      chrome.tabs.get(helperTabId, (t) => {
        if (chrome.runtime.lastError || !t) return;
        if (!t.url || t.url === "about:blank" || t.url.startsWith("qioqio://")) {
          chrome.tabs.remove(helperTabId).catch(() => {});
        }
      });
    }, 2500);
  }
  return helperTabId;
}

function scheduleBackgroundPairingPoll() {
  if (!activePairing) return;
  const cur = activePairing;
  cur.timerId = setTimeout(async () => {
    if (!activePairing || activePairing.pairId !== cur.pairId) return;
    if (Date.now() >= cur.expiresAt) {
      stopBackgroundPairing({
        closeHelperTab: true,
        finalStatus: "expired",
        error: "登录授权已超时，请重新点击「一键从桌面端登录」",
      });
      return;
    }

    try {
      const cfg = await loadConfig();
      const res = await pollExtensionPair(cfg, {
        pairId: cur.pairId,
        pollSecret: cur.pollSecret,
      });
      if (!activePairing || activePairing.pairId !== cur.pairId) return;

      if (res?.status === "approved" && res?.token) {
        const saved = await saveConfig({
          controlPort: res.controlPort || cfg.controlPort,
          token: res.token,
          approvalToken: res.approvalToken || "",
        });
        snapshotCache.at = 0;
        stopBackgroundPairing({ closeHelperTab: true, finalStatus: "approved" });
        await pushContextToSupportedTabs();
        void syncResearchPollingLoop();
        chrome.runtime.sendMessage({ type: "QIOQIO_CONFIG_UPDATED", config: saved }).catch(() => {});
        return;
      }

      if (res?.status === "rejected") {
        stopBackgroundPairing({
          closeHelperTab: true,
          finalStatus: "rejected",
          error: "桌面端已拒绝此次登录请求",
        });
        return;
      }

      if (res?.status === "expired") {
        stopBackgroundPairing({
          closeHelperTab: true,
          finalStatus: "expired",
          error: "登录授权已过期，请重试",
        });
        return;
      }

      scheduleBackgroundPairingPoll();
    } catch (err) {
      if (!activePairing || activePairing.pairId !== cur.pairId) return;
      if (err?.status === 404) {
        stopBackgroundPairing({
          closeHelperTab: true,
          finalStatus: "expired",
          error: "配对会话已失效，请重新发起登录",
        });
        return;
      }
      scheduleBackgroundPairingPoll();
    }
  }, 1200);
}

async function startBackgroundPairing(browserHint = "") {
  stopBackgroundPairing({ closeHelperTab: true });
  const cfg = await loadConfig();
  const started = await startExtensionPair(cfg, {
    extensionName: "QioQio 能力协作助手",
    browserHint,
  });
  const loginUri = normalizeExtensionLoginUri(started.loginUri);
  if (!loginUri) {
    throw new Error("服务端返回的登录协议链接无效");
  }
  const helperTabId = await openHelperTabForUri(loginUri);
  activePairing = {
    pairId: started.pairId,
    pollSecret: started.pollSecret,
    loginUri,
    expiresAt: started.expiresAt,
    helperTabId,
    timerId: null,
    status: "waiting",
    error: "",
  };
  broadcastPairingState();
  scheduleBackgroundPairingPoll();
  return sanitizedPairingState();
}

chrome.runtime.onInstalled.addListener(() => {
  void pushContextToSupportedTabs();
  void syncResearchPollingLoop();
});

chrome.runtime.onStartup.addListener(() => {
  void pushContextToSupportedTabs();
  void syncResearchPollingLoop();
});

chrome.alarms?.onAlarm?.addListener((alarm) => {
  if (alarm?.name === RESEARCH_ALARM_NAME) {
    void syncResearchPollingLoop();
  }
});

async function detectOpenWebAiSites() {
  if (!chrome.tabs?.query) return [];
  try {
    const tabs = await chrome.tabs.query({});
    const sites = [];
    for (const tab of tabs) {
      const site = detectSiteFromUrl(tab?.url);
      if (site?.siteId && !isForbiddenWebAiSite(site.siteId) && !sites.includes(site.siteId)) {
        sites.push(site.siteId);
      }
    }
    return sites;
  } catch {
    return [];
  }
}

function broadcastResearchState(prefs = null) {
  chrome.runtime
    .sendMessage({
      type: "QIOQIO_RESEARCH_STATE",
      state: { ...researchRuntimeState },
      ...(prefs ? { prefs } : {}),
    })
    .catch(() => {});
}

async function ensureResearchAlarm(shouldRun) {
  if (!chrome.alarms) return;
  try {
    if (shouldRun) {
      chrome.alarms.create(RESEARCH_ALARM_NAME, { periodInMinutes: 1 });
    } else {
      await chrome.alarms.clear(RESEARCH_ALARM_NAME);
    }
  } catch {
    // Ignore alarm registration errors
  }
}

async function sleepAbortable(ms, signal) {
  if (signal?.aborted) return;
  await new Promise((resolve) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve();
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

async function runClaimedResearchTask(cfg, prefs, task) {
  researchRuntimeState.activeTasks += 1;
  broadcastResearchState(prefs);
  try {
    const result = await executeResearchTask(researchTabPool, task, {
      allowWebAi: prefs.allowWebAi,
      allowedWebAiSites: prefs.allowedWebAiSites,
      blockedDomains: prefs.blockedDomains,
    });
    const payload = formatResearchCompletionPayload(task.taskId, result);
    await completeResearchTask(cfg, task.taskId, payload).catch(() => {});
  } catch (err) {
    const fallback = formatResearchCompletionPayload(task.taskId, {
      status: "error",
      error: err?.message || "research task execution failed",
    });
    await completeResearchTask(cfg, task.taskId, fallback).catch(() => {});
  } finally {
    researchRuntimeState.activeTasks = Math.max(0, researchRuntimeState.activeTasks - 1);
    broadcastResearchState();
  }
}

async function stopResearchPollingLoop({ notifyDaemonDisabled = false } = {}) {
  const controller = researchAbortController;
  researchAbortController = null;
  if (controller) {
    controller.abort();
  }
  researchLoopRunning = false;
  researchRuntimeState.polling = false;
  researchRuntimeState.online = false;
  researchRuntimeState.lastError = "";
  await ensureResearchAlarm(false);
  await researchTabPool.closeAll().catch(() => {});

  if (notifyDaemonDisabled) {
    const cfg = await loadConfig().catch(() => null);
    if (cfg?.token) {
      await claimResearchTask(cfg, {
        waitMs: 100,
        researchEnabled: false,
        activeWebAiSites: [],
        capabilities: [],
      }).catch(() => {});
    }
  }
  broadcastResearchState();
}

async function startResearchPollingLoop() {
  if (researchLoopRunning) return;
  researchLoopRunning = true;
  const controller = new AbortController();
  researchAbortController = controller;

  try {
    while (!controller.signal.aborted) {
      const [cfg, prefs] = await Promise.all([loadConfig(), loadResearchPrefs()]);
      researchRuntimeState.enabled = Boolean(prefs.enabled);
      if (!cfg.token || !prefs.enabled) {
        break;
      }

      researchRuntimeState.polling = true;
      if (researchRuntimeState.activeTasks >= MAX_RESEARCH_TABS) {
        await sleepAbortable(250, controller.signal);
        continue;
      }

      const activeWebAiSites = prefs.allowWebAi ? await detectOpenWebAiSites() : [];
      const capabilities = [
        "serp_search",
        "page_extract",
        ...(prefs.allowWebAi ? ["web_ai_query"] : []),
      ];

      try {
        const res = await claimResearchTask(
          cfg,
          {
            waitMs: RESEARCH_POLL_WAIT_MS,
            researchEnabled: true,
            activeWebAiSites,
            capabilities,
          },
          { signal: controller.signal },
        );
        if (controller.signal.aborted) break;
        researchRuntimeState.online = true;
        researchRuntimeState.lastHeartbeatAt = Date.now();
        researchRuntimeState.lastError = "";
        broadcastResearchState(prefs);

        if (res?.task?.taskId) {
          void runClaimedResearchTask(cfg, prefs, res.task);
        }
      } catch (err) {
        if (controller.signal.aborted || err?.name === "AbortError") {
          break;
        }
        researchRuntimeState.online = false;
        researchRuntimeState.lastError = err?.message || "连接守护进程失败";
        broadcastResearchState(prefs);
        if (err?.code === "unauthorized" || err?.code === "missing_token") {
          break;
        }
        await sleepAbortable(4_000, controller.signal);
      }
    }
  } finally {
    if (researchAbortController === controller) {
      researchAbortController = null;
    }
    researchLoopRunning = false;
    researchRuntimeState.polling = false;
    if (!researchRuntimeState.enabled) {
      researchRuntimeState.online = false;
    }
    broadcastResearchState();
  }
}

async function syncResearchPollingLoop({ notifyOnDisable = false } = {}) {
  const [cfg, prefs] = await Promise.all([loadConfig(), loadResearchPrefs()]);
  researchRuntimeState.enabled = Boolean(prefs.enabled);
  if (cfg.token && prefs.enabled) {
    await ensureResearchAlarm(true);
    void startResearchPollingLoop();
  } else {
    await stopResearchPollingLoop({
      notifyDaemonDisabled: notifyOnDisable && Boolean(cfg.token),
    });
  }
  return { prefs, state: { ...researchRuntimeState } };
}

void syncResearchPollingLoop();

function broadcastActiveTab(tab) {
  if (!tab?.id) return;
  const site = detectSiteFromUrl(tab.url);
  chrome.runtime
    .sendMessage({
      type: "QIOQIO_ACTIVE_TAB_CHANGED",
      tabId: tab.id,
      url: tab.url || "",
      site,
    })
    .catch(() => {});
  if (site) {
    void ensureContentScriptAndPushContext(tab.id, site.label, site.siteDomain);
  }
}

chrome.tabs.onActivated.addListener(async ({ tabId }) => {
  try {
    const tab = await chrome.tabs.get(tabId);
    broadcastActiveTab(tab);
  } catch {
    // Ignore inaccessible tab states
  }
});

chrome.tabs.onUpdated.addListener((_tabId, changeInfo, tab) => {
  if (!tab?.active) return;
  if (changeInfo.url || changeInfo.status === "complete") {
    broadcastActiveTab(tab);
  }
});

function filterCallableTools(snapshot) {
  return (snapshot?.tools || []).filter(
    (t) => t.hasHandler && t.callable && (t.effectivePolicy || t.policyDecision || "ask") !== "deny",
  );
}

function filterCallableSkills(snapshot) {
  return (snapshot?.skills || []).filter(
    (s) => s.callable && (s.effectivePolicy || s.policyDecision) !== "deny",
  );
}

async function fetchSnapshotCached(cfg, forceRefresh = false) {
  const now = Date.now();
  if (
    !forceRefresh &&
    snapshotCache.snapshot &&
    snapshotCache.token === cfg.token &&
    snapshotCache.port === cfg.controlPort &&
    now - snapshotCache.at < SNAPSHOT_TTL_MS
  ) {
    return snapshotCache.snapshot;
  }
  const snap = await getCapabilitiesSnapshot(cfg);
  snapshotCache = {
    at: now,
    token: cfg.token,
    port: cfg.controlPort,
    snapshot: snap,
  };
  return snap;
}

async function buildPageContext(forceRefresh = false, siteLabel = "", tabId = null, siteHint = "") {
  const maxInputChars = getSiteMaxInputChars(siteHint || siteLabel);
  const [cfg, prefs, selection] = await Promise.all([loadConfig(), loadPrefs(), loadSelection()]);
  if (!cfg.token) {
    updateActionBadge(0, false);
    return {
      connected: false,
      loggedIn: false,
      prefs,
      selectedToolsCount: 0,
      selectedSkillsCount: 0,
      preamble: "",
      compactPreamble: "",
      maxInputChars,
      pendingApprovals: [],
      activeWorkspace: "",
      workspaceRoots: [],
    };
  }

  try {
    const [snap, approvalsSnap] = await Promise.all([
      fetchSnapshotCached(cfg, forceRefresh),
      listApprovals(cfg).catch(() => ({ pending: [] })),
    ]);
    const callableTools = filterCallableTools(snap);
    const callableSkills = filterCallableSkills(snap);
    const workspaceRoots = Array.isArray(snap?.governance?.policies?.global?.workspaceRoots)
      ? snap.governance.policies.global.workspaceRoots
      : [];
    const savedTabWs = tabId ? tabWorkspaces.get(tabId) || "" : "";
    const activeWorkspace =
      savedTabWs || (workspaceRoots.length === 1 ? workspaceRoots[0] : "");

    let selectedToolIds = selection.tools;
    let selectedSkillIds = selection.skills;
    if (!selection.initialized && selectedToolIds.length === 0 && selectedSkillIds.length === 0) {
      selectedToolIds = selectDefaultToolIds(callableTools);
      selectedSkillIds = selectDefaultSkillIds(callableSkills);
      await saveSelectionData({ tools: selectedToolIds, skills: selectedSkillIds });
    }

    const toolSet = new Set(selectedToolIds);
    const skillSet = new Set(selectedSkillIds);
    const tools = callableTools.filter((t) => toolSet.has(t.id));
    const skills = callableSkills.filter((s) => skillSet.has(s.id));

    const revision = snap?.capabilityRevision ?? 1;
    const preamble =
      tools.length + skills.length > 0
        ? buildCapabilityPreamble({
            tools,
            skills,
            revision,
            siteName: siteLabel || undefined,
            defaultWorkspace: activeWorkspace || undefined,
          })
        : "";
    const compactPreamble =
      tools.length + skills.length > 0
        ? buildCapabilityPreamble({
            tools,
            skills,
            revision,
            siteName: siteLabel || undefined,
            defaultWorkspace: activeWorkspace || undefined,
            compact: true,
          })
        : "";

    const pendingApprovals = Array.isArray(approvalsSnap?.pending) ? approvalsSnap.pending : [];
    updateActionBadge(pendingApprovals.length, inFlightTurns.size > 0);

    return {
      connected: true,
      loggedIn: true,
      revision,
      prefs,
      selectedToolsCount: tools.length,
      selectedSkillsCount: skills.length,
      preamble,
      compactPreamble,
      maxInputChars,
      pendingApprovals,
      activeWorkspace,
      workspaceRoots,
    };
  } catch (err) {
    updateActionBadge(0, false);
    return {
      connected: false,
      loggedIn: Boolean(cfg.token),
      error: err?.message || "连接本地 QioQio 失败",
      prefs,
      selectedToolsCount: 0,
      selectedSkillsCount: 0,
      preamble: "",
      compactPreamble: "",
      maxInputChars,
      pendingApprovals: [],
      activeWorkspace: "",
      workspaceRoots: [],
    };
  }
}

async function sendToTab(tabId, payload) {
  if (!tabId) return;
  try {
    await chrome.tabs.sendMessage(tabId, payload);
  } catch {
    // Content script may not be mounted yet or tab navigated away
  }
}

async function ensureContentScriptOnTab(tabId) {
  if (!tabId) return false;
  try {
    const pong = await chrome.tabs.sendMessage(tabId, { type: "QIOQIO_PING" });
    if (pong?.ok) return true;
  } catch {
    // Not injected yet on an already-open tab after extension reload
  }
  if (!chrome.scripting?.executeScript) return false;
  try {
    await chrome.scripting.executeScript({
      target: { tabId },
      files: ["content.js"],
    });
    return true;
  } catch {
    return false;
  }
}

async function ensureContentScriptAndPushContext(tabId, siteLabel = "", siteHint = "") {
  const ready = await ensureContentScriptOnTab(tabId);
  if (!ready) return;
  let resolvedHint = siteHint;
  let resolvedLabel = siteLabel;
  if (!resolvedHint && chrome.tabs?.get) {
    const tab = await chrome.tabs.get(tabId).catch(() => null);
    const site = detectSiteFromUrl(tab?.url);
    if (site) {
      resolvedHint = site.siteDomain;
      resolvedLabel = resolvedLabel || site.label;
    }
  }
  const ctx = await buildPageContext(false, resolvedLabel, tabId, resolvedHint);
  await sendToTab(tabId, { type: "QIOQIO_CONTEXT_UPDATED", context: ctx });
}

async function pushContextToSupportedTabs() {
  if (!chrome.tabs?.query) return;
  const tabs = await chrome.tabs.query({});
  const targets = tabs
    .map((tab) => ({ tab, site: detectSiteFromUrl(tab.url) }))
    .filter((entry) => entry.tab?.id && entry.site);
  if (targets.length === 0) return;

  await Promise.all(
    targets.map(async ({ tab, site }) => {
      await ensureContentScriptOnTab(tab.id);
      const ctx = await buildPageContext(false, site.label, tab.id, site.siteDomain);
      await sendToTab(tab.id, { type: "QIOQIO_CONTEXT_UPDATED", context: ctx });
    }),
  );
}

function summarizeCallArgs(args) {
  if (!args || typeof args !== "object") return "";
  const primary = args.path || args.cwd || args.command || args.query || args.url || "";
  if (typeof primary === "string" && primary.trim()) {
    const clean = primary.trim();
    return clean.length > 48 ? `${clean.slice(0, 45)}…` : clean;
  }
  return "";
}

async function ensureWebAgentForSite(cfg, siteHint) {
  if (!cfg?.token) return;
  const spec = getSiteSpec(siteHint);
  if (!spec || registeredSiteDomains.has(spec.siteDomain)) return;
  registeredSiteDomains.add(spec.siteDomain);
  try {
    await ensureWebAgentRegistered(cfg, spec);
  } catch {
    registeredSiteDomains.delete(spec.siteDomain);
  }
}

async function executeTurnCalls(tabId, msg) {
  const turnKey = String(msg?.turnKey || "").trim();
  const calls = Array.isArray(msg?.calls) ? msg.calls : [];
  if (!tabId || !turnKey || calls.length === 0) {
    return { ok: false, reason: "empty_calls" };
  }

  const dedupeKey = `${tabId}::${turnKey}`;
  if (inFlightTurns.has(dedupeKey)) {
    return { ok: true, skipped: "in_flight" };
  }

  const [cfg, prefs] = await Promise.all([loadConfig(), loadPrefs()]);
  if (!cfg.token) {
    await sendToTab(tabId, {
      type: "QIOQIO_HUD_STATE",
      status: "error",
      message: "未登录桌面端，请在下方点击「一键登录桌面端」",
    });
    return { ok: false, reason: "missing_token" };
  }

  const manual = Boolean(msg?.manual);
  if (!prefs.autoExecuteCalls && !manual) {
    await sendToTab(tabId, {
      type: "QIOQIO_HUD_PENDING_CALLS",
      turnKey,
      calls,
      siteDomain: msg?.siteDomain || "",
    });
    chrome.runtime
      .sendMessage({
        type: "QIOQIO_PAGE_TOOL_CALLS",
        siteId: msg?.siteId || "",
        host: msg?.siteDomain || "",
        calls,
      })
      .catch(() => {});
    return { ok: true, deferred: true };
  }

  inFlightTurns.add(dedupeKey);
  const siteDomain = msg?.siteDomain || undefined;
  const sessionId = `ext:${siteDomain || "web"}:${tabId}`;
  void ensureWebAgentForSite(cfg, siteDomain || msg?.siteId);

  const steps = calls.map((c, idx) => ({
    id: c.id || `step_${idx + 1}`,
    name: c.name,
    argsSummary: summarizeCallArgs(c.arguments),
    status: "pending",
    durationMs: 0,
    error: "",
  }));
  const runState = {
    sessionId,
    turnKey,
    aborted: false,
    runningTool: "",
    steps,
  };
  activeTabRuns.set(tabId, runState);
  updateActionBadge(0, true);
  chrome.runtime
    .sendMessage({ type: "QIOQIO_RUN_STATE", tabId, active: true, runningTool: "", steps })
    .catch(() => {});

  const results = [];

  try {
    for (let i = 0; i < calls.length; i += 1) {
      if (runState.aborted) break;
      const call = calls[i];
      const step = runState.steps[i];
      step.status = "running";
      runState.runningTool = call.name;

      await sendToTab(tabId, {
        type: "QIOQIO_HUD_STATE",
        status: "running",
        runningTool: call.name,
        message: `正在执行 ${call.name}…`,
        steps: runState.steps,
      });
      chrome.runtime
        .sendMessage({
          type: "QIOQIO_RUN_STATE",
          tabId,
          active: true,
          runningTool: call.name,
          steps: runState.steps,
        })
        .catch(() => {});

      const pollTimer = setInterval(async () => {
        if (runState.aborted) return;
        try {
          const snap = await listApprovals(cfg);
          if (runState.aborted) return;
          const pending = Array.isArray(snap?.pending) ? snap.pending : [];
          updateActionBadge(pending.length, true);
          await sendToTab(tabId, {
            type: "QIOQIO_HUD_STATE",
            status: pending.length > 0 ? "approval" : "running",
            runningTool: call.name,
            pendingApprovals: pending,
            steps: runState.steps,
          });
          chrome.runtime
            .sendMessage({ type: "QIOQIO_APPROVALS_UPDATED", pending })
            .catch(() => {});
        } catch {
          // Ignore transient poll errors while awaiting execution
        }
      }, 450);

      try {
        const resp = await executeTool(cfg, {
          toolId: call.name,
          args: call.arguments || {},
          sessionId,
          siteDomain,
          waitForApproval: true,
        });
        const resObj = resp?.result || { ok: false, toolName: call.name, error: "无返回结果" };
        step.durationMs = Number(resObj.durationMs || 0);
        if (runState.aborted || resObj.cancelled) {
          step.status = "stopped";
          step.error = "已停止";
          break;
        }
        if (
          !resObj.ok &&
          !msg?.allowWorkspaceError &&
          typeof resObj.error === "string" &&
          resObj.error.includes("workspace_required")
        ) {
          updateActionBadge(0, false);
          await sendToTab(tabId, {
            type: "QIOQIO_HUD_NEED_WORKSPACE",
            turnKey,
            calls,
            siteId: msg?.siteId || "",
            siteDomain: siteDomain || "",
            failedTool: call.name,
          });
          return { ok: true, workspaceRequired: true };
        }
        step.status = resObj.ok ? "ok" : "error";
        step.error = resObj.error || "";
        results.push({ call, result: resObj });
      } catch (err) {
        step.status = runState.aborted ? "stopped" : "error";
        step.error = runState.aborted ? "已停止" : err?.message || "执行工具失败";
        if (runState.aborted) break;
        results.push({
          call,
          result: {
            ok: false,
            toolName: call.name,
            output: null,
            error: step.error,
            truncated: false,
          },
        });
      } finally {
        clearInterval(pollTimer);
      }
    }

    const latestApprovals = await listApprovals(cfg).catch(() => ({ pending: [] }));
    const pending = Array.isArray(latestApprovals?.pending) ? latestApprovals.pending : [];

    if (runState.aborted) {
      for (const s of runState.steps) {
        if (s.status === "pending" || s.status === "running") s.status = "stopped";
      }
      updateActionBadge(pending.length, false);
      await sendToTab(tabId, {
        type: "QIOQIO_HUD_STATE",
        status: "idle",
        runningTool: "",
        message: "已停止当前执行",
        pendingApprovals: pending,
        steps: runState.steps,
      });
      chrome.runtime
        .sendMessage({
          type: "QIOQIO_RUN_STATE",
          tabId,
          active: false,
          stopped: true,
          steps: runState.steps,
        })
        .catch(() => {});
      return { ok: false, aborted: true };
    }

    updateActionBadge(pending.length, false);
    await sendToTab(tabId, {
      type: "QIOQIO_HUD_STATE",
      status: pending.length > 0 ? "approval" : "idle",
      runningTool: "",
      pendingApprovals: pending,
      steps: runState.steps,
    });
    chrome.runtime
      .sendMessage({ type: "QIOQIO_APPROVALS_UPDATED", pending })
      .catch(() => {});
    chrome.runtime
      .sendMessage({
        type: "QIOQIO_RUN_STATE",
        tabId,
        active: false,
        runningTool: "",
        steps: runState.steps,
      })
      .catch(() => {});

    const maxInputChars = getSiteMaxInputChars(siteDomain || msg?.siteId);
    const batch = formatToolResultsBatchWithMeta(results, { maxChars: maxInputChars });
    await sendToTab(tabId, {
      type: "QIOQIO_DELIVER_TOOL_RESULTS",
      turnKey,
      text: batch.text,
      wasCompacted: batch.wasCompacted,
      originalChars: batch.originalChars,
      maxInputChars,
      autoSend: Boolean(prefs.autoSendResults),
      results,
    });
    chrome.runtime
      .sendMessage({
        type: "QIOQIO_EXECUTION_COMPLETED",
        turnKey,
        results,
      })
      .catch(() => {});

    return { ok: true, count: results.length };
  } finally {
    inFlightTurns.delete(dedupeKey);
    if (activeTabRuns.get(tabId) === runState) {
      activeTabRuns.delete(tabId);
    }
  }
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || typeof msg !== "object") return false;

  if (msg.type === "QIOQIO_PAIRING_START") {
    void startBackgroundPairing(msg.browserHint || "")
      .then((pairing) => sendResponse({ ok: true, pairing }))
      .catch((err) => sendResponse({ ok: false, error: err?.message || "发起授权失败" }));
    return true;
  }

  if (msg.type === "QIOQIO_PAIRING_STATUS") {
    sendResponse(sanitizedPairingState());
    return false;
  }

  if (msg.type === "QIOQIO_PAIRING_CANCEL") {
    stopBackgroundPairing({ closeHelperTab: true, finalStatus: "cancelled" });
    sendResponse(sanitizedPairingState({ status: "cancelled" }));
    return false;
  }

  if (msg.type === "QIOQIO_PAIRING_REOPEN") {
    if (!activePairing?.loginUri) {
      sendResponse({ ok: false, error: "当前没有等待中的登录会话" });
      return false;
    }
    void openHelperTabForUri(activePairing.loginUri)
      .then((helperTabId) => {
        if (activePairing && helperTabId) activePairing.helperTabId = helperTabId;
        sendResponse({ ok: true });
      })
      .catch((err) => sendResponse({ ok: false, error: err?.message || "唤起失败" }));
    return true;
  }

  if (msg.type === "QIOQIO_GET_PAGE_CONTEXT") {
    const tabId = msg.tabId || sender?.tab?.id || null;
    const siteHint = msg.siteDomain || sender?.tab?.url || msg.siteLabel || "";
    void buildPageContext(Boolean(msg.force), msg.siteLabel || "", tabId, siteHint).then(
      sendResponse,
    );
    return true;
  }

  if (msg.type === "QIOQIO_PICK_WORKSPACE") {
    const tabId = msg.tabId || sender?.tab?.id || null;
    const siteDomain = msg.siteDomain || "web";
    const sessionId = tabId ? `ext:${siteDomain}:${tabId}` : undefined;
    void loadConfig()
      .then(async (cfg) => {
        const res = await pickWorkspaceDirectory(cfg, {
          sessionId,
          persist: true,
          prompt: msg.prompt,
        });
        if (!res?.cancelled && res?.path && tabId) {
          tabWorkspaces.set(tabId, res.path);
          snapshotCache.at = 0;
          await ensureContentScriptAndPushContext(tabId);
          chrome.runtime
            .sendMessage({
              type: "QIOQIO_WORKSPACE_UPDATED",
              tabId,
              activeWorkspace: res.path,
              workspaceRoots: res.workspaceRoots || [],
            })
            .catch(() => {});
        }
        sendResponse({
          ok: true,
          cancelled: Boolean(res?.cancelled),
          path: res?.path || null,
          workspaceRoots: res?.workspaceRoots || [],
        });
      })
      .catch((err) => sendResponse({ ok: false, error: err?.message || "选择目录失败" }));
    return true;
  }

  if (msg.type === "QIOQIO_SET_WORKSPACE") {
    const tabId = msg.tabId || sender?.tab?.id || null;
    const siteDomain = msg.siteDomain || "web";
    const sessionId = tabId ? `ext:${siteDomain}:${tabId}` : "";
    void loadConfig()
      .then(async (cfg) => {
        if (!sessionId) throw new Error("无法定位当前标签页会话");
        const res = await setSessionWorkspace(cfg, {
          sessionId,
          path: msg.path || null,
          persist: false,
        });
        if (msg.path && res?.path) {
          tabWorkspaces.set(tabId, res.path);
        } else {
          tabWorkspaces.delete(tabId);
        }
        snapshotCache.at = 0;
        await ensureContentScriptAndPushContext(tabId);
        chrome.runtime
          .sendMessage({
            type: "QIOQIO_WORKSPACE_UPDATED",
            tabId,
            activeWorkspace: res?.path || "",
            workspaceRoots: res?.workspaceRoots || [],
          })
          .catch(() => {});
        sendResponse({
          ok: true,
          path: res?.path || null,
          workspaceRoots: res?.workspaceRoots || [],
        });
      })
      .catch((err) => sendResponse({ ok: false, error: err?.message || "设置工作目录失败" }));
    return true;
  }

  if (msg.type === "QIOQIO_SYNC_BROADCAST") {
    snapshotCache.at = 0;
    void pushContextToSupportedTabs().then(() => sendResponse({ ok: true }));
    return true;
  }

  if (msg.type === "QIOQIO_UPDATE_PREFS") {
    void savePrefs(msg.prefs || {}).then(async (nextPrefs) => {
      chrome.runtime.sendMessage({ type: "QIOQIO_PREFS_UPDATED", prefs: nextPrefs }).catch(() => {});
      await pushContextToSupportedTabs();
      sendResponse({ ok: true, prefs: nextPrefs });
    });
    return true;
  }

  if (msg.type === "QIOQIO_DECIDE_APPROVAL") {
    // Never allow web page content scripts to decide approvals (prevents self-approval).
    if (sender?.tab) {
      sendResponse({
        ok: false,
        error: "请在浏览器右上角 QioQio 扩展弹窗或桌面端完成审批",
      });
      return false;
    }
    void loadConfig()
      .then(async (cfg) => {
        await decideApproval(cfg, msg.approvalId, msg.decision, msg.reason);
        if (msg.decision === "allow_persist" || msg.decision === "deny_persist") {
          snapshotCache.at = 0;
        }
        const snap = await listApprovals(cfg).catch(() => ({ pending: [] }));
        const pending = Array.isArray(snap?.pending) ? snap.pending : [];
        updateActionBadge(pending.length, inFlightTurns.size > 0);
        if (sender?.tab?.id) {
          await sendToTab(sender.tab.id, {
            type: "QIOQIO_HUD_STATE",
            status: pending.length > 0 ? "approval" : activeTabRuns.has(sender.tab.id) ? "running" : "idle",
            pendingApprovals: pending,
          });
        }
        chrome.runtime.sendMessage({ type: "QIOQIO_APPROVALS_UPDATED", pending }).catch(() => {});
        sendResponse({ ok: true, pendingApprovals: pending });
      })
      .catch((err) => {
        sendResponse({ ok: false, error: err?.message || "审批操作失败" });
      });
    return true;
  }

  if (msg.type === "QIOQIO_STOP_AGENT") {
    const tabId = msg.tabId || sender?.tab?.id;
    void (async () => {
      const cfg = await loadConfig();
      const run = tabId ? activeTabRuns.get(tabId) : null;
      const siteDomain = msg.siteDomain || "web";
      const sessionId = run?.sessionId || (tabId ? `ext:${siteDomain}:${tabId}` : "");
      if (run) {
        run.aborted = true;
        for (const s of run.steps) {
          if (s.status === "pending" || s.status === "running") s.status = "stopped";
        }
      }
      if (cfg.token && sessionId) {
        await cancelSession(cfg, sessionId, "stopped_by_user").catch(() => {});
      }
      const snap = cfg.token ? await listApprovals(cfg).catch(() => ({ pending: [] })) : { pending: [] };
      const pending = Array.isArray(snap?.pending) ? snap.pending : [];
      updateActionBadge(pending.length, false);
      if (tabId) {
        await sendToTab(tabId, {
          type: "QIOQIO_AGENT_STOPPED",
          steps: run?.steps || [],
          pendingApprovals: pending,
        });
      }
      chrome.runtime.sendMessage({ type: "QIOQIO_APPROVALS_UPDATED", pending }).catch(() => {});
      chrome.runtime
        .sendMessage({
          type: "QIOQIO_RUN_STATE",
          tabId,
          active: false,
          stopped: true,
          steps: run?.steps || [],
        })
        .catch(() => {});
      sendResponse({ ok: true, pendingApprovals: pending });
    })();
    return true;
  }

  if (msg.type === "QIOQIO_ENSURE_WEB_AGENT") {
    void loadConfig()
      .then((cfg) => ensureWebAgentForSite(cfg, msg.siteDomain || msg.url || msg.siteId))
      .then(() => sendResponse({ ok: true }))
      .catch(() => sendResponse({ ok: false }));
    return true;
  }

  if (msg.type === "QIOQIO_GET_TAB_RUN_STATE") {
    const tabId = msg.tabId;
    const run = tabId ? activeTabRuns.get(tabId) : null;
    sendResponse({
      ok: true,
      active: Boolean(run && !run.aborted),
      runningTool: run?.runningTool || "",
      steps: run?.steps || [],
    });
    return false;
  }

  if (msg.type === "QIOQIO_PAGE_TURN_CALLS" || msg.type === "QIOQIO_EXECUTE_TURN_CALLS") {
    const tabId = msg.tabId || sender?.tab?.id;
    void executeTurnCalls(tabId, msg).then(sendResponse);
    return true;
  }

  if (msg.type === "QIOQIO_RESEARCH_GET_STATE") {
    void loadResearchPrefs().then((prefs) => {
      researchRuntimeState.enabled = Boolean(prefs.enabled);
      sendResponse({ ok: true, prefs, state: { ...researchRuntimeState } });
    });
    return true;
  }

  if (msg.type === "QIOQIO_RESEARCH_UPDATE_PREFS") {
    void saveResearchPrefs(msg.prefs || {})
      .then(async (nextPrefs) => {
        const synced = await syncResearchPollingLoop({ notifyOnDisable: !nextPrefs.enabled });
        broadcastResearchState(nextPrefs);
        sendResponse({ ok: true, prefs: nextPrefs, state: synced.state });
      })
      .catch((err) => sendResponse({ ok: false, error: err?.message || "更新研究辅助设置失败" }));
    return true;
  }

  if (msg.type === "QIOQIO_RESEARCH_STOP") {
    void stopResearchPollingLoop({ notifyDaemonDisabled: false }).then(() =>
      sendResponse({ ok: true, state: { ...researchRuntimeState } }),
    );
    return true;
  }

  return false;
});
