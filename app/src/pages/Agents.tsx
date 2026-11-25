import * as React from "react";
import {
  Bot,
  Globe,
  MoreHorizontal,
  Play,
  Plus,
  RefreshCw,
  ShieldAlert,
  Square,
  UserPlus,
} from "lucide-react";
import type { AgentKind } from "@/data/types";
import type { ObservedSiteCandidate, WebProtocolCapability } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { useQio } from "@/store/useQio";
import { trafficOf, UNKNOWN_AGENT } from "@/store/selectors";
import { agentIngressText, agentStrategy } from "@/lib/routing";
import { ago, clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { Drawer } from "@/components/ui/dialog";
import {
  DisclosureSection,
  EmptyState,
  NotImplementedBanner,
  SearchInput,
  SectionCard,
} from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { strategyTag } from "@/components/agents/strategyTag";

const ATTR_LABEL: Record<"high" | "medium" | "unknown", { label: string; tone: "emerald" | "amber" | "zinc" }> = {
  high: { label: "已验证身份", tone: "emerald" },
  medium: { label: "启发式推断", tone: "amber" },
  unknown: { label: "未知来源", tone: "zinc" },
};

const UNKNOWN_VERIFY_LABEL: Record<
  "authoritative" | "best_effort" | "unknown",
  { label: string; tone: "emerald" | "amber" | "zinc" }
> = {
  authoritative: { label: "已验证进程身份", tone: "emerald" },
  best_effort: { label: "启发式推断", tone: "amber" },
  unknown: { label: "无法识别", tone: "zinc" },
};

const KIND_LABEL: Record<AgentKind, string> = {
  cli: "CLI",
  app: "桌面端",
  web: "Web",
  custom: "自定义",
  unknown: "未知",
};

function webCapBadgeLabel(cap: WebProtocolCapability): string {
  switch (cap) {
    case "observed_traffic_only":
      return "流量观测";
    case "site_adapter_read_only":
      return "只读适配器";
    case "site_adapter_enhanced":
      return "协议增强";
    default:
      return "仅登记";
  }
}

export function Agents() {
  const s = useQio();
  const [search, setSearch] = React.useState("");
  const [kindFilter, setKindFilter] = React.useState<"all" | "cli" | "app" | "web" | "custom">("all");
  const [statusFilter, setStatusFilter] = React.useState<"all" | "running" | "taken" | "bypassed">("all");
  const [sortBy, setSortBy] = React.useState<"recent" | "requests" | "cost" | "status" | "name">("recent");
  const [showHidden, setShowHidden] = React.useState(false);
  const [scanning, setScanning] = React.useState(false);
  const [observedSites, setObservedSites] = React.useState<ObservedSiteCandidate[]>([]);
  const pendingUnknown = s.unknown.filter((u) => !u.ignored);
  const [unknownOpen, setUnknownOpen] = React.useState(
    () => s.agentsTab === "unknown" || pendingUnknown.length > 0,
  );
  const [launchOpen, setLaunchOpen] = React.useState(() => s.launchSessions.length > 0);
  const offline = s.connection !== "open";
  const hiddenCount = s.agents.filter((a) => a.hiddenFromDock).length;

  const loadObservedSites = React.useCallback(async () => {
    if (offline) return;
    try {
      const res = await api.observedSites();
      const sites = Array.isArray(res.sites)
        ? res.sites.map((site) => ({
            ...site,
            siteDomains: Array.isArray(site.siteDomains) ? site.siteDomains : [],
            browsers: Array.isArray(site.browsers) ? site.browsers : [],
          }))
        : [];
      setObservedSites(sites);
    } catch {
      /* daemon 暂未开启或不支持时不注入模拟数据 */
    }
  }, [offline]);

  React.useEffect(() => {
    void loadObservedSites();
  }, [loadObservedSites]);

  React.useEffect(() => {
    if (s.agentsTab === "unknown") {
      setUnknownOpen(true);
    }
  }, [s.agentsTab]);

  const registeredWebHosts = React.useMemo(() => {
    const hosts = new Set<string>();
    for (const a of s.agents) {
      if (a.kind !== "web") continue;
      for (const d of a.siteDomains ?? []) hosts.add(d.toLowerCase());
      if (a.siteUrl) {
        try {
          hosts.add(new URL(a.siteUrl).hostname.toLowerCase());
        } catch {
          /* ignore */
        }
      }
    }
    return hosts;
  }, [s.agents]);

  const pendingWebSites = React.useMemo(
    () =>
      observedSites.filter(
        (site) =>
          !site.alreadyRegistered &&
          !registeredWebHosts.has(site.canonicalHost.toLowerCase()) &&
          !registeredWebHosts.has(site.host.toLowerCase()),
      ),
    [observedSites, registeredWebHosts],
  );

  const agentTrafficStats = React.useMemo(() => {
    const stats = new Map<string, { count: number; cost: number }>();
    for (const r of s.requests) {
      if (!r.app) continue;
      const cur = stats.get(r.app) ?? { count: 0, cost: 0 };
      cur.count += 1;
      cur.cost += r.costEstimate ?? 0;
      stats.set(r.app, cur);
    }
    return stats;
  }, [s.requests]);

  const filteredAgents = React.useMemo(() => {
    const q = search.trim().toLowerCase();
    const list = s.agents.filter((a) => {
      if (!showHidden && a.hiddenFromDock) return false;
      if (kindFilter !== "all" && a.kind !== kindFilter) return false;
      const strat = agentStrategy(a, s.rules);
      const takenOver = strat.kind !== "bypass";
      if (statusFilter === "running" && !a.running) return false;
      if (statusFilter === "taken" && !takenOver) return false;
      if (statusFilter === "bypassed" && takenOver) return false;
      if (!q) return true;
      return `${a.name} ${a.path} ${a.endpoint} ${a.siteUrl ?? ""} ${(a.siteDomains ?? []).join(" ")} ${a.nativeModels.join(" ")}`
        .toLowerCase()
        .includes(q);
    });
    return [...list].sort((a, b) => {
      if (sortBy === "name") return a.name.localeCompare(b.name);
      if (sortBy === "requests") {
        const diff = (agentTrafficStats.get(b.id)?.count ?? 0) - (agentTrafficStats.get(a.id)?.count ?? 0);
        return diff || Number(b.pinned) - Number(a.pinned) || (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0);
      }
      if (sortBy === "cost") {
        const diff = (agentTrafficStats.get(b.id)?.cost ?? 0) - (agentTrafficStats.get(a.id)?.cost ?? 0);
        return diff || Number(b.pinned) - Number(a.pinned) || (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0);
      }
      if (sortBy === "status") {
        return Number(b.running) - Number(a.running) || Number(b.pinned) - Number(a.pinned);
      }
      return (
        Number(b.pinned) - Number(a.pinned) ||
        Number(b.running) - Number(a.running) ||
        (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0)
      );
    });
  }, [s.agents, s.rules, agentTrafficStats, search, kindFilter, statusFilter, sortBy, showHidden]);

  const scan = async () => {
    setScanning(true);
    try {
      await Promise.all([s.refreshAgentDiscovery(), loadObservedSites()]);
    } finally {
      setScanning(false);
    }
  };

  const addObservedWebSite = (site: ObservedSiteCandidate) => {
    s.addAgent({
      name: site.name,
      kind: "web",
      path: site.siteUrl,
      siteUrl: site.siteUrl,
      siteDomains: site.siteDomains ?? [],
      faviconUrl: site.faviconUrl,
      siteAdapterId: site.siteAdapterId,
      protocolCapability: site.protocolCapability,
      mitmAuthorized: false,
    });
    setObservedSites((prev) =>
      prev.map((item) =>
        item.canonicalHost === site.canonicalHost ? { ...item, alreadyRegistered: true } : item,
      ),
    );
  };

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1360px] flex-col gap-5">
        {s.apiCapabilities.discovery === "not_implemented" && (
          <NotImplementedBanner
            title="Agent 发现接口暂未接线 (501)"
            detail="当前 Rust daemon 尚未开放 /api/discovery 与 /api/applications；已连接请求中的进程身份与 JA4 画像仍可在「请求监控」查看。"
          />
        )}

        {/* 筛选与操作栏 */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <SearchInput
              value={search}
              onChange={setSearch}
              placeholder="搜索名称、路径、域名或模型..."
              className="w-[220px]"
            />
            <Segmented
              value={kindFilter}
              onChange={(v) => setKindFilter(v as typeof kindFilter)}
              options={[
                { value: "all", label: `全部 · ${s.agents.length}` },
                { value: "cli", label: `CLI · ${s.agents.filter((x) => x.kind === "cli").length}` },
                { value: "app", label: `桌面端 · ${s.agents.filter((x) => x.kind === "app").length}` },
                { value: "web", label: `Web · ${s.agents.filter((x) => x.kind === "web").length}` },
                { value: "custom", label: "自定义" },
              ]}
            />
            <Select
              ariaLabel="按状态筛选"
              value={statusFilter}
              onChange={(v) => setStatusFilter(v as typeof statusFilter)}
              options={[
                { value: "all", label: "全部状态" },
                { value: "running", label: "仅运行中" },
                { value: "taken", label: "已接管" },
                { value: "bypassed", label: "已绕过" },
              ]}
              className="w-[115px]"
            />
            <Select
              ariaLabel="排序方式"
              value={sortBy}
              onChange={(v) => setSortBy(v as typeof sortBy)}
              options={[
                { value: "recent", label: "置顶与最近" },
                { value: "requests", label: "请求量优先" },
                { value: "cost", label: "费用优先" },
                { value: "status", label: "运行状态优先" },
                { value: "name", label: "按名称 A-Z" },
              ]}
              className="w-[125px]"
            />
            {hiddenCount > 0 && (
              <Button
                size="sm"
                variant={showHidden ? "primary" : "ghost"}
                onClick={() => setShowHidden((v) => !v)}
              >
                {showHidden ? "隐藏已折叠项" : `显示已隐藏 (${hiddenCount})`}
              </Button>
            )}
          </div>
          <div className="flex items-center gap-2">
            <Button size="sm" disabled={scanning || offline} onClick={() => void scan()}>
              {scanning ? <Spinner /> : <RefreshCw className="size-3" />} 刷新发现
            </Button>
            <Button size="sm" variant="primary" onClick={() => s.setAddAgent(true)}>
              <Plus className="size-3" /> 添加 Agent
            </Button>
          </div>
        </div>

        {/* 主表格：默认保持简洁紧凑，详细会话与统计放进右侧 Inspector */}
        <SectionCard>
          {filteredAgents.length === 0 ? (
            <div className="p-5">
              <EmptyState
                icon={<Bot className="size-5" />}
                title={offline ? "后台服务未连接" : "暂无已识别 Agent"}
                description={
                  offline
                    ? "启动并连接 qioqio-daemon 后将显示可管理的 CLI 与桌面应用。"
                    : s.apiCapabilities.discovery === "not_implemented"
                      ? "后端 /api/discovery 暂不可用 (501)；当前仅展示真实接口返回结果，不注入模拟数据。"
                      : "未匹配到符合筛选条件的 Agent，可调整搜索词或点击「添加 Agent」。"
                }
              />
            </div>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full min-w-[820px] table-fixed border-collapse text-[12.5px]">
                <thead>
                  <tr className="h-8 border-b border-line text-left text-[11px] text-fg-3">
                    <th className="w-[210px] px-4 font-medium">Agent / 应用</th>
                    <th className="w-[155px] px-3 font-medium">类型与接入方式</th>
                    <th className="w-[115px] px-3 font-medium">身份等级</th>
                    <th className="w-[175px] px-3 font-medium">当前模型 / 策略</th>
                    <th className="w-[135px] px-3 font-medium">最近活动</th>
                    <th className="w-[95px] px-3 text-right font-medium">QioQio 接管</th>
                    <th className="w-[46px] px-2 text-right font-medium" />
                  </tr>
                </thead>
                <tbody className="divide-y divide-line">
                  {filteredAgents.map((a) => {
                    const tag = strategyTag(a, s.rules, s.models, s.settings);
                    const strat = agentStrategy(a, s.rules);
                    const t = trafficOf(a.id, s.requests, s.now);
                    const attrMeta = ATTR_LABEL[a.attribution];
                    const takenOver = strat.kind !== "bypass";
                    return (
                      <tr
                        key={a.id}
                        onClick={() => s.selectAgent(a.id, true)}
                        className={cn(
                          "h-12 cursor-default hover:bg-hover",
                          s.selectedAgentId === a.id && s.inspectorOpen && "bg-accent-soft",
                          a.hiddenFromDock && "opacity-65",
                        )}
                      >
                        <td className="px-4">
                          <div className="flex min-w-0 items-center gap-2.5">
                            <AgentIcon agent={a} size={24} />
                            <div className="min-w-0">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate font-medium text-fg">{a.name}</span>
                                <StatusIndicator
                                  tone={
                                    a.running
                                      ? "emerald"
                                      : a.installState === "missing"
                                        ? "red"
                                        : a.installState === "config_only"
                                          ? "amber"
                                          : "zinc"
                                  }
                                    label={
                                      a.running
                                        ? "运行中"
                                        : a.installState === "web" || a.kind === "web"
                                          ? "Web 站点"
                                          : a.installState === "config_only"
                                            ? "仅配置目录"
                                            : a.installState === "missing"
                                              ? "路径已失效"
                                              : a.installState === "manual"
                                                ? "手动配置"
                                                : "已安装"
                                    }
                                  compact
                                />
                                {a.hiddenFromDock && <Chip>已隐藏</Chip>}
                              </div>
                              <div className="truncate font-mono text-[10.5px] text-fg-3">{a.path}</div>
                            </div>
                          </div>
                        </td>
                        <td className="px-3 text-[11.5px] text-fg-2">
                          <div>{KIND_LABEL[a.kind]}</div>
                          <div className="truncate text-[10.5px] text-fg-3">
                            {agentIngressText(a, s.settings)}
                          </div>
                        </td>
                        <td className="px-3">
                          <StatusIndicator tone={attrMeta.tone} label={attrMeta.label} compact />
                        </td>
                        <td className="px-3">
                          <Chip tone={tag.tone === "plain" ? "neutral" : tag.tone}>{tag.text}</Chip>
                        </td>
                        <td className="px-3 text-[11.5px] text-fg-2 tabular">
                          {t.lastAt
                            ? ago(t.lastAt, s.now)
                            : a.lastUsedAt
                              ? ago(a.lastUsedAt, s.now)
                              : "暂无记录"}
                        </td>
                        <td
                          className="px-3 text-right"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <Switch
                            size="sm"
                            checked={takenOver}
                            disabled={offline}
                            onChange={(v) =>
                              s.setAgentStrategy(a.id, v ? { kind: "inherit" } : { kind: "bypass" })
                            }
                            label={`接管 ${a.name}`}
                          />
                        </td>
                        <td
                          className="px-2 text-right"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <DropdownMenu
                            align="end"
                            entries={[
                              {
                                type: "item",
                                label: "查看详情与策略",
                                onSelect: () => s.selectAgent(a.id, true),
                              },
                              {
                                type: "item",
                                label: "查看关联请求",
                                onSelect: () => s.showTraffic(a.id),
                              },
                              {
                                type: "item",
                                label: a.pinned ? "取消置顶" : "置顶 Agent",
                                onSelect: () => s.togglePin(a.id),
                              },
                              {
                                type: "item",
                                label: a.hiddenFromDock ? "从隐藏中恢复" : "在列表隐藏",
                                onSelect: () => s.setHidden(a.id, !a.hiddenFromDock),
                              },
                              {
                                type: "item",
                                label: "编辑名称与显示…",
                                onSelect: () => s.setEditAgent(a.id),
                              },
                              ...(a.discovery === "manual"
                                ? [
                                    { type: "separator" as const },
                                    {
                                      type: "item" as const,
                                      label: "删除自定义 Agent",
                                      danger: true,
                                      onSelect: () => {
                                        if (window.confirm(`确认删除自定义 Agent「${a.name}」？`)) {
                                          s.removeAgent(a.id);
                                        }
                                      },
                                    },
                                  ]
                                : []),
                            ]}
                            trigger={
                              <button
                                type="button"
                                aria-label={`操作 ${a.name}`}
                                className="inline-flex size-7 items-center justify-center rounded-md text-fg-3 hover:bg-hover hover:text-fg"
                              >
                                <MoreHorizontal className="size-4" />
                              </button>
                            }
                          />
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </SectionCard>

        {/* 从流量中发现的未注册目标（进程 + AI 网站，默认可折叠，显示待处理数量） */}
        <DisclosureSection
          title="从流量中发现的未注册目标"
          summary={`默认规则：${strategyTag(UNKNOWN_AGENT, s.rules, s.models, s.settings).text}`}
          badge={
            <Chip tone={pendingUnknown.length + pendingWebSites.length > 0 ? "warn" : "neutral"}>
              待处理 {pendingUnknown.length + pendingWebSites.length}
            </Chip>
          }
          open={unknownOpen}
          onToggle={() => setUnknownOpen((v) => !v)}
        >
          {s.unknown.length === 0 && pendingWebSites.length === 0 ? (
            <EmptyState
              icon={<ShieldAlert className="size-5" />}
              title="暂无未归因应用或站点"
              description={
                s.apiCapabilities.unknown === "not_implemented"
                  ? "未知进程列表接口 (/api/agents/unknown) 尚未实现 (501)。"
                  : "所有观测到的 LLM 请求均已归属已知 Agent 或尚未收到未知来源请求。"
              }
            />
          ) : (
            <div className="flex flex-col gap-3">
              {pendingWebSites.length > 0 && (
                <div className="divide-y divide-line rounded-lg border border-line">
                  {pendingWebSites.map((site) => (
                    <div
                      key={site.canonicalHost}
                      className="flex flex-wrap items-center gap-3 px-3.5 py-2.5"
                    >
                      <AgentIcon
                        agent={{
                          id: site.siteAdapterId ?? site.canonicalHost,
                          name: site.name,
                          kind: "web",
                          siteAdapterId: site.siteAdapterId,
                          siteUrl: site.siteUrl,
                          siteDomains: site.siteDomains,
                          faviconUrl: site.faviconUrl,
                        }}
                        size={24}
                      />
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-2 text-[12.5px] font-medium">
                          <span>{site.name}</span>
                          <Chip tone="info">AI 网站</Chip>
                          <Chip>{webCapBadgeLabel(site.protocolCapability)}</Chip>
                        </div>
                        <div className="truncate font-mono text-[11px] text-fg-3">
                          {site.canonicalHost}
                          {(site.browsers ?? []).length > 0
                            ? ` · ${(site.browsers ?? []).join("、")}`
                            : ""}
                        </div>
                      </div>
                      <div className="text-right text-[11.5px] text-fg-2">
                        <div>{site.requests} 次请求</div>
                        <div className="text-fg-3">最近 {ago(site.lastSeenAt, s.now)}</div>
                      </div>
                      <div className="flex items-center gap-1.5">
                        <Button
                          size="xs"
                          variant="tinted"
                          disabled={offline}
                          onClick={() => addObservedWebSite(site)}
                        >
                          <Globe className="size-3" /> 添加为 Web Agent
                        </Button>
                      </div>
                    </div>
                  ))}
                </div>
              )}

              {s.unknown.length > 0 && (
                <div className="divide-y divide-line rounded-lg border border-line">
                  {s.unknown.map((u) => {
                    const verifyMeta = UNKNOWN_VERIFY_LABEL[u.verificationLevel ?? "unknown"];
                    return (
                      <div
                        key={u.id}
                        className={cn(
                          "flex flex-wrap items-center gap-3 px-3.5 py-2.5",
                          u.ignored && "opacity-55",
                        )}
                      >
                        <AgentIcon
                          agent={{ id: "unknown", name: "?", kind: "unknown" }}
                          size={24}
                          className="text-fg-2"
                        />
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2 text-[12.5px] font-medium">
                            <span>{u.process}</span>
                            <span className="font-mono text-[11px] font-normal text-fg-3">PID {u.pid}</span>
                            <StatusIndicator tone={verifyMeta.tone} label={verifyMeta.label} compact />
                          </div>
                          <div className="truncate font-mono text-[11px] text-fg-3">{u.path}</div>
                          {u.evidence && u.evidence.length > 0 && (
                            <div className="truncate text-[10.5px] text-fg-3">
                              依据：{u.evidence.slice(0, 4).join(" · ")}
                            </div>
                          )}
                        </div>
                        <div className="text-right text-[11.5px] text-fg-2">
                          <div>
                            {u.requests} 次 → {u.hosts.join(", ")}
                          </div>
                          <div className="text-fg-3">最近 {ago(u.lastSeenAt, s.now)}</div>
                        </div>
                        <div className="flex items-center gap-1.5">
                          <Button
                            size="xs"
                            variant="tinted"
                            onClick={() => s.createAgentFromUnknown(u.id)}
                            disabled={u.ignored}
                          >
                            <UserPlus className="size-3" /> 添加为 Agent
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            onClick={() => s.bypassUnknown(u.id)}
                            disabled={u.ignored}
                          >
                            设为绕过
                          </Button>
                          <Button size="xs" variant="ghost" onClick={() => s.ignoreUnknown(u.id)}>
                            {u.ignored ? "取消忽略" : "忽略"}
                          </Button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </DisclosureSection>

        {/* Console Launch（按需展开） */}
        <DisclosureSection
          title="控制台启动（Console Launch）"
          summary="通过独立 loopback 端口池启动 CLI 会话并获得权威进程归因"
          badge={<Chip tone="neutral">活跃 {s.launchSessions.filter((x) => x.status === "running").length}</Chip>}
          open={launchOpen}
          onToggle={() => setLaunchOpen((v) => !v)}
        >
          <LaunchPanel />
        </DisclosureSection>
      </div>

      <Drawer
        open={s.inspectorOpen}
        onOpenChange={s.setInspectorOpen}
        label="Agent 详情"
        width={400}
        modal={false}
      >
        <AgentInspector onClose={() => s.setInspectorOpen(false)} />
      </Drawer>
    </div>
  );
}

function LaunchPanel() {
  const s = useQio();
  const [exe, setExe] = React.useState("");
  const [name, setName] = React.useState("");
  const offline = s.connection !== "open";
  const cliPresets = React.useMemo(() => {
    const out: { label: string; path: string }[] = [];
    for (const a of s.agents) {
      if (
        a.kind === "cli" &&
        a.path &&
        a.executableExists !== false &&
        a.installState !== "config_only" &&
        a.installState !== "missing" &&
        !out.some((x) => x.path === a.path)
      ) {
        out.push({ label: a.name, path: a.path });
      }
    }
    for (const src of s.capabilities.sources) {
      if (src.binaryPath && !out.some((x) => x.path === src.binaryPath)) {
        out.push({ label: src.label, path: src.binaryPath });
      }
    }
    return out.slice(0, 6);
  }, [s.agents, s.capabilities.sources]);

  const blockedLaunchAgent = React.useMemo(() => {
    const trimmed = exe.trim();
    if (!trimmed) return null;
    return (
      s.agents.find(
        (a) =>
          a.path === trimmed &&
          (a.executableExists === false ||
            a.installState === "config_only" ||
            a.installState === "missing"),
      ) ?? null
    );
  }, [exe, s.agents]);

  return (
    <div className="flex flex-col gap-3">
      {s.apiCapabilities.launch === "not_implemented" && (
        <NotImplementedBanner
          title="Console Launch 接口暂不可用 (501)"
          detail="当前 daemon 尚未启用 /api/launch 端口池启动会话。"
        />
      )}
      {cliPresets.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5 text-[11.5px]">
          <span className="text-fg-3">快速填入已发现 CLI：</span>
          {cliPresets.map((p) => (
            <Button
              key={p.path}
              size="xs"
              variant="ghost"
              onClick={() => {
                setExe(p.path);
                setName(p.label);
              }}
            >
              {p.label}
            </Button>
          ))}
        </div>
      )}
      <form
        className="flex flex-wrap gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (!exe.trim()) return;
          if (blockedLaunchAgent) {
            s.toast({
              tone: "warn",
              title: "无法启动该 Agent",
              detail:
                blockedLaunchAgent.installState === "config_only"
                  ? "仅发现配置目录，未找到真实可执行文件"
                  : "可执行文件路径已失效，请刷新发现或更新路径",
            });
            return;
          }
          s.launchStart({ executable: exe.trim(), name: name.trim() || undefined });
          setExe("");
          setName("");
        }}
      >
        <Input
          value={exe}
          onChange={(e) => setExe(e.target.value)}
          placeholder="可执行文件路径，例如 /usr/local/bin/codex"
          className="h-7.5 min-w-[240px] flex-1 font-mono"
          aria-label="启动路径"
        />
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="显示名称（可选）"
          className="h-7.5 w-[160px]"
          aria-label="启动名称"
        />
        <Button size="sm" type="submit" disabled={!exe.trim() || offline || Boolean(blockedLaunchAgent)}>
          <Play className="size-3" /> 启动
        </Button>
      </form>
      {s.launchSessions.length === 0 ? (
        <p className="text-[12px] text-fg-3">暂无 Console Launch 会话记录。</p>
      ) : (
        <div className="divide-y divide-line rounded-lg border border-line">
          {s.launchSessions.map((x) => (
            <div key={x.id} className="flex flex-wrap items-center gap-2 px-3 py-2 text-[12px]">
              <StatusIndicator
                tone={x.status === "running" ? "emerald" : "zinc"}
                label={x.name}
                compact
              />
              <span className="font-mono text-[11px] text-fg-3">
                127.0.0.1:{x.proxyPort} · {clock(Date.parse(x.startedAt))}
              </span>
              <span className="flex-1" />
              <Chip tone={x.status === "running" ? "ok" : "neutral"}>{x.status}</Chip>
              {x.status === "running" && (
                <Button size="xs" variant="ghost" className="text-err" onClick={() => s.launchStop(x.id)}>
                  <Square className="size-3" /> 停止
                </Button>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
