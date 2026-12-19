import type { RemoteMuxClientMsg } from "@qioqio/protocol";
import {
  type CryptoAdapter,
  type NotificationAdapter,
  type StorageAdapter,
  type TimerAdapter,
  type TransportAdapter,
  type WebRtcAdapter,
  defaultTimerAdapter,
  noopNotificationAdapter,
} from "../adapters/types.js";
import { type ComposerStore, createComposerStore } from "../stores/composerStore.js";
import { type ConnectionStore, createConnectionStore } from "../stores/connectionStore.js";
import { type DockStore, createDockStore } from "../stores/dockStore.js";
import { type SettingsStore, createSettingsStore } from "../stores/settingsStore.js";
import { type TerminalStore, createTerminalStore } from "../stores/terminalStore.js";
import { type ThreadStore, createThreadStore } from "../stores/threadStore.js";
import { type WorkspaceStore, createWorkspaceStore } from "../stores/workspaceStore.js";
import { DirectWsTicketTransport } from "../transport/directWsTicketTransport.js";
import { RelayE2eeTransport } from "../transport/relayE2eeTransport.js";
import type { MuxTransportHandle, SavedSession } from "../transport/types.js";
import {
  type DirectPairRequest,
  type RelayPairRequest,
  launchDirectPairing,
  launchRelayPairing,
} from "./pairingController.js";
import { createTransportCallbacks } from "./transportCallbacks.js";

export type { DirectPairRequest, RelayPairRequest } from "./pairingController.js";

const DEFAULT_STORAGE_KEY = "qioqio_companion_session_v2";

export interface QioClientOptions {
  transport: TransportAdapter;
  crypto: CryptoAdapter;
  storage: StorageAdapter;
  webrtc?: WebRtcAdapter;
  notifications?: NotificationAdapter;
  timers?: TimerAdapter;
  storageKey?: string;
  random?: () => number;
}

export abstract class QioClientBase {
  readonly connection: ConnectionStore;
  readonly workspace: WorkspaceStore;
  readonly thread: ThreadStore;
  readonly composer: ComposerStore;
  readonly dock: DockStore;
  readonly settings: SettingsStore;
  readonly terminal: TerminalStore;

  protected readonly transportAdapter: TransportAdapter;
  protected readonly cryptoAdapter: CryptoAdapter;
  protected readonly storageAdapter: StorageAdapter;
  protected readonly webrtcAdapter?: WebRtcAdapter;
  protected readonly notifications: NotificationAdapter;
  protected readonly timers: TimerAdapter;
  protected readonly storageKey: string;
  protected readonly random?: () => number;

  protected activeTransport: MuxTransportHandle | null = null;
  protected activeSession: SavedSession | null = null;
  protected cancelPairingFn: (() => void) | null = null;
  protected reqSeq = 1;
  protected readonly pendingSubReqs = new Map<string, string>();
  protected readonly pendingBrowseReqs = new Set<string>();
  protected readonly pendingTerminalOpenReqs = new Map<string, string>();

  constructor(options: QioClientOptions) {
    this.transportAdapter = options.transport;
    this.cryptoAdapter = options.crypto;
    this.storageAdapter = options.storage;
    this.webrtcAdapter = options.webrtc;
    this.notifications = options.notifications ?? noopNotificationAdapter;
    this.timers = options.timers ?? defaultTimerAdapter;
    this.storageKey = options.storageKey ?? DEFAULT_STORAGE_KEY;
    this.random = options.random;

    this.connection = createConnectionStore();
    this.workspace = createWorkspaceStore();
    this.thread = createThreadStore();
    this.composer = createComposerStore();
    this.dock = createDockStore();
    this.settings = createSettingsStore();
    this.terminal = createTerminalStore();
  }

  protected nextReqId(): string {
    return `r-${this.reqSeq++}`;
  }

  abstract refreshWorkspace(): Promise<void>;
  abstract refreshPendingApprovals(): Promise<boolean>;

  async restoreSession(): Promise<boolean> {
    try {
      const raw = await this.storageAdapter.getItem(this.storageKey);
      if (!raw) return false;
      const parsed = JSON.parse(raw) as Partial<SavedSession>;
      if (
        (parsed.mode !== "relay" && parsed.mode !== "direct") ||
        !parsed.baseUrl ||
        !parsed.deviceId ||
        !parsed.deviceToken ||
        !parsed.role
      ) {
        return false;
      }
      await this.connectWithSession(parsed as SavedSession);
      return true;
    } catch {
      return false;
    }
  }

  protected async saveSession(session: SavedSession | null): Promise<void> {
    this.activeSession = session;
    if (!session) {
      await this.storageAdapter.removeItem(this.storageKey);
    } else {
      await this.storageAdapter.setItem(this.storageKey, JSON.stringify(session));
    }
  }

  cancelPairing(): void {
    if (this.cancelPairingFn) {
      this.cancelPairingFn();
      this.cancelPairingFn = null;
    }
    this.connection.setPairingState({
      pairingPhase: "idle",
      confirmCode: null,
      sasCode: null,
      pairingError: null,
    });
  }

  pairWithRelay(req: RelayPairRequest): void {
    this.cancelPairing();
    this.stopTransport();
    this.cancelPairingFn = launchRelayPairing(
      {
        connection: this.connection,
        transport: this.transportAdapter,
        crypto: this.cryptoAdapter,
        timers: this.timers,
        onApproved: async (session) => {
          this.cancelPairingFn = null;
          await this.connectWithSession(session);
        },
      },
      req
    );
  }

  async pairWithDirect(req: DirectPairRequest): Promise<void> {
    this.cancelPairing();
    this.stopTransport();
    this.cancelPairingFn = await launchDirectPairing(
      {
        connection: this.connection,
        transport: this.transportAdapter,
        crypto: this.cryptoAdapter,
        timers: this.timers,
        onApproved: async (session) => {
          this.cancelPairingFn = null;
          await this.connectWithSession(session);
        },
      },
      req
    );
  }

  async connectWithSession(session: SavedSession): Promise<void> {
    this.cancelPairing();
    this.stopTransport();
    await this.saveSession(session);

    this.connection.setState((prev) => ({
      ...prev,
      status: "connecting",
      mode: session.mode,
      transportPath: session.mode === "direct" ? "lan_direct" : "wss_relay",
      baseUrl: session.baseUrl,
      hostId: session.hostId ?? null,
      hostName: session.hostName ?? prev.hostName,
      deviceId: session.deviceId,
      role: session.role,
      authenticated: false,
      reconnectAttempt: 0,
      reconnectDelayMs: null,
      banner: null,
    }));

    const callbacks = createTransportCallbacks({
      session,
      connection: this.connection,
      workspace: this.workspace,
      thread: this.thread,
      dock: this.dock,
      settings: this.settings,
      terminal: this.terminal,
      notifications: this.notifications,
      pendingSubReqs: this.pendingSubReqs,
      pendingBrowseReqs: this.pendingBrowseReqs,
      pendingTerminalOpenReqs: this.pendingTerminalOpenReqs,
      getActiveSession: () => this.activeSession,
      saveSession: (s) => this.saveSession(s),
      refreshWorkspace: () => this.refreshWorkspace(),
      refreshPendingApprovals: () => this.refreshPendingApprovals(),
      logout: (r) => this.logout(r),
    });

    if (session.mode === "relay") {
      if (!session.hostId) {
        throw new Error("Relay session requires hostId");
      }
      const relayTransport = new RelayE2eeTransport({
        baseUrl: session.baseUrl,
        hostId: session.hostId,
        deviceId: session.deviceId,
        deviceToken: session.deviceToken,
        transport: this.transportAdapter,
        crypto: this.cryptoAdapter,
        webrtc: this.webrtcAdapter,
        timers: this.timers,
        random: this.random,
        callbacks,
      });
      this.activeTransport = relayTransport;
      relayTransport.start();
    } else {
      const directTransport = new DirectWsTicketTransport({
        baseUrl: session.baseUrl,
        deviceToken: session.deviceToken,
        transport: this.transportAdapter,
        timers: this.timers,
        random: this.random,
        callbacks,
      });
      this.activeTransport = directTransport;
      directTransport.start();
    }
  }

  protected stopTransport(): void {
    if (this.activeTransport) {
      this.activeTransport.close();
      this.activeTransport = null;
    }
    this.pendingSubReqs.clear();
    this.pendingBrowseReqs.clear();
    this.pendingTerminalOpenReqs.clear();
    this.terminal.markAllDisconnected();
  }

  disconnect(): void {
    this.cancelPairing();
    this.stopTransport();
    this.connection.setState((prev) => ({
      ...prev,
      status: "disconnected",
      authenticated: false,
    }));
  }

  async logout(reason?: string): Promise<void> {
    this.cancelPairing();
    this.stopTransport();
    await this.saveSession(null);
    this.workspace.reset();
    this.thread.reset();
    this.dock.reset();
    this.settings.reset();
    this.terminal.reset();
    this.connection.reset();
    if (reason) {
      this.connection.setBanner({ kind: "danger", message: reason });
    }
  }

  visibilityRestore(): void {
    if (this.activeSession && this.activeTransport && !this.activeTransport.isConnected()) {
      this.activeTransport.reconnectNow();
    }
  }

  async sendMux(msg: RemoteMuxClientMsg): Promise<boolean> {
    if (!this.activeTransport) return false;
    return this.activeTransport.sendMux(msg);
  }

  dispose(): void {
    this.cancelPairing();
    this.stopTransport();
  }
}
