export const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
export const TOOL_CALL_END = "<<<END_QIOQIO_TOOL_CALL>>>";
export const TOOL_RESULT_START = "<<<QIOQIO_TOOL_RESULT>>>";
export const TOOL_RESULT_END = "<<<END_QIOQIO_TOOL_RESULT>>>";
export const PROTOCOL_VERSION = "qioqio.tool.v1";
export const EXTENSION_LOGIN_URI_PREFIX = "qioqio://extension/login?pairId=";
export const CAPABILITY_PREAMBLE_MARKER = "[QioQio Dynamic Capabilities";

export const DEFAULT_EXTENSION_PREFS = Object.freeze({
  autoInjectOnFirstTurn: true,
  autoExecuteCalls: true,
  autoSendResults: true,
});

export function normalizeExtensionPrefs(raw) {
  const src = raw && typeof raw === "object" ? raw : {};
  return {
    autoInjectOnFirstTurn:
      typeof src.autoInjectOnFirstTurn === "boolean"
        ? src.autoInjectOnFirstTurn
        : DEFAULT_EXTENSION_PREFS.autoInjectOnFirstTurn,
    autoExecuteCalls:
      typeof src.autoExecuteCalls === "boolean"
        ? src.autoExecuteCalls
        : DEFAULT_EXTENSION_PREFS.autoExecuteCalls,
    autoSendResults:
      typeof src.autoSendResults === "boolean"
        ? src.autoSendResults
        : DEFAULT_EXTENSION_PREFS.autoSendResults,
  };
}

export const COMMON_TOOL_ORDER = [
  "qioqio.fs.list_dir",
  "qioqio.fs.find_files",
  "qioqio.fs.read_file",
  "qioqio.fs.search",
  "qioqio.fs.edit_file",
  "qioqio.fs.write_file",
  "qioqio.git.status",
  "qioqio.git.diff",
  "qioqio.git.log",
  "qioqio.shell.exec",
  "qioqio.skills.search",
  "qioqio.skills.load",
];

export function selectDefaultToolIds(tools) {
  const list = Array.isArray(tools) ? tools : [];
  const next = new Set();
  for (const name of COMMON_TOOL_ORDER) {
    const found = list.find((t) => t.name === name);
    if (found?.id) next.add(found.id);
  }
  for (const t of list) {
    if (next.size >= 16) break;
    if (t?.id && (t.name?.startsWith("qioqio.tools.") || t.origin === "mcp")) {
      next.add(t.id);
    }
  }
  if (next.size === 0) {
    for (const t of list.slice(0, 10)) {
      if (t?.id) next.add(t.id);
    }
  }
  return Array.from(next);
}

export function selectDefaultSkillIds(skills) {
  return (Array.isArray(skills) ? skills : [])
    .slice(0, 6)
    .map((s) => s?.id)
    .filter(Boolean);
}

/**
 * Validate and normalize a private `qioqio://` login URI returned by daemon pairing.
 * @param {string | undefined | null} rawUri
 * @returns {string | null}
 */
export function normalizeExtensionLoginUri(rawUri) {
  if (!rawUri || typeof rawUri !== "string") return null;
  const trimmed = rawUri.trim();
  if (!trimmed.startsWith("qioqio://extension/login?")) return null;
  const query = trimmed.slice("qioqio://extension/login?".length);
  const params = new URLSearchParams(query);
  const pairId = (params.get("pairId") || "").trim();
  if (!/^[A-Za-z0-9_-]{4,80}$/.test(pairId)) return null;
  return `${EXTENSION_LOGIN_URI_PREFIX}${encodeURIComponent(pairId)}`;
}

export const SUPPORTED_SITES = [
  {
    siteId: "deepseek",
    templateId: "deepseek-web",
    label: "DeepSeek",
    siteDomain: "chat.deepseek.com",
    siteUrl: "https://chat.deepseek.com",
    hosts: ["chat.deepseek.com"],
  },
  {
    siteId: "chatgpt",
    templateId: "chatgpt-web",
    label: "ChatGPT",
    siteDomain: "chatgpt.com",
    siteUrl: "https://chatgpt.com",
    hosts: ["chatgpt.com", "chat.openai.com"],
  },
  {
    siteId: "claude",
    templateId: "claude-web",
    label: "Claude",
    siteDomain: "claude.ai",
    siteUrl: "https://claude.ai",
    hosts: ["claude.ai"],
  },
  {
    siteId: "gemini",
    templateId: "gemini-web",
    label: "Gemini",
    siteDomain: "gemini.google.com",
    siteUrl: "https://gemini.google.com",
    hosts: ["gemini.google.com"],
  },
  {
    siteId: "doubao",
    templateId: "doubao-web",
    label: "豆包",
    siteDomain: "www.doubao.com",
    siteUrl: "https://www.doubao.com",
    hosts: ["www.doubao.com", "doubao.com"],
  },
  {
    siteId: "kimi",
    templateId: "kimi-web",
    label: "Kimi",
    siteDomain: "kimi.moonshot.cn",
    siteUrl: "https://kimi.moonshot.cn",
    hosts: ["kimi.moonshot.cn", "www.kimi.com", "kimi.com"],
  },
  {
    siteId: "qwen",
    templateId: "qwen-web",
    label: "通义千问",
    siteDomain: "chat.qwen.ai",
    siteUrl: "https://chat.qwen.ai",
    hosts: ["chat.qwen.ai", "tongyi.aliyun.com"],
  },
  {
    siteId: "yuanbao",
    templateId: "yuanbao-web",
    label: "腾讯元宝",
    siteDomain: "yuanbao.tencent.com",
    siteUrl: "https://yuanbao.tencent.com",
    hosts: ["yuanbao.tencent.com"],
  },
  {
    siteId: "perplexity",
    templateId: "perplexity-web",
    label: "Perplexity",
    siteDomain: "www.perplexity.ai",
    siteUrl: "https://www.perplexity.ai",
    hosts: ["www.perplexity.ai", "perplexity.ai"],
  },
  {
    siteId: "grok",
    templateId: "grok-web",
    label: "Grok",
    siteDomain: "grok.com",
    siteUrl: "https://grok.com",
    hosts: ["grok.com"],
  },
];

/**
 * Resolve full built-in Web AI site metadata by siteId, siteDomain, or URL.
 * @param {string | undefined | null} raw
 */
export function getSiteSpec(raw) {
  if (!raw || typeof raw !== "string") return null;
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed) return null;
  let host = trimmed;
  if (trimmed.includes("://")) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return null;
      host = parsed.hostname.toLowerCase();
    } catch {
      return null;
    }
  }
  return (
    SUPPORTED_SITES.find(
      (site) =>
        site.siteId === trimmed ||
        site.siteDomain === host ||
        site.hosts.some((h) => host === h || host.endsWith(`.${h}`)),
    ) || null
  );
}

/**
 * Identify supported AI web chat site from a URL.
 * @param {string | undefined | null} rawUrl
 * @returns {{ siteId: string, label: string, siteDomain: string } | null}
 */
export function detectSiteFromUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== "string") return null;
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return null;
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    return null;
  }
  const host = parsed.hostname.toLowerCase();
  for (const site of SUPPORTED_SITES) {
    if (site.hosts.some((h) => host === h || host.endsWith(`.${h}`))) {
      return {
        siteId: site.siteId,
        label: site.label,
        siteDomain: site.siteDomain,
      };
    }
  }
  return null;
}

/**
 * Build compact capability preamble aligned with daemon `CapabilityLoopBridge`.
 * @param {{
 *   tools?: Array<{ id?: string, name: string, origin?: string, source?: string, description?: string, policyDecision?: string, effectivePolicy?: string, requiresApproval?: boolean }>,
 *   skills?: Array<{ id: string, name: string, description?: string, policyDecision?: string, effectivePolicy?: string, requiresApproval?: boolean }>,
 *   revision?: number,
 *   siteName?: string,
 * }} opts
 */
export function buildCapabilityPreamble(opts = {}) {
  const tools = Array.isArray(opts.tools) ? opts.tools : [];
  const skills = Array.isArray(opts.skills) ? opts.skills : [];
  const revision = Number.isFinite(opts.revision) ? opts.revision : 1;
  const defaultWorkspace =
    typeof opts.defaultWorkspace === "string" ? opts.defaultWorkspace.trim() : "";

  const toolLines = tools.slice(0, 32).map((t) => {
    const origin = t.origin || t.source || "local";
    const eff = t.effectivePolicy || t.policyDecision;
    const approvalHint = t.requiresApproval || eff === "ask" ? " [requires approval]" : "";
    const desc = String(t.description || "").replace(/\s+/g, " ").trim();
    return `- ${t.name} (${origin})${approvalHint} : ${desc}`;
  });

  const skillHints = skills.slice(0, 20).map((s) => {
    const eff = s.effectivePolicy || s.policyDecision;
    const approvalHint = s.requiresApproval || eff === "ask" ? " | requires approval" : "";
    return `${s.name} [${s.id}${approvalHint}]`;
  });

  const lines = [
    `[QioQio Dynamic Capabilities v1 (rev ${revision})]`,
    "When you need real local runtime tools or on-demand Skills, emit ONLY this protocol block:",
    TOOL_CALL_START,
    `{"protocol":"${PROTOCOL_VERSION}","id":"call_1","name":"TOOL_NAME","arguments":{}}`,
    TOOL_CALL_END,
    `Wait for ${TOOL_RESULT_START} before answering the user. Never fabricate tool outputs.`,
  ];
  if (defaultWorkspace) {
    lines.push(
      `Active Workspace Directory: ${defaultWorkspace} (omitted or relative file/git/shell paths default here)`,
    );
  }
  lines.push(
    `Callable Tools (${tools.length}):`,
    toolLines.length > 0 ? toolLines.join("\n") : "- (none selected)",
    `On-Demand Skills (${skills.length}): use \`qioqio.skills.search\` / \`qioqio.skills.load\` when relevant (${
      skillHints.length > 0 ? skillHints.join(", ") : "none"
    }).`,
  );
  return lines.join("\n");
}

function stripOptionalCodeFence(raw) {
  const trimmed = String(raw || "").trim();
  const fenceMatch = trimmed.match(/^```[a-zA-Z0-9_-]*\s*\n([\s\S]*?)\n```$/);
  if (fenceMatch) {
    return fenceMatch[1].trim();
  }
  return trimmed;
}

/**
 * Parse `<<<QIOQIO_TOOL_CALL>>> ... <<<END_QIOQIO_TOOL_CALL>>>` blocks from assistant text.
 * Safely skips malformed JSON or non-matching blocks and deduplicates identical calls.
 * @param {string} text
 */
export function parseToolCallsFromText(text) {
  if (!text || typeof text !== "string") return [];
  const calls = [];
  const seenKeys = new Set();
  let cursor = 0;

  while (cursor < text.length) {
    const startIdx = text.indexOf(TOOL_CALL_START, cursor);
    if (startIdx === -1) break;
    const bodyStart = startIdx + TOOL_CALL_START.length;
    const endIdx = text.indexOf(TOOL_CALL_END, bodyStart);
    if (endIdx === -1) break;

    const rawBody = text.slice(bodyStart, endIdx);
    cursor = endIdx + TOOL_CALL_END.length;

    const jsonText = stripOptionalCodeFence(rawBody);
    if (!jsonText) continue;

    let parsed;
    try {
      parsed = JSON.parse(jsonText);
    } catch {
      continue;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      continue;
    }
    if (parsed.protocol && parsed.protocol !== PROTOCOL_VERSION) {
      continue;
    }
    const name = typeof parsed.name === "string" ? parsed.name.trim() : "";
    if (!name) continue;

    const id =
      typeof parsed.id === "string" && parsed.id.trim()
        ? parsed.id.trim()
        : `call_${calls.length + 1}`;
    const args =
      parsed.arguments && typeof parsed.arguments === "object" && !Array.isArray(parsed.arguments)
        ? parsed.arguments
        : {};

    const dedupeKey = `${id}::${name}::${JSON.stringify(args)}`;
    if (seenKeys.has(dedupeKey)) continue;
    seenKeys.add(dedupeKey);

    calls.push({
      id,
      name,
      arguments: args,
      raw: jsonText,
    });
  }

  return calls;
}

function neutralizeSentinels(str) {
  return String(str)
    .replaceAll(TOOL_CALL_START, "\\u003c<<QIOQIO_TOOL_CALL>>>")
    .replaceAll(TOOL_CALL_END, "\\u003c<<END_QIOQIO_TOOL_CALL>>>")
    .replaceAll(TOOL_RESULT_START, "\\u003c<<QIOQIO_TOOL_RESULT>>>")
    .replaceAll(TOOL_RESULT_END, "\\u003c<<END_QIOQIO_TOOL_RESULT>>>");
}

/**
 * Return true iff `text` contains at least one valid parsed tool call AND every opening
 * `<<<QIOQIO_TOOL_CALL>>>` has a matching closing `<<<END_QIOQIO_TOOL_CALL>>>`.
 * @param {string} text
 * @returns {boolean}
 */
export function hasCompletedToolCalls(text) {
  if (!text || typeof text !== "string" || !text.includes(TOOL_CALL_START)) {
    return false;
  }
  let cursor = 0;
  let blockCount = 0;
  while (cursor < text.length) {
    const startIdx = text.indexOf(TOOL_CALL_START, cursor);
    if (startIdx === -1) break;
    const bodyStart = startIdx + TOOL_CALL_START.length;
    const endIdx = text.indexOf(TOOL_CALL_END, bodyStart);
    if (endIdx === -1) {
      return false;
    }
    blockCount += 1;
    cursor = endIdx + TOOL_CALL_END.length;
  }
  if (blockCount === 0) return false;
  return parseToolCallsFromText(text).length > 0;
}

/**
 * Format a daemon tool execution result into a `<<<QIOQIO_TOOL_RESULT>>>` envelope.
 * @param {{ id: string, name: string }} call
 * @param {{ ok: boolean, toolName?: string, output?: unknown, error?: string | null, truncated?: boolean }} result
 */
export function formatToolResultBlock(call, result) {
  return `${formatToolResultEnvelope(call, result)}\nContinue your response to the user using this real tool result.`;
}

function formatToolResultEnvelope(call, result) {
  const payload = {
    protocol: PROTOCOL_VERSION,
    type: "tool_result",
    id: call?.id || "call_1",
    name: result?.toolName || call?.name || "",
    ok: Boolean(result?.ok),
    output: result?.output ?? null,
    error: result?.error ?? null,
    truncated: Boolean(result?.truncated),
  };
  const safeJson = neutralizeSentinels(JSON.stringify(payload));
  return [TOOL_RESULT_START, safeJson, TOOL_RESULT_END].join("\n");
}

/**
 * Format one or more tool execution `{ call, result }` entries as a single follow-up message.
 * @param {Array<{ call: { id: string, name: string }, result: object }>} entries
 */
export function formatToolResultsBatch(entries) {
  const list = Array.isArray(entries) ? entries : [];
  if (list.length === 0) return "";
  if (list.length === 1) {
    return formatToolResultBlock(list[0].call, list[0].result);
  }
  const blocks = list.map((item) => formatToolResultEnvelope(item.call, item.result));
  return `${blocks.join("\n\n")}\nContinue your response to the user using these real tool results.`;
}
