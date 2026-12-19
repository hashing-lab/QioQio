import type { NotificationAdapter, NotificationMeta } from "@qioqio/client-core";

export function isNotificationSupported(): boolean {
  return typeof window !== "undefined" && "Notification" in window;
}

export async function requestBrowserNotificationPermission(): Promise<NotificationPermission> {
  if (!isNotificationSupported()) return "denied";
  if (Notification.permission === "granted" || Notification.permission === "denied") {
    return Notification.permission;
  }
  return Notification.requestPermission();
}

export function createBrowserNotifications(
  onFocusThread?: (threadId: string) => void
): NotificationAdapter {
  return {
    notify(title: string, body: string, meta?: NotificationMeta): void {
      if (!isNotificationSupported()) return;
      if (Notification.permission !== "granted") return;
      if (typeof document !== "undefined" && document.visibilityState === "visible") {
        return;
      }
      const n = new Notification(title, {
        body,
        icon: "/icons/icon-192.png",
        tag: meta?.threadId ? `qioqio-${meta.threadId}` : "qioqio-remote",
      });
      n.onclick = () => {
        window.focus();
        if (meta?.threadId) {
          onFocusThread?.(meta.threadId);
        }
        n.close();
      };
    },
  };
}
