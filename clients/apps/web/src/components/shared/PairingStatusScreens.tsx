import type { UseQioConnectionResult } from "@qioqio/client-core";
import { AlertCircle, Radio, RotateCcw, ShieldCheck } from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

function formatSixDigitCode(code: string | null): string {
  if (!code) return "--- ---";
  const digits = code.replace(/\D/g, "");
  return digits.length === 6 ? `${digits.slice(0, 3)} ${digits.slice(3)}` : code;
}

export interface PairingStatusScreensProps {
  connection: UseQioConnectionResult;
  onRetry: () => void;
}

export function PairingStatusScreens({ connection, onRetry }: PairingStatusScreensProps) {
  const { t } = useUiPrefs();
  const phase = connection.pairingPhase;

  if (phase === "claiming") {
    return (
      <div className="py-6 flex flex-col items-center text-center space-y-4">
        <div className="w-12 h-12 rounded-2xl bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] inline-flex items-center justify-center">
          <Radio className="w-6 h-6 animate-pulse" />
        </div>
        <div className="space-y-1">
          <h2 className="text-[var(--qio-font-lg)] font-semibold">
            {t("Connecting to QioQio Desktop…", "正在连接你的电脑…")}
          </h2>
          <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
            {t("Setting up a private encrypted connection…", "正在建立加密连接，请稍候")}
          </p>
        </div>
        <button
          type="button"
          onClick={connection.cancelPairing}
          className="mt-2 h-9 px-4 rounded-[10px] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
        >
          {t("Cancel", "取消")}
        </button>
      </div>
    );
  }

  if (phase === "pending_approval") {
    return (
      <div className="py-2 flex flex-col items-center text-center space-y-5">
        <div className="space-y-1.5">
          <div className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] text-[var(--qio-font-micro)] font-medium">
            <ShieldCheck className="w-3.5 h-3.5" />
            <span>{t("Waiting for Confirmation", "等待电脑端确认")}</span>
          </div>
          <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">
            {t(
              "Confirm this 6-digit number matches on your computer, then click Allow:",
              "请在电脑上核对下方 6 位数字，并点击「允许连接」："
            )}
          </p>
        </div>

        <div
          data-testid="pair-confirm-code"
          className="w-full py-4 px-5 rounded-[14px] border border-[var(--qio-accent)]/35 bg-[var(--qio-selection)] font-mono text-3xl font-bold tracking-[0.2em] text-[var(--qio-text)]"
        >
          {formatSixDigitCode(connection.confirmCode)}
        </div>

        <button
          type="button"
          onClick={connection.cancelPairing}
          className="h-9 px-5 rounded-[10px] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
        >
          {t("Cancel", "取消")}
        </button>
      </div>
    );
  }

  return (
    <div className="py-4 flex flex-col items-center text-center space-y-4">
      <div className="w-11 h-11 rounded-2xl bg-[var(--qio-danger-soft)] text-[var(--qio-danger)] inline-flex items-center justify-center">
        <AlertCircle className="w-5 h-5" />
      </div>
      <div className="space-y-1">
        <h2 className="text-[var(--qio-font-base)] font-semibold">
          {phase === "rejected"
            ? t("Connection Declined", "电脑端已拒绝连接")
            : phase === "expired"
              ? t("Link Expired", "连接链接已过期")
              : t("Could Not Connect", "暂时无法连接")}
        </h2>
        <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)] max-w-xs">
          {t(
            "Refresh the QR code on your computer and try again.",
            "请在电脑端刷新二维码或重新复制链接后再试。"
          )}
        </p>
      </div>
      <button
        type="button"
        onClick={onRetry}
        className="h-10 px-5 rounded-[10px] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[var(--qio-font-sm)] font-medium inline-flex items-center gap-1.5 cursor-pointer hover:opacity-90"
      >
        <RotateCcw className="w-3.5 h-3.5" />
        <span>{t("Try Again", "重试")}</span>
      </button>
    </div>
  );
}
