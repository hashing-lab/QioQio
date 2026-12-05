import { AlertOctagon, AlertTriangle, RotateCcw } from "lucide-react";
import { useQio } from "@/store/useQio";
import { isIncidentDismissed, isProviderAlertDismissed } from "@/core/dismissedNotices";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/controls";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";

/**
 * 异常横幅（DESIGN.md §3「异常时在工具栏下方插入横幅」）。
 * 数据全部来自真实来源：RuntimeStatus（外部修改/不可达）、Provider 健康、
 * /api/diagnostics/events 的最新 error 级事件；不显示假绿灯，也不编造冲突详情。
 */
export function IncidentBanner() {
  const s = useQio();
  let tone: "warn" | "err" = "warn";
  let text: React.ReactNode = null;
  let actions: React.ReactNode = null;
  const down = s.providers.filter(
    (p) => p.health === "down" && !isProviderAlertDismissed(s.dismissedNotices, p),
  );
  // 真实差异：当前系统代理 vs 原始备份的第一处不同（无快照时退回服务名列表）。
  const conflictDetail = (() => {
    for (const c of s.proxy.current) {
      const b = s.proxy.backup.find((x) => x.name === c.name);
      if (b && (c.https !== b.https || c.http !== b.http)) {
        return `${c.name} 当前 ${c.https}，备份 ${b.https}`;
      }
    }
    const services = s.runtime?.systemProxy.services ?? [];
    return services.length ? `涉及网络服务：${services.join("、")}` : undefined;
  })();

  const compatMismatch =
    !DEMO_MODE &&
    s.daemonCompatibility.status !== "unknown" &&
    (!s.daemonCompatibility.compatible || s.daemonCompatibility.status === "build_skew");

  if (compatMismatch) {
    const compat = s.daemonCompatibility;
    tone = compat.status === "build_skew" ? "warn" : "err";
    text = (
      <span>
        <b>{compat.headline}</b> · {compat.detail}
      </span>
    );
    actions = (
      <>
        <Button size="xs" variant="ghost" onClick={() => s.retryConnection()}>
          <RotateCcw className="size-3" /> 重新连接检测
        </Button>
        <Button
          size="xs"
          onClick={() => {
            s.setPage("settings");
          }}
        >
          查看版本详情
        </Button>
      </>
    );
  } else if (s.gateway.status === "unresponsive" || s.proxy.status === "temp-restored") {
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
        <Button
          size="xs"
          variant="ghost"
          onClick={() => {
            s.setNetworkTab("diagnostics");
            s.setPage("diagnostics");
          }}
        >
          网络诊断
        </Button>
      </>
    );
  } else if (s.proxy.status === "conflict") {
    text = (
      <span>
        <b>系统代理在 {clock(s.proxy.changedAt ?? s.now, false)} 被其他程序修改</b>
        {conflictDetail ? `（${conflictDetail}）` : ""}。QioQio 没有覆盖你的新设置。
      </span>
    );
    actions = (
      <>
        <Button
          size="xs"
          variant="ghost"
          onClick={() => {
            s.setNetworkTab("diagnostics");
            s.setPage("diagnostics");
          }}
        >
          查看差异
        </Button>
        <Button size="xs" onClick={() => s.resolveConflict("retake")}>
          基于新设置重新接管
        </Button>
        <Button size="xs" variant="primary" onClick={() => s.resolveConflict("keep_user")}>
          保留新设置
        </Button>
      </>
    );
  } else if (down.length) {
    text = (
      <span>
        <b>{down.map((d) => d.name).join("、")} 连接超时</b> · 发往它的请求会失败；配置了备用
        Provider 的请求按规则切换。
      </span>
    );
    actions = (
      <>
        <Button
          size="xs"
          variant="ghost"
          onClick={() => {
            s.setFocusProvider(down[0]?.id ?? null);
            s.setProvidersTab("providers");
            s.setPage("providers");
          }}
        >
          查看 Provider
        </Button>
        <Button
          size="xs"
          onClick={() => {
            s.setNetworkTab("diagnostics");
            s.setPage("diagnostics");
          }}
        >
          网络诊断
        </Button>
        <Button size="xs" variant="ghost" onClick={() => s.dismissProviderAlerts(down)}>
          忽略
        </Button>
      </>
    );
  } else {
    // 兜底：显示 /api/diagnostics/events 中最新一条 error 级事件（真实诊断记录）。
    const latest = s.events.find(
      (e) => e.level === "error" && !isIncidentDismissed(s.dismissedNotices, e.id),
    );
    if (latest) {
      tone = "err";
      text = (
        <span>
          <b>{latest.title}</b>
          {latest.detail ? ` · ${latest.detail}` : ""}
        </span>
      );
      actions = (
        <>
          <Button
            size="xs"
            variant="ghost"
            onClick={() => {
              s.setNetworkTab("diagnostics");
              s.setPage("diagnostics");
            }}
          >
            网络诊断
          </Button>
          <Button size="xs" variant="ghost" onClick={() => s.dismissIncidents([latest.id])}>
            忽略
          </Button>
        </>
      );
    }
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
