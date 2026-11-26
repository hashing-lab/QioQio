export const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
export const TOOL_CALL_END = "<<<END_QIOQIO_TOOL_CALL>>>";
export const TOOL_RESULT_START = "<<<QIOQIO_TOOL_RESULT>>>";
export const TOOL_RESULT_END = "<<<END_QIOQIO_TOOL_RESULT>>>";
export const PROTOCOL_VERSION = "qioqio.tool.v1";
export const EXTENSION_LOGIN_URI_PREFIX = "qioqio://extension/login?pairId=";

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
    label: "DeepSeek",
    siteDomain: "chat.deepseek.com",
    hosts: ["chat.deepseek.com"],
  },
  {
    siteId: "chatgpt",
    label: "ChatGPT",
    siteDomain: "chatgpt.com",
    hosts: ["chatgpt.com", "chat.openai.com"],
  },
  {
    siteId: "gemini",
    label: "Gemini",
    siteDomain: "gemini.google.com",
    hosts: ["gemini.google.com"],
  },
];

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

  return [
    `[QioQio Dynamic Capabilities v1 (rev ${revision})]`,
    "When you need real local runtime tools or on-demand Skills, emit ONLY this protocol block:",
    TOOL_CALL_START,
    `{"protocol":"${PROTOCOL_VERSION}","id":"call_1","name":"TOOL_NAME","arguments":{}}`,
    TOOL_CALL_END,
    `Wait for ${TOOL_RESULT_START} before answering the user. Never fabricate tool outputs.`,
    `Callable Tools (${tools.length}):`,
    toolLines.length > 0 ? toolLines.join("\n") : "- (none selected)",
    `On-Demand Skills (${skills.length}): use \`qioqio.skills.search\` / \`qioqio.skills.load\` when relevant (${
      skillHints.length > 0 ? skillHints.join(", ") : "none"
    }).`,
  ].join("\n");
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
 * Format a daemon tool execution result into a `<<<QIOQIO_TOOL_RESULT>>>` envelope.
 * @param {{ id: string, name: string }} call
 * @param {{ ok: boolean, toolName?: string, output?: unknown, error?: string | null, truncated?: boolean }} result
 */
export function formatToolResultBlock(call, result) {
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
  return [
    TOOL_RESULT_START,
    safeJson,
    TOOL_RESULT_END,
    "Continue your response to the user using this real tool result.",
  ].join("\n");
}
