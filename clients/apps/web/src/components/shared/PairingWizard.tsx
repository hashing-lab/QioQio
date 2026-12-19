import type { DeviceRole } from "@qioqio/protocol";
import type { UseQioConnectionResult } from "@qioqio/client-core";
import { KeyRound, Lock, Radio, ShieldCheck, Wifi } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { ScannedPairingParams } from "../../adapters/hashFragment";

export interface PairingWizardProps {
  connection: UseQioConnectionResult;
  initialParams: ScannedPairingParams;
}

function defaultDeviceName(): string {
  if (typeof navigator === "undefined") return "Web Companion";
  const ua = navigator.userAgent;
  if (/iPhone|iPad/i.test(ua)) return "iOS Browser";
  if (/Android/i.test(ua)) return "Android Browser";
  return "Desktop Browser";
}

export function PairingWizard({ connection, initialParams }: PairingWizardProps) {
  const [tab, setTab] = useState<"relay" | "direct">(
    initialParams.mode === "direct" ? "direct" : "relay"
  );
  const [baseUrl, setBaseUrl] = useState(
    initialParams.baseUrl || (typeof window !== "undefined" ? window.location.origin : "")
  );
  const [hostId, setHostId] = useState(initialParams.hostId);
  const [pairId, setPairId] = useState(initialParams.pairId);
  const [bootstrapSecretHex, setBootstrapSecretHex] = useState(initialParams.bootstrapSecretHex);
  const [deviceName, setDeviceName] = useState(defaultDeviceName);
  const [requestedRole, setRequestedRole] = useState<DeviceRole>("operator");

  const autoClaimedRef = useRef(false);

  useEffect(() => {
    if (autoClaimedRef.current) return;
    if (
      initialParams.mode === "relay" &&
      initialParams.hostId &&
      initialParams.pairId &&
      initialParams.bootstrapSecretHex.length === 64 &&
      connection.pairingPhase === "idle" &&
      !connection.authenticated
    ) {
      autoClaimedRef.current = true;
      connection.pairWithRelay({
        baseUrl: initialParams.baseUrl || window.location.origin,
        hostId: initialParams.hostId,
        pairId: initialParams.pairId,
        bootstrapSecretHex: initialParams.bootstrapSecretHex,
        deviceName,
        requestedRole,
      });
    }
  }, [connection, deviceName, initialParams, requestedRole]);

  const isBusy =
    connection.pairingPhase === "claiming" || connection.pairingPhase === "pending_approval";

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (tab === "relay") {
      connection.pairWithRelay({
        baseUrl: baseUrl.trim(),
        hostId: hostId.trim(),
        pairId: pairId.trim(),
        bootstrapSecretHex: bootstrapSecretHex.trim(),
        deviceName: deviceName.trim() || "Web Companion",
        requestedRole,
      });
    } else {
      void connection.pairWithDirect({
        baseUrl: baseUrl.trim(),
        pairId: pairId.trim(),
        deviceName: deviceName.trim() || "Web Companion",
        requestedRole,
      });
    }
  };

  return (
    <div className="min-h-[100dvh] flex items-center justify-center p-4 bg-[var(--qio-canvas)]">
      <div className="w-full max-w-lg rounded-2xl border border-[var(--qio-line)] bg-[var(--qio-surface)] p-5 shadow-sm space-y-4">
        <div className="flex items-start justify-between gap-3">
          <div>
            <h1 className="text-lg font-semibold text-[var(--qio-text)] flex items-center gap-2">
              <ShieldCheck className="w-5 h-5 text-[var(--qio-accent)]" />
              <span>Connect to QioQio Desktop</span>
            </h1>
            <p className="text-xs text-[var(--qio-secondary)] mt-1">
              Scan the QR code from Desktop Settings → Network, or enter pairing parameters below.
            </p>
          </div>
          <div className="inline-flex rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] p-0.5 text-xs shrink-0">
            <button
              type="button"
              onClick={() => setTab("relay")}
              className={`px-2.5 py-1 rounded-md inline-flex items-center gap-1 cursor-pointer ${
                tab === "relay"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)]"
              }`}
            >
              <Lock className="w-3 h-3" />
              <span>E2EE Relay</span>
            </button>
            <button
              type="button"
              onClick={() => setTab("direct")}
              className={`px-2.5 py-1 rounded-md inline-flex items-center gap-1 cursor-pointer ${
                tab === "direct"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)]"
              }`}
            >
              <Wifi className="w-3 h-3" />
              <span>Direct WS</span>
            </button>
          </div>
        </div>

        {connection.pairingError && (
          <div className="rounded-xl border border-[var(--qio-danger)] bg-[var(--qio-danger-soft)] px-3 py-2 text-xs text-[var(--qio-danger)]">
            {connection.pairingError}
          </div>
        )}

        {connection.pairingPhase === "pending_approval" && (
          <div className="rounded-xl border border-[var(--qio-accent)] bg-[var(--qio-selection)] p-4 space-y-2">
            <div className="text-xs font-medium text-[var(--qio-text)] flex items-center gap-1.5">
              <Radio className="w-4 h-4 text-[var(--qio-accent)] animate-pulse" />
              <span>Confirm this 6-digit code on your QioQio Desktop and click Approve:</span>
            </div>
            <div className="flex items-center justify-between gap-4 flex-wrap">
              <div
                data-testid="pair-confirm-code"
                className="font-mono text-2xl font-bold tracking-[0.22em] text-[var(--qio-text)] bg-[var(--qio-raised)] px-4 py-2 rounded-lg border border-[var(--qio-line)]"
              >
                {connection.confirmCode ?? "------"}
              </div>
              {connection.sasCode && (
                <div className="text-xs text-[var(--qio-secondary)]">
                  <div>E2EE SAS Fingerprint</div>
                  <div
                    data-testid="pair-sas-code"
                    className="font-mono text-sm font-semibold text-[var(--qio-text)]"
                  >
                    {connection.sasCode}
                  </div>
                </div>
              )}
            </div>
          </div>
        )}

        <form onSubmit={handleSubmit} className="space-y-3">
          <label className="block text-xs font-medium text-[var(--qio-secondary)]">
            Endpoint URL
            <input
              type="url"
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
              placeholder="https://relay.example.com"
              className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm font-mono text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              required
            />
          </label>

          {tab === "relay" && (
            <label className="block text-xs font-medium text-[var(--qio-secondary)]">
              Host ID
              <input
                type="text"
                value={hostId}
                onChange={(e) => setHostId(e.target.value)}
                placeholder="host-..."
                autoComplete="off"
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm font-mono text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                required
              />
            </label>
          )}

          <label className="block text-xs font-medium text-[var(--qio-secondary)]">
            Pair ID
            <input
              type="text"
              value={pairId}
              onChange={(e) => setPairId(e.target.value)}
              placeholder="pair-..."
              autoComplete="off"
              className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm font-mono text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              required
            />
          </label>

          {tab === "relay" && (
            <label className="block text-xs font-medium text-[var(--qio-secondary)]">
              One-Time Bootstrap Secret (kept in URL #fragment only)
              <div className="relative mt-1">
                <input
                  type="password"
                  value={bootstrapSecretHex}
                  onChange={(e) => setBootstrapSecretHex(e.target.value)}
                  placeholder="64 hex characters"
                  autoComplete="off"
                  className="w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] pl-3 pr-9 py-2 text-sm font-mono text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                  required
                />
                <KeyRound className="w-4 h-4 text-[var(--qio-muted)] absolute right-3 top-2.5" />
              </div>
            </label>
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <label className="block text-xs font-medium text-[var(--qio-secondary)]">
              Device Name
              <input
                type="text"
                value={deviceName}
                onChange={(e) => setDeviceName(e.target.value)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              />
            </label>
            <label className="block text-xs font-medium text-[var(--qio-secondary)]">
              Requested Role
              <select
                value={requestedRole}
                onChange={(e) => setRequestedRole(e.target.value as DeviceRole)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-sm text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              >
                <option value="admin">Admin (High-Risk Approvals)</option>
                <option value="operator">Operator (Chat + Standard)</option>
                <option value="viewer">Viewer (Read-Only)</option>
              </select>
            </label>
          </div>

          <div className="flex items-center gap-2 pt-1">
            <button
              type="submit"
              disabled={isBusy}
              className="flex-1 min-h-[44px] rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium text-sm px-4 py-2 hover:opacity-90 disabled:opacity-50 cursor-pointer transition-opacity"
            >
              {connection.pairingPhase === "claiming"
                ? "Establishing E2EE..."
                : connection.pairingPhase === "pending_approval"
                  ? "Waiting for Desktop Approval..."
                  : "Pair Device"}
            </button>
            {isBusy && (
              <button
                type="button"
                onClick={connection.cancelPairing}
                className="min-h-[44px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-sm text-[var(--qio-text)] px-4 py-2 hover:bg-[var(--qio-hover)] cursor-pointer"
              >
                Cancel
              </button>
            )}
          </div>
        </form>
      </div>
    </div>
  );
}
