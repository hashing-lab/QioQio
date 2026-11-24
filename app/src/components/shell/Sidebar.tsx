import * as React from "react";
import {
  Activity,
  Blocks,
  BookOpen,
  Bot,
  Cpu,
  FlaskConical,
  GitBranch,
  LayoutDashboard,
  Network,
  Settings as Cog,
} from "lucide-react";
import type { Page, Scenario } from "@/data/types";
import { useQio } from "@/store/useQio";
import { hasIncident } from "@/store/selectors";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { cn } from "@/lib/cn";
import { Dot } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { QioLogo } from "@/components/agents/AgentIcon";

function SidebarToggleIcon({ collapsed }: { collapsed: boolean }) {
  return (
    <svg viewBox="0 0 18 18" fill="none" aria-hidden="true" className="size-[15px] shrink-0">
      <rect
        x="1.75"
        y="2.75"
        width="14.5"
        height="12.5"
        rx="2.75"
        stroke="currentColor"
        strokeWidth="1.35"
      />
      <rect
        x="2.4"
        y="3.4"
        width={collapsed ? "2.4" : "4.4"}
        height="11.2"
        rx="1.8"
        fill="currentColor"
        className={cn(
          "transition-all duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]",
          collapsed ? "opacity-10" : "opacity-[0.18]",
        )}
      />
      <line
        x1={collapsed ? "5.75" : "7.1"}
        y1="3.2"
        x2={collapsed ? "5.75" : "7.1"}
        y2="14.8"
        stroke="currentColor"
        strokeWidth="1.25"
        className="transition-all duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]"
      />
      <line
        x1="3.65"
        y1="6"
        x2={collapsed ? "4.4" : "5.55"}
        y2="6"
        stroke="currentColor"
        strokeWidth="1.2"
        strokeLinecap="round"
        className="transition-all duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]"
      />
      <line
        x1="3.65"
        y1="8.75"
        x2={collapsed ? "4.4" : "5.55"}
        y2="8.75"
        stroke="currentColor"
        strokeWidth="1.2"
        strokeLinecap="round"
        className="transition-all duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]"
      />
      <line
        x1="3.65"
        y1="11.5"
        x2={collapsed ? "4.4" : "5.55"}
        y2="11.5"
        stroke="currentColor"
        strokeWidth="1.2"
        strokeLinecap="round"
        className={cn(
          "transition-all duration-200 ease-[cubic-bezier(0.16,1,0.3,1)]",
          collapsed ? "opacity-45" : "opacity-100",
        )}
      />
    </svg>
  );
}

export function SidebarToggleButton({
  collapsed,
  size = "sm",
  onClick,
}: {
  collapsed: boolean;
  size?: "sm" | "md";
  onClick: () => void;
}) {
  const label = collapsed ? "展开侧边栏" : "收起侧边栏";
  return (
    <button
      type="button"
      data-tauri-drag-region="false"
      onClick={onClick}
      aria-label={label}
      title={label}
      className={cn(
        "qio-press inline-flex shrink-0 cursor-pointer items-center justify-center rounded-lg border border-line-strong/80 bg-raised/85 text-fg-2 shadow-[0_1px_1px_rgba(0,0,0,0.03)] hover:border-line-strong hover:bg-raised hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/40 focus-visible:outline-none dark:bg-white/[0.045] dark:hover:bg-white/[0.1]",
        size === "md" ? "size-8" : "size-7",
      )}
    >
      <SidebarToggleIcon collapsed={collapsed} />
    </button>
  );
}

export const NAV: { page: Page; label: string; icon: React.ReactNode; key: string }[] = [
  { page: "home", label: "总览", icon: <LayoutDashboard />, key: "1" },
  { page: "agents", label: "Agents", icon: <Bot />, key: "2" },
  { page: "capabilities", label: "能力中心", icon: <Blocks />, key: "3" },
  { page: "traffic", label: "请求监控", icon: <Activity />, key: "4" },
  { page: "routing", label: "路由规则", icon: <GitBranch />, key: "5" },
  { page: "providers", label: "模型供应商", icon: <Cpu />, key: "6" },
  { page: "diagnostics", label: "网络与接入", icon: <Network />, key: "7" },
  { page: "settings", label: "偏好设置", icon: <Cog />, key: "8" },
];

export function Sidebar({
  onNavigate,
  showTrafficLightInset = false,
}: {
  onNavigate?: () => void;
  showTrafficLightInset?: boolean;
}) {
  const s = useQio();
  const incident = hasIncident(s);
  const streaming = s.requests.filter((r) => r.status === "streaming").length;
  const activeAgents = s.agents.filter((a) => a.running).length;
  const pendingUnknown = s.unknown.filter((u) => !u.ignored).length;
  const enabledPlugins = s.plugins.filter((p) => p.state === "enabled").length;
  const pluginErrors = s.plugins.filter((p) => Boolean(p.lastError)).length;
  const capSummary = summarizeCapabilities(s.capabilities, s.plugins);
  const providerErrors = s.providers.filter((p) => p.health === "down").length;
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
    if (page === "capabilities") {
      const warnCount = pluginErrors + capSummary.unresolvedConflictsCount;
      if (warnCount > 0) {
        return (
          <span
            className="font-mono text-[10.5px] font-semibold text-warn tabular"
            title={`${pluginErrors} 个插件异常 · ${capSummary.unresolvedConflictsCount} 个未处理冲突`}
          >
            {warnCount}!
          </span>
        );
      }
      if (capSummary.totalSkills > 0 || capSummary.totalMcpServers > 0 || enabledPlugins > 0) {
        return (
          <span className="font-mono text-[10.5px] text-fg-3 tabular">
            {capSummary.totalSkills + capSummary.totalMcpServers + enabledPlugins}
          </span>
        );
      }
      return null;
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
    return (
      <button
        key={n.page}
        onClick={() => go(n.page)}
        aria-current={active ? "page" : undefined}
        aria-label={n.label}
        className={cn(
          "group relative flex h-8.5 w-full items-center gap-2.5 rounded-lg px-2.5 text-[13px] font-medium transition-colors outline-none",
          active
            ? "bg-raised text-fg shadow-[0_1px_2px_rgba(15,23,42,0.06)] dark:shadow-none"
            : "text-fg-2 hover:bg-hover hover:text-fg",
        )}
      >
        <span
          className={cn(
            "flex size-4 shrink-0 items-center justify-center transition-transform duration-150 group-hover:scale-105 [&_svg]:size-[15px]",
            active ? "text-fg" : "text-fg-2 group-hover:text-fg",
          )}
        >
          {n.icon}
        </span>
        <span className="flex-1 truncate text-left">{n.label}</span>
        {badge ??
          (n.key ? (
            <span className="font-mono text-[10px] text-fg-3 opacity-0 transition-opacity group-hover:opacity-100">
              ⌘{n.key}
            </span>
          ) : null)}
      </button>
    );
  };

  return (
    <nav
      aria-label="主导航"
      className={cn(
        "flex h-full shrink-0 flex-col border-r border-line bg-side select-none",
        showTrafficLightInset ? "w-[224px]" : "w-[212px]",
      )}
    >
      <div
        data-tauri-drag-region="deep"
        className={cn(
          "flex h-12 shrink-0 items-center justify-end border-b border-line pr-3",
          showTrafficLightInset ? "pl-[122px]" : "pl-[50px]",
        )}
      >
        <div className="flex min-w-0 items-center gap-2">
          <QioLogo size={18} />
          <span className="truncate text-[13.5px] font-semibold tracking-tight text-fg">
            QioQio
          </span>
        </div>
      </div>

      <div className="thin-scroll flex flex-1 flex-col gap-0.5 overflow-y-auto px-2 py-3">
        {mainItems.map(item)}
      </div>

      {DEMO_MODE && (
        <div className="flex flex-col gap-0.5 px-2 pb-2">
          {item({ page: "notes", label: "设计说明", icon: <BookOpen /> })}
          <DemoMenu />
        </div>
      )}

      <div className="flex flex-col gap-0.5 border-t border-line px-2 py-2.5">
        {item(settingsItem)}
      </div>
    </nav>
  );
}

function DemoMenu() {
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
          className="flex h-8 w-full items-center gap-2 rounded-lg px-2.5 text-[12.5px] text-fg-2 outline-none hover:bg-hover data-popup-open:bg-hover"
          aria-label="原型演示"
        >
          <FlaskConical className="size-[15px]" />
          <span className="flex-1 text-left">原型演示</span>
          <span className="rounded border border-dashed border-fg-3/60 px-1 text-[9.5px] leading-[14px] text-fg-3">
            仅原型
          </span>
        </button>
      }
    />
  );
}
