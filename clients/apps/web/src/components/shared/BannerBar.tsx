import type { BannerNotice } from "@qioqio/client-core";
import { AlertTriangle, Bell, Info, X } from "lucide-react";
import { useState } from "react";
import {
  isNotificationSupported,
  requestBrowserNotificationPermission,
} from "../../adapters/browserNotifications";

export interface BannerBarProps {
  banner: BannerNotice | null;
  onDismiss: () => void;
}

export function BannerBar({ banner, onDismiss }: BannerBarProps) {
  const [perm, setPerm] = useState<NotificationPermission>(() =>
    isNotificationSupported() ? Notification.permission : "denied"
  );

  const showNotifyPrompt = isNotificationSupported() && perm === "default";

  if (!banner && !showNotifyPrompt) return null;

  const enableNotifications = async () => {
    const next = await requestBrowserNotificationPermission();
    setPerm(next);
  };

  return (
    <div className="flex flex-col gap-1.5 px-3 py-1.5 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)]/70">
      {banner && (
        <div
          role="status"
          className={`flex items-center justify-between gap-2 rounded-lg px-3 py-1.5 text-xs border ${
            banner.kind === "danger"
              ? "border-[var(--qio-danger)] bg-[var(--qio-danger-soft)] text-[var(--qio-danger)]"
              : banner.kind === "warn"
                ? "border-[var(--qio-warning)] bg-[var(--qio-warning-soft)] text-[var(--qio-warning)]"
                : "border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-text)]"
          }`}
        >
          <span className="inline-flex items-center gap-1.5 min-w-0 truncate">
            {banner.kind === "info" ? (
              <Info className="w-3.5 h-3.5 shrink-0" />
            ) : (
              <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
            )}
            <span className="truncate">{banner.message}</span>
          </span>
          <button
            type="button"
            onClick={onDismiss}
            className="p-0.5 rounded hover:bg-black/10 cursor-pointer shrink-0"
            aria-label="Dismiss notice"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      )}

      {showNotifyPrompt && (
        <div className="flex items-center justify-between gap-2 rounded-lg px-3 py-1 text-xs bg-[var(--qio-surface)] border border-[var(--qio-line)] text-[var(--qio-secondary)]">
          <span className="inline-flex items-center gap-1.5">
            <Bell className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
            <span>Enable notifications for background approval alerts?</span>
          </span>
          <button
            type="button"
            onClick={() => void enableNotifications()}
            className="px-2 py-0.5 rounded bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium cursor-pointer"
          >
            Enable
          </button>
        </div>
      )}
    </div>
  );
}
