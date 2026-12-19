import type { UseQioConnectionResult } from "@qioqio/client-core";
import { ArrowRight, Globe, Link2, Lock, Palette, Pencil } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { parsePairingInput, type ScannedPairingParams } from "../../adapters/hashFragment";
import { useUiPrefs, WEB_THEME_OPTIONS } from "../../hooks/useThemeAndLocale";
import { QioQioCatIcon, QioQioWordmark } from "../ui/BrandMark";
import {
  BubbleDivider,
  BubbleMenuRow,
  BubbleSectionLabel,
  FloatingPopover,
} from "../ui/FloatingMenu";
import { PairingStatusScreens } from "./PairingStatusScreens";

export interface PairingWizardProps {
  connection: UseQioConnectionResult;
  initialParams: ScannedPairingParams;
}

function defaultDeviceName(): string {
  if (typeof navigator === "undefined") return "Browser";
  const ua = navigator.userAgent;
  const browser = /Edg\//.test(ua)
    ? "Edge"
    : /Chrome\//.test(ua)
      ? "Chrome"
      : /Safari\//.test(ua)
        ? "Safari"
        : /Firefox\//.test(ua)
          ? "Firefox"
          : "Browser";
  const os = /iPhone/.test(ua)
    ? "iPhone"
    : /iPad/.test(ua)
      ? "iPad"
      : /Android/.test(ua)
        ? "Android"
        : /Mac OS X/.test(ua)
          ? "macOS"
          : /Windows/.test(ua)
            ? "Windows"
            : "Linux";
  return `${browser} · ${os}`;
}

export function PairingWizard({ connection, initialParams }: PairingWizardProps) {
  const { theme, setTheme, locale, toggleLocale, t } = useUiPrefs();
  const origin = typeof window !== "undefined" ? window.location.origin : "";
  const [linkInput, setLinkInput] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);
  const [deviceName, setDeviceName] = useState(defaultDeviceName);
  const [editingDevice, setEditingDevice] = useState(false);

  const autoClaimedRef = useRef(false);

  const triggerParsedPairing = useCallback(
    (params: ScannedPairingParams) => {
      setLocalError(null);
      const name = deviceName.trim() || "Browser";
      if (params.mode === "relay" && params.hostId && params.pairId && params.bootstrapSecretHex) {
        connection.pairWithRelay({
          baseUrl: params.baseUrl || origin,
          hostId: params.hostId,
          pairId: params.pairId,
          bootstrapSecretHex: params.bootstrapSecretHex,
          deviceName: name,
          requestedRole: "admin",
        });
        return true;
      }
      if (params.pairId) {
        void connection.pairWithDirect({
          baseUrl: params.baseUrl || origin,
          pairId: params.pairId,
          deviceName: name,
          requestedRole: "admin",
        });
        return true;
      }
      return false;
    },
    [connection, deviceName, origin]
  );

  // Auto-connect immediately when opened via QR code or copied link.
  useEffect(() => {
    if (autoClaimedRef.current || connection.authenticated || connection.pairingPhase !== "idle") {
      return;
    }
    if (
      initialParams.mode === "relay" &&
      initialParams.hostId &&
      initialParams.pairId &&
      initialParams.bootstrapSecretHex.length === 64
    ) {
      autoClaimedRef.current = true;
      triggerParsedPairing(initialParams);
    } else if (initialParams.mode === "direct" && initialParams.pairId) {
      autoClaimedRef.current = true;
      triggerParsedPairing(initialParams);
    }
  }, [connection.authenticated, connection.pairingPhase, initialParams, triggerParsedPairing]);

  const handleLinkSubmit = (raw: string) => {
    const parsed = parsePairingInput(raw, origin);
    if (!parsed) {
      setLocalError(
        t(
          "Please paste the complete link copied from QioQio Desktop.",
          "请粘贴从 QioQio 电脑端复制的完整连接链接。"
        )
      );
      return false;
    }
    return triggerParsedPairing(parsed);
  };

  const phase = connection.pairingPhase;
  const showEntry = phase === "idle" || phase === "approved";

  return (
    <div className="min-h-[100dvh] flex flex-col items-center justify-center p-4 bg-[var(--qio-canvas)] text-[var(--qio-text)]">
      <div className="w-full max-w-[420px] rounded-[20px] border border-[var(--qio-line)] bg-[var(--qio-surface)] p-6 sm:p-7 shadow-[var(--qio-shadow-card)] space-y-6">
        <div className="flex items-center justify-between gap-3">
          <div className="flex items-center gap-2.5">
            <div className="w-9 h-9 rounded-xl bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center shrink-0">
              <QioQioCatIcon className="w-5 h-5" />
            </div>
            <QioQioWordmark className="h-[19px] w-auto text-[var(--qio-text)]" />
          </div>

          <FloatingPopover
            placement="bottom"
            align="end"
            widthClass="w-[210px]"
            trigger={({ open, toggle }) => (
              <button
                type="button"
                onClick={toggle}
                aria-label={t("Appearance", "外观与语言")}
                className={`w-8 h-8 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center shrink-0 transition-colors cursor-pointer ${
                  open
                    ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
                    : "text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)]"
                }`}
              >
                <Palette className="w-4 h-4" />
              </button>
            )}
          >
            {({ close }) => (
              <>
                <BubbleSectionLabel>{t("Theme", "主题")}</BubbleSectionLabel>
                {WEB_THEME_OPTIONS.map((opt) => (
                  <BubbleMenuRow
                    key={opt.id}
                    label={t(opt.labelEn, opt.labelZh)}
                    leading={
                      <span
                        className="w-3.5 h-3.5 rounded-full border border-[var(--qio-line)] shrink-0"
                        style={{ background: opt.swatch }}
                      />
                    }
                    selected={theme === opt.id}
                    onClick={() => {
                      setTheme(opt.id);
                      close();
                    }}
                  />
                ))}
                <BubbleDivider />
                <BubbleMenuRow
                  label={t("Switch to 中文", "Switch to English")}
                  meta={locale === "zh-CN" ? "中文" : "EN"}
                  leading={<Globe className="w-3.5 h-3.5 text-[var(--qio-secondary)]" />}
                  onClick={() => {
                    toggleLocale();
                    close();
                  }}
                />
              </>
            )}
          </FloatingPopover>
        </div>

        {!showEntry ? (
          <PairingStatusScreens
            connection={connection}
            onRetry={() => {
              setLinkInput("");
              setLocalError(null);
              connection.resetPairingError();
            }}
          />
        ) : (
          <div className="space-y-5">
            <div className="space-y-1.5">
              <h1 className="text-[var(--qio-font-lg)] font-semibold tracking-tight">
                {t("Connect to Your Computer", "连接你的电脑")}
              </h1>
              <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)] leading-relaxed">
                {t(
                  "Open QioQio on your computer (More → Remote Access), scan the QR code on your phone, or paste the link below.",
                  "在电脑端打开 QioQio「更多 → 远程访问」，用手机扫码，或将复制的连接链接粘贴到下方。"
                )}
              </p>
            </div>

            {localError && (
              <div className="rounded-[10px] border border-[var(--qio-danger)]/40 bg-[var(--qio-danger-soft)] px-3 py-2 text-[var(--qio-font-xs)] text-[var(--qio-danger)]">
                {localError}
              </div>
            )}

            <form
              onSubmit={(e) => {
                e.preventDefault();
                handleLinkSubmit(linkInput);
              }}
              className="space-y-3"
            >
              <div className="relative">
                <Link2 className="w-4 h-4 text-[var(--qio-muted)] absolute left-3 top-3.5" />
                <input
                  type="text"
                  value={linkInput}
                  onChange={(e) => {
                    const next = e.target.value;
                    setLinkInput(next);
                    setLocalError(null);
                    if (next.includes("#v=2&") || next.includes("#p=")) {
                      handleLinkSubmit(next);
                    }
                  }}
                  placeholder={t("Paste connection link from Desktop…", "粘贴电脑端复制的连接链接…")}
                  autoComplete="off"
                  className="w-full h-11 rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] pl-9 pr-3 text-[var(--qio-font-sm)] text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none focus:border-[var(--qio-accent)]"
                />
              </div>
              <button
                type="submit"
                disabled={!linkInput.trim()}
                className="w-full h-10 rounded-[10px] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium text-[var(--qio-font-sm)] inline-flex items-center justify-center gap-1.5 hover:opacity-90 disabled:opacity-45 cursor-pointer transition-opacity"
              >
                <span>{t("Connect", "立即连接")}</span>
                <ArrowRight className="w-4 h-4" />
              </button>
            </form>

            <div className="pt-3 border-t border-[var(--qio-line-subtle)] flex items-center justify-between gap-2 text-[var(--qio-font-xs)]">
              {editingDevice ? (
                <input
                  type="text"
                  value={deviceName}
                  onChange={(e) => setDeviceName(e.target.value)}
                  onBlur={() => setEditingDevice(false)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") setEditingDevice(false);
                  }}
                  autoFocus
                  aria-label={t("Device Name", "设备名称")}
                  className="flex-1 h-7 px-2 rounded-md border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-accent)]"
                />
              ) : (
                <button
                  type="button"
                  onClick={() => setEditingDevice(true)}
                  className="inline-flex items-center gap-1.5 text-[var(--qio-muted)] hover:text-[var(--qio-text)] cursor-pointer truncate"
                >
                  <span className="truncate">
                    {t("This device:", "本设备：")}
                    {deviceName}
                  </span>
                  <Pencil className="w-3 h-3 shrink-0" />
                </button>
              )}

              <span className="inline-flex items-center gap-1 text-[var(--qio-font-micro)] text-[var(--qio-muted)] shrink-0">
                <Lock className="w-3 h-3" />
                <span>{t("Private & encrypted", "全程加密")}</span>
              </span>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
