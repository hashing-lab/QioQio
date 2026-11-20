import { AlertOctagon, AlertTriangle, RotateCcw } from "lucide-react";
import { useQio } from "@/store/useQio";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/controls";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";

export function IncidentBanner() {
  const s = useQio();
  let tone: "warn" | "err" = "warn";
  let text: React.ReactNode = null;
  let actions: React.ReactNode = null;
  const down = s.providers.filter((p) => p.health === "down");

  if (s.gateway.status === "unresponsive" || s.proxy.status === "temp-restored") {
    tone =
      s.gateway.status === "unresponsive" && s.proxy.status !== "temp-restored" ? "err" : "warn";
    text = (
      <span className="flex items-center gap-2">
        <Spinner className="size-2.5" />
        <span>
          <b>Gateway 无响应，正在自动修复</b> · {s.gateway.step}
        </span>
      </span>
    );
    actions = (
      <>
        {s.proxy.status !== "temp-restored" && (
          <Button size="xs" onClick={() => s.restoreProxy()}>
            <RotateCcw className="size-3" /> 立即恢复原始代理
          </Button>
        )}
        <Button size="xs" variant="ghost" onClick={() => s.setPage("diagnostics")}>
          网络诊断
        </Button>
      </>
    );
  } else if (s.proxy.status === "conflict") {
    text = (
      <span>
        <b>系统代理在 {clock(s.proxy.changedAt ?? s.now, false)} 被其他程序修改</b>（Wi‑Fi →
        127.0.0.1:7897）。QioQio 没有覆盖你的新设置。
      </span>
    );
    actions = (
      <>
        <Button size="xs" variant="ghost" onClick={() => s.setPage("diagnostics")}>
          查看差异
        </Button>
        <Button size="xs" onClick={() => s.resolveConflict("retake")}>
          基于新设置重新接管
        </Button>
        <Button size="xs" variant="primary" onClick={() => s.resolveConflict("keep-user")}>
          保留新设置
        </Button>
      </>
    );
  } else if (down.length) {
    text = (
      <span>
        <b>{down.map((d) => d.name).join("、")} 连接超时</b> · 配置了备用 Provider
        的请求已自动切换，其余发往它的请求会失败。
      </span>
    );
    actions = (
      <>
        <Button size="xs" variant="ghost" onClick={() => s.setPage("providers")}>
          查看 Provider
        </Button>
        <Button size="xs" onClick={() => s.setPage("diagnostics")}>
          网络诊断
        </Button>
      </>
    );
  }
  if (!text) return null;
  return (
    <div
      role="alert"
      className={cn(
        "qq-fade-in flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b px-4 py-2 text-[12.5px]",
        tone === "err" ? "border-err/20 bg-err-soft" : "border-warn/20 bg-warn-soft",
      )}
    >
      {tone === "err" ? (
        <AlertOctagon className="size-4 shrink-0 text-err" />
      ) : (
        <AlertTriangle className="size-4 shrink-0 text-warn" />
      )}
      <div className="min-w-0 flex-1 text-fg">{text}</div>
      <div className="flex shrink-0 items-center gap-1.5">{actions}</div>
    </div>
  );
}
