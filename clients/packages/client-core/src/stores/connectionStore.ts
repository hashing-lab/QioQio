import type { DeviceRole } from "@qioqio/protocol";
import type { SessionMode, TransportPath } from "../transport/types.js";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export type ConnectionStatus =
  | "disconnected"
  | "connecting"
  | "handshaking"
  | "connected"
  | "reconnecting"
  | "host_offline"
  | "error";

export type PairingPhase =
  | "idle"
  | "claiming"
  | "pending_approval"
  | "approved"
  | "rejected"
  | "expired"
  | "error";

export interface BannerNotice {
  kind: "info" | "warn" | "danger";
  message: string;
}

export interface ConnectionState {
  status: ConnectionStatus;
  mode: SessionMode | null;
  transportPath: TransportPath;
  baseUrl: string | null;
  hostId: string | null;
  hostName: string;
  deviceId: string | null;
  role: DeviceRole | null;
  authenticated: boolean;
  hostOnline: boolean;
  sasCode: string | null;
  reconnectAttempt: number;
  reconnectDelayMs: number | null;
  pairingPhase: PairingPhase;
  pairId: string | null;
  confirmCode: string | null;
  pairingError: string | null;
  banner: BannerNotice | null;
}

export const INITIAL_CONNECTION_STATE: ConnectionState = {
  status: "disconnected",
  mode: null,
  transportPath: "wss_relay",
  baseUrl: null,
  hostId: null,
  hostName: "QioQio Host",
  deviceId: null,
  role: null,
  authenticated: false,
  hostOnline: false,
  sasCode: null,
  reconnectAttempt: 0,
  reconnectDelayMs: null,
  pairingPhase: "idle",
  pairId: null,
  confirmCode: null,
  pairingError: null,
  banner: null,
};

export interface ConnectionStore extends ExternalStore<ConnectionState> {
  reset(): void;
  setBanner(banner: BannerNotice | null): void;
  setPairingState(patch: Partial<Pick<ConnectionState, "pairingPhase" | "pairId" | "confirmCode" | "pairingError" | "sasCode">>): void;
}

export function createConnectionStore(): ConnectionStore {
  const store = createExternalStore<ConnectionState>(INITIAL_CONNECTION_STATE);
  return {
    ...store,
    reset(): void {
      store.setState(INITIAL_CONNECTION_STATE);
    },
    setBanner(banner: BannerNotice | null): void {
      store.setState((prev) => ({ ...prev, banner }));
    },
    setPairingState(patch): void {
      store.setState((prev) => ({ ...prev, ...patch }));
    },
  };
}
