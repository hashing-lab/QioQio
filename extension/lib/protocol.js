export const TOOL_CALL_START = "<<<QIOQIO_TOOL_CALL>>>";
export const TOOL_CALL_END = "<<<END_QIOQIO_TOOL_CALL>>>";
export const TOOL_RESULT_START = "<<<QIOQIO_TOOL_RESULT>>>";
export const TOOL_RESULT_END = "<<<END_QIOQIO_TOOL_RESULT>>>";
export const PROTOCOL_VERSION = "qioqio.tool.v1";
export const EXTENSION_LOGIN_URI_PREFIX = "qioqio://extension/login?pairId=";
export const CAPABILITY_PREAMBLE_MARKER = "[QioQio Dynamic Capabilities";
export const DEFAULT_MAX_INPUT_CHARS = 30_000;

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
  "qioqio.tools.read_output",
];

export function selectDefaultToolIds(tools) {
  const list = Array.isArray(tools) ? tools : [];
  const next = new Set();
  for (const name of COMMON_TOOL_ORDER) {
    const found = list.find((t) => t.name === name);
    if (found?.id) next.add(found.id);
  }
  for (const t of list) {
    if (next.size >= 18) break;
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
    maxInputChars: 30_000,
  },
  {
    siteId: "chatgpt",
    templateId: "chatgpt-web",
    label: "ChatGPT",
    siteDomain: "chatgpt.com",
    siteUrl: "https://chatgpt.com",
    hosts: ["chatgpt.com", "chat.openai.com"],
    maxInputChars: 32_000,
  },
  {
    siteId: "claude",
    templateId: "claude-web",
    label: "Claude",
    siteDomain: "claude.ai",
    siteUrl: "https://claude.ai",
    hosts: ["claude.ai"],
    maxInputChars: 60_000,
  },
  {
    siteId: "gemini",
    templateId: "gemini-web",
    label: "Gemini",
    siteDomain: "gemini.google.com",
    siteUrl: "https://gemini.google.com",
    hosts: ["gemini.google.com"],
    maxInputChars: 60_000,
  },
  {
    siteId: "doubao",
    templateId: "doubao-web",
    label: "豆包",
    siteDomain: "www.doubao.com",
    siteUrl: "https://www.doubao.com",
    hosts: ["www.doubao.com", "doubao.com"],
    maxInputChars: 30_000,
  },
  {
    siteId: "kimi",
    templateId: "kimi-web",
    label: "Kimi",
    siteDomain: "kimi.moonshot.cn",
    siteUrl: "https://kimi.moonshot.cn",
    hosts: ["kimi.moonshot.cn", "www.kimi.com", "kimi.com"],
    maxInputChars: 60_000,
  },
  {
    siteId: "qwen",
    templateId: "qwen-web",
    label: "通义千问",
    siteDomain: "chat.qwen.ai",
    siteUrl: "https://chat.qwen.ai",
    hosts: ["chat.qwen.ai", "tongyi.aliyun.com"],
    maxInputChars: 32_000,
  },
  {
    siteId: "yuanbao",
    templateId: "yuanbao-web",
    label: "腾讯元宝",
    siteDomain: "yuanbao.tencent.com",
    siteUrl: "https://yuanbao.tencent.com",
    hosts: ["yuanbao.tencent.com"],
    maxInputChars: 30_000,
  },
  {
    siteId: "perplexity",
    templateId: "perplexity-web",
    label: "Perplexity",
    siteDomain: "www.perplexity.ai",
    siteUrl: "https://www.perplexity.ai",
    hosts: ["www.perplexity.ai", "perplexity.ai"],
    maxInputChars: 32_000,
  },
  {
    siteId: "grok",
    templateId: "grok-web",
    label: "Grok",
    siteDomain: "grok.com",
    siteUrl: "https://grok.com",
    hosts: ["grok.com"],
    maxInputChars: 32_000,
  },
];

/**
 * Resolve full built-in Web AI site metadata by siteId, siteDomain, label, or URL.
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
        site.label.toLowerCase() === trimmed ||
        site.siteDomain === host ||
        site.hosts.some((h) => host === h || host.endsWith(`.${h}`)),
    ) || null
  );
}

/**
 * Safe per-message character budget for a supported AI web site.
 * Leaves safety headroom below strict site limits (e.g. DeepSeek Web 35k hard limit -> 30k safe budget).
 * @param {string | undefined | null} siteHint
 * @returns {number}
 */
export function getSiteMaxInputChars(siteHint) {
  const spec = getSiteSpec(siteHint);
  return Number(spec?.maxInputChars) || DEFAULT_MAX_INPUT_CHARS;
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
  const compact = Boolean(opts.compact);
  const defaultWorkspace =
    typeof opts.defaultWorkspace === "string" ? opts.defaultWorkspace.trim() : "";

  const toolLines = tools.slice(0, 32).map((t) => {
    const origin = t.origin || t.source || "local";
    const eff = t.effectivePolicy || t.policyDecision;
    const approvalHint = t.requiresApproval || eff === "ask" ? " [requires approval]" : "";
    if (compact) {
      return `- ${t.name}${approvalHint}`;
    }
    const desc = String(t.description || "").replace(/\s+/g, " ").trim();
    return `- ${t.name} (${origin})${approvalHint} : ${desc}`;
  });

  const skillHints = skills.slice(0, 20).map((s) => {
    if (compact) return s.id;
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
    `Wait for ${TOOL_RESULT_START} before answering the user. Never fabricate tool outputs. If a result has outputId + truncated=true, call qioqio.tools.read_output to page the rest.`,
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
export function formatToolResultBlock(call, result, opts = {}) {
  return formatToolResultsBatch([{ call, result }], opts);
}

function serializeEnvelopePayload(payload) {
  const safeJson = neutralizeSentinels(JSON.stringify(payload));
  return [TOOL_RESULT_START, safeJson, TOOL_RESULT_END].join("\n");
}

function extractRawOutputString(result) {
  const out = result?.output;
  if (typeof out === "string") return out;
  if (out && typeof out === "object" && out.truncated && typeof out.preview === "string") {
    return out.preview;
  }
  return JSON.stringify(out ?? null);
}

function buildNextReadHint(call, result, nextOffset) {
  if (result?.outputId) {
    return `Call qioqio.tools.read_output with ${JSON.stringify({
      outputId: result.outputId,
      offset: nextOffset,
      limit: 20_000,
    })} to read remaining content.`;
  }
  const toolName = result?.toolName || call?.name || "";
  if (toolName === "qioqio.fs.read_file" && Number.isFinite(result?.output?.endLine)) {
    return `Call qioqio.fs.read_file with startLine=${Number(result.output.endLine) + 1} to continue reading.`;
  }
  return "";
}

function formatToolResultEnvelope(call, result) {
  const outputId = typeof result?.outputId === "string" && result.outputId ? result.outputId : "";
  const totalChars = Number.isFinite(result?.totalChars) ? result.totalChars : null;
  const payload = {
    protocol: PROTOCOL_VERSION,
    type: "tool_result",
    id: call?.id || "call_1",
    name: result?.toolName || call?.name || "",
    ok: Boolean(result?.ok),
    output: result?.output ?? null,
    error: result?.error ?? null,
    truncated: Boolean(result?.truncated),
    ...(outputId ? { outputId } : {}),
    ...(totalChars !== null ? { totalChars } : {}),
    ...(result?.truncated && outputId
      ? { nextReadHint: buildNextReadHint(call, result, 0) }
      : {}),
  };
  return serializeEnvelopePayload(payload);
}

function compactEnvelopeToBudget(call, result, entryBudget) {
  const outputId = typeof result?.outputId === "string" && result.outputId ? result.outputId : "";
  const rawStr = extractRawOutputString(result);
  const totalChars = Number.isFinite(result?.totalChars) ? result.totalChars : rawStr.length;
  const id = call?.id || "call_1";
  const name = result?.toolName || call?.name || "";
  const ok = Boolean(result?.ok);
  const baseErr = result?.error ?? null;

  const skeleton = serializeEnvelopePayload({
    protocol: PROTOCOL_VERSION,
    type: "tool_result",
    id,
    name,
    ok,
    truncated: true,
    ...(outputId ? { outputId } : {}),
    totalChars,
    omittedChars: 0,
    nextReadHint: buildNextReadHint(call, result, 10_000),
    output: { head: "", tail: "", omittedChars: 0 },
    error: baseErr,
  });

  let innerBudget = Math.max(120, Math.floor((entryBudget - skeleton.length) * 0.9));
  for (let attempt = 0; attempt < 10; attempt += 1) {
    let headLen = Math.max(0, Math.floor(innerBudget * 0.72));
    let tailLen = Math.max(0, Math.min(innerBudget - headLen, Math.floor(rawStr.length * 0.25)));
    if (headLen + tailLen >= rawStr.length) {
      headLen = Math.min(innerBudget, rawStr.length);
      tailLen = 0;
    }
    const head = rawStr.slice(0, headLen);
    const tail = tailLen > 0 ? rawStr.slice(rawStr.length - tailLen) : "";
    const omittedChars = Math.max(0, totalChars - head.length - tail.length);
    const nextReadHint = buildNextReadHint(call, result, head.length);
    const block = serializeEnvelopePayload({
      protocol: PROTOCOL_VERSION,
      type: "tool_result",
      id,
      name,
      ok,
      truncated: true,
      ...(outputId ? { outputId } : {}),
      totalChars,
      omittedChars,
      ...(nextReadHint ? { nextReadHint } : {}),
      output: { head, tail, omittedChars },
      error: baseErr,
    });
    if (block.length <= entryBudget) {
      return block;
    }
    innerBudget = Math.floor(innerBudget * 0.68);
    if (innerBudget < 48) break;
  }

  return serializeEnvelopePayload({
    protocol: PROTOCOL_VERSION,
    type: "tool_result",
    id,
    name,
    ok,
    truncated: true,
    ...(outputId ? { outputId } : {}),
    totalChars,
    ...(outputId ? { nextReadHint: buildNextReadHint(call, result, 0) } : {}),
    output: { omittedChars: totalChars, note: "output exceeded input budget" },
    error: baseErr ? String(baseErr).slice(0, 240) : null,
  });
}

/**
 * Format one or more tool execution `{ call, result }` entries within an optional strict `maxChars` budget.
 * @param {Array<{ call: { id: string, name: string }, result: object }>} entries
 * @param {{ maxChars?: number }} [opts]
 * @returns {{ text: string, wasCompacted: boolean, originalChars: number, finalChars: number }}
 */
export function formatToolResultsBatchWithMeta(entries, opts = {}) {
  const list = Array.isArray(entries) ? entries : [];
  if (list.length === 0) {
    return { text: "", wasCompacted: false, originalChars: 0, finalChars: 0 };
  }

  const footer =
    list.length === 1
      ? "Continue your response to the user using this real tool result."
      : "Continue your response to the user using these real tool results.";
  const rawBlocks = list.map((item) => formatToolResultEnvelope(item.call, item.result));
  const rawFull = `${rawBlocks.join("\n\n")}\n${footer}`;
  const maxChars = Number(opts?.maxChars) > 0 ? Math.floor(Number(opts.maxChars)) : 0;

  if (!maxChars || rawFull.length <= maxChars) {
    return {
      text: rawFull,
      wasCompacted: false,
      originalChars: rawFull.length,
      finalChars: rawFull.length,
    };
  }

  const separatorCost = (list.length - 1) * 2 + 1 + footer.length;
  let remainingBudget = Math.max(256, maxChars - separatorCost);
  const perEntryBudget = new Array(list.length).fill(0);

  const orderBySize = list
    .map((_, idx) => idx)
    .sort((a, b) => rawBlocks[a].length - rawBlocks[b].length);

  for (let pos = 0; pos < orderBySize.length; pos += 1) {
    const idx = orderBySize[pos];
    const remainingCount = orderBySize.length - pos;
    const fairShare = Math.floor(remainingBudget / remainingCount);
    if (rawBlocks[idx].length <= fairShare) {
      perEntryBudget[idx] = rawBlocks[idx].length;
      remainingBudget -= rawBlocks[idx].length;
    } else {
      for (let rest = pos; rest < orderBySize.length; rest += 1) {
        const rIdx = orderBySize[rest];
        const leftCount = orderBySize.length - rest;
        const alloc = Math.floor(remainingBudget / leftCount);
        perEntryBudget[rIdx] = alloc;
        remainingBudget -= alloc;
      }
      break;
    }
  }

  const finalBlocks = list.map((item, idx) => {
    const rawBlock = rawBlocks[idx];
    const budget = perEntryBudget[idx];
    if (rawBlock.length <= budget) {
      return rawBlock;
    }
    return compactEnvelopeToBudget(item.call, item.result, budget);
  });

  let finalText = `${finalBlocks.join("\n\n")}\n${footer}`;
  if (finalText.length > maxChars) {
    const bodyMax = Math.max(0, maxChars - footer.length - 20);
    finalText = `${finalBlocks.join("\n\n").slice(0, bodyMax)}\n${TOOL_RESULT_END}\n${footer}`;
    if (finalText.length > maxChars) {
      finalText = finalText.slice(0, maxChars);
    }
  }

  return {
    text: finalText,
    wasCompacted: true,
    originalChars: rawFull.length,
    finalChars: finalText.length,
  };
}

/**
 * Format one or more tool execution `{ call, result }` entries as a single follow-up message.
 * @param {Array<{ call: { id: string, name: string }, result: object }>} entries
 * @param {{ maxChars?: number }} [opts]
 */
export function formatToolResultsBatch(entries, opts = {}) {
  return formatToolResultsBatchWithMeta(entries, opts).text;
}
