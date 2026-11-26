import * as React from "react";
import {
  Bot,
  ChevronRight,
  Globe,
  MoreHorizontal,
  Play,
  Plus,
  RefreshCw,
  Square,
  UserPlus,
} from "lucide-react";
import type { AgentKind } from "@/data/types";
import type { ObservedSiteCandidate } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { useQio } from "@/store/useQio";
import { trafficOf } from "@/store/selectors";
import { agentIngressText, agentStrategy } from "@/lib/routing";
import { ago, clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { DataTable, type DataTableColumn } from "@/components/ui/DataTable";
import { DropdownMenu } from "@/components/ui/menu";
import { Drawer } from "@/components/ui/dialog";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { buildAgentMenu } from "@/components/agents/agentMenu";
import { strategyTag } from "@/components/agents/strategyTag";
import { countPendingDiscoveries, filterPendingObservedSites } from "@/core/agentDiscovery";
import type { Agent } from "@/data/types";

const KIND_LABEL: Record<AgentKind, string> = {
  cli: "CLI",
  app: "桌面",
  web: "Web",
  custom: "自定义",
  unknown: "未知",
};

export function Agents() {
  const s = useQio();
  const [search, setSearch] = React.useState("");
  const [kindFilter, setKindFilter] = React.useState<"all" | "cli" | "app" | "web">("all");
  const [statusFilter, setStatusFilter] = React.useState<"all" | "running" | "taken" | "bypassed">("all");
  const [showHidden, setShowHidden] = React.useState(false);
  const [scanning, setScanning] = React.useState(false);
  const [ignoringAll, setIgnoringAll] = React.useState(false);
  const [observedSites, setObservedSites] = React.useState<ObservedSiteCandidate[]>([]);
  const pendingUnknown = s.unknown.filter((u) => !u.ignored);
  const [unknownOpen, setUnknownOpen] = React.useState(() => s.agentsTab === "unknown");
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
      /* ignore when endpoint unavailable */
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
    () => filterPendingObservedSites(observedSites, registeredWebHosts),
    [observedSites, registeredWebHosts],
  );

  const discoveredTotal = countPendingDiscoveries(pendingWebSites, s.unknown);

  React.useEffect(() => {
    if (discoveredTotal === 0) {
      setUnknownOpen(false);
    }
  }, [discoveredTotal]);

  const agentColumns = React.useMemo<DataTableColumn<Agent>[]>(
    () => [
      {
        id: "name",
        label: "Agent",
        hideable: false,
        defaultWeight: 44,
        minPx: 110,
        headerClassName: "pl-4",
        cellClassName: "pl-4 py-2",
        renderCell: (a) => (
          <div className="flex min-w-0 items-center gap-2">
            <AgentIcon agent={a} size={20} />
            <span className="truncate font-medium text-fg">{a.name}</span>
          </div>
        ),
      },
      {
        id: "strategy",
        label: "当前模型",
        defaultVisible: true,
        defaultWeight: 38,
        minPx: 90,
        renderCell: (a) => {
          const tag = strategyTag(a, s.rules, s.models, s.settings, s.requests);
          return (
            <span
              title={tag.title}
              className={cn(
                "block truncate text-[12px] text-fg-2",
                tag.tone === "info" && "text-accent-fg",
                tag.tone === "warn" && "text-warn",
                tag.tone === "ok" && "text-ok",
                tag.tone === "violet" && "text-fg-2",
                tag.tone === "off" && "text-fg-3",
              )}
            >
              {tag.text}
            </span>
          );
        },
      },
      {
        id: "status",
        label: "运行状态",
        defaultVisible: false,
        defaultWeight: 20,
        minPx: 72,
        renderCell: (a) => (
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
                : a.installState === "missing"
                  ? "路径失效"
                  : a.installState === "config_only"
                    ? "仅配置"
                    : "空闲"
            }
            compact
          />
        ),
      },
      {
        id: "kind",
        label: "类型",
        defaultVisible: false,
        defaultWeight: 16,
        minPx: 56,
        renderCell: (a) => <span className="text-[12px] text-fg-2">{KIND_LABEL[a.kind]}</span>,
      },
      {
        id: "ingress",
        label: "接入方式",
        defaultVisible: false,
        defaultWeight: 28,
        minPx: 84,
        renderCell: (a) => (
          <span
            className="block truncate text-[12px] text-fg-3"
            title={agentIngressText(a, s.settings)}
          >
            {agentIngressText(a, s.settings)}
          </span>
        ),
      },
      {
        id: "lastUsed",
        label: "最近活跃",
        defaultVisible: false,
        defaultWeight: 20,
        minPx: 72,
        renderCell: (a) => {
          const t = trafficOf(a.id, s.requests, s.now);
          return (
            <span className="text-[11.5px] text-fg-3 tabular">
              {t.lastAt ? ago(t.lastAt, s.now) : "—"}
            </span>
          );
        },
      },
      {
        id: "takeover",
        label: "接管",
        defaultVisible: true,
        resizable: false,
        fixedPx: 64,
        align: "right",
        renderCell: (a) => {
          const takenOver = agentStrategy(a, s.rules).kind !== "bypass";
          return (
            <div className="inline-flex justify-end" onClick={(e) => e.stopPropagation()}>
              <Switch
                size="sm"
                checked={takenOver}
                disabled={offline}
                onChange={(v) =>
                  s.setAgentStrategy(a.id, v ? { kind: "inherit" } : { kind: "bypass" })
                }
                label={`接管 ${a.name}`}
              />
            </div>
          );
        },
      },
      {
        id: "actions",
        label: "操作",
        hideable: false,
        resizable: false,
        fixedPx: 44,
        align: "right",
        headerClassName: "pr-3",
        cellClassName: "pr-3",
        renderHeader: () => null,
        renderCell: (a) => (
          <div className="inline-flex justify-end" onClick={(e) => e.stopPropagation()}>
            <DropdownMenu
              align="end"
              entries={buildAgentMenu(a, s)}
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
          </div>
        ),
      },
    ],
    [s, offline],
  );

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
    return [...list].sort(
      (a, b) =>
        Number(b.pinned) - Number(a.pinned) ||
        Number(b.running) - Number(a.running) ||
        (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0),
    );
  }, [s.agents, s.rules, search, kindFilter, statusFilter, showHidden]);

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

  const restoreObservedWebSite = async (canonicalHost: string, silent = false) => {
    setObservedSites((prev) =>
      prev.map((item) =>
        item.canonicalHost === canonicalHost ? { ...item, ignored: false } : item,
      ),
    );
    try {
      await api.ignoreObservedSite(canonicalHost, false);
      if (!silent) {
        s.toast({ tone: "ok", title: "已恢复关注" });
      }
    } catch (e) {
      setObservedSites((prev) =>
        prev.map((item) =>
          item.canonicalHost === canonicalHost ? { ...item, ignored: true } : item,
        ),
      );
      s.toast({
        tone: "err",
        title: "恢复失败",
        detail: e instanceof Error ? e.message : String(e),
      });
    }
  };

  const ignoreObservedWebSite = async (site: ObservedSiteCandidate) => {
    setObservedSites((prev) =>
      prev.map((item) =>
        item.canonicalHost === site.canonicalHost ? { ...item, ignored: true } : item,
      ),
    );
    try {
      await api.ignoreObservedSite(site.canonicalHost, true);
      s.toast({
        tone: "ok",
        title: `已忽略 ${site.name}`,
        action: {
          label: "撤销",
          run: () => void restoreObservedWebSite(site.canonicalHost),
        },
      });
    } catch (e) {
      setObservedSites((prev) =>
        prev.map((item) =>
          item.canonicalHost === site.canonicalHost ? { ...item, ignored: false } : item,
        ),
      );
      s.toast({
        tone: "err",
        title: "忽略失败",
        detail: e instanceof Error ? e.message : String(e),
      });
    }
  };

  const ignoreAllDiscovered = async () => {
    const sitesToIgnore = pendingWebSites;
    const unknownsToIgnore = pendingUnknown;
    const total = sitesToIgnore.length + unknownsToIgnore.length;
    if (total === 0) return;

    const siteHosts = new Set(sitesToIgnore.map((item) => item.canonicalHost));
    setIgnoringAll(true);
    setUnknownOpen(false);
    setObservedSites((prev) =>
      prev.map((item) => (siteHosts.has(item.canonicalHost) ? { ...item, ignored: true } : item)),
    );
    try {
      await Promise.all([
        ...(offline
          ? []
          : sitesToIgnore.map((item) => api.ignoreObservedSite(item.canonicalHost, true))),
        ...unknownsToIgnore.map((u) => s.ignoreUnknown(u.id, true, { silent: true })),
      ]);
      s.toast({
        tone: "ok",
        title: `已忽略 ${total} 项新发现`,
        action: {
          label: "撤销",
          run: () => {
            void Promise.all([
              ...(offline
                ? []
                : sitesToIgnore.map((item) => restoreObservedWebSite(item.canonicalHost, true))),
              ...unknownsToIgnore.map((u) => s.ignoreUnknown(u.id, false, { silent: true })),
            ]).then(() => {
              s.toast({ tone: "ok", title: "已恢复关注" });
            });
          },
        },
      });
    } catch (e) {
      setObservedSites((prev) =>
        prev.map((item) =>
          siteHosts.has(item.canonicalHost) ? { ...item, ignored: false } : item,
        ),
      );
      s.toast({
        tone: "err",
        title: "忽略失败",
        detail: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setIgnoringAll(false);
    }
  };

  return (
    <div className="thin-scroll h-full overflow-y-auto px-4 py-3.5">
      <div className="mx-auto flex max-w-[1280px] flex-col gap-3">
        <div className="flex items-start justify-between gap-2.5">
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
            <SearchInput
              value={search}
              onChange={setSearch}
              placeholder="搜索 Agent、域名或模型"
              className="min-w-[150px] max-w-[210px] flex-1"
            />
            <Segmented
              value={kindFilter}
              onChange={(v) => setKindFilter(v as typeof kindFilter)}
              options={[
                { value: "all", label: "全部" },
                { value: "cli", label: "CLI" },
                { value: "app", label: "桌面" },
                { value: "web", label: "Web" },
              ]}
            />
            <Select
              ariaLabel="按状态筛选"
              value={statusFilter}
              onChange={(v) => setStatusFilter(v as typeof statusFilter)}
              options={[
                { value: "all", label: "全部状态" },
                { value: "running", label: "运行中" },
                { value: "taken", label: "已接管" },
                { value: "bypassed", label: "已绕过" },
              ]}
              className="w-[100px]"
            />
            {hiddenCount > 0 && (
              <Button
                size="sm"
                variant={showHidden ? "tinted" : "ghost"}
                onClick={() => setShowHidden((v) => !v)}
              >
                {showHidden ? "收起已隐藏" : `已隐藏 (${hiddenCount})`}
              </Button>
            )}
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <Button
              size="sm"
              icon
              aria-label="刷新发现"
              disabled={scanning || offline}
              onClick={() => void scan()}
            >
              {scanning ? <Spinner /> : <RefreshCw className="size-3.5" />}
            </Button>
            <Button size="sm" variant="primary" onClick={() => s.setAddAgent(true)}>
              <Plus className="size-3" /> 添加 Agent
            </Button>
          </div>
        </div>

        {discoveredTotal > 0 && (
          <div className="overflow-hidden rounded-xl border border-accent/25 bg-accent-soft/50">
            <div className="flex items-center justify-between gap-3 px-4 py-2.5">
              <button
                type="button"
                onClick={() => setUnknownOpen((v) => !v)}
                className="flex min-w-0 flex-1 items-center gap-2 text-left text-[12.5px] font-medium text-fg"
              >
                <ChevronRight
                  className={cn("size-3.5 shrink-0 text-fg-3 transition-transform", unknownOpen && "rotate-90")}
                />
                <span className="truncate">{`发现 ${discoveredTotal} 个新应用或站点`}</span>
              </button>
              <div className="flex shrink-0 items-center gap-1.5">
                <Button
                  size="xs"
                  variant="ghost"
                  disabled={ignoringAll}
                  onClick={() => void ignoreAllDiscovered()}
                >
                  忽略
                </Button>
                <Button
                  size="xs"
                  variant="ghost"
                  onClick={() => setUnknownOpen((v) => !v)}
                >
                  {unknownOpen ? "收起" : "查看"}
                </Button>
              </div>
            </div>
            {unknownOpen && (
              <div className="divide-y divide-line border-t border-line bg-raised">
                {pendingWebSites.map((site) => (
                  <div
                    key={site.canonicalHost}
                    className="flex items-center justify-between gap-3 px-4 py-2.5"
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-3">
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
                        size={22}
                      />
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-[12.5px] font-medium text-fg">{site.name}</div>
                        <div className="truncate text-[11px] text-fg-3">
                          {site.canonicalHost} · {site.requests} 次请求
                        </div>
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="tinted"
                        disabled={offline}
                        onClick={() => addObservedWebSite(site)}
                      >
                        <Globe className="size-3" /> 注册站点
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        disabled={offline}
                        onClick={() => void ignoreObservedWebSite(site)}
                      >
                        忽略
                      </Button>
                    </div>
                  </div>
                ))}
                {pendingUnknown.map((u) => (
                  <div
                    key={u.id}
                    className="flex items-center justify-between gap-3 px-4 py-2.5"
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-3">
                      <AgentIcon
                        agent={{ id: "unknown", name: "?", kind: "unknown" }}
                        size={22}
                        className="text-fg-2"
                      />
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-[12.5px] font-medium text-fg">{u.process}</div>
                        <div className="truncate text-[11px] text-fg-3">
                          {u.requests} 次请求 · {u.hosts.join(", ")} · {ago(u.lastSeenAt, s.now)}
                        </div>
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="tinted"
                        onClick={() => s.createAgentFromUnknown(u.id)}
                      >
                        <UserPlus className="size-3" /> 添加
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => s.bypassUnknown(u.id)}
                      >
                        绕过
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => void s.ignoreUnknown(u.id, true)}
                      >
                        忽略
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}

        <SectionCard>
          {filteredAgents.length === 0 ? (
            <div className="p-4">
              <EmptyState
                compact
                icon={<Bot className="size-4" />}
                title={offline ? "后台服务未连接" : "暂无匹配 Agent"}
                action={
                  !offline && (
                    <Button size="sm" onClick={() => s.setAddAgent(true)}>
                      添加 Agent
                    </Button>
                  )
                }
              />
            </div>
          ) : (
            <DataTable
              tableId="agents-list"
              columns={agentColumns}
              rows={filteredAgents}
              rowKey={(a) => a.id}
              onRowClick={(a) => s.selectAgent(a.id, true)}
              getRowContextMenu={(a) => buildAgentMenu(a, s)}
              rowClassName={(a) =>
                cn(
                  "h-9.5",
                  s.selectedAgentId === a.id && s.inspectorOpen && "bg-accent-soft",
                  a.hiddenFromDock && "opacity-65",
                )
              }
            />
          )}
        </SectionCard>

        <DisclosureSection
          title="CLI 会话启动"
          badge={
            s.launchSessions.some((x) => x.status === "running") ? (
              <Chip tone="ok">
                运行中 {s.launchSessions.filter((x) => x.status === "running").length}
              </Chip>
            ) : undefined
          }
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
        width={360}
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
      {cliPresets.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5 text-[11.5px]">
          <span className="text-fg-3">快速选择：</span>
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
                  ? "未找到可执行文件"
                  : "可执行文件路径失效",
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
          placeholder="可执行文件路径，如 /usr/local/bin/codex"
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
      {s.launchSessions.length > 0 && (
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
              <span className="text-[11px] text-fg-2">
                {x.status === "running" ? "运行中" : "已结束"}
              </span>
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
