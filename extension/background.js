import {
  decideApproval,
  executeTool,
  getCapabilitiesSnapshot,
  listApprovals,
  loadConfig,
  loadPrefs,
  loadSelection,
  savePrefs,
  saveSelectionData,
} from "./lib/api.js";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultsBatch,
  selectDefaultSkillIds,
  selectDefaultToolIds,
} from "./lib/protocol.js";

const SNAPSHOT_TTL_MS = 10_000;
let snapshotCache = { at: 0, token: "", port: 0, snapshot: null };
const inFlightTurns = new Set();

function enableActionOpenSidePanel() {
  if (chrome.sidePanel?.setPanelBehavior) {
    chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {});
  }
}

chrome.runtime.onInstalled.addListener(() => {
  enableActionOpenSidePanel();
  void pushContextToSupportedTabs();
});

chrome.runtime.onStartup.addListener(() => {
  enableActionOpenSidePanel();
  void pushContextToSupportedTabs();
});

enableActionOpenSidePanel();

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
    void ensureContentScriptAndPushContext(tab.id, site.label);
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

async function buildPageContext(forceRefresh = false, siteLabel = "") {
  const [cfg, prefs, selection] = await Promise.all([loadConfig(), loadPrefs(), loadSelection()]);
  if (!cfg.token) {
    return {
      connected: false,
      loggedIn: false,
      prefs,
      selectedToolsCount: 0,
      selectedSkillsCount: 0,
      preamble: "",
      pendingApprovals: [],
    };
  }

  try {
    const [snap, approvalsSnap] = await Promise.all([
      fetchSnapshotCached(cfg, forceRefresh),
      listApprovals(cfg).catch(() => ({ pending: [] })),
    ]);
    const callableTools = filterCallableTools(snap);
    const callableSkills = filterCallableSkills(snap);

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

    const preamble =
      tools.length + skills.length > 0
        ? buildCapabilityPreamble({
            tools,
            skills,
            revision: snap?.capabilityRevision ?? 1,
            siteName: siteLabel || undefined,
          })
        : "";

    return {
      connected: true,
      loggedIn: true,
      revision: snap?.capabilityRevision ?? 1,
      prefs,
      selectedToolsCount: tools.length,
      selectedSkillsCount: skills.length,
      preamble,
      pendingApprovals: Array.isArray(approvalsSnap?.pending) ? approvalsSnap.pending : [],
    };
  } catch (err) {
    return {
      connected: false,
      loggedIn: Boolean(cfg.token),
      error: err?.message || "连接本地 QioQio 失败",
      prefs,
      selectedToolsCount: 0,
      selectedSkillsCount: 0,
      preamble: "",
      pendingApprovals: [],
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

async function ensureContentScriptAndPushContext(tabId, siteLabel = "") {
  const ready = await ensureContentScriptOnTab(tabId);
  if (!ready) return;
  const ctx = await buildPageContext(false, siteLabel);
  await sendToTab(tabId, { type: "QIOQIO_CONTEXT_UPDATED", context: ctx });
}

async function pushContextToSupportedTabs() {
  if (!chrome.tabs?.query) return;
  const tabs = await chrome.tabs.query({});
  const targets = tabs
    .map((tab) => ({ tab, site: detectSiteFromUrl(tab.url) }))
    .filter((entry) => entry.tab?.id && entry.site);
  if (targets.length === 0) return;

  const ctx = await buildPageContext(false);
  await Promise.all(
    targets.map(async ({ tab }) => {
      await ensureContentScriptOnTab(tab.id);
      await sendToTab(tab.id, { type: "QIOQIO_CONTEXT_UPDATED", context: ctx });
    }),
  );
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
      message: "请先在 QioQio 扩展侧栏完成一键登录",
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
  const results = [];

  try {
    for (const call of calls) {
      await sendToTab(tabId, {
        type: "QIOQIO_HUD_STATE",
        status: "running",
        runningTool: call.name,
        message: `正在执行 ${call.name}…`,
      });

      const pollTimer = setInterval(async () => {
        try {
          const snap = await listApprovals(cfg);
          const pending = Array.isArray(snap?.pending) ? snap.pending : [];
          await sendToTab(tabId, {
            type: "QIOQIO_HUD_STATE",
            status: pending.length > 0 ? "approval" : "running",
            runningTool: call.name,
            pendingApprovals: pending,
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
        results.push({
          call,
          result: resp?.result || { ok: false, toolName: call.name, error: "无返回结果" },
        });
      } catch (err) {
        results.push({
          call,
          result: {
            ok: false,
            toolName: call.name,
            output: null,
            error: err?.message || "执行工具失败",
            truncated: false,
          },
        });
      } finally {
        clearInterval(pollTimer);
      }
    }

    const latestApprovals = await listApprovals(cfg).catch(() => ({ pending: [] }));
    const pending = Array.isArray(latestApprovals?.pending) ? latestApprovals.pending : [];
    await sendToTab(tabId, {
      type: "QIOQIO_HUD_STATE",
      status: pending.length > 0 ? "approval" : "idle",
      pendingApprovals: pending,
    });
    chrome.runtime
      .sendMessage({ type: "QIOQIO_APPROVALS_UPDATED", pending })
      .catch(() => {});

    const formatted = formatToolResultsBatch(results);
    await sendToTab(tabId, {
      type: "QIOQIO_DELIVER_TOOL_RESULTS",
      turnKey,
      text: formatted,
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
  }
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg || typeof msg !== "object") return false;

  if (msg.type === "QIOQIO_GET_PAGE_CONTEXT") {
    void buildPageContext(Boolean(msg.force), msg.siteLabel || "").then(sendResponse);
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
    void loadConfig()
      .then(async (cfg) => {
        await decideApproval(cfg, msg.approvalId, msg.decision, msg.reason);
        const snap = await listApprovals(cfg).catch(() => ({ pending: [] }));
        const pending = Array.isArray(snap?.pending) ? snap.pending : [];
        if (sender?.tab?.id) {
          await sendToTab(sender.tab.id, {
            type: "QIOQIO_HUD_STATE",
            status: pending.length > 0 ? "approval" : "running",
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

  if (msg.type === "QIOQIO_PAGE_TURN_CALLS" || msg.type === "QIOQIO_EXECUTE_TURN_CALLS") {
    const tabId = msg.tabId || sender?.tab?.id;
    void executeTurnCalls(tabId, msg).then(sendResponse);
    return true;
  }

  return false;
});
