import * as React from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Blocks, CornerDownLeft, GitBranch, Network, RefreshCw, RotateCcw, Search, Stethoscope, Power } from "lucide-react";
import { useQio } from "@/store/useQio";
import { windowRef } from "@/components/ui/window-ref";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { UNKNOWN_AGENT } from "@/store/selectors";
import { strategyTag } from "@/components/agents/strategyTag";
import { NAV } from "./Sidebar";
import { cn } from "@/lib/cn";

type Cmd = {
  id: string;
  group: string;
  label: string;
  hint?: string;
  icon: React.ReactNode;
  run: () => void;
};

export function CommandPalette() {
  const s = useQio();
  const [q, setQ] = React.useState("");
  const [i, setI] = React.useState(0);
  React.useEffect(() => {
    if (s.paletteOpen) {
      setQ("");
      setI(0);
    }
  }, [s.paletteOpen]);

  const close = () => s.setPalette(false);
  const proxyActive = s.proxy.status === "active" || s.proxy.status === "conflict";
  const agentList = s.unknown.length > 0 ? [...s.agents, UNKNOWN_AGENT] : s.agents;
  const cmds: Cmd[] = [
    ...agentList.map((a) => ({
      id: "a-" + a.id,
      group: "Agent",
      label: a.name,
      hint: strategyTag(a, s.rules, s.models, s.settings, s.requests).text,
      icon: <AgentIcon agent={a} size={18} className={a.kind === "unknown" ? "text-fg-2" : ""} />,
      run: () => {
        s.setPage("agents");
        s.selectAgent(a.id, true);
      },
    })),
    ...NAV.map((n) => ({
      id: "p-" + n.page,
      group: "页面",
      label: n.label,
      hint: `⌘${n.key}`,
      icon: <span className="text-fg-2 [&_svg]:size-4">{n.icon}</span>,
      run: () => s.setPage(n.page),
    })),
    {
      id: "sub-cap-skills",
      group: "子视图",
      label: "能力中心 → Skills",
      icon: <Blocks className="size-4 text-fg-2" />,
      run: () => {
        s.setCapabilitiesTab("skills");
        s.setPage("capabilities");
      },
    },
    {
      id: "sub-cap-mcp",
      group: "子视图",
      label: "能力中心 → MCP",
      icon: <Blocks className="size-4 text-fg-2" />,
      run: () => {
        s.setCapabilitiesTab("mcp");
        s.setPage("capabilities");
      },
    },
    {
      id: "sub-cap-conflicts",
      group: "子视图",
      label: "能力中心 → 冲突处理",
      icon: <Blocks className="size-4 text-fg-2" />,
      run: () => {
        s.setCapabilitiesTab("conflicts");
        s.setPage("capabilities");
      },
    },
    {
      id: "sub-cap-policies",
      group: "子视图",
      label: "能力中心 → 使用策略",
      icon: <Blocks className="size-4 text-fg-2" />,
      run: () => {
        s.setCapabilitiesTab("policies");
        s.setPage("capabilities");
      },
    },
    {
      id: "sub-route-ext",
      group: "子视图",
      label: "路由规则 → 扩展",
      icon: <GitBranch className="size-4 text-fg-2" />,
      run: () => {
        s.setRoutingTab("advanced");
        s.setRoutingAdvancedTab("extensions");
        s.setPage("routing");
      },
    },
    {
      id: "sub-diag-cfg",
      group: "子视图",
      label: "网络与接入 → 接入配置",
      icon: <Network className="size-4 text-fg-2" />,
      run: () => {
        s.setNetworkTab("access");
        s.setPage("diagnostics");
      },
    },
    {
      id: "c-scan-cap",
      group: "操作",
      label: "重新扫描本机能力",
      icon: <RefreshCw className="size-4 text-fg-2" />,
      run: () => {
        void s.scanCapabilities();
      },
    },
    {
      id: "c-take",
      group: "操作",
      label: proxyActive ? "停止接管" : "启用接管",
      icon: <Power className="size-4 text-fg-2" />,
      run: () => s.setTakeover(!proxyActive),
    },
    ...(proxyActive
      ? [
          {
            id: "c-restore",
            group: "操作",
            label: "恢复原始代理配置",
            icon: <RotateCcw className="size-4 text-fg-2" />,
            run: () => s.restoreProxy(),
          } satisfies Cmd,
        ]
      : []),
    {
      id: "c-check",
      group: "操作",
      label: "运行网络检查",
      icon: <Stethoscope className="size-4 text-fg-2" />,
      run: () => {
        s.setNetworkTab("diagnostics");
        s.setPage("diagnostics");
        s.runChecks();
      },
    },
  ];
  const ql = q.trim().toLowerCase();
  const list = ql
    ? cmds.filter((c) => c.label.toLowerCase().includes(ql) || c.group.toLowerCase().includes(ql))
    : cmds;
  const run = (c?: Cmd) => {
    if (!c) return;
    close();
    c.run();
  };

  return (
    <Dialog.Root open={s.paletteOpen} onOpenChange={(v) => s.setPalette(v)}>
      <Dialog.Portal container={windowRef}>
        <Dialog.Backdrop className="absolute inset-0 z-[88] bg-black/10 transition-opacity duration-100 data-ending-style:opacity-0 data-starting-style:opacity-0 dark:bg-black/30" />
        <Dialog.Popup
          aria-label="快速跳转"
          className="shadow-pop absolute top-[72px] left-1/2 z-[89] flex max-h-[min(460px,calc(100%-100px))] w-[min(560px,calc(100%-32px))] -translate-x-1/2 flex-col overflow-hidden rounded-[14px] bg-raised/95 backdrop-blur-2xl outline-none transition-[opacity,scale] duration-120 data-ending-style:scale-[0.98] data-ending-style:opacity-0 data-starting-style:scale-[0.98] data-starting-style:opacity-0"
        >
          <div className="flex items-center gap-2.5 border-b border-line px-4">
            <Search className="size-4 text-fg-3" />
            <input
              autoFocus
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={q}
              onChange={(e) => {
                setQ(e.target.value);
                setI(0);
              }}
              onKeyDown={(e) => {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setI((x) => Math.min(list.length - 1, x + 1));
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setI((x) => Math.max(0, x - 1));
                }
                if (e.key === "Enter") run(list[i]);
              }}
              placeholder="搜索 Agent、页面或操作…"
              className="h-12 flex-1 bg-transparent text-[15px] outline-none placeholder:text-fg-3"
            />
          </div>
          <div className="thin-scroll overflow-y-auto p-1.5">
            {list.length === 0 && (
              <div className="px-3 py-6 text-center text-[12px] text-fg-3">没有结果</div>
            )}
            {list.map((c, idx) => (
              <React.Fragment key={c.id}>
                {(idx === 0 || list[idx - 1].group !== c.group) && (
                  <div className="px-2.5 pt-2 pb-1 text-[11px] font-semibold text-fg-3">
                    {c.group}
                  </div>
                )}
                <button
                  onMouseMove={() => setI(idx)}
                  onClick={() => run(c)}
                  className={cn(
                    "flex h-9 w-full items-center gap-2.5 rounded-[8px] px-2.5 text-left text-[13px]",
                    idx === i ? "bg-accent text-white" : "",
                  )}
                >
                  {c.icon}
                  <span className="flex-1 truncate">{c.label}</span>
                  {c.hint && (
                    <span
                      className={cn("text-[11.5px]", idx === i ? "text-white/75" : "text-fg-3")}
                    >
                      {c.hint}
                    </span>
                  )}
                  {idx === i && <CornerDownLeft className="size-3.5 text-white/80" />}
                </button>
              </React.Fragment>
            ))}
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
