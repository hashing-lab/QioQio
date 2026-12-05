import * as React from "react";
import {
  ArrowDown,
  ArrowUp,
  GitBranch,
  GripVertical,
  Layers,
  MoreHorizontal,
  Pencil,
  Plus,
  Route as RouteIcon,
  ShieldAlert,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import type {
  AffinityMode,
  FailoverPolicy,
  FailureKind,
  GatewayHookEvent,
  GatewayHookSpec,
  HookKind,
  HookMode,
  IntentCategory,
  IntentRouterConfig,
  MiddlewareErrorPolicy,
  MiddlewareKind,
  MiddlewarePhase,
  MiddlewarePreviewResult,
  MiddlewareSpec,
  ProviderCircuitSnapshot,
  RoutingCandidate,
  RoutingExplanation,
  RoutingGroup,
  RoutingStrategy,
  Rule,
  RuleAction,
  Strategy,
} from "@/data/types";
import { useQio } from "@/store/useQio";
import { UNKNOWN_AGENT } from "@/store/selectors";
import { ApiError, api } from "@/lib/api/client";
import type { PolicyDecision, IngressMode } from "@/lib/api/schema";
import {
  actionLabel,
  bypassAvailability,
  defaultRule,
  describeMatch,
  STRATEGY_META,
  UNKNOWN_ID,
} from "@/lib/routing";
import { ago } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch, Tip } from "@/components/ui/controls";
import { DataTable, type DataTableColumn } from "@/components/ui/DataTable";
import { DropdownMenu } from "@/components/ui/menu";
import { Drawer, DialogClose, DialogTitle, Sheet } from "@/components/ui/dialog";
import { EmptyState, DisclosureSection, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { StrategyPicker, modelGroups } from "@/components/agents/StrategyPicker";

const ROUTING_STRATEGIES: { value: RoutingStrategy; label: string; desc: string }[] = [
  { value: "in_order", label: "配置顺序", desc: "按候选列表优先级从高到低选用。" },
  { value: "fixed", label: "固定首选", desc: "优先匹配默认模型与最高优先级候选。" },
  { value: "round_robin", label: "轮询", desc: "在可用候选中按顺序轮流分发请求。" },
  { value: "weighted", label: "加权分配", desc: "按候选权重比例分配请求。" },
  { value: "least_used", label: "最少使用", desc: "优先选择已观测请求数最少的候选。" },
  { value: "speed_first", label: "低延迟优先", desc: "优先选择实测延迟更低的候选，未测排在之后。" },
  { value: "cheapest_first", label: "低成本优先", desc: "优先选择实测单价更低的候选，未知价格排在之后。" },
  { value: "small_context_first", label: "最小上下文优先", desc: "在满足上下文大小的候选中选择窗口最小的一项。" },
  { value: "quota_first", label: "高剩余额度优先", desc: "优先使用官方已知剩余额度更高的账号。" },
  { value: "use_before_expiry", label: "先用将重置额度", desc: "优先消耗有余量且即将重置的官方订阅额度。" },
  { value: "free_first", label: "已验证免费优先", desc: "优先选用已明确标记为免费的候选。" },
  { value: "drain", label: "耗尽后切换", desc: "持续使用当前可用候选，直到受限或耗尽再切换。" },
];

export function Routing() {
  const s = useQio();
  const tab = s.routingTab;
  const setTab = s.setRoutingTab;
  const [editing, setEditing] = React.useState<Rule | null>(null);
  const [dragId, setDragId] = React.useState<string | null>(null);
  const [overIdx, setOverIdx] = React.useState<number | null>(null);
  const [ruleSearch, setRuleSearch] = React.useState("");
  const [ruleActionFilter, setRuleActionFilter] = React.useState<
    "all" | "route" | "keep" | "passthrough" | "bypass"
  >("all");
  const rules = s.rules.filter((r) => r.origin !== "default");
  const def = defaultRule(s.rules);
  const isFiltered = ruleSearch.trim() !== "" || ruleActionFilter !== "all";

  const filteredRules = React.useMemo(() => {
    const q = ruleSearch.trim().toLowerCase();
    return rules.filter((r) => {
      if (ruleActionFilter !== "all" && r.action.kind !== ruleActionFilter) return false;
      if (!q) return true;
      const targetStr =
        r.action.kind === "route" ? `${r.action.model} ${r.action.provider}` : r.action.kind;
      return `${r.name} ${r.match.app ?? ""} ${r.match.endpoint ?? ""} ${r.match.model ?? ""} ${targetStr}`
        .toLowerCase()
        .includes(q);
    });
  }, [rules, ruleSearch, ruleActionFilter]);

  React.useEffect(() => {
    if (!s.focusRuleId) return;
    setTab("rules");
    const el = document.querySelector(`[data-rule="${s.focusRuleId}"]`);
    el?.scrollIntoView({ block: "center", behavior: "smooth" });
    const t = window.setTimeout(() => useQio.setState({ focusRuleId: null }), 2600);
    return () => clearTimeout(t);
  }, [s.focusRuleId, setTab]);

  const newRule = (): Rule => ({
    id: "r-" + Date.now().toString(36),
    name: "新规则",
    enabled: true,
    origin: "custom",
    match: {},
    action: { kind: "keep" },
    hits24h: 0,
  });

  const ruleColumns = React.useMemo<DataTableColumn<Rule>[]>(
    () => [
      {
        id: "priority",
        label: "优先级",
        hideable: false,
        resizable: false,
        fixedPx: 64,
        renderCell: (r, i) => (
          <span className="flex items-center gap-0.5 text-fg-3">
            <GripVertical
              className={cn(
                "size-3.5 opacity-50",
                isFiltered ? "cursor-not-allowed opacity-25" : "cursor-grab group-hover:opacity-100",
              )}
              aria-hidden
            />
            <span className="w-4 font-mono text-[11px] tabular">{i + 1}</span>
            <span
              className="flex flex-col opacity-0 group-hover:opacity-100 focus-within:opacity-100"
              onClick={(e) => e.stopPropagation()}
            >
              <button
                aria-label="上移"
                disabled={isFiltered || i === 0}
                onClick={() => s.moveRule(r.id, -1)}
                className="disabled:opacity-30"
              >
                <ArrowUp className="size-3" />
              </button>
              <button
                aria-label="下移"
                disabled={isFiltered || i === filteredRules.length - 1}
                onClick={() => s.moveRule(r.id, 1)}
                className="disabled:opacity-30"
              >
                <ArrowDown className="size-3" />
              </button>
            </span>
          </span>
        ),
      },
      {
        id: "name",
        label: "名称",
        hideable: false,
        defaultWeight: 28,
        minPx: 100,
        renderCell: (r) => {
          const agent = r.match.app
            ? r.match.app === UNKNOWN_ID
              ? UNKNOWN_AGENT
              : s.agents.find((a) => a.id === r.match.app)
            : undefined;
          return (
            <button
              type="button"
              onClick={() => setEditing(r)}
              className="flex w-full min-w-0 items-center gap-2 text-left"
            >
              {r.origin === "agent" && agent && (
                <AgentIcon agent={agent} size={18} className="shrink-0 text-fg-2" />
              )}
              <span className="min-w-0 flex-1">
                <span className="block truncate font-medium">{r.name}</span>
                {r.origin === "agent" && (
                  <span className="block text-[10.5px] text-accent-fg">Agent 策略</span>
                )}
              </span>
            </button>
          );
        },
      },
      {
        id: "match",
        label: "匹配条件",
        defaultWeight: 34,
        minPx: 110,
        renderCell: (r) => (
          <span className="flex min-w-0 flex-wrap gap-1">
            {describeMatch(r.match, s.agents).map((m) => (
              <Chip key={m.k} mono={m.k !== "应用"}>
                <span className="font-sans text-fg-3">{m.k}</span> {m.v}
              </Chip>
            ))}
          </span>
        ),
      },
      {
        id: "action",
        label: "动作",
        defaultWeight: 28,
        minPx: 96,
        renderCell: (r) => (
          <span className="block truncate">
            <ActionTag action={r.action} />
          </span>
        ),
      },
      {
        id: "origin",
        label: "来源",
        defaultVisible: false,
        defaultWeight: 16,
        minPx: 64,
        renderCell: (r) => (
          <span className="text-[11.5px] text-fg-3">
            {r.origin === "agent" ? "Agent" : "自定义"}
          </span>
        ),
      },
      {
        id: "hits24h",
        label: "24h 命中",
        defaultVisible: false,
        defaultWeight: 16,
        minPx: 64,
        align: "right",
        cellClassName: "font-mono text-[11px] text-fg-3 tabular",
        renderCell: (r) => r.hits24h,
      },
      {
        id: "enabled",
        label: "启用",
        resizable: false,
        fixedPx: 56,
        align: "right",
        renderCell: (r) => (
          <div className="inline-flex justify-end" onClick={(e) => e.stopPropagation()}>
            <Switch
              size="sm"
              checked={r.enabled}
              onChange={(v) => s.updateRule(r.id, { enabled: v })}
              label={`启用 ${r.name}`}
            />
          </div>
        ),
      },
      {
        id: "actions",
        label: "操作",
        hideable: false,
        resizable: false,
        fixedPx: 40,
        align: "right",
        renderHeader: () => null,
        renderCell: (r, i) => (
          <div className="inline-flex justify-end" onClick={(e) => e.stopPropagation()}>
            <DropdownMenu
              align="end"
              entries={[
                { type: "item", label: "编辑…", onSelect: () => setEditing(r) },
                {
                  type: "item",
                  label: "上移",
                  onSelect: () => s.moveRule(r.id, -1),
                  disabled: isFiltered || i === 0,
                },
                {
                  type: "item",
                  label: "下移",
                  onSelect: () => s.moveRule(r.id, 1),
                  disabled: isFiltered || i === filteredRules.length - 1,
                },
                { type: "separator" },
                {
                  type: "item",
                  label: r.origin === "agent" ? "删除（恢复跟随全局规则）" : "删除规则",
                  danger: true,
                  onSelect: () => {
                    if (window.confirm(`确认删除规则「${r.name}」？`)) {
                      s.deleteRule(r.id);
                    }
                  },
                },
              ]}
              trigger={
                <button
                  aria-label="规则操作"
                  className="flex size-6 items-center justify-center rounded-[6px] text-fg-3 hover:bg-hover hover:text-fg"
                >
                  <MoreHorizontal className="size-4" />
                </button>
              }
            />
          </div>
        ),
      },
    ],
    [isFiltered, filteredRules.length, s],
  );

  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-5 py-3">
        <Segmented
          size="md"
          value={tab}
          onChange={setTab}
          options={[
            { value: "rules", label: `规则 · ${rules.length}` },
            { value: "groups", label: `路由组 · ${s.routingGroups.length}` },
            { value: "advanced", label: "高级" },
          ]}
        />
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-4 py-3.5">
        <div key={tab} className="qio-anim-view mx-auto flex max-w-[1360px] flex-col gap-4">
          {tab === "rules" && (
            <>
              {s.settings.trafficMode !== "normal_routing" && (
                <div
                  role="status"
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-amber-500/25 bg-amber-500/[0.08] px-4 py-2.5 text-[12px] text-fg"
                >
                  <div className="flex items-center gap-2">
                    <ShieldAlert className="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
                    <span>
                      当前流量模式为「
                      <strong className="font-semibold">
                        {s.settings.trafficMode === "llm_passthrough" ? "LLM 直通" : "完全绕过"}
                      </strong>
                      」，自定义路由规则已暂停。
                    </span>
                  </div>
                  <Button
                    size="sm"
                    variant="default"
                    onClick={() => void s.setGlobalTrafficMode("normal_routing")}
                  >
                    恢复正常路由
                  </Button>
                </div>
              )}

              <SectionCard>
                <DefaultRow rule={def} focused={s.focusRuleId === def.id} />
              </SectionCard>

              <div className="flex items-start justify-between gap-2.5">
                <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
                  <SearchInput
                    value={ruleSearch}
                    onChange={setRuleSearch}
                    placeholder="搜索规则、Agent、模型或域名"
                    className="min-w-[150px] max-w-[220px] flex-1"
                  />
                  <Select
                    ariaLabel="按动作筛选规则"
                    value={ruleActionFilter}
                    onChange={(v) => setRuleActionFilter(v as typeof ruleActionFilter)}
                    options={[
                      { value: "all", label: `全部规则 · ${rules.length}` },
                      { value: "route", label: "指定路由" },
                      { value: "keep", label: "保持原模型" },
                      { value: "passthrough", label: "透传" },
                      { value: "bypass", label: "绕过网关" },
                    ]}
                    className="w-[135px]"
                  />
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  <Button
                    size="sm"
                    onClick={() => {
                      setTab("advanced");
                      s.setRoutingAdvancedTab("test");
                    }}
                  >
                    <Sparkles className="size-3" /> 路由测试
                  </Button>
                  <Button size="sm" variant="primary" onClick={() => setEditing(newRule())}>
                    <Plus className="size-3" /> 新建规则
                  </Button>
                </div>
              </div>

              {filteredRules.length === 0 ? (
                <EmptyState
                  compact
                  icon={<RouteIcon className="size-5" />}
                  title={isFiltered ? "没有匹配的规则" : "暂无自定义规则"}
                  action={
                    isFiltered ? (
                      <Button
                        size="sm"
                        onClick={() => {
                          setRuleSearch("");
                          setRuleActionFilter("all");
                        }}
                      >
                        清除筛选
                      </Button>
                    ) : undefined
                  }
                />
              ) : (
                <SectionCard>
                  <DataTable
                    tableId="routing-rules"
                    columns={ruleColumns}
                    rows={filteredRules}
                    rowKey={(r) => r.id}
                    headerRowClassName="bg-black/[0.02] dark:bg-white/[0.02]"
                    rowClassName={(r, i) =>
                      cn(
                        "group min-h-[44px]",
                        !r.enabled && "text-fg-3",
                        s.focusRuleId === r.id && "bg-accent-soft",
                        dragId === r.id && "opacity-40",
                        overIdx === i &&
                          dragId !== r.id &&
                          "shadow-[inset_0_2px_0_var(--qq-accent)]",
                      )
                    }
                    rowProps={(r, i) =>
                      ({
                        "data-rule": r.id,
                        draggable: !isFiltered,
                        onDragStart: (e: React.DragEvent<HTMLTableRowElement>) => {
                          if (isFiltered) return;
                          e.dataTransfer.effectAllowed = "move";
                          setDragId(r.id);
                        },
                        onDragOver: (e: React.DragEvent<HTMLTableRowElement>) => {
                          if (isFiltered) return;
                          e.preventDefault();
                          setOverIdx(i);
                        },
                        onDrop: () => {
                          if (dragId && !isFiltered) {
                            s.reorderRule(
                              dragId,
                              s.rules.findIndex((x) => x.id === r.id),
                            );
                          }
                          setDragId(null);
                          setOverIdx(null);
                        },
                        onDragEnd: () => {
                          setDragId(null);
                          setOverIdx(null);
                        },
                        onDoubleClick: () => setEditing(r),
                      }) as React.HTMLAttributes<HTMLTableRowElement>
                    }
                  />
                </SectionCard>
              )}

              {rules.length > 0 && isFiltered && (
                <p className="text-[11.5px] text-fg-3">筛选状态下已暂停拖拽排序</p>
              )}
            </>
          )}

          {tab === "groups" && <RoutingGroupsTab />}
          {tab === "advanced" && <RoutingAdvancedTab />}
        </div>
      </div>

      <RuleEditor
        rule={editing}
        onClose={() => setEditing(null)}
        onOpenTest={() => {
          setEditing(null);
          setTab("advanced");
          s.setRoutingAdvancedTab("test");
        }}
      />
    </div>
  );
}

function ActionTag({ action }: { action: RuleAction }) {
  const s = useQio();
  const tone =
    action.kind === "route"
      ? "info"
      : action.kind === "passthrough"
        ? "violet"
        : action.kind === "bypass"
          ? "warn"
          : "neutral";
  let warnReason: string | null = null;
  if (action.kind === "route") {
    if (action.provider === "intent:auto") {
      if (!s.intentConfig.enabled) warnReason = "Intent Routing 当前未开启";
    } else if (action.provider.startsWith("group:")) {
      const gid = action.provider.slice("group:".length);
      const grp = s.routingGroups.find((g) => g.id === gid);
      if (!grp) warnReason = `引用路由组 ${gid} 不存在`;
      else if (!grp.enabled) warnReason = `路由组「${grp.name}」已禁用`;
    } else {
      const prov = s.providers.find((p) => p.id === action.provider);
      const mdl = s.models.find((m) => m.id === action.model);
      if (!prov) warnReason = `Provider「${action.provider}」不存在`;
      else if (!prov.enabled) warnReason = `Provider「${prov.name}」已禁用`;
      else if (prov.health === "down") warnReason = `Provider「${prov.name}」当前离线`;
      else if (mdl && !mdl.enabled) warnReason = `模型「${mdl.id}」已禁用`;
    }
  }
  return (
    <Tip
      content={
        warnReason
          ? `⚠ ${warnReason}`
          : action.kind === "route" && action.fallbackProvider
            ? `备用：${s.providers.find((p) => p.id === action.fallbackProvider)?.name}`
            : actionLabel(action, s.models, s.providers)
      }
    >
      <span className="inline-flex items-center gap-1">
        <Chip tone={warnReason ? "warn" : tone}>
          {action.kind === "route" ? "→ " : ""}
          {actionLabel(action, s.models, s.providers)}
          {action.kind === "route" && action.fallbackProvider ? " ⤳" : ""}
        </Chip>
        {warnReason && <ShieldAlert className="size-3.5 shrink-0 text-warn" />}
      </span>
    </Tip>
  );
}

function DefaultRow({ rule, focused }: { rule: Rule; focused: boolean }) {
  const s = useQio();
  const a = rule.action;
  const kind = a.kind;
  const firstEnabledModel = s.models.find((m) => m.enabled) ?? s.models[0];
  const fallbackProvider = firstEnabledModel?.providers[0] ?? s.providers.find((p) => p.enabled)?.id ?? s.providers[0]?.id;
  return (
    <div
      data-rule={rule.id}
      className={cn(
        "flex flex-wrap items-center gap-3 px-4 py-3 text-[12.5px]",
        focused && "bg-accent-soft",
      )}
    >
      <span className="font-medium text-fg">默认回退</span>
      <span className="text-fg-2">其他规则未匹配时生效</span>
      <div className="ml-auto flex flex-wrap items-center gap-2">
        <Select
          ariaLabel="默认策略"
          value={kind}
          onChange={(k) => {
            if (k === "route") {
              const targetModel = s.recentModels[0] ?? firstEnabledModel?.id;
              const targetProvider =
                (targetModel && s.models.find((m) => m.id === targetModel)?.providers[0]) ||
                fallbackProvider;
              if (!targetModel || !targetProvider) {
                s.toast({
                  tone: "warn",
                  title: "尚未配置可用模型或 Provider",
                  detail: "请先在「模型供应商」中配置至少一个模型与 Provider",
                });
                return;
              }
              s.setDefaultAction({
                kind: "route",
                model: targetModel,
                provider: targetProvider,
              });
            } else {
              s.setDefaultAction({ kind: k as "keep" | "passthrough" });
            }
          }}
          options={[
            { value: "keep", label: "保持原模型" },
            { value: "route", label: "指定模型" },
            { value: "passthrough", label: "透传" },
            ...(kind === "bypass" ? [{ value: "bypass", label: "绕过网关" }] : []),
          ]}
          className="w-[120px]"
        />
        {a.kind === "route" && (
          <Select
            ariaLabel="默认模型"
            value={a.model}
            groups={modelGroups(s.models, s.providers)}
            onChange={(mid) =>
              s.setDefaultAction({
                kind: "route",
                model: mid,
                provider: s.models.find((m) => m.id === mid)?.providers[0] ?? a.provider,
              })
            }
            className="w-[170px]"
          />
        )}
      </div>
    </div>
  );
}

function RuleEditor({
  rule,
  onClose,
  onOpenTest,
}: {
  rule: Rule | null;
  onClose: () => void;
  onOpenTest: () => void;
}) {
  const s = useQio();
  const [draft, setDraft] = React.useState<Rule | null>(rule);
  React.useEffect(() => setDraft(rule), [rule]);
  if (!draft)
    return (
      <Drawer open={false} onOpenChange={onClose} label="编辑规则">
        {null}
      </Drawer>
    );
  const exists = s.rules.some((r) => r.id === draft.id);
  const isAgent = draft.origin === "agent";
  const agentForBypass = draft.match.app
    ? draft.match.app === UNKNOWN_ID
      ? UNKNOWN_AGENT
      : s.agents.find((a) => a.id === draft.match.app)
    : undefined;
  const bypass = agentForBypass
    ? bypassAvailability(agentForBypass, s.settings)
    : {
        ok: false,
        reason: "仅指定具体 CLI Agent 的规则支持绕过；按域名绕过请前往网络规则。",
      };
  const setMatch = (k: keyof Rule["match"], v: string) =>
    setDraft({ ...draft, match: { ...draft.match, [k]: v || undefined } });
  const def = defaultRule(s.rules).action;
  const appOptions = [
    { value: "", label: "任意应用" },
    ...s.agents.filter((a) => a.kind !== "web").map((a) => ({ value: a.id, label: a.name })),
    { value: UNKNOWN_ID, label: "未知来源" },
  ];

  return (
    <Drawer open={!!rule} onOpenChange={(v) => !v && onClose()} label="编辑规则" width={430}>
      <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2.5">
        <DialogTitle className="flex-1 text-[14px] font-semibold">
          {exists ? "编辑规则" : "新建规则"}
        </DialogTitle>
        <DialogClose
          aria-label="关闭"
          className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
        >
          <X className="size-4" />
        </DialogClose>
      </div>
      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-4 py-3 text-[12px]">
        {isAgent && (
          <div className="mb-3 rounded-[9px] bg-accent-soft px-3 py-2 text-[12px]">
            关联 Agent 策略，匹配条件固定为该应用。
          </div>
        )}
        <div className="grid grid-cols-[72px_1fr] items-center gap-x-3 gap-y-2.5">
          <label className="text-fg-2">名称</label>
          <Input
            value={draft.name}
            onChange={(e) => setDraft({ ...draft, name: e.target.value })}
            className="h-7"
            disabled={isAgent}
          />
          <span className="col-span-2 pt-2 text-[11px] font-semibold text-fg-3">匹配条件</span>
          <label className="text-fg-2">应用</label>
          <Select
            value={draft.match.app ?? ""}
            onChange={(v) => setMatch("app", v)}
            options={appOptions}
            size="md"
            className="w-full"
            disabled={isAgent}
          />
          <label className="text-fg-2">进程</label>
          <Input
            value={draft.match.process ?? ""}
            onChange={(e) => setMatch("process", e.target.value)}
            placeholder="例如 python3"
            className="h-7 font-mono"
          />
          <label className="text-fg-2">Endpoint</label>
          <Input
            value={draft.match.endpoint ?? ""}
            onChange={(e) => setMatch("endpoint", e.target.value)}
            placeholder="例如 api.openai.com"
            className="h-7 font-mono"
          />
          <label className="text-fg-2">原始模型</label>
          <Input
            value={draft.match.model ?? ""}
            onChange={(e) => setMatch("model", e.target.value)}
            placeholder="例如 claude-opus-*"
            className="h-7 font-mono"
          />
        </div>
        <div className="mt-5 mb-2 text-[11px] font-semibold text-fg-3">动作</div>
        <StrategyPicker
          value={draft.action}
          onChange={(st: Strategy) => st.kind !== "inherit" && setDraft({ ...draft, action: st })}
          defaultAction={def}
          models={s.models}
          providers={s.providers}
          allowInherit={false}
          bypass={bypass}
          recentModel={s.recentModels[0]}
        />
        {draft.action.kind === "route" && (s.routingGroups.length > 0 || s.intentConfig.enabled) && (
          <div className="mt-2.5 flex items-center gap-2 rounded-lg border border-line px-2.5 py-2 text-[11.5px]">
            <span className="text-fg-2">路由组 / 意图</span>
            <Select
              ariaLabel="选择路由组"
              value={
                draft.action.provider.startsWith("group:") || draft.action.provider === "intent:auto"
                  ? draft.action.provider
                  : ""
              }
              onChange={(val) => {
                if (draft.action.kind !== "route") return;
                if (!val) {
                  const firstModel = s.models.find((m) => m.enabled) ?? s.models[0];
                  const directProvider =
                    firstModel?.providers.find((pid) => s.providers.some((p) => p.id === pid && p.enabled)) ??
                    firstModel?.providers[0] ??
                    s.providers.find((p) => p.enabled)?.id ??
                    s.providers[0]?.id ??
                    "";
                  setDraft({
                    ...draft,
                    action: {
                      ...draft.action,
                      provider: directProvider,
                      model: draft.action.model || firstModel?.id || "",
                    },
                  });
                  return;
                }
                setDraft({
                  ...draft,
                  action: { ...draft.action, provider: val },
                });
              }}
              options={[
                { value: "", label: "直连 Provider" },
                { value: "intent:auto", label: "自动意图路由" },
                ...s.routingGroups.map((g) => ({
                  value: `group:${g.id}`,
                  label: g.name,
                })),
              ]}
              className="flex-1"
            />
          </div>
        )}
        {exists && (
          <div className="mt-4 flex flex-wrap items-center justify-between gap-2 border-t border-line pt-3 text-[11.5px] text-fg-3">
            <span>
              24h 命中 {draft.hits24h.toLocaleString()} 次 ·{" "}
              {draft.lastHitAt ? `最近 ${ago(draft.lastHitAt, s.now)}` : "尚未命中"}
            </span>
            <button
              type="button"
              onClick={onOpenTest}
              className="text-accent-fg hover:underline"
            >
              前往「路由测试」验证 →
            </button>
          </div>
        )}
      </div>
      <div className="flex items-center gap-2 border-t border-line bg-sunken/60 px-5 py-3">
        {exists && (
          <Button
            size="md"
            className="text-err"
            onClick={() => {
              s.deleteRule(draft.id);
              onClose();
            }}
          >
            删除
          </Button>
        )}
        <div className="flex-1" />
        <Button size="md" onClick={onClose}>
          取消
        </Button>
        <Button
          size="md"
          variant="primary"
          disabled={!draft.name.trim()}
          onClick={() => {
            s.saveRule(draft);
            onClose();
          }}
        >
          保存
        </Button>
      </div>
    </Drawer>
  );
}

/* ------------------------------------------------------------------ */
/* Routing Groups 管理                                                */
/* ------------------------------------------------------------------ */

const AFFINITY_MODES: { value: AffinityMode; label: string; desc: string }[] = [
  { value: "auto", label: "自动", desc: "同会话优先复用原节点，故障时自动切换。" },
  { value: "session", label: "会话粘性", desc: "同会话固定命中同一候选，不可用时再切换。" },
  { value: "turn", label: "单轮绑定", desc: "仅在单轮请求内保持绑定，下轮重新调度。" },
  { value: "off", label: "关闭", desc: "每次请求独立选择候选。" },
  { value: "strict", label: "严格模式", desc: "绑定目标不可用时直接报错，不自动切换。" },
];

const DEFAULT_FAILOVER_POLICY: FailoverPolicy = {
  maxAttempts: 3,
  retryOnConnectError: true,
  retryOnRateLimit: true,
  retryOnServerError: true,
  retryOnTimeout: false,
  allowNonIdempotentRetry: false,
  cooldownSecs: 30,
  halfOpenProbeLimit: 1,
};

function circuitBadgeLabel(snap?: ProviderCircuitSnapshot): string | null {
  if (!snap) return null;
  if (snap.state === "open") return "已熔断";
  if (snap.state === "half_open") return `恢复中 ${snap.recoveryRampPct}%`;
  return snap.failureCount > 0 ? `失败 ${snap.failureCount} 次` : null;
}

function RoutingGroupsTab() {
  const s = useQio();
  const [selectedId, setSelectedId] = React.useState<string | undefined>(s.routingGroups[0]?.id);
  const [creating, setCreating] = React.useState(false);
  const selected = s.routingGroups.find((g) => g.id === selectedId) ?? s.routingGroups[0];

  const [newCandProvider, setNewCandProvider] = React.useState(s.providers[0]?.id ?? "");
  const [newCandModel, setNewCandModel] = React.useState("");
  const [newCandSub, setNewCandSub] = React.useState("");
  const [newCandWeight, setNewCandWeight] = React.useState("1");

  React.useEffect(() => {
    if (!newCandProvider && s.providers[0]?.id) setNewCandProvider(s.providers[0].id);
  }, [newCandProvider, s.providers]);

  const strategyMeta = selected
    ? ROUTING_STRATEGIES.find((x) => x.value === selected.strategy)
    : undefined;

  const addCandidate = async () => {
    if (!selected || !newCandProvider) return;
    const cand: RoutingCandidate = {
      id: "cand-" + Date.now().toString(36).slice(-4),
      providerId: newCandProvider,
      modelId: newCandModel.trim() || selected.defaultModel || undefined,
      subscriptionAccountId: newCandSub.trim() || undefined,
      weight: Math.max(1, Number(newCandWeight) || 1),
      priority: 0,
      enabled: true,
      isFree: false,
    };
    const ok = await s.patchRoutingGroup(selected.id, {
      candidates: [...selected.candidates, cand],
    });
    if (ok) {
      setNewCandModel("");
      setNewCandSub("");
    }
  };

  const policy = selected?.failoverPolicy ?? DEFAULT_FAILOVER_POLICY;
  const affinityMode = selected?.affinityMode ?? "auto";
  const affinityMeta = AFFINITY_MODES.find((x) => x.value === affinityMode);

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center justify-end gap-2">
        <Button size="sm" variant="primary" onClick={() => setCreating(true)}>
          <Plus className="size-3" /> 新建路由组
        </Button>
      </div>

      {s.routingGroups.length === 0 ? (
        <EmptyState
          compact
          icon={<Layers className="size-5" />}
          title="暂无路由组"
          action={
            <Button size="sm" variant="primary" onClick={() => setCreating(true)}>
              新建路由组
            </Button>
          }
        />
      ) : (
        <div className="grid gap-4 lg:grid-cols-[280px_1fr]">
          <SectionCard>
            <div className="divide-y divide-line">
              {s.routingGroups.map((g) => (
                <button
                  key={g.id}
                  type="button"
                  onClick={() => setSelectedId(g.id)}
                  className={cn(
                    "flex w-full items-center gap-3 px-4 py-3 text-left hover:bg-hover",
                    selected?.id === g.id && "bg-accent-soft",
                  )}
                >
                  <Layers className="size-4 shrink-0 text-fg-3" />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-[13px] font-medium">{g.name}</div>
                    <div className="truncate text-[11px] text-fg-3">
                      {ROUTING_STRATEGIES.find((x) => x.value === g.strategy)?.label ?? g.strategy} ·{" "}
                      {g.candidates.length} 候选
                    </div>
                  </div>
                  {!g.enabled && <Chip>已禁用</Chip>}
                </button>
              ))}
            </div>
          </SectionCard>

          {selected && (
            <SectionCard
              title={selected.name}
              action={
                <div className="flex items-center gap-2">
                  <Switch
                    size="sm"
                    checked={selected.enabled}
                    onChange={(v) => void s.patchRoutingGroup(selected.id, { enabled: v })}
                    label={`启用 ${selected.name}`}
                  />
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() => {
                      if (window.confirm(`确认删除路由组「${selected.name}」？`)) {
                        s.deleteRoutingGroup(selected.id);
                      }
                    }}
                  >
                    <Trash2 className="size-3" /> 删除
                  </Button>
                </div>
              }
            >
              <div className="flex flex-col gap-4 p-4 text-[12.5px]">
                <div className="grid grid-cols-[96px_1fr] items-center gap-x-3 gap-y-2.5">
                  <label className="text-fg-2">调度策略</label>
                  <div className="flex flex-col gap-1">
                    <Select
                      value={selected.strategy}
                      onChange={(v) =>
                        void s.patchRoutingGroup(selected.id, { strategy: v as RoutingStrategy })
                      }
                      options={ROUTING_STRATEGIES.map((x) => ({ value: x.value, label: x.label }))}
                      className="w-[260px]"
                    />
                    {strategyMeta?.desc && (
                      <span className="text-[11px] text-fg-3">{strategyMeta.desc}</span>
                    )}
                  </div>
                  <label className="text-fg-2">默认模型</label>
                  <Input
                    key={selected.id + "-dm"}
                    defaultValue={selected.defaultModel ?? ""}
                    onBlur={(e) =>
                      void s.patchRoutingGroup(selected.id, { defaultModel: e.target.value })
                    }
                    placeholder="如 gpt-4o"
                    className="h-7 max-w-[260px] font-mono"
                  />
                </div>

                <div>
                  <div className="mb-2 text-[11.5px] font-semibold text-fg-3">候选成员</div>
                  {selected.candidates.length === 0 ? (
                    <div className="rounded-lg border border-dashed border-line px-3 py-2 text-[12px] text-fg-3">
                      暂无候选成员
                    </div>
                  ) : (
                    <div className="divide-y divide-line rounded-lg border border-line">
                      {selected.candidates.map((c, idx) => {
                        const cSnap = c.providerId
                          ? s.routingCircuits.find((x) => x.providerId === c.providerId)
                          : undefined;
                        const cLabel = circuitBadgeLabel(cSnap);
                        const candProv = c.providerId
                          ? s.providers.find((p) => p.id === c.providerId)
                          : undefined;
                        const candModel = c.modelId
                          ? s.models.find((m) => m.id === c.modelId)
                          : undefined;
                        const candWarn =
                          c.providerId && !candProv
                            ? "Provider 不存在"
                            : candProv && !candProv.enabled
                              ? "Provider 已禁用"
                              : candProv && candProv.health === "down"
                                ? "Provider 离线"
                                : candModel && !candModel.enabled
                                  ? "模型已禁用"
                                  : null;
                        return (
                          <div key={c.id} className="flex flex-wrap items-center gap-2 px-3 py-2 text-[12px]">
                            <span className="font-mono text-[11px] text-fg-3">#{idx + 1}</span>
                            <span className="font-medium text-fg">
                              {candProv?.name ?? c.providerId ?? c.nestedGroupId}
                            </span>
                            {c.modelId && <span className="font-mono text-fg-2">{c.modelId}</span>}
                            {c.subscriptionAccountId && (
                              <span className="text-[11px] text-fg-3">
                                · 订阅 {c.subscriptionAccountId}
                              </span>
                            )}
                            {c.weight > 1 && (
                              <span className="text-[11px] text-fg-3 tabular">权重 {c.weight}</span>
                            )}
                            {c.isFree && <Chip>免费</Chip>}
                            {cLabel && <Chip tone={cSnap?.state === "open" ? "err" : "warn"}>{cLabel}</Chip>}
                            {candWarn && <Chip tone="warn">{candWarn}</Chip>}
                            <div className="ml-auto flex items-center gap-2">
                              <Switch
                                size="sm"
                                checked={c.enabled}
                                onChange={(v) => {
                                  const next = selected.candidates.map((x) =>
                                    x.id === c.id ? { ...x, enabled: v } : x,
                                  );
                                  void s.patchRoutingGroup(selected.id, { candidates: next });
                                }}
                                label={`启用候选 ${c.id}`}
                              />
                              <Button
                                size="xs"
                                variant="ghost"
                                className="text-err"
                                onClick={() => {
                                  const next = selected.candidates.filter((x) => x.id !== c.id);
                                  void s.patchRoutingGroup(selected.id, { candidates: next });
                                }}
                              >
                                <Trash2 className="size-3" />
                              </Button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <div className="mt-2.5 flex flex-wrap items-center gap-2">
                    <Select
                      ariaLabel="候选 Provider"
                      value={newCandProvider}
                      onChange={setNewCandProvider}
                      options={s.providers.map((p) => ({
                        value: p.id,
                        label: p.enabled ? p.name : `${p.name} (已禁用)`,
                      }))}
                      className="w-[165px]"
                    />
                    <Select
                      ariaLabel="候选模型"
                      value={
                        newCandModel === "" || s.models.some((m) => m.id === newCandModel)
                          ? newCandModel
                          : "__custom__"
                      }
                      onChange={(v) => setNewCandModel(v === "__custom__" ? "custom-model" : v)}
                      options={[
                        { value: "", label: "遵循默认模型" },
                        ...s.models
                          .filter(
                            (m) =>
                              !newCandProvider ||
                              m.providers.includes(newCandProvider) ||
                              m.providers.length === 0,
                          )
                          .map((m) => ({
                            value: m.id,
                            label: m.enabled ? m.id : `${m.id} (已禁用)`,
                          })),
                        { value: "__custom__", label: "自定义模型…" },
                      ]}
                      className="w-[170px]"
                    />
                    {newCandModel !== "" && !s.models.some((m) => m.id === newCandModel) && (
                      <Input
                        value={newCandModel === "custom-model" ? "" : newCandModel}
                        onChange={(e) => setNewCandModel(e.target.value || "custom-model")}
                        placeholder="模型 ID"
                        className="h-7 w-[130px] font-mono"
                      />
                    )}
                    <Select
                      ariaLabel="关联订阅账号"
                      value={newCandSub}
                      onChange={setNewCandSub}
                      options={[
                        { value: "", label: "不绑定订阅" },
                        ...s.subscriptions
                          .filter((sub) => !newCandProvider || sub.providerId === newCandProvider)
                          .map((sub) => ({
                            value: sub.id,
                            label: sub.label,
                          })),
                      ]}
                      className="w-[150px]"
                    />
                    <Input
                      value={newCandWeight}
                      onChange={(e) => setNewCandWeight(e.target.value.replace(/\D/g, ""))}
                      placeholder="权重"
                      className="h-7 w-[60px] font-mono"
                    />
                    <Button size="sm" disabled={!newCandProvider} onClick={() => void addCandidate()}>
                      <Plus className="size-3" /> 添加候选
                    </Button>
                  </div>
                </div>

                <div className="border-t border-line pt-3">
                  <DisclosureSection
                    variant="plain"
                    title="高级配置"
                    summary={
                      selected.fallbackGroupId || s.activeAffinitySessions > 0
                        ? `会话粘性 · 活跃 ${s.activeAffinitySessions}`
                        : "回退组、粘性与故障切换"
                    }
                  >
                    <div className="flex flex-col gap-3">
                      <div className="grid grid-cols-[96px_1fr] items-center gap-x-3 gap-y-2.5">
                        <label className="text-fg-2">备用路由组</label>
                        <Select
                          value={selected.fallbackGroupId ?? ""}
                          onChange={(v) =>
                            void s.patchRoutingGroup(selected.id, { fallbackGroupId: v })
                          }
                          options={[
                            { value: "", label: "无备用路由组" },
                            ...s.routingGroups
                              .filter((g) => g.id !== selected.id)
                              .map((g) => ({ value: g.id, label: g.name })),
                          ]}
                          className="w-[260px]"
                        />
                        <label className="text-fg-2">会话粘性</label>
                        <div className="flex flex-col gap-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <Select
                              value={affinityMode}
                              onChange={(v) =>
                                void s.patchRoutingGroup(selected.id, {
                                  affinityMode: v as AffinityMode,
                                })
                              }
                              options={AFFINITY_MODES.map((x) => ({ value: x.value, label: x.label }))}
                              className="w-[180px]"
                            />
                            {s.activeAffinitySessions > 0 && (
                              <Button
                                size="xs"
                                onClick={() => void s.clearRoutingSessions()}
                              >
                                清理粘性会话 ({s.activeAffinitySessions})
                              </Button>
                            )}
                          </div>
                          {affinityMeta?.desc && (
                            <span className="text-[11px] text-fg-3">{affinityMeta.desc}</span>
                          )}
                        </div>
                        <span className="self-start pt-1 text-fg-2">Failover</span>
                        <div className="flex flex-col gap-2 text-[11.5px]">
                          <div className="flex flex-wrap items-center gap-3">
                            <label className="flex items-center gap-1.5 text-fg-2">
                              最大尝试
                              <Input
                                key={`${selected.id}-ma-${policy.maxAttempts}`}
                                defaultValue={String(policy.maxAttempts)}
                                onBlur={(e) => {
                                  const n = Math.min(4, Math.max(1, Number(e.target.value) || 3));
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, maxAttempts: n },
                                  });
                                }}
                                className="h-6.5 w-14 font-mono"
                              />
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              冷却(s)
                              <Input
                                key={`${selected.id}-cd-${policy.cooldownSecs}`}
                                defaultValue={String(policy.cooldownSecs)}
                                onBlur={(e) => {
                                  const n = Math.max(1, Number(e.target.value) || 30);
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, cooldownSecs: n },
                                  });
                                }}
                                className="h-6.5 w-16 font-mono"
                              />
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              探针上限
                              <Input
                                key={`${selected.id}-ho-${policy.halfOpenProbeLimit}`}
                                defaultValue={String(policy.halfOpenProbeLimit)}
                                onBlur={(e) => {
                                  const n = Math.max(1, Number(e.target.value) || 1);
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, halfOpenProbeLimit: n },
                                  });
                                }}
                                className="h-6.5 w-14 font-mono"
                              />
                            </label>
                          </div>
                          <div className="flex flex-wrap gap-4">
                            <label className="flex items-center gap-1.5 text-fg-2">
                              <Switch
                                size="sm"
                                checked={policy.retryOnConnectError}
                                onChange={(v) =>
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, retryOnConnectError: v },
                                  })
                                }
                                label="连接失败切换"
                              />
                              连接失败切换
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              <Switch
                                size="sm"
                                checked={policy.retryOnRateLimit}
                                onChange={(v) =>
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, retryOnRateLimit: v },
                                  })
                                }
                                label="429限流切换"
                              />
                              429 限流切换
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              <Switch
                                size="sm"
                                checked={policy.retryOnServerError}
                                onChange={(v) =>
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, retryOnServerError: v },
                                  })
                                }
                                label="5xx错误切换"
                              />
                              5xx 切换
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              <Switch
                                size="sm"
                                checked={policy.retryOnTimeout}
                                onChange={(v) =>
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, retryOnTimeout: v },
                                  })
                                }
                                label="超时切换"
                              />
                              超时切换
                            </label>
                            <label className="flex items-center gap-1.5 text-fg-2">
                              <Switch
                                size="sm"
                                checked={policy.allowNonIdempotentRetry}
                                onChange={(v) =>
                                  void s.patchRoutingGroup(selected.id, {
                                    failoverPolicy: { ...policy, allowNonIdempotentRetry: v },
                                  })
                                }
                                label="允许非幂等重试"
                              />
                              非幂等重试（已开始输出流时禁止重放）
                            </label>
                          </div>
                        </div>
                      </div>
                    </div>
                  </DisclosureSection>
                </div>
              </div>
            </SectionCard>
          )}
        </div>
      )}

      <AddGroupSheet open={creating} onOpenChange={setCreating} onCreated={setSelectedId} />
    </div>
  );
}

function AddGroupSheet({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  onCreated: (id: string) => void;
}) {
  const s = useQio();
  const [id, setId] = React.useState("");
  const [name, setName] = React.useState("");
  const [strategy, setStrategy] = React.useState<RoutingStrategy>("in_order");
  const [affinityMode, setAffinityMode] = React.useState<AffinityMode>("auto");
  const [defaultModel, setDefaultModel] = React.useState("");

  const submit = async () => {
    const cleanId =
      id.trim() ||
      name
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-") +
        "-" +
        Date.now().toString(36).slice(-3);
    const group: RoutingGroup = {
      id: cleanId,
      name: name.trim() || cleanId,
      enabled: true,
      strategy,
      affinityMode,
      defaultModel: defaultModel.trim() || undefined,
      candidates: [],
    };
    const ok = await s.createRoutingGroup(group);
    if (ok) {
      onCreated(cleanId);
      setId("");
      setName("");
      setDefaultModel("");
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="新建路由组"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!name.trim()} onClick={() => void submit()}>
            创建
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">ID</label>
        <Input
          value={id}
          onChange={(e) => setId(e.target.value)}
          placeholder="可选，如 grp-coding"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">调度策略</label>
        <Select
          value={strategy}
          onChange={(v) => setStrategy(v as RoutingStrategy)}
          options={ROUTING_STRATEGIES.map((x) => ({ value: x.value, label: x.label }))}
          className="w-[240px]"
        />
        <label className="text-right text-fg-2">会话粘性</label>
        <Select
          value={affinityMode}
          onChange={(v) => setAffinityMode(v as AffinityMode)}
          options={AFFINITY_MODES.map((x) => ({ value: x.value, label: x.label }))}
          className="w-[240px]"
        />
        <label className="text-right text-fg-2">默认模型</label>
        <Input
          value={defaultModel}
          onChange={(e) => setDefaultModel(e.target.value)}
          placeholder="可选，如 gpt-4o"
          className="h-7 font-mono"
        />
      </div>
    </Sheet>
  );
}

/* ------------------------------------------------------------------ */
/* 高级：路由测试 · 意图路由 · 扩展                                    */
/* ------------------------------------------------------------------ */

function RoutingAdvancedTab() {
  const s = useQio();
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <Segmented
          size="sm"
          value={s.routingAdvancedTab}
          onChange={s.setRoutingAdvancedTab}
          options={[
            { value: "test", label: "路由测试" },
            { value: "intent", label: s.intentConfig.enabled ? "意图路由 · 开启" : "意图路由" },
            { value: "extensions", label: `扩展 · ${s.middlewares.length + s.hooks.length}` },
          ]}
        />
      </div>
      {s.routingAdvancedTab === "test" && <RoutingTestTab />}
      {s.routingAdvancedTab === "intent" && <IntentRoutingTab />}
      {s.routingAdvancedTab === "extensions" && <ExtensionsTab />}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* 可选 Intent Routing 配置                                           */
/* ------------------------------------------------------------------ */

function IntentRoutingTab() {
  const s = useQio();
  const [draft, setDraft] = React.useState<IntentRouterConfig>(s.intentConfig);
  React.useEffect(() => setDraft(s.intentConfig), [s.intentConfig]);

  const [catId, setCatId] = React.useState("");
  const [catDesc, setCatDesc] = React.useState("");
  const [catGroup, setCatGroup] = React.useState(s.routingGroups[0]?.id ?? "");
  const [catKeywords, setCatKeywords] = React.useState("");

  React.useEffect(() => {
    if (!catGroup && s.routingGroups[0]?.id) setCatGroup(s.routingGroups[0].id);
  }, [catGroup, s.routingGroups]);

  const addCat = () => {
    const id = catId.trim();
    if (!id || !catGroup) return;
    const cat: IntentCategory = {
      id,
      name: id,
      description: catDesc.trim() || id,
      targetGroupId: catGroup,
      priority: 10,
      enabled: true,
      matchConditions: {
        keywords: catKeywords
          .split(",")
          .map((k) => k.trim())
          .filter(Boolean),
      },
    };
    setDraft({ ...draft, categories: [...draft.categories, cat] });
    setCatId("");
    setCatDesc("");
    setCatKeywords("");
  };

  const isDirty = React.useMemo(
    () => JSON.stringify(draft) !== JSON.stringify(s.intentConfig),
    [draft, s.intentConfig],
  );

  return (
    <div className="flex flex-col gap-4">
      <SectionCard
        title="意图路由"
        action={
          <div className="flex items-center gap-2">
            {isDirty && <Chip tone="warn">未保存</Chip>}
            <Button size="sm" variant="primary" onClick={() => void s.saveIntentConfig(draft)}>
              保存
            </Button>
          </div>
        }
      >
        <div className="flex flex-col gap-4 p-4 text-[12.5px]">
          <div className="grid grid-cols-[140px_1fr] items-center gap-x-4 gap-y-3">
            <span className="text-fg-2">启用意图路由</span>
            <label className="flex items-center gap-2">
              <Switch
                size="sm"
                checked={draft.enabled}
                onChange={(v) => setDraft({ ...draft, enabled: v })}
                label="启用意图路由"
              />
              {draft.enabled ? "已开启" : "已关闭"}
            </label>
            <span className="text-fg-2">默认回退路由组</span>
            <Select
              value={draft.defaultGroupId ?? ""}
              onChange={(v) => setDraft({ ...draft, defaultGroupId: v || undefined })}
              options={[
                { value: "", label: "无默认回退组" },
                ...s.routingGroups.map((g) => ({ value: g.id, label: g.name })),
              ]}
              className="w-[240px]"
            />
          </div>
          <div className="border-t border-line pt-3">
            <DisclosureSection variant="plain" title="分类器设置">
              <div className="grid grid-cols-[140px_1fr] items-center gap-x-4 gap-y-2.5">
                <span className="text-fg-2">分类 Provider</span>
                <Select
                  value={draft.classifierProviderId ?? ""}
                  onChange={(v) => setDraft({ ...draft, classifierProviderId: v || undefined })}
                  options={[
                    { value: "", label: "仅规则匹配" },
                    ...s.providers.map((p) => ({ value: p.id, label: p.name })),
                  ]}
                  className="w-[240px]"
                />
                <span className="text-fg-2">分类模型</span>
                <Input
                  value={draft.classifierModelId ?? ""}
                  onChange={(e) => setDraft({ ...draft, classifierModelId: e.target.value || undefined })}
                  placeholder="如 gpt-4o-mini"
                  className="h-7 max-w-[240px] font-mono"
                />
                <span className="text-fg-2">分类超时（ms）</span>
                <Input
                  value={String(draft.timeoutMs)}
                  onChange={(e) =>
                    setDraft({ ...draft, timeoutMs: Math.max(100, Number(e.target.value) || 2000) })
                  }
                  className="h-7 max-w-[140px] font-mono"
                />
                <span className="text-fg-2">最小化输入摘要</span>
                <Switch
                  size="sm"
                  checked={draft.minimizeInput}
                  onChange={(v) => setDraft({ ...draft, minimizeInput: v })}
                  label="最小化输入摘要"
                />
                <span className="text-fg-2">同会话意图保持</span>
                <Switch
                  size="sm"
                  checked={draft.sessionIntentPersistence}
                  onChange={(v) => setDraft({ ...draft, sessionIntentPersistence: v })}
                  label="同会话意图保持"
                />
              </div>
            </DisclosureSection>
          </div>
        </div>
      </SectionCard>

      <SectionCard title={`意图类别（${draft.categories.length}）`}>
        <div className="flex flex-col gap-3 p-4 text-[12px]">
          {draft.categories.map((cat) => (
            <div key={cat.id} className="flex flex-wrap items-center gap-2 rounded-lg border border-line px-3 py-2">
              <GitBranch className="size-3.5 text-fg-3" />
              <Chip mono>{cat.id}</Chip>
              <span className="font-medium">{cat.description}</span>
              <Chip>→ group:{cat.targetGroupId}</Chip>
              {cat.matchConditions.keywords.length > 0 && (
                <span className="text-fg-3">关键词：{cat.matchConditions.keywords.join(", ")}</span>
              )}
              <Button
                size="xs"
                variant="ghost"
                className="ml-auto text-err"
                onClick={() =>
                  setDraft({
                    ...draft,
                    categories: draft.categories.filter((x) => x.id !== cat.id),
                  })
                }
              >
                <Trash2 className="size-3" />
              </Button>
            </div>
          ))}
          <div className="flex flex-wrap items-center gap-2">
            <Input
              value={catId}
              onChange={(e) => setCatId(e.target.value)}
              placeholder="类别 ID，如 code"
              className="h-7 w-[130px] font-mono"
            />
            <Input
              value={catDesc}
              onChange={(e) => setCatDesc(e.target.value)}
              placeholder="描述，如 编程与重构"
              className="h-7 w-[180px]"
            />
            <Input
              value={catKeywords}
              onChange={(e) => setCatKeywords(e.target.value)}
              placeholder="规则关键词（逗号分隔）"
              className="h-7 w-[170px]"
            />
            <Select
              ariaLabel="目标 Group"
              value={catGroup}
              onChange={setCatGroup}
              options={s.routingGroups.map((g) => ({ value: g.id, label: g.name }))}
              className="w-[150px]"
            />
            <Button size="sm" disabled={!catId.trim() || !catGroup} onClick={addCat}>
              <Plus className="size-3" /> 添加类别
            </Button>
          </div>
        </div>
      </SectionCard>
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* 路由测试（规则匹配 + 调度决策解释）                                */
/* ------------------------------------------------------------------ */

function RoutingTestTab() {
  const s = useQio();
  const [testMode, setTestMode] = React.useState<"rule" | "group">("rule");
  // Rule match dry-run
  const [sim, setSim] = React.useState({
    app: "",
    host: "api.anthropic.com",
    port: "443",
    ingress: "system_proxy" as IngressMode,
  });
  const [simRunning, setSimRunning] = React.useState(false);
  const [simResult, setSimResult] = React.useState<PolicyDecision | null>(null);
  const [simError, setSimError] = React.useState<string | null>(null);

  // Group explain / failover simulation
  const [groupId, setGroupId] = React.useState(s.routingGroups[0]?.id ?? "");
  const [agentId, setAgentId] = React.useState("");
  const [model, setModel] = React.useState("");
  const [sessionId, setSessionId] = React.useState("");
  const [promptSnippet, setPromptSnippet] = React.useState("");
  const [useIntent, setUseIntent] = React.useState(false);
  const [simFailure, setSimFailure] = React.useState<string>("");
  const [busy, setBusy] = React.useState(false);
  const [result, setResult] = React.useState<RoutingExplanation | null>(null);

  React.useEffect(() => {
    if (!groupId && s.routingGroups[0]?.id) setGroupId(s.routingGroups[0].id);
  }, [groupId, s.routingGroups]);

  const appOptions = [
    { value: "", label: "任意应用" },
    ...s.agents.filter((a) => a.kind !== "web").map((a) => ({ value: a.id, label: a.name })),
    { value: UNKNOWN_ID, label: "未知来源" },
  ];

  const runRuleTest = async () => {
    setSimRunning(true);
    setSimError(null);
    try {
      const agent =
        sim.app && sim.app !== UNKNOWN_ID ? s.agents.find((a) => a.id === sim.app) : undefined;
      const r = await api.dryRun({
        host: sim.host.trim() || "example.com",
        port: Number(sim.port) || 443,
        ingressMode: sim.ingress,
        appStableKey: agent?.stableKey,
      });
      setSimResult(r);
    } catch (e) {
      setSimResult(null);
      setSimError(e instanceof ApiError ? e.userMessage : String(e));
    } finally {
      setSimRunning(false);
    }
  };

  const runGroupExplain = async () => {
    setBusy(true);
    const exp = await s.explainRouting({
      groupId: groupId || undefined,
      agentId: agentId || undefined,
      requestedModel: model.trim() || undefined,
      sessionId: sessionId.trim() || undefined,
      promptSnippet: promptSnippet.trim() || undefined,
      useIntent,
    });
    setResult(exp);
    setBusy(false);
  };

  const runFailoverSim = async () => {
    if (!groupId) return;
    setBusy(true);
    const isPartial = simFailure === "partial_stream_delivered";
    const exp = await s.simulateFailover({
      groupId,
      sessionId: sessionId.trim() || undefined,
      bytesDelivered: isPartial ? 64 : 0,
      simulatedFailures: simFailure ? [simFailure as FailureKind] : [],
    });
    setResult(exp);
    setBusy(false);
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <Segmented
          size="sm"
          value={testMode}
          onChange={setTestMode}
          options={[
            { value: "rule", label: "规则匹配测试" },
            { value: "group", label: "调度与 Failover 测试" },
          ]}
        />
      </div>

      {testMode === "rule" ? (
        <SectionCard
          title="规则匹配测试"
          action={
            <Button size="sm" variant="primary" disabled={simRunning} onClick={() => void runRuleTest()}>
              {simRunning ? <Spinner className="size-3" /> : <Sparkles className="size-3" />} 运行测试
            </Button>
          }
        >
          <div className="flex flex-col gap-3 p-4 text-[12px]">
            <div className="grid gap-2.5 md:grid-cols-4">
              <Select
                value={sim.app}
                onChange={(v) => setSim({ ...sim, app: v })}
                options={appOptions}
                className="w-full"
                ariaLabel="测试应用"
              />
              <Input
                value={sim.host}
                onChange={(e) => setSim({ ...sim, host: e.target.value })}
                className="h-7.5 font-mono"
                placeholder="目标域名"
                aria-label="目标 Endpoint"
              />
              <Input
                value={sim.port}
                onChange={(e) => setSim({ ...sim, port: e.target.value.replace(/\D/g, "") })}
                className="h-7.5 font-mono"
                aria-label="端口"
                placeholder="443"
              />
              <Select
                value={sim.ingress}
                onChange={(v) => setSim({ ...sim, ingress: v as IngressMode })}
                options={[
                  { value: "system_proxy", label: "系统代理" },
                  { value: "cli_wrapper", label: "CLI Shell 集成" },
                  { value: "console_launch", label: "控制台启动" },
                  { value: "network_extension", label: "系统扩展" },
                ]}
                className="w-full"
                ariaLabel="接入方式"
              />
            </div>

            {simError && <div className="text-[12px] text-err">{simError}</div>}

            {simResult && (
              <div className="flex flex-col gap-2 border-t border-line pt-3">
                <div className="text-[13px]">
                  结果：<b>{simResult.decision}</b>
                  {simResult.strategy.kind !== "inherit" && (
                    <>
                      {" "}
                      → {STRATEGY_META[simResult.strategy.kind].label}
                      {simResult.strategy.kind === "route" &&
                        `（${actionLabel(simResult.strategy, s.models, s.providers)}）`}
                    </>
                  )}
                </div>
                <div className="text-fg-2">{simResult.reason}</div>
                <DisclosureSection variant="plain" title="规则评估轨迹" summary={`${simResult.trace.length} 条`}>
                  <ol className="flex flex-col gap-0.5 text-[11px] text-fg-3">
                    {simResult.trace.map((t, i) => (
                      <li key={t.ruleId + i}>
                        {t.matched ? "✓" : "·"} {t.name}：{t.note}
                      </li>
                    ))}
                  </ol>
                </DisclosureSection>
                {simResult.routingExplanation && (
                  <ExplanationSummary exp={simResult.routingExplanation} />
                )}
              </div>
            )}
          </div>
        </SectionCard>
      ) : (
        <>
          <SectionCard
            title="路由调度测试"
            action={
              <div className="flex flex-wrap items-center gap-2">
                <Select
                  ariaLabel="模拟故障"
                  value={simFailure}
                  onChange={setSimFailure}
                  options={[
                    { value: "", label: "无故障注入" },
                    { value: "connect_failed", label: "连接失败" },
                    { value: "http_rate_limited", label: "429 限流" },
                    { value: "http_auth_error", label: "401 鉴权失败" },
                    { value: "partial_stream_delivered", label: "已交付部分流" },
                    { value: "protocol_incompatible", label: "协议不兼容" },
                  ]}
                  className="w-[160px]"
                />
                <Button size="sm" disabled={busy || !groupId} onClick={() => void runFailoverSim()}>
                  模拟切换
                </Button>
                <Button size="sm" variant="primary" disabled={busy} onClick={() => void runGroupExplain()}>
                  {busy ? <Spinner /> : <RouteIcon className="size-3" />} 测试决策
                </Button>
              </div>
            }
          >
            <div className="grid gap-3 p-4 md:grid-cols-3 text-[12px]">
              <Select
                ariaLabel="目标路由组"
                value={groupId}
                onChange={setGroupId}
                options={[
                  { value: "", label: "自动选择路由组" },
                  ...s.routingGroups.map((g) => ({ value: g.id, label: g.name })),
                ]}
              />
              <Select
                ariaLabel="来源 Agent"
                value={agentId}
                onChange={setAgentId}
                options={[
                  { value: "", label: "任意 Agent" },
                  ...s.agents.filter((a) => a.kind !== "web").map((a) => ({ value: a.id, label: a.name })),
                ]}
              />
              <Input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                placeholder="请求模型（如 gpt-4o）"
                className="h-7.5 font-mono"
              />
              <Input
                value={sessionId}
                onChange={(e) => setSessionId(e.target.value)}
                placeholder="Session ID（可选）"
                className="h-7.5 font-mono"
              />
              <Input
                value={promptSnippet}
                onChange={(e) => setPromptSnippet(e.target.value)}
                placeholder="意图测试文本（可选）"
                className="h-7.5"
              />
              <label className="flex items-center gap-2 text-fg-2">
                <Switch size="sm" checked={useIntent} onChange={setUseIntent} label="启用意图分类" />
                启用意图分类
              </label>
            </div>
          </SectionCard>

          {result && (
            <SectionCard title={`选中：${result.selectedProvider ?? "无"} / ${result.selectedModel ?? "—"}`}>
              <div className="p-4">
                <ExplanationSummary exp={result} />
              </div>
            </SectionCard>
          )}
        </>
      )}
    </div>
  );
}

function ExplanationSummary({ exp }: { exp: RoutingExplanation }) {
  return (
    <div className="flex flex-col gap-2.5 text-[12px]">
      <div className="flex flex-wrap items-center gap-2">
        {exp.groupId && <Chip>路由组 {exp.groupId}</Chip>}
        {exp.strategy && <Chip>策略 {exp.strategy}</Chip>}
        {exp.affinityApplied && <Chip>会话粘性命中</Chip>}
        {exp.failoverUsed && <Chip tone="warn">已切换：{exp.failoverReason}</Chip>}
        {exp.selectedAccountId && <Chip>账号 {exp.selectedAccountId}</Chip>}
      </div>
      {exp.strictError && (
        <div className="font-mono text-[11.5px] text-err">严格模式拒止：{exp.strictError}</div>
      )}
      {exp.attempts && exp.attempts.length > 0 && (
        <div>
          <div className="mb-1 text-[11px] font-medium text-fg-3">尝试轨迹</div>
          <div className="flex flex-col gap-1">
            {exp.attempts.map((a) => (
              <div key={`${a.attempt}-${a.candidateId}`} className="font-mono text-[11px] text-fg-2">
                #{a.attempt} {a.providerId} · {a.outcome}
                {a.failureKind ? ` [${a.failureKind}]` : ""}
                {a.reason ? ` — ${a.reason}` : ""}
              </div>
            ))}
          </div>
        </div>
      )}
      {exp.fallbackReason && (
        <div className="font-mono text-[11px] text-err">回退：{exp.fallbackReason}</div>
      )}
      {(exp.excludedCandidates.length > 0 || exp.rankedCandidates.length > 0 || exp.affinityNote) && (
        <DisclosureSection variant="plain" title="完整决策细节">
          <div className="flex flex-col gap-2 text-[11px]">
            {exp.affinityNote && <div className="text-fg-2">粘性说明：{exp.affinityNote}</div>}
            {exp.sessionKeyLimitation && (
              <div className="text-warn">会话标识：{exp.sessionKeyLimitation}</div>
            )}
            {exp.intent && (
              <div className="text-fg-2">
                意图分类：{exp.intent.matchedIntentId ?? "未命中"}
                {exp.intent.fallbackReason ? ` (${exp.intent.fallbackReason})` : ""}
              </div>
            )}
            {exp.excludedCandidates.length > 0 && (
              <div>
                <div className="mb-1 font-medium text-fg-3">被排除候选</div>
                {exp.excludedCandidates.map((ex) => (
                  <div key={ex.candidateId} className="font-mono text-err">
                    ✕ {ex.providerId ?? ex.candidateId}：{ex.reason}
                  </div>
                ))}
              </div>
            )}
            {exp.rankedCandidates.length > 0 && (
              <div>
                <div className="mb-1 font-medium text-fg-3">候选排序</div>
                {exp.rankedCandidates.map((r) => (
                  <div key={r.candidateId} className="font-mono text-fg-2">
                    #{r.rank} {r.providerId ?? r.candidateId} ({r.modelId ?? "—"}) · {r.scoreSummary}
                  </div>
                ))}
              </div>
            )}
          </div>
        </DisclosureSection>
      )}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* Gateway Middleware 与 Lifecycle Hooks                              */
/* ------------------------------------------------------------------ */

const MW_KINDS: { value: MiddlewareKind; label: string; sampleConfig: string }[] = [
  { value: "param_transform", label: "请求参数变换", sampleConfig: '{"overrides":{"temperature":0.2}}' },
  { value: "model_alias", label: "模型别名映射", sampleConfig: '{"aliases":{"fast":"gpt-4o-mini"}}' },
  { value: "header_normalize", label: "请求头规范化", sampleConfig: '{"set":{"x-custom-tag":"qioqio"}}' },
  { value: "system_prompt_inject", label: "System Prompt 注入", sampleConfig: '{"prompt":"Be concise.","position":"prepend"}' },
  { value: "history_trim", label: "历史消息裁剪", sampleConfig: '{"maxMessages":16}' },
  { value: "sensitive_redact", label: "敏感信息脱敏", sampleConfig: '{}' },
  { value: "response_header_fix", label: "响应头修正", sampleConfig: '{"set":{"x-qioqio-mw":"ok"}}' },
];

const HOOK_EVENTS: GatewayHookEvent[] = [
  "request_received",
  "request_normalized",
  "request_before_route",
  "request_after_route",
  "upstream_before_send",
  "upstream_headers",
  "upstream_chunk",
  "response_completed",
  "request_failed",
  "request_cancelled",
];

function ExtensionsTab() {
  const s = useQio();
  const [mwSheetOpen, setMwSheetOpen] = React.useState(false);
  const [editingMw, setEditingMw] = React.useState<MiddlewareSpec | null>(null);
  const [hookSheetOpen, setHookSheetOpen] = React.useState(false);
  const [editingHook, setEditingHook] = React.useState<GatewayHookSpec | null>(null);
  const [previewInput, setPreviewInput] = React.useState(
    '{\n  "model": "fast",\n  "messages": [{"role":"user","content":"hello"}]\n}',
  );
  const [previewRes, setPreviewRes] = React.useState<MiddlewarePreviewResult | null>(null);
  const [previewBusy, setPreviewBusy] = React.useState(false);

  const moveMw = (index: number, delta: number) => {
    const next = [...s.middlewares];
    const target = index + delta;
    if (target < 0 || target >= next.length) return;
    const [item] = next.splice(index, 1);
    next.splice(target, 0, item);
    void s.reorderMiddleware(next.map((m) => m.id));
  };

  const runPreview = async () => {
    setPreviewBusy(true);
    try {
      const parsed = JSON.parse(previewInput) as Record<string, unknown>;
      const res = await s.previewMiddleware({ adapter: "openai_chat", body: parsed });
      setPreviewRes(res);
    } catch {
      s.toast({ tone: "err", title: "Preview 输入不是合法 JSON" });
    } finally {
      setPreviewBusy(false);
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <SectionCard
        title="请求处理中间件"
        action={
          <Button
            size="sm"
            variant="primary"
            onClick={() => {
              setEditingMw(null);
              setMwSheetOpen(true);
            }}
          >
            <Plus className="size-3" /> 添加中间件
          </Button>
        }
      >
        {s.middlewares.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">暂无中间件。</div>
        ) : (
          <div className="divide-y divide-line">
            {s.middlewares.map((m, idx) => (
              <div key={m.id} className="flex flex-wrap items-center gap-2.5 px-4 py-3 text-[12px]">
                <div className="flex items-center gap-0.5">
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={idx === 0}
                    onClick={() => moveMw(idx, -1)}
                    aria-label="上移"
                  >
                    <ArrowUp className="size-3" />
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={idx === s.middlewares.length - 1}
                    onClick={() => moveMw(idx, 1)}
                    aria-label="下移"
                  >
                    <ArrowDown className="size-3" />
                  </Button>
                </div>
                <span className="font-mono text-[11px] text-fg-3">#{m.order}</span>
                <div className="min-w-[160px] flex-1">
                  <div className="font-medium text-fg">{m.name}</div>
                  <div className="text-[11px] text-fg-3">
                    {MW_KINDS.find((k) => k.value === m.kind)?.label ?? m.kind} · {m.timeoutMs}ms
                  </div>
                </div>
                <Switch
                  size="sm"
                  checked={m.enabled}
                  onChange={(v) => void s.patchMiddleware(m.id, { enabled: v })}
                  label={`启用 ${m.name}`}
                />
                <Button
                  size="xs"
                  variant="ghost"
                  onClick={() => {
                    setEditingMw(m);
                    setMwSheetOpen(true);
                  }}
                  aria-label={`编辑 ${m.name}`}
                >
                  <Pencil className="size-3" />
                </Button>
                <Button
                  size="xs"
                  variant="ghost"
                  className="text-err"
                  onClick={() => {
                    if (window.confirm(`确认删除中间件「${m.name}」？`)) {
                      s.deleteMiddleware(m.id);
                    }
                  }}
                >
                  <Trash2 className="size-3" />
                </Button>
              </div>
            ))}
          </div>
        )}
      </SectionCard>

      <DisclosureSection variant="card" title="离线效果预览">
        <div className="flex flex-col gap-3 text-[12px]">
          <div className="flex justify-end">
            <Button size="sm" disabled={previewBusy} onClick={() => void runPreview()}>
              {previewBusy ? <Spinner /> : <Sparkles className="size-3" />} 运行预览
            </Button>
          </div>
          <div className="grid gap-3 lg:grid-cols-2">
            <textarea
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={previewInput}
              onChange={(e) => setPreviewInput(e.target.value)}
              rows={5}
              className="w-full rounded-lg border border-line bg-surface p-2.5 font-mono text-[11.5px]"
            />
            <div className="flex flex-col gap-2 rounded-lg border border-line p-2.5">
              {previewRes ? (
                <>
                  <div className="flex flex-wrap gap-1.5">
                    <Chip>{previewRes.allowed ? "允许" : "已拦截"}</Chip>
                    <Chip>{previewRes.modified ? "已改写" : "未变更"}</Chip>
                  </div>
                  {previewRes.error && (
                    <div className="font-mono text-[11px] text-err">{previewRes.error}</div>
                  )}
                  <pre className="max-h-32 overflow-auto font-mono text-[11px] text-fg-2">
                    {JSON.stringify(previewRes.body, null, 2)}
                  </pre>
                  {previewRes.trace.map((t, i) => (
                    <div key={`${t.id}-${i}`} className="font-mono text-[11px] text-fg-3">
                      {t.id} · {t.status} · {t.durationUs}µs
                      {t.note ? ` — ${t.note}` : ""}
                    </div>
                  ))}
                </>
              ) : (
                <span className="text-fg-3">运行后显示处理结果。</span>
              )}
            </div>
          </div>
        </div>
      </DisclosureSection>

      <SectionCard
        title="生命周期 Hooks"
        action={
          <div className="flex items-center gap-2">
            <Button size="sm" onClick={() => void s.testHook({ event: "request_received" })}>
              测试触发
            </Button>
            <Button
              size="sm"
              variant="primary"
              onClick={() => {
                setEditingHook(null);
                setHookSheetOpen(true);
              }}
            >
              <Plus className="size-3" /> 添加 Hook
            </Button>
          </div>
        }
      >
        <div className="flex flex-col gap-3 p-4 text-[12px]">
          {s.hooks.length === 0 ? (
            <div className="text-fg-3">暂无 Hook。</div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line">
              {s.hooks.map((h) => {
                const st = s.hookStats[h.id];
                return (
                  <div key={h.id} className="flex flex-wrap items-center gap-2 px-3 py-2.5">
                    <div className="min-w-[160px] flex-1">
                      <div className="font-medium text-fg">{h.name}</div>
                      <div className="font-mono text-[11px] text-fg-3">
                        {h.events.join(", ")}
                        {h.targetUrl ? ` · ${h.targetUrl}` : ""}
                      </div>
                    </div>
                    {st && (st.failed > 0 || st.timedOut > 0) && (
                      <Chip tone="warn">
                        异常 {st.failed + st.timedOut}
                      </Chip>
                    )}
                    <Switch
                      size="sm"
                      checked={h.enabled}
                      onChange={(v) => void s.patchHook(h.id, { enabled: v })}
                      label={`启用 Hook ${h.name}`}
                    />
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        setEditingHook(h);
                        setHookSheetOpen(true);
                      }}
                      aria-label={`编辑 Hook ${h.name}`}
                    >
                      <Pencil className="size-3" />
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() => {
                        if (window.confirm(`确认删除 Hook「${h.name}」？`)) {
                          s.deleteHook(h.id);
                        }
                      }}
                    >
                      <Trash2 className="size-3" />
                    </Button>
                  </div>
                );
              })}
            </div>
          )}
          {s.hookDeliveries.length > 0 && (
            <DisclosureSection variant="plain" title="最近投递记录" summary={`${s.hookDeliveries.length} 条`}>
              <div className="flex max-h-36 flex-col gap-1 overflow-auto font-mono text-[11px] text-fg-2">
                {s.hookDeliveries
                  .slice(-8)
                  .reverse()
                  .map((d, idx) => (
                    <div key={`${d.hookId}-${d.tsMs}-${idx}`}>
                      {d.hookId} · {d.event} · {d.status} · {d.durationUs}µs
                      {d.note ? ` — ${d.note}` : ""}
                    </div>
                  ))}
              </div>
            </DisclosureSection>
          )}
        </div>
      </SectionCard>

      <MiddlewareFormSheet
        open={mwSheetOpen}
        initial={editingMw}
        onOpenChange={(v) => {
          setMwSheetOpen(v);
          if (!v) setEditingMw(null);
        }}
      />
      <HookFormSheet
        open={hookSheetOpen}
        initial={editingHook}
        onOpenChange={(v) => {
          setHookSheetOpen(v);
          if (!v) setEditingHook(null);
        }}
      />
    </div>
  );
}

function MiddlewareFormSheet({
  open,
  initial,
  onOpenChange,
}: {
  open: boolean;
  initial: MiddlewareSpec | null;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const isEdit = Boolean(initial);
  const [name, setName] = React.useState("");
  const [kind, setKind] = React.useState<MiddlewareKind>("param_transform");
  const [errorPolicy, setErrorPolicy] = React.useState<MiddlewareErrorPolicy>("fail_open");
  const [timeoutMs, setTimeoutMs] = React.useState("50");
  const [configText, setConfigText] = React.useState(MW_KINDS[0].sampleConfig);

  React.useEffect(() => {
    if (!open) return;
    if (initial) {
      setName(initial.name);
      setKind(initial.kind);
      setErrorPolicy(initial.errorPolicy);
      setTimeoutMs(String(initial.timeoutMs));
      setConfigText(JSON.stringify(initial.config ?? {}, null, 2));
    } else {
      setName("");
      setKind("param_transform");
      setErrorPolicy("fail_open");
      setTimeoutMs("50");
      setConfigText(MW_KINDS[0].sampleConfig);
    }
  }, [open, initial]);

  const onKindChange = (v: string) => {
    const k = v as MiddlewareKind;
    setKind(k);
    if (!isEdit) {
      const meta = MW_KINDS.find((x) => x.value === k);
      if (meta) setConfigText(meta.sampleConfig);
    }
  };

  const submit = async () => {
    let config: Record<string, unknown> = {};
    try {
      config = JSON.parse(configText) as Record<string, unknown>;
    } catch {
      s.toast({ tone: "err", title: "Config JSON 语法无效" });
      return;
    }
    const phase: MiddlewarePhase = kind === "response_header_fix" ? "response_headers" : "request";
    const spec: MiddlewareSpec = {
      id: initial?.id ?? "mw-" + Date.now().toString(36).slice(-5),
      name: name.trim(),
      kind,
      phase,
      enabled: initial ? initial.enabled : kind !== "system_prompt_inject",
      order: initial ? initial.order : (s.middlewares.length + 1) * 10,
      timeoutMs: Math.min(5000, Math.max(5, Number(timeoutMs) || 50)),
      errorPolicy,
      sideEffects: initial?.sideEffects ?? [],
      ioSpec: phase === "response_headers" ? "headers -> headers" : "request -> request",
      config,
    };
    if (await s.upsertMiddleware(spec)) {
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title={isEdit ? `编辑中间件 · ${initial?.name}` : "添加中间件"}
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!name.trim()} onClick={() => void submit()}>
            {isEdit ? "保存修改" : "保存 Middleware"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">类型</label>
        <Select
          value={kind}
          onChange={onKindChange}
          options={MW_KINDS.map((k) => ({ value: k.value, label: k.label }))}
        />
        <label className="text-right text-fg-2">错误策略</label>
        <Select
          value={errorPolicy}
          onChange={(v) => setErrorPolicy(v as MiddlewareErrorPolicy)}
          options={[
            { value: "fail_open", label: "Fail-Open（忽略失败回滚）" },
            { value: "fail_closed", label: "Fail-Closed（显式阻断请求）" },
          ]}
        />
        <label className="text-right text-fg-2">超时 (ms)</label>
        <Input
          value={timeoutMs}
          onChange={(e) => setTimeoutMs(e.target.value.replace(/\D/g, ""))}
          className="h-7 w-28 font-mono"
        />
        <label className="self-start pt-1 text-right text-fg-2">Config JSON</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={configText}
          onChange={(e) => setConfigText(e.target.value)}
          rows={4}
          className="w-full rounded-lg border border-line bg-surface p-2 font-mono text-[11.5px]"
        />
      </div>
    </Sheet>
  );
}

function isLoopbackHttpUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    return (
      (u.protocol === "http:" || u.protocol === "https:") &&
      (u.hostname === "127.0.0.1" || u.hostname === "localhost" || u.hostname === "::1")
    );
  } catch {
    return false;
  }
}

function HookFormSheet({
  open,
  initial,
  onOpenChange,
}: {
  open: boolean;
  initial: GatewayHookSpec | null;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const isEdit = Boolean(initial);
  const [name, setName] = React.useState("");
  const [kind, setKind] = React.useState<HookKind>("audit_log");
  const [mode, setMode] = React.useState<HookMode>("async");
  const [event, setEvent] = React.useState<GatewayHookEvent>("request_received");
  const [targetUrl, setTargetUrl] = React.useState("");

  React.useEffect(() => {
    if (!open) return;
    if (initial) {
      setName(initial.name);
      setKind(initial.kind);
      setMode(initial.mode);
      setEvent(initial.events[0] ?? "request_received");
      setTargetUrl(initial.targetUrl ?? "");
    } else {
      setName("");
      setKind("audit_log");
      setMode("async");
      setEvent("request_received");
      setTargetUrl("");
    }
  }, [open, initial]);

  const webhookInvalid = kind === "local_webhook" && !isLoopbackHttpUrl(targetUrl);

  const submit = async () => {
    if (webhookInvalid) return;
    const spec: GatewayHookSpec = {
      id: initial?.id ?? "hk-" + Date.now().toString(36).slice(-5),
      name: name.trim(),
      kind,
      enabled: initial ? initial.enabled : true,
      events: initial && initial.events.length > 1 ? initial.events : [event],
      mode,
      timeoutMs: initial?.timeoutMs ?? 100,
      targetUrl: kind === "local_webhook" ? targetUrl.trim() : undefined,
    };
    if (await s.upsertHook(spec)) {
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title={isEdit ? `编辑 Hook · ${initial?.name}` : "添加 Hook"}
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={!name.trim() || webhookInvalid}
            onClick={() => void submit()}
          >
            {isEdit ? "保存修改" : "保存 Hook"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">类型</label>
        <Select
          value={kind}
          onChange={(v) => setKind(v as HookKind)}
          options={[
            { value: "audit_log", label: "Audit Log（元信息审计）" },
            { value: "runtime_event_bridge", label: "Runtime Event Bridge" },
            { value: "metrics_counter", label: "Metrics Counter" },
            { value: "local_webhook", label: "Local Webhook（仅 loopback）" },
          ]}
        />
        <label className="text-right text-fg-2">事件</label>
        <Select
          value={event}
          onChange={(v) => setEvent(v as GatewayHookEvent)}
          options={HOOK_EVENTS.map((ev) => ({ value: ev, label: ev }))}
        />
        <label className="text-right text-fg-2">执行模式</label>
        <Select
          value={mode}
          onChange={(v) => setMode(v as HookMode)}
          options={[
            { value: "async", label: "Async（非阻塞后台派发）" },
            { value: "sync", label: "Sync（同步超时受控）" },
          ]}
        />
        {kind === "local_webhook" && (
          <>
            <label className="text-right text-fg-2">Loopback URL</label>
            <div>
              <Input
                value={targetUrl}
                onChange={(e) => setTargetUrl(e.target.value)}
                placeholder="http://127.0.0.1:9001/hook"
                className="h-7 w-full font-mono"
              />
              {webhookInvalid && (
                <p className="mt-0.5 text-[11px] text-err">
                  仅允许本机 loopback URL（http://127.0.0.1 或 http://localhost）
                </p>
              )}
            </div>
          </>
        )}
      </div>
    </Sheet>
  );
}
