export interface BackoffOptions {
  baseMs?: number;
  maxMs?: number;
  jitterRatio?: number;
  random?: () => number;
}

export function computeBackoffDelayMs(attempt: number, options: BackoffOptions = {}): number {
  const baseMs = options.baseMs ?? 1000;
  const maxMs = options.maxMs ?? 30_000;
  const jitterRatio = options.jitterRatio ?? 0.25;
  const rand = options.random ?? Math.random;

  const clampedAttempt = Math.max(0, Math.min(attempt, 10));
  const rawDelay = Math.min(maxMs, baseMs * 2 ** clampedAttempt);
  if (jitterRatio <= 0) {
    return Math.round(rawDelay);
  }
  const spread = rawDelay * jitterRatio;
  const offset = (rand() * 2 - 1) * spread;
  return Math.max(baseMs, Math.min(maxMs, Math.round(rawDelay + offset)));
}

export function stripTrailingSlash(url: string): string {
  let end = url.length;
  while (end > 0 && url.charAt(end - 1) === "/") {
    end -= 1;
  }
  return url.slice(0, end);
}

export function normalizeHttpBaseUrl(rawUrl: string): string {
  const trimmed = stripTrailingSlash(rawUrl.trim());
  if (trimmed.startsWith("wss://")) {
    return `https://${trimmed.slice("wss://".length)}`;
  }
  if (trimmed.startsWith("ws://")) {
    return `http://${trimmed.slice("ws://".length)}`;
  }
  if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
    return trimmed;
  }
  throw new Error(`Unsupported base URL scheme: ${rawUrl}`);
}

export function normalizeWsBaseUrl(rawUrl: string): string {
  const trimmed = stripTrailingSlash(rawUrl.trim());
  if (trimmed.startsWith("https://")) {
    return `wss://${trimmed.slice("https://".length)}`;
  }
  if (trimmed.startsWith("http://")) {
    return `ws://${trimmed.slice("http://".length)}`;
  }
  if (trimmed.startsWith("wss://") || trimmed.startsWith("ws://")) {
    return trimmed;
  }
  throw new Error(`Unsupported WS base URL scheme: ${rawUrl}`);
}
