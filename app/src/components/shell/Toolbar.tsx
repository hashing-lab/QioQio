import { Moon, Search, Settings, Sun } from "lucide-react";
import { useQio } from "@/store/useQio";
import { useLayout } from "./layout";
import { NAV } from "./Sidebar";
import { StatusPills, TakeoverSwitch } from "./GatewayStatus";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Kbd, Tip } from "@/components/ui/controls";

const SUB: Record<string, string> = {
  home: "运行状态、活跃 Agent 与最近请求",
  agents: "已识别 Agent、接管开关与未知应用发现",
  capabilities: "Skills、Tools、MCP Servers、Agent 来源、冲突治理与声明式插件",
  traffic: "AI 流量审计、路由链追溯与用量统计",
  routing: "有序匹配规则、默认策略与真实 Dry-Run 验证",
  providers: "上游 Provider、模型目录与订阅账号",
  diagnostics: "接入模式、Endpoint / Bypass 与系统代理恢复",
  settings: "常规、隐私存储与网关参数配置",
  notes: "信息架构、取舍与对比",
};

export function Toolbar({
  dark,
  showTrafficLightInset = false,
  sidebarDockedOpen,
}: {
  dark: boolean;
  showTrafficLightInset?: boolean;
  sidebarDockedOpen: boolean;
}) {
  const s = useQio();
  const { compactStatus, narrow } = useLayout();
  const title = s.page === "notes" ? "设计说明" : NAV.find((n) => n.page === s.page)?.label;
  return (
    <header
      data-tauri-drag-region
      className={cn(
        "flex h-12 shrink-0 items-center gap-2 border-b border-line bg-bar backdrop-blur-md transition-[padding] duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]",
        sidebarDockedOpen
          ? "px-4"
          : showTrafficLightInset
            ? "pr-4 pl-[124px]"
            : "pr-4 pl-[52px]",
      )}
    >
      <div
        data-tauri-drag-region="deep"
        className="flex min-w-0 flex-1 items-baseline gap-2.5 select-none"
      >
        <h1 className="truncate text-[14px] font-semibold tracking-tight text-fg">{title}</h1>
        {!narrow && SUB[s.page] && (
          <>
            <span className="text-fg-3 select-none" aria-hidden="true">
              /
            </span>
            <p className="truncate text-[12px] text-fg-3">{SUB[s.page]}</p>
          </>
        )}
      </div>
      <div data-tauri-drag-region="false" className="flex shrink-0 items-center gap-2">
        <TakeoverSwitch compact={compactStatus} />
        <StatusPills compact={compactStatus} />
        <div className="mx-0.5 h-4 w-px bg-line-strong" />
        <Tip
          content={
            <span>
              快速跳转 <Kbd>⌘K</Kbd>
            </span>
          }
          side="bottom"
        >
          <Button
            variant="ghost"
            size="sm"
            icon
            onClick={() => s.setPalette(true)}
            aria-label="快速跳转"
          >
            <Search className="size-3.5" />
          </Button>
        </Tip>
        <Tip content={dark ? "切换到浅色" : "切换到深色"} side="bottom">
          <Button
            variant="ghost"
            size="sm"
            icon
            onClick={() => s.updateSettings({ appearance: dark ? "light" : "dark" })}
            aria-label="切换外观"
          >
            <span key={dark ? "dark" : "light"} className="qio-anim-check inline-flex">
              {dark ? <Sun className="size-3.5" /> : <Moon className="size-3.5" />}
            </span>
          </Button>
        </Tip>
        <Tip
          content={
            <span>
              偏好设置 <Kbd>⌘,</Kbd>
            </span>
          }
          side="bottom"
        >
          <Button
            variant="ghost"
            size="sm"
            icon
            className={
              s.page === "settings"
                ? "bg-zinc-100 text-zinc-950 dark:bg-white/[0.08] dark:text-white"
                : undefined
            }
            onClick={() => s.setPage("settings")}
            aria-label="偏好设置"
          >
            <Settings className="size-3.5" />
          </Button>
        </Tip>
      </div>
    </header>
  );
}
