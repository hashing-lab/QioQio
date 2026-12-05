import { CheckCircle2, Info, AlertTriangle, XCircle, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { cn } from "@/lib/cn";

export function Toasts() {
  const toasts = useQio((s) => s.toasts);
  const dismiss = useQio((s) => s.dismissToast);
  return (
    <div
      aria-live="polite"
      className="pointer-events-none absolute bottom-4 left-1/2 z-[95] flex w-[min(440px,calc(100%-32px))] -translate-x-1/2 flex-col gap-2"
    >
      {toasts.map((t) => (
        <div
          key={t.id}
          className="shadow-pop qq-fade-in pointer-events-auto flex items-start gap-2.5 rounded-[12px] bg-raised/95 px-3.5 py-2.5 backdrop-blur-xl"
        >
          <span
            className={cn(
              "mt-px [&_svg]:size-4",
              t.tone === "ok"
                ? "text-ok"
                : t.tone === "warn"
                  ? "text-warn"
                  : t.tone === "err"
                    ? "text-err"
                    : "text-accent",
            )}
          >
            {t.tone === "ok" ? (
              <CheckCircle2 />
            ) : t.tone === "warn" ? (
              <AlertTriangle />
            ) : t.tone === "err" ? (
              <XCircle />
            ) : (
              <Info />
            )}
          </span>
          <div className="min-w-0 flex-1">
            <div className="text-[12.5px] font-medium">{t.title}</div>
            {t.detail && <div className="mt-0.5 text-[11.5px] text-fg-2">{t.detail}</div>}
          </div>
          {t.action && (
            <button
              className="shrink-0 rounded-[6px] px-2 py-0.5 text-[12px] font-medium text-accent-fg hover:bg-accent-soft"
              onClick={() => {
                t.action!.run();
                dismiss(t.id);
              }}
            >
              {t.action.label}
            </button>
          )}
          <button
            aria-label="关闭通知"
            onClick={() => dismiss(t.id)}
            className="shrink-0 rounded-full p-0.5 text-fg-3 hover:text-fg"
          >
            <X className="size-3.5" />
          </button>
        </div>
      ))}
    </div>
  );
}
