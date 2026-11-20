import { Moon, PanelLeft, Search, Settings, Sun } from "lucide-react";
import { useQio } from "@/store/useQio";
import { useLayout } from "./layout";
import { NAV } from "./Sidebar";
import { StatusPills, TakeoverSwitch } from "./GatewayStatus";
import { Button } from "@/components/ui/button";
import { Kbd, Tip } from "@/components/ui/controls";

const SUB: Record<string, string> = {
  home: "查看 Agent，切换模型策略",
  traffic: "经过 Gateway 的请求",
  routing: "首页快捷策略与高级规则共用一套配置",
  providers: "上游 Provider 与模型目录",
  agents: "识别、接入与白名单",
  diagnostics: "系统代理、恢复与健康检查",
  settings: "",
  notes: "信息架构、取舍与对比",
};

export function Toolbar({ onToggleSidebar, dark }: { onToggleSidebar: () => void; dark: boolean }) {
  const s = useQio();
  const { sidebar, compactStatus, narrow } = useLayout();
  const title = s.page === "notes" ? "设计说明" : NAV.find((n) => n.page === s.page)?.label;
  return (
    <header className="flex h-[52px] shrink-0 items-center gap-2 border-b border-line bg-bar px-3 backdrop-blur-xl">
      {sidebar === "hidden" && (
        <div className="mr-1 pl-1">
          
        </div>
      )}
      {sidebar === "hidden" && (
        <Button variant="ghost" size="md" icon onClick={onToggleSidebar} aria-label="显示侧边栏">
          <PanelLeft className="size-4" />
        </Button>
      )}
      <div className="min-w-0 flex-1 pl-1">
        <h1 className="truncate text-[13.5px] leading-tight font-semibold">{title}</h1>
        {!narrow && SUB[s.page] && (
          <p className="truncate text-[11px] leading-tight text-fg-3">{SUB[s.page]}</p>
        )}
      </div>
      <TakeoverSwitch compact={compactStatus} />
      <StatusPills compact={compactStatus} />
      <div className="mx-0.5 h-5 w-px bg-line-strong" />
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
          size="md"
          icon
          onClick={() => s.setPalette(true)}
          aria-label="快速跳转"
        >
          <Search className="size-4" />
        </Button>
      </Tip>
      <Tip content={dark ? "切换到浅色" : "切换到深色"} side="bottom">
        <Button
          variant="ghost"
          size="md"
          icon
          onClick={() => s.updateSettings({ appearance: dark ? "light" : "dark" })}
          aria-label="切换外观"
        >
          {dark ? <Sun className="size-4" /> : <Moon className="size-4" />}
        </Button>
      </Tip>
      <Tip
        content={
          <span>
            设置 <Kbd>⌘,</Kbd>
          </span>
        }
        side="bottom"
      >
        <Button
          variant="ghost"
          size="md"
          icon
          onClick={() => s.setPage("settings")}
          aria-label="设置"
        >
          <Settings className="size-4" />
        </Button>
      </Tip>
    </header>
  );
}
