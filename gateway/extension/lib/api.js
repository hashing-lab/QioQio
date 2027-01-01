import { normalizeExtensionPrefs, SUPPORTED_SITES } from "./protocol.js";

export const DEFAULT_CONFIG = {
  controlPort: 18082,
  token: "",
  approvalToken: "",
};

const STORAGE_KEY = "qioqio_extension_config_v1";
export const PREFS_KEY = "qioqio_extension_prefs_v1";
export const SELECTION_KEY = "qioqio_extension_selected_v1";
export const RESEARCH_PREFS_KEY = "qioqio_extension_research_prefs_v1";

const VALID_WEB_AI_SITE_IDS = new Set(SUPPORTED_SITES.map((s) => s.siteId));

export const DEFAULT_RESEARCH_PREFS = Object.freeze({
  enabled: false,
  allowWebAi: true,
  allowedWebAiSites: [
    "perplexity",
    "deepseek",
    "kimi",
    "chatgpt",
    "claude",
    "gemini",
    "qwen",
    "doubao",
    "yuanbao",
    "grok",
  ],
  blockedDomains: [],
});

export function normalizeResearchPrefs(raw) {
  const src = raw && typeof raw === "object" ? raw : {};
  const rawSites = Array.isArray(src.allowedWebAiSites)
    ? src.allowedWebAiSites
    : DEFAULT_RESEARCH_PREFS.allowedWebAiSites;
  const allowedWebAiSites = [];
  for (const item of rawSites) {
    const id = String(item || "").trim().toLowerCase();
    if (!id || id === "antigravity" || id === "agy" || id.includes("antigravity")) continue;
    if (!VALID_WEB_AI_SITE_IDS.has(id)) continue;
    if (!allowedWebAiSites.includes(id)) allowedWebAiSites.push(id);
  }
  const rawBlocked = Array.isArray(src.blockedDomains) ? src.blockedDomains : [];
  const blockedDomains = [];
  for (const item of rawBlocked) {
    const dom = String(item || "").trim().toLowerCase().replace(/^\.+|\.+$/g, "");
    if (dom && !blockedDomains.includes(dom)) blockedDomains.push(dom);
  }
  return {
    enabled: typeof src.enabled === "boolean" ? src.enabled : DEFAULT_RESEARCH_PREFS.enabled,
    allowWebAi:
      typeof src.allowWebAi === "boolean" ? src.allowWebAi : DEFAULT_RESEARCH_PREFS.allowWebAi,
    allowedWebAiSites,
    blockedDomains,
  };
}

export async function loadResearchPrefs() {
  if (!globalThis.chrome?.storage?.local) {
    return normalizeResearchPrefs();
  }
  const stored = await chrome.storage.local.get(RESEARCH_PREFS_KEY);
  return normalizeResearchPrefs(stored?.[RESEARCH_PREFS_KEY]);
}

export async function saveResearchPrefs(partial) {
  const current = await loadResearchPrefs();
  const next = normalizeResearchPrefs({ ...current, ...(partial || {}) });
  if (globalThis.chrome?.storage?.local) {
    await chrome.storage.local.set({ [RESEARCH_PREFS_KEY]: next });
  }
  return next;
}

export async function loadPrefs() {
  if (!globalThis.chrome?.storage?.local) {
    return normalizeExtensionPrefs();
  }
  const stored = await chrome.storage.local.get(PREFS_KEY);
  return normalizeExtensionPrefs(stored?.[PREFS_KEY]);
}

export async function savePrefs(partial) {
  const current = await loadPrefs();
  const next = normalizeExtensionPrefs({ ...current, ...(partial || {}) });
  if (globalThis.chrome?.storage?.local) {
    await chrome.storage.local.set({ [PREFS_KEY]: next });
  }
  return next;
}

export async function loadSelection() {
  if (!globalThis.chrome?.storage?.local) {
    return { tools: [], skills: [], initialized: false };
  }
  const raw = await chrome.storage.local.get(SELECTION_KEY);
  const saved = raw?.[SELECTION_KEY];
  if (!saved || typeof saved !== "object") {
    return { tools: [], skills: [], initialized: false };
  }
  return {
    tools: Array.isArray(saved.tools) ? saved.tools : [],
    skills: Array.isArray(saved.skills) ? saved.skills : [],
    initialized: true,
  };
}

export async function saveSelectionData({ tools, skills }) {
  if (!globalThis.chrome?.storage?.local) return;
  await chrome.storage.local.set({
    [SELECTION_KEY]: {
      tools: Array.isArray(tools) ? tools : [],
      skills: Array.isArray(skills) ? skills : [],
    },
  });
}

/**
 * Load saved daemon connection settings from `chrome.storage.local`.
 */
export async function loadConfig() {
  if (!globalThis.chrome?.storage?.local) {
    return { ...DEFAULT_CONFIG };
  }
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  const raw = stored?.[STORAGE_KEY] || {};
  const port = Number(raw.controlPort);
  return {
    controlPort: Number.isInteger(port) && port >= 1024 && port <= 65535 ? port : DEFAULT_CONFIG.controlPort,
    token: typeof raw.token === "string" ? raw.token.trim() : "",
    approvalToken: typeof raw.approvalToken === "string" ? raw.approvalToken.trim() : "",
  };
}

/**
 * Persist daemon connection settings to `chrome.storage.local`.
 */
export async function saveConfig(next) {
  const port = Number(next?.controlPort);
  const clean = {
    controlPort: Number.isInteger(port) && port >= 1024 && port <= 65535 ? port : DEFAULT_CONFIG.controlPort,
    token: typeof next?.token === "string" ? next.token.trim() : "",
    approvalToken: typeof next?.approvalToken === "string" ? next.approvalToken.trim() : "",
  };
  if (globalThis.chrome?.storage?.local) {
    await chrome.storage.local.set({ [STORAGE_KEY]: clean });
  }
  return clean;
}

export async function clearToken() {
  const current = await loadConfig();
  return saveConfig({ controlPort: current.controlPort, token: "", approvalToken: "" });
}

function baseUrlFor(cfg) {
  const port = Number(cfg?.controlPort) || DEFAULT_CONFIG.controlPort;
  return `http://127.0.0.1:${port}`;
}

async function apiRequest(cfg, path, options = {}) {
  const method = options.method || "GET";
  const requireAuth = options.requireAuth !== false;
  const token = (options.authToken ?? cfg?.token ?? "").trim();

  if (requireAuth && !token) {
    const err = new Error("尚未登录本机 QioQio 桌面端，请点击「一键从桌面端登录」");
    err.code = "missing_token";
    throw err;
  }

  const headers = {};
  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }
  if (options.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }

  let res;
  try {
    res = await fetch(`${baseUrlFor(cfg)}${path}`, {
      method,
      headers,
      body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
      signal: options.signal,
    });
  } catch (networkErr) {
    const err = new Error(
      `无法连接本地 QioQio 服务 (127.0.0.1:${cfg?.controlPort || DEFAULT_CONFIG.controlPort})：${
        networkErr?.message || "连接失败"
      }`,
    );
    err.code = "network_error";
    throw err;
  }

  const text = await res.text();
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = { raw: text };
    }
  }

  if (!res.ok) {
    const detail = data?.detail || data?.message || data?.error || res.statusText || `HTTP ${res.status}`;
    if (res.status === 401) {
      const err = new Error("登录状态已失效，请重新点击「一键从桌面端登录」");
      err.code = "unauthorized";
      err.status = 401;
      throw err;
    }
    if (res.status === 403) {
      const err = new Error(`本地接口拒绝访问 (${detail})，请确认已升级最新版 QioQio 守护进程`);
      err.code = "forbidden";
      err.status = 403;
      throw err;
    }
    const err = new Error(`请求失败 (${res.status}): ${detail}`);
    err.status = res.status;
    err.data = data;
    throw err;
  }

  return data;
}

export function checkHealth(cfg) {
  return apiRequest(cfg, "/api/health", { requireAuth: false });
}

export function startExtensionPair(cfg, meta = {}) {
  return apiRequest(cfg, "/api/extension/pair/start", {
    method: "POST",
    requireAuth: false,
    body: {
      extensionName: meta.extensionName || "QioQio 能力协作侧栏",
      browserHint: meta.browserHint || "",
    },
  });
}

export function pollExtensionPair(cfg, payload) {
  return apiRequest(cfg, "/api/extension/pair/poll", {
    method: "POST",
    requireAuth: false,
    body: {
      pairId: payload.pairId,
      pollSecret: payload.pollSecret,
    },
  });
}

export function getCapabilitiesSnapshot(cfg) {
  return apiRequest(cfg, "/api/capabilities/snapshot");
}

export function executeTool(cfg, payload) {
  return apiRequest(cfg, "/api/capabilities/tools/execute", {
    method: "POST",
    body: {
      toolId: payload.toolId,
      args: payload.args ?? {},
      sessionId: payload.sessionId,
      siteDomain: payload.siteDomain,
      timeoutMs: payload.timeoutMs,
      waitForApproval: payload.waitForApproval ?? true,
    },
  });
}

export function loadSkill(cfg, payload) {
  return apiRequest(cfg, "/api/capabilities/skills/load", {
    method: "POST",
    body: {
      skillId: payload.skillId,
      sessionId: payload.sessionId,
      siteDomain: payload.siteDomain,
      waitForApproval: payload.waitForApproval ?? true,
    },
  });
}

export function listApprovals(cfg) {
  return apiRequest(cfg, "/api/capabilities/approvals");
}

export function decideApproval(cfg, approvalId, decision, reason) {
  const approvalToken = (cfg?.approvalToken || "").trim();
  if (!approvalToken) {
    const err = new Error("缺少审批专用凭据，请重新点击「一键从桌面端登录」");
    err.code = "missing_approval_token";
    return Promise.reject(err);
  }
  return apiRequest(cfg, `/api/capabilities/approvals/${encodeURIComponent(approvalId)}/decide`, {
    method: "POST",
    authToken: approvalToken,
    body: {
      decision,
      ...(reason ? { reason } : {}),
    },
  });
}

export function listExecutions(cfg, limit = 25) {
  return apiRequest(cfg, `/api/capabilities/tools/executions?limit=${encodeURIComponent(String(limit))}`);
}

export function cancelSession(cfg, sessionId, reason = "stopped_by_user") {
  return apiRequest(cfg, "/api/capabilities/sessions/cancel", {
    method: "POST",
    body: { sessionId, reason },
  });
}

export function ensureWebAgentRegistered(cfg, site) {
  return apiRequest(cfg, "/api/applications", {
    method: "POST",
    body: {
      name: `${site.label} Web`,
      kind: "web",
      path: site.siteUrl,
      siteUrl: site.siteUrl,
      siteDomains: site.hosts || [site.siteDomain],
      templateId: site.templateId,
      mitmAuthorized: false,
      capabilityPolicy: "inherit",
    },
  });
}

export function pickWorkspaceDirectory(cfg, payload = {}) {
  return apiRequest(cfg, "/api/capabilities/workspace/pick", {
    method: "POST",
    body: {
      sessionId: payload.sessionId || undefined,
      persist: payload.persist ?? true,
      prompt: payload.prompt || undefined,
    },
  });
}

export function setSessionWorkspace(cfg, payload) {
  return apiRequest(cfg, "/api/capabilities/sessions/workspace", {
    method: "POST",
    body: {
      sessionId: payload.sessionId,
      path: payload.path ?? null,
      persist: payload.persist ?? false,
    },
  });
}

export function claimResearchTask(cfg, payload = {}, options = {}) {
  return apiRequest(cfg, "/api/extension/research/tasks/claim", {
    method: "POST",
    signal: options.signal,
    body: {
      waitMs: payload.waitMs ?? 20_000,
      researchEnabled: payload.researchEnabled ?? true,
      activeWebAiSites: Array.isArray(payload.activeWebAiSites) ? payload.activeWebAiSites : [],
      capabilities: Array.isArray(payload.capabilities) ? payload.capabilities : [],
    },
  });
}

export function completeResearchTask(cfg, taskId, payload) {
  return apiRequest(cfg, `/api/extension/research/tasks/${encodeURIComponent(taskId)}/complete`, {
    method: "POST",
    body: payload,
  });
}
