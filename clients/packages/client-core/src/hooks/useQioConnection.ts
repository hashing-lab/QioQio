import { useCallback, useSyncExternalStore } from "react";
import type { DirectPairRequest, QioClient, RelayPairRequest } from "../client/QioClient.js";
import type { ConnectionState } from "../stores/connectionStore.js";
import type { SavedSession } from "../transport/types.js";

export interface UseQioConnectionResult extends ConnectionState {
  pairWithRelay: (req: RelayPairRequest) => void;
  pairWithDirect: (req: DirectPairRequest) => Promise<void>;
  connectWithSession: (session: SavedSession) => Promise<void>;
  restoreSession: () => Promise<boolean>;
  cancelPairing: () => void;
  resetPairingError: () => void;
  disconnect: () => void;
  logout: (reason?: string) => Promise<void>;
  visibilityRestore: () => void;
  clearBanner: () => void;
}

export function useQioConnection(client: QioClient): UseQioConnectionResult {
  const state = useSyncExternalStore(
    client.connection.subscribe,
    client.connection.getState,
    client.connection.getState
  );

  const pairWithRelay = useCallback(
    (req: RelayPairRequest) => client.pairWithRelay(req),
    [client]
  );
  const pairWithDirect = useCallback(
    (req: DirectPairRequest) => client.pairWithDirect(req),
    [client]
  );
  const connectWithSession = useCallback(
    (session: SavedSession) => client.connectWithSession(session),
    [client]
  );
  const restoreSession = useCallback(() => client.restoreSession(), [client]);
  const cancelPairing = useCallback(() => client.cancelPairing(), [client]);
  const resetPairingError = useCallback(
    () =>
      client.connection.setPairingState({
        pairingPhase: "idle",
        confirmCode: null,
        pairingError: null,
      }),
    [client]
  );
  const disconnect = useCallback(() => client.disconnect(), [client]);
  const logout = useCallback((reason?: string) => client.logout(reason), [client]);
  const visibilityRestore = useCallback(() => client.visibilityRestore(), [client]);
  const clearBanner = useCallback(() => client.connection.setBanner(null), [client]);

  return {
    ...state,
    pairWithRelay,
    pairWithDirect,
    connectWithSession,
    restoreSession,
    cancelPairing,
    resetPairingError,
    disconnect,
    logout,
    visibilityRestore,
    clearBanner,
  };
}
