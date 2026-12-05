export type ConversationBlock = {
  role: "system" | "user" | "assistant" | "tool" | "info";
  text: string;
  meta?: string;
};

/** 诚实格式化费用：缺失价格或缺失用量返回 "Unknown"，绝不使用猜测价格。 */
export function formatCostHonest(cost: number | null | undefined): string {
  if (cost === null || cost === undefined || !Number.isFinite(cost)) {
    return "Unknown";
  }
  if (cost === 0) return "$0.0000";
  if (cost < 0.01) return `$${cost.toFixed(4)}`;
  return `$${cost.toFixed(2)}`;
}

/** 会话来源标签：无法确认显式/启动会话时明确标为本地推断。 */
export function formatSessionSourceLabel(source?: string): {
  label: string;
  isInferred: boolean;
  tone: "ok" | "info" | "warn" | "neutral";
} {
  switch (source) {
    case "explicit_header":
      return { label: "显式 Header", isInferred: false, tone: "ok" };
    case "launch_session":
      return { label: "Console Launch", isInferred: false, tone: "ok" };
    case "protocol_session_id":
      return { label: "协议会话 ID", isInferred: false, tone: "info" };
    case "explicit_body":
      return { label: "请求体标识", isInferred: false, tone: "info" };
    case "local_inferred":
      return { label: "本地推断", isInferred: true, tone: "warn" };
    default:
      return { label: "未归属 / 本地推断", isInferred: true, tone: "neutral" };
  }
}

function extractTextFromContent(content: unknown): string {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content
      .map((part) => {
        if (typeof part === "string") return part;
        if (part && typeof part === "object") {
          const obj = part as Record<string, unknown>;
          if (typeof obj.text === "string") return obj.text;
          if (obj.type === "tool_use") return `[tool_use: ${String(obj.name ?? "tool")}]`;
          if (obj.type === "tool_result") return `[tool_result] ${extractTextFromContent(obj.content)}`;
          if (obj.type === "image" || obj.type === "input_image") return "[image attachment]";
        }
        return "";
      })
      .filter(Boolean)
      .join("\n");
  }
  if (content && typeof content === "object") {
    const obj = content as Record<string, unknown>;
    if (typeof obj.text === "string") return obj.text;
  }
  return "";
}

/**
 * 将 OpenAI / Anthropic / Responses / Gemini 请求或响应体解析成结构化对话视图。
 * 无法识别为对话结构时返回 null，交由 JSON 源码视图展示。
 */
export function parseConversationPayload(body: string | undefined): ConversationBlock[] | null {
  if (!body) return null;
  const trimmed = body.trim();
  if (!trimmed.startsWith("{")) return null;
  let parsed: Record<string, unknown>;
  try {
    const v = JSON.parse(trimmed);
    if (!v || typeof v !== "object" || Array.isArray(v)) return null;
    parsed = v as Record<string, unknown>;
  } catch {
    return null;
  }

  const blocks: ConversationBlock[] = [];

  if (typeof parsed.instructions === "string" && parsed.instructions.trim()) {
    blocks.push({ role: "system", text: parsed.instructions, meta: "instructions" });
  }
  if (parsed.system !== undefined) {
    const sysText = extractTextFromContent(parsed.system);
    if (sysText.trim()) {
      blocks.push({ role: "system", text: sysText, meta: "system" });
    }
  }

  // OpenAI / Anthropic messages
  if (Array.isArray(parsed.messages)) {
    for (const msg of parsed.messages) {
      if (!msg || typeof msg !== "object") continue;
      const m = msg as Record<string, unknown>;
      const role = normalizeRole(typeof m.role === "string" ? m.role : "user");
      const text = extractTextFromContent(m.content);
      if (text) {
        blocks.push({
          role,
          text,
          meta: typeof m.name === "string" ? m.name : undefined,
        });
      }
    }
  }

  // OpenAI Responses input
  if (typeof parsed.input === "string" && parsed.input.trim()) {
    blocks.push({ role: "user", text: parsed.input });
  } else if (Array.isArray(parsed.input)) {
    for (const item of parsed.input) {
      if (!item || typeof item !== "object") continue;
      const m = item as Record<string, unknown>;
      const role = normalizeRole(typeof m.role === "string" ? m.role : "user");
      const text = extractTextFromContent(m.content);
      if (text) blocks.push({ role, text });
    }
  }

  // OpenAI Chat Completion response choices
  if (Array.isArray(parsed.choices)) {
    for (const ch of parsed.choices) {
      if (!ch || typeof ch !== "object") continue;
      const c = ch as Record<string, unknown>;
      const msg = c.message as Record<string, unknown> | undefined;
      if (msg) {
        const text = extractTextFromContent(msg.content);
        if (text) {
          blocks.push({
            role: "assistant",
            text,
            meta: [parsed.model, c.finish_reason].filter(Boolean).join(" · ") || undefined,
          });
        }
      }
    }
  }

  // Anthropic Messages response (type === "message" or content array with assistant role)
  if (Array.isArray(parsed.content) && !Array.isArray(parsed.messages)) {
    const text = extractTextFromContent(parsed.content);
    if (text) {
      blocks.push({
        role: "assistant",
        text,
        meta: [parsed.model, parsed.stop_reason].filter(Boolean).join(" · ") || undefined,
      });
    }
  }

  // OpenAI Responses output
  if (Array.isArray(parsed.output)) {
    for (const out of parsed.output) {
      if (!out || typeof out !== "object") continue;
      const o = out as Record<string, unknown>;
      const text = extractTextFromContent(o.content ?? o.text);
      if (text) {
        blocks.push({
          role: normalizeRole(typeof o.role === "string" ? o.role : "assistant"),
          text,
          meta: typeof parsed.model === "string" ? parsed.model : undefined,
        });
      }
    }
  }

  return blocks.length > 0 ? blocks : null;
}

function normalizeRole(raw: string): ConversationBlock["role"] {
  const r = raw.toLowerCase();
  if (r === "system" || r === "developer") return "system";
  if (r === "assistant" || r === "model") return "assistant";
  if (r === "tool") return "tool";
  return "user";
}
