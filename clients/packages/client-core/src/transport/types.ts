import type {
  DeviceRole,
  PairPollOutcome,
  RemoteMuxClientMsg,
  RemoteMuxServerMsg,
} from "@qioqio/protocol";

export type SessionMode = "relay" | "direct";
export type TransportPath = "lan_direct" | "wss_relay" | "p2p_stun" | "turn_relay";

export interface SavedSession {
  mode: SessionMode;
  baseUrl: string;
  hostId?: string;
  hostName?: string;
  deviceId: string;
  deviceToken: string;
  role: DeviceRole;
}

export interface MuxTransportCallbacks {
  onConnecting?: () => void;
  onHandshaking?: () => void;
  onConnected?: () => void;
  onHostOnline?: () => void;
  onHostOffline?: () => void;
  onSasCode?: (sasCode: string) => void;
  onTransportPath?: (path: TransportPath) => void;
  onReconnecting?: (attempt: number, delayMs: number, reason: string) => void;
  onAuthRevoked?: (reason: string) => void;
  onError?: (message: string) => void;
  onServerMsg: (msg: RemoteMuxServerMsg) => void;
}

export interface RelayPairCallbacks {
  onStatus?: (message: string) => void;
  onHostOffline?: () => void;
  onSasCode?: (sasCode: string) => void;
  onPairClaimed?: (confirmCode: string, pollSecret: string) => void;
  onOutcome: (outcome: PairPollOutcome) => void;
  onError: (message: string) => void;
}

export interface MuxTransportHandle {
  sendMux(msg: RemoteMuxClientMsg): Promise<boolean>;
  reconnectNow(): void;
  close(): void;
  isConnected(): boolean;
}
