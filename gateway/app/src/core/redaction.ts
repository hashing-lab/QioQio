import type { RequestDetail, RequestLog } from "@/data/types";
import type { HeaderPair } from "@/lib/api/schema";

const SENSITIVE_HEADER_NAMES = new Set([
  "authorization",
  "proxy-authorization",
  "x-api-key",
  "api-key",
  "x-auth-token",
  "cookie",
  "set-cookie",
  "x-agent-router-token",
]);

const SENSITIVE_QUERY_KEYS = new Set([
  "key",
  "api_key",
  "apikey",
  "token",
  "access_token",
  "secret",
  "auth",
]);

/** 将密钥文本折叠为可辨识指纹，不在界面暴露完整凭据。 */
export function redactSecretValue(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (trimmed.includes("…") || trimmed.includes("••••")) return trimmed;

  const spaceIdx = trimmed.indexOf(" ");
  if (spaceIdx > 0 && trimmed.slice(0, spaceIdx).toLowerCase() === "bearer") {
    const token = trimmed.slice(spaceIdx + 1).trim();
    return `Bearer ${maskToken(token)}`;
  }
  return maskToken(trimmed);
}

function maskToken(token: string): string {
  if (!token) return "";
  if (token.length <= 8) return `${token.slice(0, 2)}…`;
  return `${token.slice(0, 4)}…${token.slice(-4)}`;
}

export function isSensitiveHeaderName(name: string): boolean {
  const lower = name.trim().toLowerCase();
  return SENSITIVE_HEADER_NAMES.has(lower) || lower.includes("secret") || lower.includes("token");
}

/** 对协议头做展示级兜底脱敏（当 redact 开启时生效）。 */
export function redactHeaderPairs(
  headers: HeaderPair[] | undefined,
  redactEnabled: boolean,
): HeaderPair[] {
  if (!headers) return [];
  if (!redactEnabled) return headers;
  return headers.map((h) =>
    isSensitiveHeaderName(h.name) ? { name: h.name, value: redactSecretValue(h.value) } : h,
  );
}

/** 对 query 字符串里的敏感参数值做展示级兜底脱敏。 */
export function redactQueryString(query: string | undefined, redactEnabled: boolean): string {
  if (!query) return "";
  if (!redactEnabled) return query;
  return query
    .split("&")
    .map((part) => {
      const eq = part.indexOf("=");
      if (eq < 0) return part;
      const k = part.slice(0, eq);
      const v = part.slice(eq + 1);
      return SENSITIVE_QUERY_KEYS.has(k.toLowerCase()) ? `${k}=${redactSecretValue(v)}` : part;
    })
    .join("&");
}

/** 对文本中的 Bearer / API Key / JSON 敏感键值做默认脱敏，供复制与导出复用。 */
export function redactTextSecrets(text: string, redactEnabled = true): string {
  if (!text || !redactEnabled) return text;
  let out = text.replace(
    /Bearer\s+[A-Za-z0-9._\-+=]{6,}/gi,
    (m) => `Bearer ${maskToken(m.slice(6).trim())}`,
  );
  out = out.replace(
    /\b(sk-(?:proj-|ant-)?[A-Za-z0-9_-]{8,}|AIza[A-Za-z0-9_-]{12,})\b/g,
    (tok) => maskToken(tok),
  );
  out = out.replace(
    /("(?:authorization|api[_-]?key|x-api-key|cookie|set-cookie|access[_-]?token|secret)"\s*:\s*")([^"]+)(")/gi,
    (_m, prefix: string, val: string, suffix: string) =>
      `${prefix}${redactSecretValue(val)}${suffix}`,
  );
  return out;
}

/** 生成单条请求的脱敏摘要导出对象（不包含原始凭证或未观测到的透传正文）。 */
export function buildRedactedRequestExport(
  r: RequestLog,
  detail?: RequestDetail | null,
  redactEnabled = true,
): Record<string, unknown> {
  const unobservableBody =
    r.status === "tunnel" || r.action === "passthrough" || r.action === "bypass";
  return {
    id: r.id,
    ts: r.ts,
    endAt: r.endAt,
    app: r.app,
    processLabel: r.processLabel,
    attributionTier: r.applicationAttribution?.tier ?? r.applicationAttribution?.attributionSource,
    endpoint: r.endpoint,
    path: r.path,
    method: r.method,
    protocol: r.protocol,
    streaming: r.streaming,
    originalModel: r.originalModel,
    actualModel: r.actualModel,
    provider: r.provider,
    ruleId: r.ruleId,
    ruleName: r.ruleName,
    action: r.action,
    status: r.status,
    code: r.code,
    errorCategory: r.errorCategory,
    error: r.error,
    latencyMs: r.latencyMeasured ? r.latency : null,
    ttftMs: r.ttftMeasured ? r.ttft : null,
    usage: r.hasUsage
      ? {
          tokensIn: r.tokensIn,
          tokensOut: r.tokensOut,
          cached: r.cached,
          quality: r.usageQuality ?? null,
        }
      : null,
    costEstimateUsd: r.costEstimate ?? null,
    sessionId: r.sessionId ?? null,
    sessionSource: r.sessionSource ?? null,
    upstreamPath: r.upstreamPath ?? null,
    upstreamEpoch: r.upstreamEpoch ?? null,
    trace: r.trace,
    routingExplanation: r.routingExplanation ?? null,
    events: r.events ?? [],
    headers: detail?.dev
      ? {
          requestHeaders: redactHeaderPairs(detail.dev.requestHeaders, redactEnabled),
          upstreamRequestHeaders: redactHeaderPairs(detail.dev.upstreamRequestHeaders, redactEnabled),
          responseHeaders: redactHeaderPairs(detail.dev.responseHeaders, redactEnabled),
        }
      : undefined,
    payloadSummary: unobservableBody
      ? "unobservable_tunnel_or_passthrough"
      : {
          requestBody:
            detail?.requestBody !== undefined
              ? redactTextSecrets(detail.requestBody, redactEnabled)
              : undefined,
          responseBody:
            detail?.responseBody !== undefined
              ? redactTextSecrets(detail.responseBody, redactEnabled)
              : undefined,
        },
  };
}

/** 将请求监控列表导出为脱敏 JSONL（严格只含元数据，绝不拉取或包含完整正文）。 */
export function formatRedactedExportJsonl(rows: RequestLog[]): string {
  return rows.map((r) => JSON.stringify(buildRedactedRequestExport(r, null, true))).join("\n");
}
