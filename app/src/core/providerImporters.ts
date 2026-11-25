import type { Provider } from "@/data/types";

export type ImportFormatId = "auto" | "cpa" | "sub2api" | "codex-auth" | "openai-json";
export type ConcreteImportFormat = Exclude<ImportFormatId, "auto">;

export interface ImportFormatSpec {
  id: ConcreteImportFormat;
  label: string;
  hint: string;
}

export interface ParsedProviderCandidate {
  tempId: string;
  name: string;
  baseUrl: string;
  apiKey: string;
  apiKeyMasked: string;
  protocol: Provider["protocol"];
  hosts: string[];
  detectedFormat: ConcreteImportFormat;
  sourceFileName: string;
}

export type ParseImportResult =
  | { ok: true; format: ConcreteImportFormat; items: ParsedProviderCandidate[] }
  | { ok: false; error: string };

export const PROVIDER_IMPORT_FORMATS: ImportFormatSpec[] = [
  { id: "cpa", label: "CPA", hint: "CLIProxyAPI / CPA 供应商配置 JSON" },
  { id: "sub2api", label: "sub2api", hint: "sub2api 导出的账号 / 节点 JSON" },
  { id: "codex-auth", label: "Codex auth.json", hint: "OpenAI Codex CLI auth.json" },
  { id: "openai-json", label: "通用 Provider JSON", hint: "包含 name / baseUrl / protocol 的数组或对象" },
];

export function maskApiKey(raw: string | undefined | null): string {
  const cleaned = (raw ?? "").trim();
  if (!cleaned) return "未提供密钥";
  if (cleaned.includes("••••")) return cleaned;
  if (cleaned.length <= 8) return `${cleaned.slice(0, 2)}••••••••`;
  return `${cleaned.slice(0, 4)}••••••••${cleaned.slice(-4)}`;
}

export function normalizeBaseUrl(url: string): string {
  return url.trim().replace(/\/+$/, "").toLowerCase();
}

function hostFromUrl(url: string): string[] {
  try {
    const parsed = new URL(url);
    return parsed.hostname ? [parsed.hostname] : [];
  } catch {
    return [];
  }
}

function inferProtocol(raw: unknown, baseUrl = ""): Provider["protocol"] {
  const str = String(raw ?? "").toLowerCase();
  const u = baseUrl.toLowerCase();
  if (str.includes("anthropic") || str.includes("claude") || u.includes("anthropic")) {
    return "anthropic";
  }
  if (str.includes("responses")) return "openai-responses";
  if (str.includes("gemini") || str.includes("google") || u.includes("googleapis")) {
    return "gemini";
  }
  if (str === "openai-chat") return "openai-chat";
  return "openai-compat";
}

function detectFormatFromData(data: unknown, fileName: string): ConcreteImportFormat | null {
  const lower = fileName.toLowerCase();
  if (data && typeof data === "object" && !Array.isArray(data)) {
    const obj = data as Record<string, unknown>;
    if (
      "OPENAI_API_KEY" in obj ||
      "auth_mode" in obj ||
      (obj.tokens && typeof obj.tokens === "object" && "access_token" in (obj.tokens as Record<string, unknown>))
    ) {
      return "codex-auth";
    }
    if (
      "openai-compatibility" in obj ||
      "claude-api-key" in obj ||
      "gemini-api-key" in obj ||
      "codex-api-key" in obj
    ) {
      return "cpa";
    }
    if (
      obj.source === "sub2api" ||
      "accounts" in obj ||
      ("platform" in obj && ("base_url" in obj || "api_key" in obj))
    ) {
      return "sub2api";
    }
    if ("baseUrl" in obj || "base_url" in obj || Array.isArray(obj.providers)) {
      return "openai-json";
    }
  }
  if (Array.isArray(data)) return "openai-json";
  if (lower.includes("auth.json") || lower.includes("codex")) return "codex-auth";
  if (lower.includes("sub2api")) return "sub2api";
  if (lower.includes("cpa") || lower.includes("cliproxy")) return "cpa";
  return null;
}

function parseCpa(data: unknown, fileName: string): ParsedProviderCandidate[] {
  const items: ParsedProviderCandidate[] = [];
  if (!data || typeof data !== "object") return items;
  const obj = data as Record<string, unknown>;

  const pushEntry = (
    name: string,
    baseUrl: string,
    rawKey: string,
    protocol: Provider["protocol"],
    idx: number,
  ) => {
    const cleanUrl = baseUrl.trim();
    if (!cleanUrl) return;
    items.push({
      tempId: `imp-cpa-${idx}-${items.length}`,
      name: name.trim() || `CPA Provider #${idx + 1}`,
      baseUrl: cleanUrl,
      apiKey: rawKey.trim(),
      apiKeyMasked: maskApiKey(rawKey),
      protocol,
      hosts: hostFromUrl(cleanUrl),
      detectedFormat: "cpa",
      sourceFileName: fileName,
    });
  };

  if (Array.isArray(obj["openai-compatibility"])) {
    obj["openai-compatibility"].forEach((entry, idx) => {
      if (!entry || typeof entry !== "object") return;
      const e = entry as Record<string, unknown>;
      const keyEntries = Array.isArray(e["api-key-entries"])
        ? (e["api-key-entries"] as Array<Record<string, unknown>>)
        : [];
      const rawKey = String(keyEntries[0]?.["api-key"] ?? e["api-key"] ?? e.apiKey ?? "");
      const baseUrl = String(e["base-url"] ?? e.baseUrl ?? "https://api.openai.com/v1");
      pushEntry(String(e.name ?? `CPA OpenAI #${idx + 1}`), baseUrl, rawKey, "openai-compat", idx);
    });
  }

  if (Array.isArray(obj["claude-api-key"])) {
    obj["claude-api-key"].forEach((entry, idx) => {
      if (!entry || typeof entry !== "object") return;
      const e = entry as Record<string, unknown>;
      const baseUrl = String(e["base-url"] ?? e.baseUrl ?? "https://api.anthropic.com");
      pushEntry(
        String(e.name ?? `CPA Claude #${idx + 1}`),
        baseUrl,
        String(e["api-key"] ?? e.apiKey ?? ""),
        "anthropic",
        idx,
      );
    });
  }

  if (Array.isArray(obj["gemini-api-key"])) {
    obj["gemini-api-key"].forEach((entry, idx) => {
      if (!entry || typeof entry !== "object") return;
      const e = entry as Record<string, unknown>;
      const baseUrl = String(
        e["base-url"] ?? e.baseUrl ?? "https://generativelanguage.googleapis.com/v1beta",
      );
      pushEntry(
        String(e.name ?? `CPA Gemini #${idx + 1}`),
        baseUrl,
        String(e["api-key"] ?? e.apiKey ?? ""),
        "gemini",
        idx,
      );
    });
  }

  return items;
}

function parseSub2Api(data: unknown, fileName: string): ParsedProviderCandidate[] {
  const list: unknown[] = Array.isArray(data)
    ? data
    : data && typeof data === "object"
      ? Array.isArray((data as Record<string, unknown>).accounts)
        ? ((data as Record<string, unknown>).accounts as unknown[])
        : Array.isArray((data as Record<string, unknown>).data)
          ? ((data as Record<string, unknown>).data as unknown[])
          : Array.isArray((data as Record<string, unknown>).providers)
            ? ((data as Record<string, unknown>).providers as unknown[])
            : [data]
      : [];

  const items: ParsedProviderCandidate[] = [];
  list.forEach((entry, idx) => {
    if (!entry || typeof entry !== "object") return;
    const e = entry as Record<string, unknown>;
    const baseUrl = String(e.base_url ?? e.baseUrl ?? e.endpoint ?? e.url ?? "").trim();
    const rawKey = String(e.api_key ?? e.apiKey ?? e.token ?? e.key ?? "").trim();
    if (!baseUrl && !rawKey) return;
    const proto = inferProtocol(e.platform ?? e.protocol ?? e.type, baseUrl);
    const resolvedUrl =
      baseUrl ||
      (proto === "anthropic"
        ? "https://api.anthropic.com"
        : proto === "gemini"
          ? "https://generativelanguage.googleapis.com/v1beta"
          : "https://api.openai.com/v1");
    const name = String(e.name ?? e.label ?? `sub2api #${idx + 1}`).trim();
    items.push({
      tempId: `imp-sub2-${idx}`,
      name,
      baseUrl: resolvedUrl,
      apiKey: rawKey,
      apiKeyMasked: maskApiKey(rawKey),
      protocol: proto,
      hosts: hostFromUrl(resolvedUrl),
      detectedFormat: "sub2api",
      sourceFileName: fileName,
    });
  });
  return items;
}

function parseCodexAuth(data: unknown, fileName: string): ParsedProviderCandidate[] {
  if (!data || typeof data !== "object" || Array.isArray(data)) return [];
  const obj = data as Record<string, unknown>;
  const tokens =
    obj.tokens && typeof obj.tokens === "object"
      ? (obj.tokens as Record<string, unknown>)
      : null;
  const rawKey = String(
    obj.OPENAI_API_KEY ??
      obj.api_key ??
      obj.apiKey ??
      tokens?.access_token ??
      tokens?.id_token ??
      "",
  ).trim();
  if (!rawKey) return [];
  const baseUrl = String(
    obj.OPENAI_BASE_URL ?? obj.base_url ?? obj.baseUrl ?? "https://api.openai.com/v1",
  ).trim();
  const accountId = tokens?.account_id ? String(tokens.account_id) : "";
  const name = accountId ? `Codex Auth (${accountId.slice(0, 14)})` : "OpenAI Codex (auth.json)";
  return [
    {
      tempId: "imp-codex-0",
      name,
      baseUrl,
      apiKey: rawKey,
      apiKeyMasked: maskApiKey(rawKey),
      protocol: "openai-responses",
      hosts: hostFromUrl(baseUrl),
      detectedFormat: "codex-auth",
      sourceFileName: fileName,
    },
  ];
}

function parseGenericJson(data: unknown, fileName: string): ParsedProviderCandidate[] {
  const list: unknown[] = Array.isArray(data)
    ? data
    : data && typeof data === "object" && Array.isArray((data as Record<string, unknown>).providers)
      ? ((data as Record<string, unknown>).providers as unknown[])
      : data && typeof data === "object"
        ? [data]
        : [];
  const items: ParsedProviderCandidate[] = [];
  list.forEach((entry, idx) => {
    if (!entry || typeof entry !== "object") return;
    const e = entry as Record<string, unknown>;
    const baseUrl = String(e.baseUrl ?? e.base_url ?? e["base-url"] ?? "").trim();
    if (!baseUrl) return;
    const rawKey = String(e.apiKey ?? e.api_key ?? e["api-key"] ?? "").trim();
    const protocol = inferProtocol(e.protocol ?? e.type, baseUrl);
    items.push({
      tempId: `imp-json-${idx}`,
      name: String(e.name ?? `Provider #${idx + 1}`).trim(),
      baseUrl,
      apiKey: rawKey,
      apiKeyMasked: maskApiKey(rawKey),
      protocol,
      hosts: hostFromUrl(baseUrl),
      detectedFormat: "openai-json",
      sourceFileName: fileName,
    });
  });
  return items;
}

export function parseProviderImportText(
  rawText: string,
  formatHint: ImportFormatId = "auto",
  fileName = "providers.json",
): ParseImportResult {
  const trimmed = rawText.trim();
  if (!trimmed) {
    return { ok: false, error: `输入或文件 ${fileName} 内容为空，无法解析 Provider 配置。` };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return {
      ok: false,
      error: `无法解析 ${fileName}：请提供合法的 JSON（支持 CPA / sub2api / Codex auth.json / 通用 Provider JSON）。`,
    };
  }
  const resolved = formatHint === "auto" ? detectFormatFromData(parsed, fileName) : formatHint;
  if (!resolved) {
    return {
      ok: false,
      error: `未能自动识别 ${fileName} 的格式，请手动选择 CPA、sub2api、Codex auth.json 或通用 JSON。`,
    };
  }
  let items: ParsedProviderCandidate[] = [];
  if (resolved === "cpa") items = parseCpa(parsed, fileName);
  else if (resolved === "sub2api") items = parseSub2Api(parsed, fileName);
  else if (resolved === "codex-auth") items = parseCodexAuth(parsed, fileName);
  else items = parseGenericJson(parsed, fileName);

  if (items.length === 0) {
    return {
      ok: false,
      error: `${fileName} 中未解析出有效的 Provider 条目（需包含 baseUrl 或凭据字段）。`,
    };
  }
  return { ok: true, format: resolved, items };
}

export function candidateToProviderPayload(candidate: ParsedProviderCandidate): Provider {
  const slug = candidate.name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "");
  return {
    id: `${slug || "provider"}-${Date.now().toString(36).slice(-4)}`,
    name: candidate.name,
    baseUrl: candidate.baseUrl,
    protocol: candidate.protocol,
    hosts: candidate.hosts,
    keyStored: false,
    enabled: true,
    health: "unknown",
    p50: 0,
    errRate: 0,
    latency: [],
    lastCheckAt: 0,
    price: [0, 0],
  };
}
