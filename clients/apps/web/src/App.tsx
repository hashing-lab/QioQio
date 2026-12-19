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
import { QioQioCatIcon } from "./components/ui/BrandMark";
import { useDeviceLayout } from "./hooks/useDeviceLayout";
import { UiPrefsProvider, useUiPrefs } from "./hooks/useThemeAndLocale";

export interface AppProps {
  client?: QioClient;
  initialPairingParams?: ScannedPairingParams;
}

export function App(props: AppProps) {
  return (
    <UiPrefsProvider>
      <AppInner {...props} />
    </UiPrefsProvider>
  );
}

function AppInner({ client: injectedClient, initialPairingParams }: AppProps) {
  const { t } = useUiPrefs();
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
      <div className="min-h-[100dvh] flex flex-col items-center justify-center gap-3 bg-[var(--qio-canvas)] text-[var(--qio-font-sm)] text-[var(--qio-secondary)]">
        <QioQioCatIcon className="w-7 h-7 text-[var(--qio-accent)] opacity-85 animate-pulse" />
        <span>{t("Restoring QioQio companion session…", "正在恢复 QioQio 远控会话…")}</span>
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
