import { Search, Settings } from "lucide-react";
import { useQio } from "@/store/useQio";
import { useLayout } from "./layout";
import { NAV } from "./Sidebar";
import { StatusPills, TakeoverSwitch } from "./GatewayStatus";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Kbd, Tip } from "@/components/ui/controls";

export function Toolbar({
  showTrafficLightInset = false,
  sidebarDockedOpen,
}: {
  showTrafficLightInset?: boolean;
  sidebarDockedOpen: boolean;
}) {
  const s = useQio();
  const { compactStatus } = useLayout();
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
        className="flex min-w-0 flex-1 items-center select-none"
      >
        <h1 className="truncate text-[14px] font-semibold tracking-tight text-fg">{title}</h1>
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
