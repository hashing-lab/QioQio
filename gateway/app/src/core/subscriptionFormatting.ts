import type {
  SubscriptionAdapterDescriptor,
  SubscriptionAuthStatus,
  SubscriptionQuota,
  SubscriptionQuotaWindow,
} from "@/lib/api/schema";

export const SUBSCRIPTION_STATUS_META: Record<
  SubscriptionAuthStatus,
  { label: string; tone: "ok" | "warn" | "bad" | "muted" }
> = {
  active: { label: "Active", tone: "ok" },
  expiring: { label: "Expiring", tone: "warn" },
  expired: { label: "Expired", tone: "bad" },
  reauth_required: { label: "Reauth Required", tone: "bad" },
  revoked: { label: "Revoked", tone: "bad" },
  disabled: { label: "Disabled", tone: "muted" },
  pending: { label: "Pending", tone: "muted" },
  error: { label: "Error", tone: "bad" },
};

const FORBIDDEN_CONFIG_KEYS = new Set([
  "accesstoken",
  "access_token",
  "refreshtoken",
  "refresh_token",
  "idtoken",
  "id_token",
  "sessiontoken",
  "session_token",
  "clientsecret",
  "client_secret",
]);

export function toEpochMs(ts?: number): number | undefined {
  if (ts === undefined || !Number.isFinite(ts) || ts <= 0) return undefined;
  return ts < 1e12 ? Math.round(ts * 1000) : Math.round(ts);
}

export function formatSubscriptionTimestamp(ts?: number): string {
  const ms = toEpochMs(ts);
  if (ms === undefined) return "—";
  return new Date(ms).toLocaleString();
}

export function formatQuotaWindowSummary(w: SubscriptionQuotaWindow): string {
  if (w.unlimited) return `${w.name}: 无限制`;
  if (!w.known) return `${w.name}: Unknown`;
  const rem = w.remaining !== undefined ? Number(w.remaining.toFixed(2)) : undefined;
  if (w.unit === "credits") {
    return `${w.name}: ${rem !== undefined ? rem : "—"} Credits`;
  }
  if (w.unit === "requests") {
    const lim = w.limit !== undefined ? Number(w.limit.toFixed(2)) : "—";
    return `${w.name}: ${rem ?? "—"} / ${lim} req`;
  }
  if (w.unit === "percent") {
    if (rem !== undefined) {
      return `${w.name}: 剩余 ${rem}%`;
    }
    if (w.usedPercent !== undefined) {
      return `${w.name}: 已用 ${Number(w.usedPercent.toFixed(1))}%`;
    }
  }
  return `${w.name}: ${rem ?? "—"} ${w.unit}`;
}

export function formatTopLevelQuotaSummary(quota?: SubscriptionQuota): string {
  if (!quota || !quota.known) {
    if (quota?.source === "unavailable") {
      return "Unknown (官方接口不支持额度查询)";
    }
    return "Unknown";
  }
  if (quota.windows && quota.windows.length > 0) {
    return quota.windows.map(formatQuotaWindowSummary).join(" · ");
  }
  if (quota.remaining !== undefined && quota.limit !== undefined) {
    return `${Number(quota.remaining.toFixed(2))} / ${Number(quota.limit.toFixed(2))} ${quota.unit ?? ""}`.trim();
  }
  if (quota.unit === "unlimited") {
    return "无限制";
  }
  return "Unknown";
}

export function buildDefaultAdapterConfig(
  descriptor?: SubscriptionAdapterDescriptor,
): Record<string, string> {
  if (!descriptor) return {};
  const out: Record<string, string> = {};
  for (const field of descriptor.configSchema) {
    if (field.defaultValue !== undefined && field.defaultValue.trim() !== "") {
      out[field.key] = field.defaultValue;
    }
  }
  return out;
}

export function filterNonSecretConfig(
  config: Record<string, string>,
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(config)) {
    const trimmedKey = k.trim();
    const trimmedVal = v.trim();
    if (!trimmedKey || !trimmedVal) continue;
    if (FORBIDDEN_CONFIG_KEYS.has(trimmedKey.toLowerCase())) continue;
    out[trimmedKey] = trimmedVal;
  }
  return out;
}
