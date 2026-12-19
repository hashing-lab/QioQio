import { type QioClient, useQioConnection } from "@qioqio/client-core";
import { useEffect, useMemo, useState } from "react";
import { createBrowserQioClient } from "./adapters/createBrowserClient";
import {
  parseAndScrubPairingUrl,
  type ScannedPairingParams,
} from "./adapters/hashFragment";
import { DesktopShell } from "./components/desktop/DesktopShell";
import { MobileShell } from "./components/mobile/MobileShell";
import { PairingWizard } from "./components/shared/PairingWizard";
import { useDeviceLayout } from "./hooks/useDeviceLayout";

export interface AppProps {
  client?: QioClient;
  initialPairingParams?: ScannedPairingParams;
}

export function App({ client: injectedClient, initialPairingParams }: AppProps) {
  const [scannedParams] = useState<ScannedPairingParams>(
    () => initialPairingParams ?? parseAndScrubPairingUrl()
  );
  const client = useMemo(() => injectedClient ?? createBrowserQioClient(), [injectedClient]);
  const connection = useQioConnection(client);
  const { layout, cycleOverride } = useDeviceLayout();
  const [restoredChecked, setRestoredChecked] = useState(false);

  useEffect(() => {
    let active = true;
    const hasFreshQrParams = Boolean(scannedParams.pairId);
    if (hasFreshQrParams) {
      setRestoredChecked(true);
      return;
    }
    void client.restoreSession().finally(() => {
      if (active) setRestoredChecked(true);
    });
    return () => {
      active = false;
    };
  }, [client, scannedParams.pairId]);

  useEffect(() => {
    const onVisible = () => {
      if (document.visibilityState === "visible") {
        client.visibilityRestore();
      }
    };
    const onOnline = () => {
      client.visibilityRestore();
    };
    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("online", onOnline);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("online", onOnline);
    };
  }, [client]);

  if (!restoredChecked) {
    return (
      <div className="min-h-[100dvh] flex items-center justify-center bg-[var(--qio-canvas)] text-sm text-[var(--qio-secondary)]">
        Restoring QioQio companion session…
      </div>
    );
  }

  const showPairing =
    !connection.authenticated &&
    (connection.status === "disconnected" || connection.pairingPhase !== "idle");

  if (showPairing) {
    return <PairingWizard connection={connection} initialParams={scannedParams} />;
  }

  if (layout === "mobile") {
    return <MobileShell client={client} onCycleLayout={cycleOverride} />;
  }

  return <DesktopShell client={client} onCycleLayout={cycleOverride} />;
}
