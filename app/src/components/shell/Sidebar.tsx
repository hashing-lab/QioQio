import * as React from "react";
import {
  Activity,
  BookOpen,
  Bot,
  Cpu,
  FlaskConical,
  GitBranch,
  LayoutDashboard,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  Settings as Cog,
} from "lucide-react";
import type { Page, Scenario } from "@/data/types";
import { useQio } from "@/store/useQio";
import { gatewayStatus, hasIncident } from "@/store/selectors";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { cn } from "@/lib/cn";
import { Dot, Tip } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { QioLogo } from "@/components/agents/AgentIcon";

export const NAV: { page: Page; label: string; icon: React.ReactNode; key: string }[] = [
  { page: "home", label: "总览", icon: <LayoutDashboard />, key: "1" },
  { page: "agents", label: "Agents", icon: <Bot />, key: "2" },
  { page: "traffic", label: "请求监控", icon: <Activity />, key: "3" },
  { page: "routing", label: "路由规则", icon: <GitBranch />, key: "4" },
  { page: "providers", label: "模型供应商", icon: <Cpu />, key: "5" },
  { page: "diagnostics", label: "网络与接入", icon: <Network />, key: "6" },
  { page: "settings", label: "偏好设置", icon: <Cog />, key: "7" },
];

export function Sidebar({ mode, onNavigate }: { mode: "full" | "icons"; onNavigate?: () => void }) {
  const s = useQio();
  const incident = hasIncident(s);
  const g = gatewayStatus(s);
  const streaming = s.requests.filter((r) => r.status === "streaming").length;
  const activeAgents = s.agents.filter((a) => a.running).length;
  const pendingUnknown = s.unknown.filter((u) => !u.ignored).length;
  const providerErrors = s.providers.filter((p) => p.health === "down").length;
  const full = mode === "full" && !s.sidebarCollapsed;
  const mainItems = NAV.filter((x) => x.page !== "settings");
  const settingsItem = NAV.find((x) => x.page === "settings")!;

  const go = (p: Page) => {
    s.setPage(p);
    onNavigate?.();
  };

  const renderBadge = (page: Page) => {
    if (page === "agents" && (activeAgents > 0 || pendingUnknown > 0)) {
      return (
        <span className="font-mono text-[10.5px] text-fg-3 tabular">
          {pendingUnknown > 0 ? `${activeAgents} · +${pendingUnknown}` : activeAgents}
        </span>
      );
    }
    if (page === "traffic" && streaming > 0) {
      return <span className="font-mono text-[10.5px] text-accent-fg tabular">{streaming}</span>;
    }
    if (page === "providers" && providerErrors > 0) {
      return <span className="font-mono text-[10.5px] font-semibold text-warn tabular">{providerErrors}!</span>;
    }
    if (page === "diagnostics" && incident) {
      return <Dot tone="warn" />;
    }
    return null;
  };

  const item = (
    n: (typeof NAV)[number] | { page: Page; label: string; icon: React.ReactNode; key?: string },
  ) => {
    const active = s.page === n.page;
    const badge = renderBadge(n.page);
    const btn = (
      <button
        onClick={() => go(n.page)}
        aria-current={active ? "page" : undefined}
        aria-label={n.label}
        className={cn(
          "group relative flex h-8.5 w-full items-center gap-2.5 rounded-lg text-[13px] font-medium transition-colors outline-none",
          full ? "px-2.5" : "justify-center px-0",
          active
            ? "bg-raised text-fg shadow-[0_1px_2px_rgba(15,23,42,0.06)] dark:shadow-none"
            : "text-fg-2 hover:bg-hover hover:text-fg",
        )}
      >
        <span
          className={cn(
            "flex size-4 shrink-0 items-center justify-center [&_svg]:size-[15px]",
            active ? "text-fg" : "text-fg-2 group-hover:text-fg",
          )}
        >
          {n.icon}
        </span>
        {full && <span className="flex-1 truncate text-left">{n.label}</span>}
        {full ? (
          badge ??
          (n.key ? (
            <span className="font-mono text-[10px] text-fg-3 opacity-0 transition-opacity group-hover:opacity-100">
              ⌘{n.key}
            </span>
          ) : null)
        ) : (
          badge && (
            <span className="absolute top-1.5 right-1.5">
              {n.page === "diagnostics" ? badge : <span className="block size-1.5 rounded-full bg-accent" />}
            </span>
          )
        )}
      </button>
    );
    return full ? (
      <React.Fragment key={n.page}>{btn}</React.Fragment>
    ) : (
      <Tip key={n.page} content={`${n.label}${n.key ? `  ⌘${n.key}` : ""}`} side="right">
        {btn}
      </Tip>
    );
  };

  return (
    <nav
      aria-label="主导航"
      className={cn(
        "flex h-full shrink-0 flex-col border-r border-line bg-side transition-[width] duration-150 select-none",
        full ? "w-[216px]" : "w-[58px]",
      )}
    >
      <div
        className={cn(
          "flex h-12 shrink-0 items-center border-b border-line",
          full ? "justify-between px-3.5" : "justify-center",
        )}
      >
        <div className="flex min-w-0 items-center gap-2">
          <QioLogo size={20} />
          {full && (
            <span className="truncate text-[13.5px] font-semibold tracking-tight text-fg">
              QioQio
            </span>
          )}
        </div>
        {full && (
          <span className="rounded bg-black/[0.05] px-1.5 py-0.5 font-mono text-[10px] text-fg-3 dark:bg-white/[0.06]">
            :{s.settings.ports.frontend}
          </span>
        )}
      </div>

      <div className={cn("thin-scroll flex flex-1 flex-col gap-0.5 overflow-y-auto py-3", full ? "px-2" : "px-1.5")}>
        {mainItems.map(item)}
      </div>

      {DEMO_MODE && (
        <div className={cn("flex flex-col gap-0.5 pb-2", full ? "px-2" : "px-1.5")}>
          {item({ page: "notes", label: "设计说明", icon: <BookOpen /> })}
          <DemoMenu full={full} />
        </div>
      )}

      <div className={cn("flex flex-col gap-0.5 border-t border-line py-2.5", full ? "px-2" : "px-1.5")}>
        {item(settingsItem)}
        {mode === "full" && (
          <button
            type="button"
            onClick={() => s.toggleSidebar()}
            aria-label={s.sidebarCollapsed ? "展开侧边栏" : "收起侧边栏"}
            className={cn(
              "flex h-8 w-full items-center gap-2.5 rounded-lg text-[12px] text-fg-3 transition-colors hover:bg-hover hover:text-fg",
              full ? "px-2.5" : "justify-center",
            )}
          >
            {s.sidebarCollapsed ? (
              <PanelLeftOpen className="size-4 shrink-0" />
            ) : (
              <>
                <PanelLeftClose className="size-4 shrink-0" />
                <span className="truncate">收起侧边栏</span>
              </>
            )}
          </button>
        )}
      </div>

      <div
        className={cn(
          "flex items-center gap-2 border-t border-line py-2 text-[11px] text-fg-3",
          full ? "px-3.5" : "justify-center",
        )}
      >
        <Dot tone={g.tone} />
        {full && (
          <span className="truncate tabular">
            qioqiod {g.label} · {s.connection === "open" ? "已连接" : "未连接"}
          </span>
        )}
      </div>
    </nav>
  );
}

function DemoMenu({ full }: { full: boolean }) {
  const s = useQio();
  const scenarios: { value: Scenario; label: string; hint: string }[] = [
    { value: "normal", label: "一切正常", hint: "" },
    { value: "provider-outage", label: "上游 Provider 故障", hint: "Anthropic 超时" },
    { value: "proxy-conflict", label: "系统代理被外部修改", hint: "冲突处理" },
    { value: "gateway-hang", label: "Gateway 无响应", hint: "自动修复" },
    { value: "stopped", label: "Gateway 已停止", hint: "" },
  ];
  return (
    <DropdownMenu
      side="top"
      align="start"
      entries={[
        {
          type: "radio",
          label: "演示场景（仅原型）",
          value: s.scenario,
          onChange: (v) => s.setScenario(v as Scenario),
          options: scenarios.map((x) => ({ value: x.value, label: x.label, hint: x.hint })),
        },
        { type: "separator" },
        { type: "item", label: "首次启动引导", onSelect: () => s.setOnboarding(true) },
        { type: "item", label: "模拟发现新 Agent", onSelect: () => s.discoverNewAgent() },
        { type: "item", label: "重置演示数据", onSelect: () => s.resetDemo() },
      ]}
      trigger={
        <button
          className={cn(
            "flex h-8 w-full items-center gap-2 rounded-lg text-[12.5px] text-fg-2 outline-none hover:bg-hover data-popup-open:bg-hover",
            full ? "px-2.5" : "justify-center",
          )}
          aria-label="原型演示"
        >
          <FlaskConical className="size-[15px]" />
          {full && (
            <>
              <span className="flex-1 text-left">原型演示</span>
              <span className="rounded border border-dashed border-fg-3/60 px-1 text-[9.5px] leading-[14px] text-fg-3">
                仅原型
              </span>
            </>
          )}
        </button>
      }
    />
  );
}
