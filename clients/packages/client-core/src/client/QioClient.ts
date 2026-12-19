import type {
  RemoteApprovalDecision,
  RemoteCreateThreadRequest,
  RemoteMuxClientMsg,
  RemoteMuxServerMsg,
  RemoteSearchKind,
} from "@qioqio/protocol";
import {
  type CryptoAdapter,
  type NotificationAdapter,
  type StorageAdapter,
  type TimerAdapter,
  type TransportAdapter,
  defaultTimerAdapter,
  noopNotificationAdapter,
} from "../adapters/types.js";
import { type ComposerStore, createComposerStore } from "../stores/composerStore.js";
import { type ConnectionStore, createConnectionStore } from "../stores/connectionStore.js";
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
import { handleServerMuxMessage } from "./serverMessageHandler.js";

export type { DirectPairRequest, RelayPairRequest } from "./pairingController.js";

const DEFAULT_STORAGE_KEY = "qioqio_companion_session_v2";

export interface QioClientOptions {
  transport: TransportAdapter;
  crypto: CryptoAdapter;
  storage: StorageAdapter;
  notifications?: NotificationAdapter;
  timers?: TimerAdapter;
  storageKey?: string;
  random?: () => number;
}

export class QioClient {
  readonly connection: ConnectionStore;
  readonly workspace: WorkspaceStore;
  readonly thread: ThreadStore;
  readonly composer: ComposerStore;

  private readonly transportAdapter: TransportAdapter;
  private readonly cryptoAdapter: CryptoAdapter;
  private readonly storageAdapter: StorageAdapter;
  private readonly notifications: NotificationAdapter;
  private readonly timers: TimerAdapter;
  private readonly storageKey: string;
  private readonly random?: () => number;

  private activeTransport: MuxTransportHandle | null = null;
  private activeSession: SavedSession | null = null;
  private cancelPairingFn: (() => void) | null = null;
  private reqSeq = 1;
  private readonly pendingSubReqs = new Map<string, string>();
  private readonly pendingBrowseReqs = new Set<string>();

  constructor(options: QioClientOptions) {
    this.transportAdapter = options.transport;
    this.cryptoAdapter = options.crypto;
    this.storageAdapter = options.storage;
    this.notifications = options.notifications ?? noopNotificationAdapter;
    this.timers = options.timers ?? defaultTimerAdapter;
    this.storageKey = options.storageKey ?? DEFAULT_STORAGE_KEY;
    this.random = options.random;

    this.connection = createConnectionStore();
    this.workspace = createWorkspaceStore();
    this.thread = createThreadStore();
    this.composer = createComposerStore();
  }

  private nextReqId(): string {
    return `r-${this.reqSeq++}`;
  }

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

  private async saveSession(session: SavedSession | null): Promise<void> {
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

    const callbacks = {
      onConnecting: () => {
        this.connection.setState((prev) => ({
          ...prev,
          status: "connecting",
          authenticated: false,
        }));
      },
      onHandshaking: () => {
        this.connection.setState((prev) => ({ ...prev, status: "handshaking" }));
      },
      onConnected: () => {
        this.connection.setState((prev) => ({
          ...prev,
          status: session.mode === "relay" ? "handshaking" : "connected",
          reconnectAttempt: 0,
          reconnectDelayMs: null,
        }));
      },
      onHostOnline: () => {
        this.connection.setState((prev) => ({ ...prev, hostOnline: true, banner: null }));
      },
      onHostOffline: () => {
        this.connection.setState((prev) => ({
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
        this.connection.setState((prev) => ({ ...prev, sasCode }));
      },
      onReconnecting: (attempt: number, delayMs: number, reason: string) => {
        this.connection.setState((prev) => ({
          ...prev,
          status: "reconnecting",
          authenticated: false,
          reconnectAttempt: attempt,
          reconnectDelayMs: delayMs,
          banner: { kind: "warn", message: `Reconnecting (${attempt}): ${reason}` },
        }));
      },
      onAuthRevoked: (reason: string) => {
        void this.logout(reason);
      },
      onError: (message: string) => {
        this.connection.setState((prev) => ({
          ...prev,
          banner: { kind: "danger", message },
        }));
      },
      onServerMsg: (msg: RemoteMuxServerMsg) => {
        handleServerMuxMessage(
          {
            connection: this.connection,
            workspace: this.workspace,
            thread: this.thread,
            notifications: this.notifications,
            pendingSubReqs: this.pendingSubReqs,
            pendingBrowseReqs: this.pendingBrowseReqs,
            getActiveSession: () => this.activeSession,
            saveSession: (s) => this.saveSession(s),
            refreshWorkspace: () => this.refreshWorkspace(),
            logout: (r) => this.logout(r),
          },
          msg
        );
      },
    };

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

  private stopTransport(): void {
    if (this.activeTransport) {
      this.activeTransport.close();
      this.activeTransport = null;
    }
    this.pendingSubReqs.clear();
    this.pendingBrowseReqs.clear();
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

  async refreshWorkspace(): Promise<void> {
    await Promise.all([
      this.sendMux({ type: "list_projects", req_id: this.nextReqId() }),
      this.sendMux({ type: "list_workspaces", req_id: this.nextReqId() }),
      this.sendMux({ type: "list_threads", req_id: this.nextReqId() }),
      this.sendMux({ type: "get_host_catalog", req_id: this.nextReqId() }),
    ]);
    const activeId = this.thread.getState().activeThreadId;
    if (activeId) {
      await this.subscribeThread(activeId);
    }
  }

  async browseHostDir(path?: string | null): Promise<boolean> {
    const reqId = this.nextReqId();
    this.pendingBrowseReqs.add(reqId);
    this.workspace.setDirLoading(true);
    return this.sendMux({ type: "browse_host_dir", req_id: reqId, path: path ?? null });
  }

  async searchWorkspaceEntries(
    threadId: string,
    query: string,
    kind: RemoteSearchKind = "all",
    limit = 40
  ): Promise<boolean> {
    return this.sendMux({
      type: "search_workspace_entries",
      req_id: this.nextReqId(),
      thread_id: threadId,
      query,
      kind,
      limit,
    });
  }

  async selectThread(threadId: string | null): Promise<void> {
    this.thread.setActiveThread(threadId);
    if (!threadId) {
      await this.sendMux({ type: "unsubscribe_thread" });
      return;
    }
    await this.subscribeThread(threadId);
  }

  async subscribeThread(threadId: string): Promise<boolean> {
    const reqId = this.nextReqId();
    const lastRevision = this.thread.getLastRevision(threadId);
    this.pendingSubReqs.set(reqId, threadId);
    return this.sendMux({
      type: "subscribe_thread",
      req_id: reqId,
      thread_id: threadId,
      last_revision: lastRevision,
    });
  }

  async createThread(req: RemoteCreateThreadRequest): Promise<boolean> {
    return this.sendMux({ type: "create_thread", req_id: this.nextReqId(), ...req });
  }

  async sendPrompt(threadId: string, prompt: string): Promise<boolean> {
    return this.sendMux({ type: "send_prompt", req_id: this.nextReqId(), thread_id: threadId, prompt });
  }

  async submitComposer(threadId: string): Promise<boolean> {
    const expanded = this.composer.submitDraft(threadId);
    if (!expanded) return false;
    return this.sendPrompt(threadId, expanded);
  }

  async setThreadConfig(
    threadId: string,
    config: {
      scenario?: string | null;
      work_mode?: string | null;
      model_id?: string | null;
      agent_backend?: string | null;
    }
  ): Promise<boolean> {
    return this.sendMux({
      type: "set_thread_config",
      req_id: this.nextReqId(),
      thread_id: threadId,
      ...config,
    });
  }

  async resolveApproval(
    threadId: string,
    cardId: string,
    decision: RemoteApprovalDecision
  ): Promise<boolean> {
    return this.sendMux({
      type: "resolve_approval",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      decision,
    });
  }

  async answerQuestion(
    threadId: string,
    cardId: string,
    selectedIds: string[],
    customNote = ""
  ): Promise<boolean> {
    return this.sendMux({
      type: "answer_question",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      selected_ids: selectedIds,
      custom_note: customNote,
    });
  }

  async resolvePlan(threadId: string, cardId: string, approve: boolean): Promise<boolean> {
    return this.sendMux({
      type: "resolve_plan",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      approve,
    });
  }

  async rewindThread(
    threadId: string,
    targetMessageId: string,
    revertFiles = false
  ): Promise<boolean> {
    return this.sendMux({
      type: "rewind_thread",
      req_id: this.nextReqId(),
      thread_id: threadId,
      target_message_id: targetMessageId,
      revert_files: revertFiles,
    });
  }

  async cancelTurn(threadId: string): Promise<boolean> {
    return this.sendMux({ type: "cancel_turn", req_id: this.nextReqId(), thread_id: threadId });
  }

  async compactThread(threadId: string): Promise<boolean> {
    return this.sendMux({ type: "compact_thread", req_id: this.nextReqId(), thread_id: threadId });
  }

  dispose(): void {
    this.cancelPairing();
    this.stopTransport();
  }
}
