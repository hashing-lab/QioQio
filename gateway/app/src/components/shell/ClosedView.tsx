import { useQio } from "@/store/useQio";
import { gatewayStatus, proxyStatus } from "@/store/selectors";
import { QioLogo } from "@/components/agents/AgentIcon";
import { Button } from "@/components/ui/button";
import { Dot } from "@/components/ui/controls";
import { ArrowUp } from "lucide-react";

export function ClosedView() {
  const s = useQio();
  const quit = s.windowState === "quit";
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  return (
    <div className="fixed inset-0 top-6 flex items-center justify-center p-6">
      {!quit && s.settings.menubarIcon && (
        <div className="pointer-events-none absolute top-2 right-[190px] flex flex-col items-center gap-1 text-[12px] font-medium text-black/60 dark:text-white/70">
          <ArrowUp className="size-4 animate-bounce" />
          菜单栏
        </div>
      )}
      <div className="shadow-win qq-fade-in flex w-[min(420px,100%)] flex-col items-center gap-3 rounded-[16px] bg-raised/85 px-8 py-7 text-center backdrop-blur-2xl">
        <QioLogo size={44} />
        {quit ? (
          <>
            <h2 className="text-[16px] font-semibold">QioQio 已退出</h2>
            <p className="text-[12.5px] leading-relaxed text-fg-2">
              Gateway 已停止，系统代理已恢复为备份的原始配置。你的网络现在与启用 QioQio
              之前完全一致。
            </p>
            <Button
              variant="primary"
              size="md"
              onClick={() => {
                s.setWindow("open");
                s.setTakeover(true);
              }}
            >
              重新打开 QioQio
            </Button>
          </>
        ) : (
          <>
            <h2 className="text-[16px] font-semibold">窗口已关闭，Gateway 仍在后台运行</h2>
            <p className="text-[12.5px] leading-relaxed text-fg-2">
              关闭主窗口不会停止服务。可随时从菜单栏图标打开控制台、停止接管或恢复原始代理。
            </p>
            <div className="flex flex-col gap-1 rounded-[10px] bg-black/[0.04] px-4 py-2.5 text-[12px] dark:bg-white/[0.06]">
              <span className="flex items-center gap-2">
                <Dot tone={g.tone} /> Gateway {g.label}
              </span>
              <span className="flex items-center gap-2">
                <Dot tone={p.tone} /> 系统代理 {p.label}
              </span>
            </div>
            <Button variant="primary" size="md" onClick={() => s.setWindow("open")}>
              打开主控制台
            </Button>
          </>
        )}
      </div>
    </div>
  );
}
