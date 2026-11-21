import * as React from "react";
import {
  Activity,
  AppWindow,
  BookOpen,
  FlaskConical,
  House,
  Route,
  Server,
  Settings as Cog,
  Stethoscope,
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
  { page: "home", label: "控制中心", icon: <House />, key: "1" },
  { page: "traffic", label: "请求记录", icon: <Activity />, key: "2" },
  { page: "routing", label: "路由规则", icon: <Route />, key: "3" },
  { page: "providers", label: "模型与上游", icon: <Server />, key: "4" },
  { page: "agents", label: "Agent 与接入", icon: <AppWindow />, key: "5" },
  { page: "diagnostics", label: "网络诊断", icon: <Stethoscope />, key: "6" },
  { page: "settings", label: "设置", icon: <Cog />, key: "7" },
];

export function Sidebar({ mode, onNavigate }: { mode: "full" | "icons"; onNavigate?: () => void }) {
  const s = useQio();
  const incident = hasIncident(s);
  const g = gatewayStatus(s);
  const streaming = s.requests.filter((r) => r.status === "streaming").length;
  const full = mode === "full";
  const go = (p: Page) => {
    s.setPage(p);
    onNavigate?.();
  };

  const item = (
    n: (typeof NAV)[number] | { page: Page; label: string; icon: React.ReactNode; key?: string },
  ) => {
    const active = s.page === n.page;
    const badge =
      n.page === "diagnostics" && incident ? (
        <Dot tone="warn" />
      ) : n.page === "traffic" && streaming > 0 ? (
        <span className="text-[11px] text-fg-3 tabular">{streaming}</span>
      ) : null;
    const btn = (
      <button
        onClick={() => go(n.page)}
        aria-current={active ? "page" : undefined}
        className={cn(
          "relative flex h-[28px] w-full items-center gap-2 rounded-[7px] text-[13px] outline-none",
          full ? "px-2" : "justify-center",
          active
            ? "bg-black/[0.08] font-medium text-fg dark:bg-white/[0.11]"
            : "text-fg hover:bg-black/[0.04] dark:hover:bg-white/[0.05]",
        )}
      >
        <span
          className={cn(
            "flex size-4 items-center justify-center [&_svg]:size-[15px]",
            active ? "text-accent" : "text-fg-2",
          )}
        >
          {n.icon}
        </span>
        {full && <span className="flex-1 truncate text-left">{n.label}</span>}
        {full
          ? badge
          : badge && (
              <span className="absolute top-1 right-1.5">
                {n.page === "diagnostics" ? badge : null}
              </span>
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
        "flex h-full shrink-0 flex-col border-r border-line bg-side backdrop-blur-2xl",
        full ? "w-[212px]" : "w-[60px]",
      )}
    >
      <div className={cn("flex h-[52px] shrink-0 items-center", full ? "px-4" : "justify-center")}>
        
      </div>
      <div className={cn("flex items-center gap-2 pb-3", full ? "px-4" : "justify-center")}>
        <QioLogo size={full ? 22 : 24} />
        {full && (
          <div className="min-w-0">
            <div className="text-[13.5px] leading-tight font-semibold tracking-tight">QioQio</div>
            <div className="text-[10.5px] leading-tight text-fg-3">AI Traffic Gateway</div>
          </div>
        )}
      </div>
      <div className={cn("flex flex-col gap-[2px]", full ? "px-2.5" : "px-2")}>{NAV.map(item)}</div>
      <div className="flex-1" />
      {DEMO_MODE && (
        <div className={cn("flex flex-col gap-[2px] pb-2", full ? "px-2.5" : "px-2")}>
          {item({ page: "notes", label: "设计说明", icon: <BookOpen /> })}
          <DemoMenu full={full} />
        </div>
      )}
      <div
        className={cn(
          "flex items-center gap-2 border-t border-line py-2.5 text-[11.5px] text-fg-2",
          full ? "px-4" : "justify-center",
        )}
      >
        <Dot tone={g.tone} />
        {full && (
          <span className="truncate">
            qioqiod {g.label} · :{s.settings.ports.frontend}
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
            "flex h-[28px] w-full items-center gap-2 rounded-[7px] text-[13px] text-fg-2 outline-none hover:bg-black/[0.04] data-popup-open:bg-black/[0.06] dark:hover:bg-white/[0.05]",
            full ? "px-2" : "justify-center",
          )}
          aria-label="原型演示"
        >
          <FlaskConical className="size-[15px]" />
          {full && (
            <>
              <span className="flex-1 text-left">原型演示</span>
              <span className="rounded-[4px] border border-dashed border-fg-3/60 px-1 text-[9.5px] leading-[14px] text-fg-3">
                仅原型
              </span>
            </>
          )}
        </button>
      }
    />
  );
}
