import * as React from "react";
import {
  ChevronLeft,
  ChevronRight,
  Info,
  LayoutGrid,
  MoreHorizontal,
  Pin,
  Plus,
  Search,
  X,
} from "lucide-react";
import type { Agent } from "@/data/types";
import { cn } from "@/lib/cn";
import { useQio } from "@/store/useQio";
import { dockGroups, trafficOf, UNKNOWN_AGENT } from "@/store/selectors";
import { agentAccess, ACCESS_LABEL, agentStrategy } from "@/lib/routing";
import { ago } from "@/lib/format";
import { AgentIcon } from "./AgentIcon";
import { buildAgentMenu } from "./agentMenu";
import { strategyTag } from "./strategyTag";
import { ContextMenuArea, DropdownMenu } from "@/components/ui/menu";
import { Button } from "@/components/ui/button";
import { Chip, Pop, Tip, Kbd } from "@/components/ui/controls";
import { useLayout } from "@/components/shell/layout";

const DISCOVERY_LABEL: Record<Agent["discovery"], string> = {
  "installed-app": "已安装应用",
  "cli-found": "已发现 CLI",
  "web-site": "Web 站点",
  manual: "手动添加",
  unattributed: "无法确认来源",
};

export function AgentDock() {
  const s = useQio();
  const { dockIcon, narrow } = useLayout();
  const [query, setQuery] = React.useState("");
  const [menuFor, setMenuFor] = React.useState<string | null>(null);
  const scroller = React.useRef<HTMLDivElement>(null);
  const [edges, setEdges] = React.useState({ left: false, right: false });
  const searchRef = React.useRef<HTMLInputElement>(null);

  const groups = dockGroups(s.agents, s.requests, s.now);
  const q = query.trim().toLowerCase();
  const filt = (xs: Agent[]) =>
    q ? xs.filter((a) => a.name.toLowerCase().includes(q) || a.path.toLowerCase().includes(q)) : xs;
  const sections = [
    { key: "pinned", label: "置顶", items: filt(groups.pinned) },
    { key: "active", label: "活跃", items: filt(groups.active) },
    { key: "others", label: "其他", items: filt(groups.others) },
  ].filter((x) => x.items.length);
  const flat = sections.flatMap((x) => x.items);
  const all = [...flat, UNKNOWN_AGENT];
  const runningCount = s.agents.filter((a) => a.running).length;
  const hiddenCount = s.agents.filter((a) => a.hiddenFromDock).length;

  const updateEdges = React.useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    setEdges({
      left: el.scrollLeft > 4,
      right: el.scrollLeft + el.clientWidth < el.scrollWidth - 4,
    });
  }, []);
  React.useEffect(() => {
    updateEdges();
    const el = scroller.current;
    if (!el) return;
    const ro = new ResizeObserver(updateEdges);
    ro.observe(el);
    return () => ro.disconnect();
  }, [updateEdges, flat.length, dockIcon]);

  // Keep the selected tile visible.
  React.useEffect(() => {
    const el = scroller.current?.querySelector(
      `[data-agent="${s.selectedAgentId}"]`,
    ) as HTMLElement | null;
    el?.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "smooth" });
  }, [s.selectedAgentId]);

  React.useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        (e.metaKey || e.ctrlKey) &&
        e.key.toLowerCase() === "f" &&
        useQio.getState().page === "home"
      ) {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const focusTile = (id: string) =>
    (document.querySelector(`[data-dock-tile="${id}"]`) as HTMLElement | null)?.focus();
  const onKeyDown = (e: React.KeyboardEvent) => {
    const ids = all.map((a) => a.id);
    const i = ids.indexOf(s.selectedAgentId);
    if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
      e.preventDefault();
      const n =
        ids[
          Math.max(0, Math.min(ids.length - 1, (i < 0 ? 0 : i) + (e.key === "ArrowRight" ? 1 : -1)))
        ];
      s.selectAgent(n, false);
      requestAnimationFrame(() => focusTile(n));
    } else if ((e.key === "F10" && e.shiftKey) || e.key === "ContextMenu") {
      e.preventDefault();
      setMenuFor(s.selectedAgentId);
    } else if (
      e.key.toLowerCase() === "p" &&
      !e.metaKey &&
      s.selectedAgentId !== UNKNOWN_AGENT.id
    ) {
      s.togglePin(s.selectedAgentId);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      s.selectAgent(s.selectedAgentId, true);
    }
  };

  const scrollBy = (dir: number) =>
    scroller.current?.scrollBy({
      left: dir * (scroller.current.clientWidth * 0.7),
      behavior: "smooth",
    });
  const mask =
    edges.left && edges.right
      ? "linear-gradient(90deg, transparent 0, #000 40px, #000 calc(100% - 40px), transparent 100%)"
      : edges.left
        ? "linear-gradient(90deg, transparent 0, #000 40px)"
        : edges.right
          ? "linear-gradient(90deg, #000 calc(100% - 40px), transparent 100%)"
          : undefined;

  return (
    <section aria-label="Agent Dock">
      <div className="mb-2.5 flex flex-wrap items-center gap-x-3 gap-y-2 px-0.5">
        <div className="flex items-baseline gap-2">
          <h2 className="text-[15px] font-semibold tracking-tight">Agent</h2>
          <span className="text-[12px] text-fg-3 tabular">
            {s.agents.length} 个已发现 · {runningCount} 个运行中
            {hiddenCount > 0 && ` · ${hiddenCount} 个已隐藏`}
          </span>
          <Legend />
        </div>
        <div className="ml-auto flex items-center gap-1.5">
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-fg-3" />
            <input
              ref={searchRef}
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") setQuery("");
                if (e.key === "Enter" && flat[0]) {
                  s.selectAgent(flat[0].id, true);
                  focusTile(flat[0].id);
                }
              }}
              placeholder="查找 Agent"
              aria-label="查找 Agent"
              className={cn(
                "h-[26px] rounded-[7px] bg-black/[0.05] pr-7 pl-7 text-[12px] outline-none placeholder:text-fg-3 focus:bg-surface focus:shadow-[0_0_0_1px_var(--qq-accent),0_0_0_3.5px_var(--qq-accent-soft)] dark:bg-white/[0.07]",
                narrow ? "w-[130px]" : "w-[180px]",
              )}
            />
            {query ? (
              <button
                aria-label="清除"
                onClick={() => setQuery("")}
                className="absolute top-1/2 right-1.5 flex size-4 -translate-y-1/2 items-center justify-center rounded-full bg-fg-3/60 text-surface"
              >
                <X className="size-2.5" strokeWidth={3} />
              </button>
            ) : (
              <span className="absolute top-1/2 right-1.5 -translate-y-1/2">
                <Kbd>⌘F</Kbd>
              </span>
            )}
          </div>
          <Button size="sm" variant="ghost" onClick={() => s.setPage("agents")} className="gap-1">
            <LayoutGrid className="size-3.5" />
            {!narrow && "全部 Agent"}
          </Button>
        </div>
      </div>

      <div className="relative flex items-stretch rounded-[16px] bg-black/[0.035] p-1.5 shadow-[inset_0_0_0_0.5px_var(--qq-line)] dark:bg-white/[0.035]">
        <div className="relative min-w-0 flex-1">
          <div
            ref={scroller}
            role="toolbar"
            aria-label="Agent 列表，使用左右方向键切换，Shift+F10 打开菜单"
            onScroll={updateEdges}
            onKeyDown={onKeyDown}
            style={{ maskImage: mask, WebkitMaskImage: mask }}
            className="no-scrollbar flex items-stretch overflow-x-auto scroll-smooth"
          >
            {sections.length === 0 && (
              <div className="flex flex-1 items-center justify-center gap-2 px-4 py-6 text-[12px] text-fg-2">
                {s.connection !== "open" ? (
                  // 后台不可达：如实显示，不渲染模拟 Agent（migration map §2.3）。
                  query
                    ? `后台服务未连接，无法搜索「${query}」`
                    : "后台服务未连接，尚未加载已发现的 Agent"
                ) : (
                  <>
                    {query ? `没有匹配「${query}」的 Agent` : "尚未发现任何 Agent，等待后台扫描"}
                    {!query && (
                      <Button size="xs" variant="tinted" onClick={() => s.setAddAgent(true)}>
                        添加自定义 Agent
                      </Button>
                    )}
                  </>
                )}
              </div>
            )}
            {sections.map((sec, si) => (
              <React.Fragment key={sec.key}>
                {si > 0 && <Divider />}
                <div className="flex items-stretch" role="group" aria-label={sec.label}>
                  {sec.items.map((a) => (
                    <DockTile
                      key={a.id}
                      agent={a}
                      menuOpen={menuFor === a.id}
                      onMenuOpenChange={(v) => setMenuFor(v ? a.id : null)}
                      pinnedGroup={sec.key === "pinned"}
                    />
                  ))}
                </div>
              </React.Fragment>
            ))}
          </div>
          {edges.left && <ScrollBtn dir={-1} onClick={() => scrollBy(-1)} />}
          {edges.right && <ScrollBtn dir={1} onClick={() => scrollBy(1)} />}
        </div>
        <Divider />
        <div className="flex shrink-0 items-stretch" onKeyDown={onKeyDown}>
          <DockTile
            agent={UNKNOWN_AGENT}
            menuOpen={menuFor === UNKNOWN_AGENT.id}
            onMenuOpenChange={(v) => setMenuFor(v ? UNKNOWN_AGENT.id : null)}
          />
          <AddTile />
        </div>
      </div>
    </section>
  );
}

function Divider() {
  return <div aria-hidden className="mx-1 my-3 w-px shrink-0 bg-line-strong" />;
}

function ScrollBtn({ dir, onClick }: { dir: -1 | 1; onClick: () => void }) {
  return (
    <button
      aria-label={dir < 0 ? "向左滚动" : "向右滚动"}
      onClick={onClick}
      className={cn(
        "shadow-pop absolute top-[30px] z-10 flex size-6 items-center justify-center rounded-full bg-raised text-fg-2 hover:text-fg",
        dir < 0 ? "left-0.5" : "right-0.5",
      )}
    >
      {dir < 0 ? <ChevronLeft className="size-3.5" /> : <ChevronRight className="size-3.5" />}
    </button>
  );
}

function DockTile({
  agent,
  menuOpen,
  onMenuOpenChange,
  pinnedGroup,
}: {
  agent: Agent;
  menuOpen: boolean;
  onMenuOpenChange: (v: boolean) => void;
  pinnedGroup?: boolean;
}) {
  const s = useQio();
  const { dockIcon } = useLayout();
  const selected = s.selectedAgentId === agent.id;
  const isUnknown = agent.kind === "unknown";
  const t = trafficOf(agent.id, s.requests, s.now);
  const strategy = agentStrategy(agent, s.rules);
  const bypassed = strategy.kind === "bypass";
  const tag = strategyTag(agent, s.rules, s.models, s.settings);
  const entries = buildAgentMenu(agent, s);
  const unknownProcs = s.unknown.filter((u) => !u.ignored);
  const running = isUnknown ? unknownProcs.length > 0 && t.lastHour > 0 : agent.running;
  const hot = !bypassed && t.last60s > 0;
  const warm = !bypassed && !hot && t.lastHour > 0;

  const hover = (
    <div className="flex w-60 flex-col gap-1.5 py-1">
      <div className="flex items-center gap-2">
        <span className="font-semibold">{agent.name}</span>
        <Chip>{DISCOVERY_LABEL[agent.discovery]}</Chip>
      </div>
      <div className="truncate font-mono text-[11px] text-fg-3">
        {isUnknown ? `${unknownProcs.length} 个未归因进程` : agent.path}
      </div>
      <HoverRow
        k="进程"
        v={
          isUnknown
            ? unknownProcs.map((u) => `${u.process} ${u.pid}`).join("、") || "—"
            : agent.running
              ? `运行中 · ${agent.pids.length} 个进程`
              : `未运行 · 最近使用 ${ago(agent.lastUsedAt, s.now)}`
        }
      />
      <HoverRow
        k="流量"
        v={
          bypassed
            ? "已绕过，Gateway 不可见"
            : t.lastAt
              ? `1 小时 ${t.lastHour} 次 · 最后 ${ago(t.lastAt, s.now)}`
              : "暂无可观测请求"
        }
      />
      <HoverRow k="策略" v={tag.title} />
      {!isUnknown && <HoverRow k="接入" v={ACCESS_LABEL[agentAccess(agent, s.settings)]} />}
      <div className="pt-0.5 text-[11px] text-fg-3">点击设置策略 · 右键或 ··· 打开菜单</div>
    </div>
  );

  return (
    <ContextMenuArea entries={entries} className="group/tile relative flex shrink-0">
      <Tip content={hover} side="bottom" delay={700}>
        <button
          data-dock-tile={agent.id}
          data-agent={agent.id}
          tabIndex={selected ? 0 : -1}
          aria-pressed={selected}
          aria-label={`${agent.name}，${running ? "运行中" : "未运行"}，${hot ? `最近一分钟 ${t.last60s} 次请求` : "无近期流量"}，策略 ${tag.title}`}
          onClick={() => s.selectAgent(agent.id, true)}
          className={cn(
            "relative flex flex-col items-center rounded-[12px] px-1.5 pt-2.5 pb-2 outline-none transition-colors duration-100 focus-visible:ring-2 focus-visible:ring-accent/60",
            dockIcon >= 52 ? "w-[96px]" : "w-[82px]",
            selected
              ? "bg-surface shadow-[0_0_0_1.5px_var(--qq-accent),0_2px_8px_-2px_rgba(0,0,0,0.12)] dark:bg-white/[0.08]"
              : "hover:bg-black/[0.04] dark:hover:bg-white/[0.05]",
          )}
        >
          <span
            className={cn(
              "relative rounded-[14px] transition-transform duration-150 group-hover/tile:-translate-y-0.5",
              hot && t.streaming > 0 && "qq-pulse",
            )}
            style={{ width: dockIcon, height: dockIcon }}
          >
            <AgentIcon
              agent={agent}
              size={dockIcon}
              className={cn(isUnknown && "text-fg-2", !running && !isUnknown && "opacity-[0.88]")}
            />
            {(hot || warm) && (
              <span
                className={cn(
                  "absolute -top-1.5 -right-1.5 flex h-[17px] min-w-[17px] items-center justify-center rounded-full px-1 text-[10.5px] font-semibold text-white tabular ring-2 ring-[var(--qq-win)]",
                  hot ? "bg-accent" : "bg-fg-3",
                )}
              >
                {hot ? t.last60s : t.lastHour > 99 ? "99+" : t.lastHour}
              </span>
            )}
            {agent.isNew && (
              <span className="absolute -top-1.5 -left-1.5 rounded-full bg-ok px-1 text-[9.5px] leading-[1.45] font-bold text-white ring-2 ring-[var(--qq-win)]">
                新
              </span>
            )}
            {pinnedGroup && (
              <Pin
                className="absolute -bottom-0.5 -left-1 size-3 rotate-45 fill-fg-3 text-fg-3"
                aria-hidden
              />
            )}
          </span>
          <span
            aria-hidden
            className={cn(
              "mt-1.5 size-[4px] rounded-full",
              running ? "bg-fg/70" : "bg-transparent",
            )}
          />
          <span
            className={cn(
              "mt-1 w-full truncate text-center text-[12px] leading-tight",
              selected ? "font-semibold text-fg" : "text-fg",
            )}
          >
            {agent.name}
          </span>
          <span
            className={cn(
              "mt-1 max-w-full truncate rounded-[5px] px-1.5 text-[10.5px] leading-[1.45] font-medium",
              tag.tone === "plain" && "text-fg-3",
              tag.tone === "info" && "bg-accent-soft text-accent-fg",
              tag.tone === "neutral" && "bg-black/[0.05] text-fg-2 dark:bg-white/[0.08]",
              tag.tone === "violet" && "bg-violet-soft text-violet",
              tag.tone === "warn" && "bg-warn-soft text-warn",
              tag.tone === "off" && "text-fg-3 line-through decoration-fg-3/50",
            )}
          >
            {tag.text}
          </span>
        </button>
      </Tip>
      <DropdownMenu
        open={menuOpen}
        onOpenChange={onMenuOpenChange}
        entries={entries}
        trigger={
          <button
            aria-label={`${agent.name} 更多操作`}
            tabIndex={-1}
            className={cn(
              "absolute top-[30px] right-[3px] flex h-[18px] w-[20px] items-center justify-center rounded-full bg-raised/90 text-fg-2 shadow-[0_0_0_0.5px_var(--qq-line-strong),0_1px_2px_rgba(0,0,0,0.1)] transition-opacity duration-100 hover:text-fg data-popup-open:opacity-100",
              selected || menuOpen
                ? "opacity-100"
                : "opacity-0 group-hover/tile:opacity-100 focus-visible:opacity-100",
            )}
          >
            <MoreHorizontal className="size-3.5" />
          </button>
        }
      />
    </ContextMenuArea>
  );
}

function HoverRow({ k, v }: { k: string; v: string }) {
  return (
    <div className="flex gap-2 text-[12px]">
      <span className="w-8 shrink-0 text-fg-3">{k}</span>
      <span className="min-w-0 flex-1 text-fg">{v}</span>
    </div>
  );
}

function AddTile() {
  const { dockIcon } = useLayout();
  const setAddAgent = useQio((s) => s.setAddAgent);
  return (
    <button
      onClick={() => setAddAgent(true)}
      aria-label="添加自定义 Agent"
      className={cn(
        "group/add flex shrink-0 flex-col items-center rounded-[12px] px-1.5 pt-2.5 pb-2 text-fg-3 hover:bg-black/[0.04] hover:text-fg-2 dark:hover:bg-white/[0.05]",
        dockIcon >= 52 ? "w-[80px]" : "w-[70px]",
      )}
    >
      <span
        className="flex items-center justify-center rounded-[14px] border-[1.5px] border-dashed border-current/40"
        style={{ width: dockIcon, height: dockIcon }}
      >
        <Plus className="size-5" />
      </span>
      <span className="mt-[11px] text-[12px] leading-tight">添加</span>
    </button>
  );
}

function Legend() {
  return (
    <Pop
      openOnHover
      side="bottom"
      align="start"
      className="w-[290px] p-3"
      trigger={
        <button
          aria-label="Dock 图例"
          className="flex size-4 items-center justify-center self-center rounded-full text-fg-3 hover:text-fg"
        >
          <Info className="size-3.5" />
        </button>
      }
    >
      <div className="mb-2 text-[12px] font-semibold">三个维度，三种标记</div>
      <div className="flex flex-col gap-2.5 text-[12px]">
        <LegendRow
          mark={<span className="size-[4px] rounded-full bg-fg/70" />}
          title="进程状态"
          desc="图标下方小圆点 = 正在运行（同 macOS Dock）"
        />
        <LegendRow
          mark={
            <span className="flex gap-1">
              <span className="flex h-[15px] min-w-[15px] items-center justify-center rounded-full bg-accent px-1 text-[9.5px] font-bold text-white">
                3
              </span>
              <span className="flex h-[15px] min-w-[15px] items-center justify-center rounded-full bg-fg-3 px-1 text-[9.5px] font-bold text-white">
                12
              </span>
            </span>
          }
          title="可观测流量"
          desc="蓝色 = 最近 60 秒请求数（流式中带脉冲）；灰色 = 最近 1 小时"
        />
        <LegendRow
          mark={
            <span className="rounded-[4px] bg-accent-soft px-1 text-[10px] font-medium text-accent-fg">
              → sonnet
            </span>
          }
          title="路由策略"
          desc="名称下方标签；灰字表示继承默认"
        />
      </div>
    </Pop>
  );
}

function LegendRow({ mark, title, desc }: { mark: React.ReactNode; title: string; desc: string }) {
  return (
    <div className="flex items-start gap-2.5">
      <span className="flex h-4 w-14 shrink-0 items-center justify-center">{mark}</span>
      <span>
        <span className="font-medium">{title}</span>
        <span className="block text-[11.5px] text-fg-2">{desc}</span>
      </span>
    </div>
  );
}
