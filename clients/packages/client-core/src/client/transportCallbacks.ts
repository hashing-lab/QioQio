import type { RemoteMuxServerMsg } from "@qioqio/protocol";
import type { NotificationAdapter } from "../adapters/types.js";
import type { ConnectionStore } from "../stores/connectionStore.js";
import type { DockStore } from "../stores/dockStore.js";
import type { SettingsStore } from "../stores/settingsStore.js";
import type { TerminalStore } from "../stores/terminalStore.js";
import type { ThreadStore } from "../stores/threadStore.js";
import type { WorkspaceStore } from "../stores/workspaceStore.js";
import type { MuxTransportCallbacks, SavedSession } from "../transport/types.js";
import { handleServerMuxMessage } from "./serverMessageHandler.js";

export interface TransportCallbackDeps {
  session: SavedSession;
  connection: ConnectionStore;
  workspace: WorkspaceStore;
  thread: ThreadStore;
  dock: DockStore;
  settings: SettingsStore;
  terminal: TerminalStore;
  notifications: NotificationAdapter;
  pendingSubReqs: Map<string, string>;
  pendingBrowseReqs: Set<string>;
  pendingTerminalOpenReqs: Map<string, string>;
  getActiveSession: () => SavedSession | null;
  saveSession: (session: SavedSession | null) => Promise<void>;
  refreshWorkspace: () => Promise<void>;
  refreshPendingApprovals: () => Promise<boolean>;
  logout: (reason?: string) => Promise<void>;
}

export function createTransportCallbacks(deps: TransportCallbackDeps): MuxTransportCallbacks {
  const { session, connection } = deps;
  return {
    onConnecting: () => {
      connection.setState((prev) => ({
        ...prev,
        status: "connecting",
        authenticated: false,
      }));
    },
    onHandshaking: () => {
      connection.setState((prev) => ({ ...prev, status: "handshaking" }));
    },
    onConnected: () => {
      connection.setState((prev) => ({
        ...prev,
        status: session.mode === "relay" ? "handshaking" : "connected",
        reconnectAttempt: 0,
        reconnectDelayMs: null,
      }));
    },
    onHostOnline: () => {
      connection.setState((prev) => ({ ...prev, hostOnline: true, banner: null }));
    },
    onHostOffline: () => {
      deps.terminal.markAllDisconnected();
      connection.setState((prev) => ({
        ...prev,
        hostOnline: false,
        authenticated: false,
        status: "host_offline",
        banner: {
          kind: "info",
          message: "Host is offline on Relay; session will resume automatically when online.",
        },
      }));
    },
    onSasCode: (sasCode: string) => {
      connection.setState((prev) => ({ ...prev, sasCode }));
    },
    onTransportPath: (transportPath) => {
      connection.setState((prev) => ({ ...prev, transportPath }));
    },
    onReconnecting: (attempt: number, delayMs: number, reason: string) => {
      deps.terminal.markAllDisconnected();
      connection.setState((prev) => ({
        ...prev,
        status: "reconnecting",
        authenticated: false,
        reconnectAttempt: attempt,
        reconnectDelayMs: delayMs,
        banner: { kind: "warn", message: `Reconnecting (${attempt}): ${reason}` },
      }));
    },
    onAuthRevoked: (reason: string) => {
      void deps.logout(reason);
    },
    onError: (message: string) => {
      connection.setState((prev) => ({
        ...prev,
        banner: { kind: "danger", message },
      }));
    },
    onServerMsg: (msg: RemoteMuxServerMsg) => {
      handleServerMuxMessage(
        {
          connection: deps.connection,
          workspace: deps.workspace,
          thread: deps.thread,
          dock: deps.dock,
          settings: deps.settings,
          terminal: deps.terminal,
          notifications: deps.notifications,
          pendingSubReqs: deps.pendingSubReqs,
          pendingBrowseReqs: deps.pendingBrowseReqs,
          pendingTerminalOpenReqs: deps.pendingTerminalOpenReqs,
          getActiveSession: deps.getActiveSession,
          saveSession: deps.saveSession,
          refreshWorkspace: deps.refreshWorkspace,
          refreshPendingApprovals: deps.refreshPendingApprovals,
          logout: deps.logout,
        },
        msg
      );
    },
  };
}
