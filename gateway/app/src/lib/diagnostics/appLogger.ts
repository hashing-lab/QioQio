import {
  getBridge,
  isMenubarWindow,
  logFrontendEventToHost,
  type FrontendLogLevel,
} from "@/lib/api/bridge";

const RECENT_EVENT_TTL_MS = 2_000;
const RATE_WINDOW_MS = 10_000;
const MAX_EVENTS_PER_WINDOW = 40;
const MAX_DETAIL_CHARS = 3_500;

let listenersInstalled = false;
let windowEventsCount = 0;
let windowResetAt = 0;
const recentEventKeys = new Map<string, number>();

/** 脱敏诊断文本中的 Bearer Token、API Key 与桥接 capability token。 */
export function redactDiagnosticText(raw: string): string {
  let out = raw;
  const bridgeToken = getBridge().token;
  if (bridgeToken && bridgeToken.length >= 6) {
    out = out.split(bridgeToken).join("[REDACTED_TOKEN]");
  }
  out = out.replace(/Authorization\s*:\s*Bearer\s+[^\s"',;)]+/gi, "Authorization: Bearer [REDACTED]");
  out = out.replace(/Bearer\s+[^\s"',;)]+/gi, "Bearer [REDACTED]");
  out = out.replace(/\bsk-[A-Za-z0-9_-]{6,}/g, "sk-[REDACTED]");
  return out;
}

/** 将未知异常与附加上下文格式化为紧凑的单行/截断诊断字符串。 */
export function formatErrorDetail(err: unknown, extra?: Record<string, unknown>): string {
  const parts: string[] = [];
  if (err instanceof Error) {
    parts.push(`${err.name}: ${err.message}`);
    if (err.stack) parts.push(`stack=${err.stack}`);
  } else if (err !== undefined && err !== null) {
    parts.push(typeof err === "string" ? err : JSON.stringify(err));
  }
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      if (v === undefined) continue;
      const rendered = typeof v === "string" ? v : JSON.stringify(v);
      parts.push(`${k}=${rendered}`);
    }
  }
  const combined = redactDiagnosticText(parts.join(" | "));
  if (combined.length > MAX_DETAIL_CHARS) {
    return `${combined.slice(0, MAX_DETAIL_CHARS)}...[truncated]`;
  }
  return combined;
}

function shouldEmit(category: string, message: string): boolean {
  const now = Date.now();
  if (now - windowResetAt >= RATE_WINDOW_MS) {
    windowResetAt = now;
    windowEventsCount = 0;
  }
  if (windowEventsCount >= MAX_EVENTS_PER_WINDOW) {
    return false;
  }
  const key = `${category}::${message}`;
  const prev = recentEventKeys.get(key);
  if (prev !== undefined && now - prev < RECENT_EVENT_TTL_MS) {
    return false;
  }
  recentEventKeys.set(key, now);
  if (recentEventKeys.size > 120) {
    for (const [k, ts] of recentEventKeys) {
      if (now - ts >= RECENT_EVENT_TTL_MS) recentEventKeys.delete(k);
    }
  }
  windowEventsCount += 1;
  return true;
}

function emit(
  level: FrontendLogLevel,
  category: string,
  message: string,
  detail?: string,
): void {
  const safeMsg = redactDiagnosticText(message);
  if (!shouldEmit(category, safeMsg)) return;
  const safeDetail = detail ? redactDiagnosticText(detail) : undefined;
  if (level === "error") console.error(`[qioqio:${category}] ${safeMsg}`, safeDetail ?? "");
  else if (level === "warn") console.warn(`[qioqio:${category}] ${safeMsg}`, safeDetail ?? "");
  else if (level === "info") console.info(`[qioqio:${category}] ${safeMsg}`, safeDetail ?? "");
  logFrontendEventToHost(level, category, safeMsg, safeDetail);
}

export function logAppInfo(
  category: string,
  message: string,
  extra?: Record<string, unknown>,
): void {
  emit("info", category, message, extra ? formatErrorDetail(undefined, extra) : undefined);
}

export function logAppWarn(
  category: string,
  message: string,
  extra?: Record<string, unknown>,
): void {
  emit("warn", category, message, extra ? formatErrorDetail(undefined, extra) : undefined);
}

export function logAppError(
  category: string,
  err: unknown,
  extra?: Record<string, unknown>,
): void {
  const message =
    err instanceof Error
      ? `${err.name}: ${err.message}`
      : typeof err === "string"
        ? err
        : "Unexpected frontend error";
  emit("error", category, message, formatErrorDetail(err, extra));
}

/** 安装全局未捕获异常、Promise 拒绝与资源加载失败日志监听器（幂等）。 */
export function installGlobalErrorLogging(): void {
  if (listenersInstalled || typeof window === "undefined") return;
  listenersInstalled = true;

  const bridge = getBridge();
  logAppInfo("app.boot", "frontend mounted", {
    window: isMenubarWindow() ? "menubar" : "main",
    hash: window.location.hash || "#home",
    controlPort: bridge.controlPort ?? null,
    hasToken: Boolean(bridge.token),
    platform: bridge.platform ?? "web",
  });

  window.addEventListener(
    "error",
    (event: Event) => {
      if (event instanceof ErrorEvent) {
        logAppError("window.error", event.error ?? event.message, {
          filename: event.filename,
          lineno: event.lineno,
          colno: event.colno,
          hash: window.location.hash,
        });
        return;
      }
      const target = event.target as HTMLElement | null;
      if (target && target.tagName) {
        const src =
          (target as HTMLScriptElement).src || (target as HTMLLinkElement).href || "unknown";
        logAppError("resource.error", `Failed to load <${target.tagName.toLowerCase()}>`, {
          src,
          hash: window.location.hash,
        });
      }
    },
    true,
  );

  window.addEventListener("unhandledrejection", (event) => {
    logAppError("window.unhandledrejection", event.reason, {
      hash: window.location.hash,
    });
  });
}
