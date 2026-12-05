import type { Provider } from "@/data/types";
import type { CapabilityUpdateItem } from "@/lib/capabilities/types";
import { isMenubarWindow } from "@/lib/api/bridge";

export const DISMISSED_NOTICES_STORAGE_KEY = "qioqio-dismissed-notices-v1";
const MAX_ENTRIES_PER_BUCKET = 500;

export type DismissedNoticesState = {
  /** key = `${targetKind}:${targetId}`, value = remoteHash || remoteVersion || "available" */
  updates: Record<string, string>;
  /** key = requestLog.id, value = dismissedAt ms */
  errors: Record<string, number>;
  /** key = diagEvent.id, value = dismissedAt ms */
  incidents: Record<string, number>;
  /** key = provider.id, value = `${lastCheckAt || 0}:${lastError || "down"}` */
  providers: Record<string, string>;
};

export function emptyDismissedNotices(): DismissedNoticesState {
  return {
    updates: {},
    errors: {},
    incidents: {},
    providers: {},
  };
}

function capRecord<T>(rec: Record<string, T>): Record<string, T> {
  const keys = Object.keys(rec);
  if (keys.length <= MAX_ENTRIES_PER_BUCKET) return rec;
  const keep = keys.slice(keys.length - MAX_ENTRIES_PER_BUCKET);
  const out: Record<string, T> = {};
  for (const k of keep) {
    out[k] = rec[k];
  }
  return out;
}

export function capabilityUpdateKey(
  item: Pick<CapabilityUpdateItem, "targetKind" | "targetId">,
): string {
  return `${item.targetKind}:${item.targetId}`;
}

export function capabilityUpdateFingerprint(
  item: Pick<CapabilityUpdateItem, "remoteHash" | "remoteVersion">,
): string {
  return item.remoteHash?.trim() || item.remoteVersion?.trim() || "available";
}

export function isCapabilityUpdateDismissed(
  state: DismissedNoticesState,
  item: Pick<CapabilityUpdateItem, "targetKind" | "targetId" | "remoteHash" | "remoteVersion">,
): boolean {
  const dismissedFp = state.updates[capabilityUpdateKey(item)];
  if (!dismissedFp) return false;
  return dismissedFp === capabilityUpdateFingerprint(item);
}

export function providerAlertFingerprint(
  p: Pick<Provider, "lastCheckAt" | "lastError">,
): string {
  return `${p.lastCheckAt || 0}:${p.lastError?.trim() || "down"}`;
}

export function isProviderAlertDismissed(
  state: DismissedNoticesState,
  p: Pick<Provider, "id" | "lastCheckAt" | "lastError">,
): boolean {
  const dismissedFp = state.providers[p.id];
  if (!dismissedFp) return false;
  return dismissedFp === providerAlertFingerprint(p);
}

export function isErrorRequestDismissed(state: DismissedNoticesState, reqId: string): boolean {
  return Boolean(state.errors[reqId]);
}

export function isIncidentDismissed(state: DismissedNoticesState, eventId: string): boolean {
  return Boolean(state.incidents[eventId]);
}

export function dismissUpdatesInState(
  state: DismissedNoticesState,
  items: Pick<CapabilityUpdateItem, "targetKind" | "targetId" | "remoteHash" | "remoteVersion">[],
): DismissedNoticesState {
  if (items.length === 0) return state;
  const updates = { ...state.updates };
  for (const item of items) {
    updates[capabilityUpdateKey(item)] = capabilityUpdateFingerprint(item);
  }
  return { ...state, updates: capRecord(updates) };
}

export function restoreUpdatesInState(
  state: DismissedNoticesState,
  items: Pick<CapabilityUpdateItem, "targetKind" | "targetId">[],
): DismissedNoticesState {
  if (items.length === 0) return state;
  const updates = { ...state.updates };
  let changed = false;
  for (const item of items) {
    const key = capabilityUpdateKey(item);
    if (key in updates) {
      delete updates[key];
      changed = true;
    }
  }
  return changed ? { ...state, updates } : state;
}

export function dismissIdsInState(
  state: DismissedNoticesState,
  bucket: "errors" | "incidents",
  ids: string[],
  now = Date.now(),
): DismissedNoticesState {
  if (ids.length === 0) return state;
  const nextBucket = { ...state[bucket] };
  for (const id of ids) {
    if (id) nextBucket[id] = now;
  }
  return { ...state, [bucket]: capRecord(nextBucket) };
}

export function restoreIdsInState(
  state: DismissedNoticesState,
  bucket: "errors" | "incidents",
  ids: string[],
): DismissedNoticesState {
  if (ids.length === 0) return state;
  const nextBucket = { ...state[bucket] };
  let changed = false;
  for (const id of ids) {
    if (id in nextBucket) {
      delete nextBucket[id];
      changed = true;
    }
  }
  return changed ? { ...state, [bucket]: nextBucket } : state;
}

export function dismissProvidersInState(
  state: DismissedNoticesState,
  providers: Pick<Provider, "id" | "lastCheckAt" | "lastError">[],
): DismissedNoticesState {
  if (providers.length === 0) return state;
  const next = { ...state.providers };
  for (const p of providers) {
    next[p.id] = providerAlertFingerprint(p);
  }
  return { ...state, providers: capRecord(next) };
}

export function restoreProvidersInState(
  state: DismissedNoticesState,
  providerIds: string[],
): DismissedNoticesState {
  if (providerIds.length === 0) return state;
  const next = { ...state.providers };
  let changed = false;
  for (const id of providerIds) {
    if (id in next) {
      delete next[id];
      changed = true;
    }
  }
  return changed ? { ...state, providers: next } : state;
}

function sanitizeStringRecord(raw: unknown): Record<string, string> {
  if (!raw || typeof raw !== "object") return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw)) {
    if (typeof v === "string" && v.length > 0) {
      out[k] = v;
    }
  }
  return capRecord(out);
}

function sanitizeNumberRecord(raw: unknown): Record<string, number> {
  if (!raw || typeof raw !== "object") return {};
  const out: Record<string, number> = {};
  for (const [k, v] of Object.entries(raw)) {
    if (typeof v === "number" && Number.isFinite(v)) {
      out[k] = v;
    }
  }
  return capRecord(out);
}

export function loadDismissedNotices(): DismissedNoticesState {
  const empty = emptyDismissedNotices();
  if (typeof window === "undefined") return empty;
  try {
    const raw = window.localStorage?.getItem(DISMISSED_NOTICES_STORAGE_KEY);
    if (!raw) return empty;
    const parsed = JSON.parse(raw) as Partial<DismissedNoticesState> | null;
    if (!parsed || typeof parsed !== "object") return empty;
    return {
      updates: sanitizeStringRecord(parsed.updates),
      errors: sanitizeNumberRecord(parsed.errors),
      incidents: sanitizeNumberRecord(parsed.incidents),
      providers: sanitizeStringRecord(parsed.providers),
    };
  } catch {
    return empty;
  }
}

export function saveDismissedNotices(state: DismissedNoticesState): void {
  if (typeof window === "undefined" || isMenubarWindow()) return;
  try {
    window.localStorage?.setItem(DISMISSED_NOTICES_STORAGE_KEY, JSON.stringify(state));
  } catch {
    /* ignore quota errors */
  }
}
