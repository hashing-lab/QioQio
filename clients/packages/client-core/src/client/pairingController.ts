import type { DeviceRole } from "@qioqio/protocol";
import type { CryptoAdapter, TimerAdapter, TransportAdapter } from "../adapters/types.js";
import type { ConnectionStore } from "../stores/connectionStore.js";
import { claimDirectPairing, pollDirectPairing } from "../transport/directWsTicketTransport.js";
import { startRelayPairingSession } from "../transport/relayE2eeTransport.js";
import type { SavedSession } from "../transport/types.js";

export interface RelayPairRequest {
  baseUrl: string;
  hostId: string;
  pairId: string;
  bootstrapSecretHex: string;
  deviceName: string;
  requestedRole: DeviceRole;
}

export interface DirectPairRequest {
  baseUrl: string;
  pairId: string;
  deviceName: string;
  requestedRole: DeviceRole;
}

export interface PairingDeps {
  connection: ConnectionStore;
  transport: TransportAdapter;
  crypto: CryptoAdapter;
  timers: TimerAdapter;
  onApproved: (session: SavedSession) => Promise<void>;
}

export function launchRelayPairing(deps: PairingDeps, req: RelayPairRequest): () => void {
  deps.connection.setState((prev) => ({
    ...prev,
    mode: "relay",
    baseUrl: req.baseUrl,
    hostId: req.hostId,
    pairId: req.pairId,
    pairingPhase: "claiming",
    confirmCode: null,
    sasCode: null,
    pairingError: null,
    banner: null,
  }));

  return startRelayPairingSession({
    baseUrl: req.baseUrl,
    hostId: req.hostId,
    pairId: req.pairId,
    bootstrapSecretHex: req.bootstrapSecretHex,
    deviceName: req.deviceName,
    requestedRole: req.requestedRole,
    transport: deps.transport,
    crypto: deps.crypto,
    timers: deps.timers,
    callbacks: {
      onStatus: (message) => {
        deps.connection.setBanner({ kind: "info", message });
      },
      onHostOffline: () => {
        deps.connection.setState((prev) => ({
          ...prev,
          hostOnline: false,
          pairingError: "Host is offline on Relay",
        }));
      },
      onSasCode: (sasCode) => {
        deps.connection.setPairingState({ sasCode });
      },
      onPairClaimed: (confirmCode) => {
        deps.connection.setPairingState({
          pairingPhase: "pending_approval",
          confirmCode,
          pairingError: null,
        });
      },
      onOutcome: (outcome) => {
        if (outcome.status === "approved") {
          deps.connection.setPairingState({ pairingPhase: "approved", pairingError: null });
          void deps.onApproved({
            mode: "relay",
            baseUrl: req.baseUrl,
            hostId: req.hostId,
            deviceId: outcome.device_id,
            deviceToken: outcome.device_token,
            role: outcome.role,
          });
        } else if (outcome.status === "rejected" || outcome.status === "expired") {
          deps.connection.setPairingState({
            pairingPhase: outcome.status,
            pairingError:
              outcome.status === "rejected"
                ? "Pairing rejected by host"
                : "Pairing challenge expired",
          });
        }
      },
      onError: (message) => {
        deps.connection.setPairingState({
          pairingPhase: "error",
          pairingError: message,
        });
      },
    },
  });
}

export async function launchDirectPairing(
  deps: PairingDeps,
  req: DirectPairRequest
): Promise<() => void> {
  deps.connection.setState((prev) => ({
    ...prev,
    mode: "direct",
    baseUrl: req.baseUrl,
    pairId: req.pairId,
    pairingPhase: "claiming",
    confirmCode: null,
    sasCode: null,
    pairingError: null,
    banner: null,
  }));

  try {
    const claim = await claimDirectPairing(
      deps.transport,
      req.baseUrl,
      req.pairId,
      req.deviceName,
      req.requestedRole
    );
    deps.connection.setPairingState({
      pairingPhase: "pending_approval",
      pairId: claim.pairId,
      confirmCode: claim.confirmCode,
    });

    let stopped = false;
    const timerId = deps.timers.setInterval(async () => {
      if (stopped) return;
      try {
        const outcome = await pollDirectPairing(
          deps.transport,
          req.baseUrl,
          claim.pairId,
          claim.pollSecret
        );
        if (stopped) return;
        if (outcome.status === "approved") {
          stopped = true;
          deps.timers.clearInterval(timerId);
          deps.connection.setPairingState({ pairingPhase: "approved", pairingError: null });
          await deps.onApproved({
            mode: "direct",
            baseUrl: req.baseUrl,
            deviceId: outcome.device_id,
            deviceToken: outcome.device_token,
            role: outcome.role,
          });
        } else if (outcome.status === "rejected" || outcome.status === "expired") {
          stopped = true;
          deps.timers.clearInterval(timerId);
          deps.connection.setPairingState({
            pairingPhase: outcome.status,
            pairingError:
              outcome.status === "rejected"
                ? "Pairing rejected by host"
                : "Pairing challenge expired",
          });
        }
      } catch (err) {
        stopped = true;
        deps.timers.clearInterval(timerId);
        deps.connection.setPairingState({
          pairingPhase: "error",
          pairingError: err instanceof Error ? err.message : String(err),
        });
      }
    }, 1200);

    return () => {
      stopped = true;
      deps.timers.clearInterval(timerId);
    };
  } catch (err) {
    deps.connection.setPairingState({
      pairingPhase: "error",
      pairingError: err instanceof Error ? err.message : String(err),
    });
    return () => {};
  }
}
