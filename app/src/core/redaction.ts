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
