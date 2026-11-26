/**
 * Control API 安全桥（docs/implementation/00-port-map.md §4）。
 *
 * WebView 前端禁止直连无认证的 127.0.0.1:18082：
 * - Tauri 宿主进程读取 0600 的本地 capability token 后，通过 `window.__QIOQIO_BRIDGE__`
 *   注入 `{ controlPort, token }`（token 只存在于内存，绝不写入 localStorage/日志）；
 * - 本文件把注入点收敛为唯一入口 `getBridge()`，API client / SSE 通道一律经它取参数；
 * - 纯浏览器开发（无桥）时 token 为空，daemon 按 00-port-map §4 只放行 GET /api/health。
 */

import { DEFAULT_PORTS } from "./schema";

export type BridgeFetch = (
  input: { url: string; init: RequestInit },
) => Promise<Response>;

export type BridgeEventStreamFactory = (args: {
  url: string;
  lastEventId?: string;
  signal: AbortSignal;
}) => Promise<ReadableStream<Uint8Array>>;

export type BridgeConfig = {
  /** Control API 端口；默认镜像 00-port-map.md §1 的 18082。 */
  controlPort?: number;
  /** 宿主注入的短期 capability token；只进内存。 */
  token?: string;
  /** 宿主操作系统标识（由 Tauri initialization_script 注入，如 "macos"）。 */
  platform?: string;
  /** 是否启用 macOS 原生 Overlay Titlebar（由宿主注入，非 macOS/浏览器为 false）。 */
  overlayTitlebar?: boolean;
  /** 完整 origin 覆盖（测试用）。 */
  baseUrl?: string;
  /** 自定义传输（UDS 桥 / Tauri command 转发）；默认 loopback fetch。 */
  fetch?: BridgeFetch;
  /** 自定义 SSE 传输；默认带 Authorization 头的 fetch 流解析。 */
  eventStream?: BridgeEventStreamFactory;
};

declare global {
  interface Window {
    __QIOQIO_BRIDGE__?: BridgeConfig;
  }
}

export type HostAppInfo = {
  name: string;
  version: string;
  gitSha: string;
  buildId: string;
  buildProfile: string;
  apiRevision: number;
  controlPort: number;
  hasToken: boolean;
  appHomeDir: string;
  logFilePath?: string;
};

export type FrontendLogLevel = "debug" | "info" | "warn" | "error";

export function logFrontendEventToHost(
  level: FrontendLogLevel,
  category: string,
  message: string,
  detail?: string,
): void {
  if (!hasTauriRuntime()) return;
  void import("@tauri-apps/api/core")
    .then(({ invoke }) =>
      invoke("log_frontend_event", {
        level,
        category,
        message,
        detail: detail ?? null,
      }),
    )
    .catch(() => undefined);
}

export function hasTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function getBridge(): BridgeConfig {
  return (typeof window !== "undefined" && window.__QIOQIO_BRIDGE__) || {};
}

export async function refreshBridgeFromHost(): Promise<boolean> {
  if (!hasTauriRuntime()) return false;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    const next = await invoke<{
      controlPort: number;
      token: string;
      platform: string;
      overlayTitlebar: boolean;
    }>("refresh_bridge");
    if (typeof window !== "undefined" && next && typeof next.controlPort === "number") {
      window.__QIOQIO_BRIDGE__ = Object.assign(window.__QIOQIO_BRIDGE__ || {}, next);
      return true;
    }
  } catch {
    /* ignore when running outside Tauri */
  }
  return false;
}

export async function fetchAppInfoFromHost(): Promise<HostAppInfo | null> {
  if (!hasTauriRuntime()) return null;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    return await invoke<HostAppInfo>("app_info");
  } catch {
    return null;
  }
}

export async function showMainWindowFromHost(page?: string): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("show_main_window", { page: page ?? null });
  } catch {
    /* ignore */
  }
}

export async function hideMenubarPopoverFromHost(): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("hide_menubar_popover");
  } catch {
    /* ignore */
  }
}

export async function resizeMenubarPopoverFromHost(height: number): Promise<void> {
  if (!hasTauriRuntime() || !Number.isFinite(height)) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("resize_menubar_popover", { height });
  } catch {
    /* ignore */
  }
}

export async function setTrayVisibleFromHost(visible: boolean): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("set_tray_visible", { visible });
  } catch {
    /* ignore */
  }
}

export type TrayMode = "active" | "sleeping" | "alert" | "connecting";

export function isMenubarWindow(): boolean {
  const search = typeof window !== "undefined" ? window.location?.search : undefined;
  if (!search) return false;
  return new URLSearchParams(search).get("window") === "menubar";
}

export async function updateTrayTooltipFromHost(tooltip: string): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("update_tray_tooltip", { tooltip });
  } catch {
    /* ignore */
  }
}

export async function syncTrayStateFromHost(
  mode: TrayMode,
  reduceMotion: boolean,
): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("tray_sync_state", { mode, reduceMotion });
  } catch {
    /* ignore */
  }
}

export async function notifyTrayTrafficFromHost(): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("tray_notify_traffic");
  } catch {
    /* ignore */
  }
}

export async function notifyTrayEventFromHost(kind: string): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("tray_notify_event", { kind });
  } catch {
    /* ignore */
  }
}

export type LocalRecoverySnapshot = {
  exists: boolean;
  phase?: string;
  active: boolean;
  ownerAlive: boolean;
  staleReason: string;
  services: string[];
  conflictingServices: string[];
  externalChange: boolean;
  helperAvailable: boolean;
  journalPath: string;
};

export type LocalEmergencyRestoreResult = {
  status: "restored" | "already_clean" | "conflict" | "owner_alive" | "failed";
  recovered: boolean;
  externalChange: boolean;
  proxyRestored: boolean;
  phase?: string;
  reason: string;
  detail: string;
  restoredServices: string[];
  conflictingServices: string[];
  errors: string[];
};

export async function inspectLocalProxyRecoveryFromHost(): Promise<LocalRecoverySnapshot | null> {
  if (!hasTauriRuntime()) return null;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    return await invoke<LocalRecoverySnapshot>("inspect_local_proxy_recovery");
  } catch {
    return null;
  }
}

export async function emergencyRestoreProxyLocalFromHost(
  force: boolean,
): Promise<LocalEmergencyRestoreResult> {
  if (!hasTauriRuntime()) {
    return {
      status: "failed",
      recovered: false,
      externalChange: false,
      proxyRestored: false,
      reason: "no_tauri_host",
      detail: "当前运行在浏览器预览模式，请通过命令行 `qioqio recover` 执行独立恢复。",
      restoredServices: [],
      conflictingServices: [],
      errors: ["no tauri host"],
    };
  }
  const { invoke } = await import("@tauri-apps/api/core");
  return await invoke<LocalEmergencyRestoreResult>("emergency_restore_proxy_local", { force });
}

export type DaemonRestartResult = {
  ok: boolean;
  method: string;
  detail: string;
};

export async function restartDaemonFromHost(): Promise<DaemonRestartResult> {
  if (!hasTauriRuntime()) {
    return {
      ok: false,
      method: "no_tauri_host",
      detail: "当前运行在浏览器预览模式，请通过 launchctl 或 ./packaging/dev-stack.sh restart 重启 Daemon。",
    };
  }
  const { invoke } = await import("@tauri-apps/api/core");
  return await invoke<DaemonRestartResult>("restart_daemon");
}

/**
 * 短轮询等待 launchd 拉起新 daemon 并刷新端口/token 桥接参数。
 */
export async function awaitDaemonReconnect(
  probeHealth: () => Promise<unknown>,
  attempts = 8,
  intervalMs = 600,
): Promise<boolean> {
  await new Promise((resolve) => setTimeout(resolve, 350));
  for (let i = 0; i < attempts; i += 1) {
    await refreshBridgeFromHost();
    try {
      await probeHealth();
      return true;
    } catch {
      if (i + 1 < attempts) {
        await new Promise((resolve) => setTimeout(resolve, intervalMs));
      }
    }
  }
  return false;
}

export async function quitAppFromHost(): Promise<void> {
  if (!hasTauriRuntime()) return;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("quit_app");
  } catch {
    /* ignore */
  }
}

export type PickedAgentPath = {
  cancelled: boolean;
  path?: string;
  name?: string;
  kind?: "app" | "cli";
  bundleId?: string;
  error?: string;
};

export async function pickAgentPathFromHost(kind?: "app" | "cli"): Promise<PickedAgentPath> {
  if (!hasTauriRuntime()) {
    return {
      cancelled: false,
      error: "当前运行在浏览器预览模式，请手动填写路径或改用内置模板。",
    };
  }
  const { invoke } = await import("@tauri-apps/api/core");
  return await invoke<PickedAgentPath>("pick_agent_path", { kind: kind ?? null });
}

export async function pickWorkspaceDirectoryFromHost(): Promise<string | null> {
  if (!hasTauriRuntime()) {
    return null;
  }
  const { invoke } = await import("@tauri-apps/api/core");
  return await invoke<string | null>("pick_workspace_directory");
}

export function controlOrigin(): string {
  const b = getBridge();
  if (b.baseUrl) return b.baseUrl.replace(/\/$/, "");
  return `http://127.0.0.1:${b.controlPort ?? DEFAULT_PORTS.control}`;
}

/** 组装一次 loopback 请求；token 以 Authorization: Bearer 附加（有桥时）。 */
export function buildRequest(path: string, init: RequestInit): { url: string; init: RequestInit } {
  const b = getBridge();
  // 已经是绝对 URL（如 SSE 通道传入完整地址）时不再拼接 origin，避免双重前缀。
  const url = /^https?:\/\//i.test(path)
    ? path
    : `${controlOrigin()}${path.startsWith("/") ? path : `/${path}`}`;
  const headers = new Headers(init.headers || {});
  if (b.token) headers.set("Authorization", `Bearer ${b.token}`);
  else headers.delete("Authorization");
  return { url, init: { ...init, headers } };
}

export function eventStreamFactory(): BridgeEventStreamFactory {
  const custom = getBridge().eventStream;
  if (custom) return custom;
  return async ({ url, lastEventId, signal }) => {
    const { url: finalUrl, init } = buildRequest(url, {
      method: "GET",
      headers: {
        Accept: "text/event-stream",
        // 断线续传（00-api-contract.md §3.12）。
        ...(lastEventId ? { "Last-Event-ID": lastEventId } : {}),
        // EventSource 无法携带鉴权头，因此用 fetch 流手动解析 SSE。
        // 注意：只带 CORS safelisted 头（Accept），避免触发 preflight——
        // daemon 未放行 Cache-Control 时 preflight 失败会导致 SSE 永远连不上。
      },
      signal,
    });
    const res = await fetch(finalUrl, init);
    if (!res.ok || !res.body) {
      throw new Error(`event stream HTTP ${res.status}`);
    }
    return res.body;
  };
}
