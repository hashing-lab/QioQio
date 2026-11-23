import * as React from "react";
import { ArrowDown, ArrowUp, GripVertical, MoreHorizontal, Plus, Sparkles, X } from "lucide-react";
import type { Rule, RuleAction, Strategy } from "@/data/types";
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
import { Chip, Input, Select, Spinner, Switch, Tip } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { NotImplementedBanner, SectionCard } from "@/components/ui/Primitives";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { StrategyPicker, modelGroups } from "@/components/agents/StrategyPicker";

export function Routing() {
  const s = useQio();
  const [editing, setEditing] = React.useState<Rule | null>(null);
  const [dragId, setDragId] = React.useState<string | null>(null);
  const [overIdx, setOverIdx] = React.useState<number | null>(null);
  const rules = s.rules.filter((r) => r.origin !== "default");
  const def = defaultRule(s.rules);

  React.useEffect(() => {
    if (!s.focusRuleId) return;
    const el = document.querySelector(`[data-rule="${s.focusRuleId}"]`);
    el?.scrollIntoView({ block: "center", behavior: "smooth" });
    const t = window.setTimeout(() => useQio.setState({ focusRuleId: null }), 2600);
    return () => clearTimeout(t);
  }, [s.focusRuleId]);

  const newRule = (): Rule => ({
    id: "r-" + Date.now().toString(36),
    name: "新规则",
    enabled: true,
    origin: "custom",
    match: {},
    action: { kind: "keep" },
    hits24h: 0,
  });

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[1360px] flex-col gap-4">
        {s.apiCapabilities.rules === "not_implemented" && (
          <NotImplementedBanner
            title="路由规则持久化 CRUD 暂未接线 (501)"
            detail="当前 Rust daemon 的 /api/rules 增删改查返回 501（将在阶段 04 落地）；下方全局默认规则与真实 Dry-Run Evaluator 仍可正常调用后端。"
          />
        )}

        <div className="flex flex-wrap items-center justify-between gap-3">
          <p className="max-w-[680px] text-[12.5px] leading-relaxed text-fg-2">
            规则从上到下依次匹配，第一条全部条件吻合的规则生效。所有策略决策均由后端唯一{" "}
            <span className="font-mono text-[11.5px] text-fg">PolicyEvaluator</span>{" "}
            执行；修改仅对新建请求生效，不影响已开始的请求。
          </p>
          <div className="flex items-center gap-2">
            <Button size="sm" onClick={() => setEditing(def)}>
              <Sparkles className="size-3" /> Dry-Run 验证
            </Button>
            <Button size="sm" variant="primary" onClick={() => setEditing(newRule())}>
              <Plus className="size-3" /> 新建规则
            </Button>
          </div>
        </div>

        <SectionCard>
          <div className="overflow-x-auto">
            <div className="min-w-[820px]">
              <div className="grid h-8 grid-cols-[52px_minmax(150px,1.2fr)_minmax(160px,1.4fr)_minmax(150px,1.1fr)_96px_44px_32px] items-center gap-3 border-b border-line bg-black/[0.02] px-3 text-[11px] font-medium text-fg-3 dark:bg-white/[0.02]">
                <span>优先级</span>
                <span>名称</span>
                <span>匹配条件</span>
                <span>动作</span>
                <span>24h 命中</span>
                <span>启用</span>
                <span />
              </div>
              {rules.map((r, i) => (
                <RuleRow
                  key={r.id}
                  rule={r}
                  index={i}
                  last={i === rules.length - 1}
                  focused={s.focusRuleId === r.id}
                  dragging={dragId === r.id}
                  dropTarget={overIdx === i && dragId !== r.id}
                  onEdit={() => setEditing(r)}
                  onDragStart={() => setDragId(r.id)}
                  onDragOver={() => setOverIdx(i)}
                  onDrop={() => {
                    if (dragId)
                      s.reorderRule(
                        dragId,
                        s.rules.findIndex((x) => x.id === r.id),
                      );
                    setDragId(null);
                    setOverIdx(null);
                  }}
                  onDragEnd={() => {
                    setDragId(null);
                    setOverIdx(null);
                  }}
                />
              ))}
              <DefaultRow rule={def} focused={s.focusRuleId === def.id} />
            </div>
          </div>
        </SectionCard>

        <p className="text-[11.5px] text-fg-3">
          拖动行或使用上下箭头调整优先级。全局默认规则固定在最后，不可禁用（停止接管请使用工具栏开关）。
        </p>
      </div>

      <RuleEditor rule={editing} onClose={() => setEditing(null)} />
    </div>
  );
}

function RuleRow({
  rule,
  index,
  last,
  focused,
  dragging,
  dropTarget,
  onEdit,
  onDragStart,
  onDragOver,
  onDrop,
  onDragEnd,
}: {
  rule: Rule;
  index: number;
  last: boolean;
  focused: boolean;
  dragging: boolean;
  dropTarget: boolean;
  onEdit: () => void;
  onDragStart: () => void;
  onDragOver: () => void;
  onDrop: () => void;
  onDragEnd: () => void;
}) {
  const s = useQio();
  const agent = rule.match.app
    ? rule.match.app === UNKNOWN_ID
      ? UNKNOWN_AGENT
      : s.agents.find((a) => a.id === rule.match.app)
    : undefined;
  return (
    <div
      data-rule={rule.id}
      draggable
      onDragStart={(e) => {
        e.dataTransfer.effectAllowed = "move";
        onDragStart();
      }}
      onDragOver={(e) => {
        e.preventDefault();
        onDragOver();
      }}
      onDrop={onDrop}
      onDragEnd={onDragEnd}
      onDoubleClick={onEdit}
      className={cn(
        "group grid min-h-[44px] grid-cols-[52px_minmax(150px,1.2fr)_minmax(160px,1.4fr)_minmax(150px,1.1fr)_96px_44px_32px] items-center gap-3 border-b border-line px-3 py-1.5 text-[12.5px] transition-colors hover:bg-hover",
        !rule.enabled && "text-fg-3",
        focused && "bg-accent-soft",
        dragging && "opacity-40",
        dropTarget && "shadow-[inset_0_2px_0_var(--qq-accent)]",
      )}
    >
      <span className="flex items-center gap-0.5 text-fg-3">
        <GripVertical className="size-3.5 cursor-grab opacity-50 group-hover:opacity-100" aria-hidden />
        <span className="w-4 font-mono text-[11px] tabular">{index + 1}</span>
        <span className="flex flex-col opacity-0 group-hover:opacity-100 focus-within:opacity-100">
          <button
            aria-label="上移"
            disabled={index === 0}
            onClick={() => s.moveRule(rule.id, -1)}
            className="disabled:opacity-30"
          >
            <ArrowUp className="size-3" />
          </button>
          <button
            aria-label="下移"
            disabled={last}
            onClick={() => s.moveRule(rule.id, 1)}
            className="disabled:opacity-30"
          >
            <ArrowDown className="size-3" />
          </button>
        </span>
      </span>
      <button onClick={onEdit} className="flex min-w-0 items-center gap-2 text-left">
        {rule.origin === "agent" && agent && (
          <AgentIcon agent={agent} size={18} className="text-fg-2" />
        )}
        <span className="min-w-0">
          <span className="block truncate font-medium">{rule.name}</span>
          {rule.origin === "agent" && (
            <span className="block text-[10.5px] text-accent-fg">来自 Agent 快捷策略</span>
          )}
        </span>
      </button>
      <span className="flex min-w-0 flex-wrap gap-1">
        {describeMatch(rule.match, s.agents).map((m) => (
          <Chip key={m.k} mono={m.k !== "应用"}>
            <span className="font-sans text-fg-3">{m.k}</span> {m.v}
          </Chip>
        ))}
      </span>
      <span className="truncate">
        <ActionTag action={rule.action} />
      </span>
      <span className="text-[11.5px] text-fg-2 tabular">
        {rule.hits24h.toLocaleString()}
        <span className="block text-[10.5px] text-fg-3">
          {rule.lastHitAt ? ago(rule.lastHitAt, s.now) : "未命中"}
        </span>
      </span>
      <Switch
        size="sm"
        checked={rule.enabled}
        onChange={(v) => s.updateRule(rule.id, { enabled: v })}
        label={`启用 ${rule.name}`}
      />
      <DropdownMenu
        align="end"
        entries={[
          { type: "item", label: "编辑…", onSelect: onEdit },
          {
            type: "item",
            label: "上移",
            onSelect: () => s.moveRule(rule.id, -1),
            disabled: index === 0,
          },
          { type: "item", label: "下移", onSelect: () => s.moveRule(rule.id, 1), disabled: last },
          { type: "separator" },
          {
            type: "item",
            label: rule.origin === "agent" ? "删除（Agent 改为继承默认）" : "删除规则",
            danger: true,
            onSelect: () => s.deleteRule(rule.id),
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
  return (
    <Tip
      content={
        action.kind === "route" && action.fallbackProvider
          ? `备用：${s.providers.find((p) => p.id === action.fallbackProvider)?.name}`
          : actionLabel(action, s.models, s.providers)
      }
    >
      <span>
        <Chip tone={tone}>
          {action.kind === "route" ? "→ " : ""}
          {actionLabel(action, s.models, s.providers)}
          {action.kind === "route" && action.fallbackProvider ? " ⤳" : ""}
        </Chip>
      </span>
    </Tip>
  );
}

function DefaultRow({ rule, focused }: { rule: Rule; focused: boolean }) {
  const s = useQio();
  const a = rule.action;
  const kind = a.kind;
  return (
    <div
      data-rule={rule.id}
      className={cn(
        "flex flex-wrap items-center gap-3 bg-black/[0.02] px-3 py-2.5 text-[12.5px] dark:bg-white/[0.02]",
        focused && "bg-accent-soft",
      )}
    >
      <span className="w-[52px] pl-[18px] font-mono text-[11px] text-fg-3">∞</span>
      <span className="font-medium">全局默认</span>
      <span className="text-fg-2">所有未匹配请求，以及「继承默认」的 Agent</span>
      <div className="ml-auto flex flex-wrap items-center gap-2">
        <Select
          ariaLabel="默认策略"
          value={kind}
          onChange={(k) => {
            if (k === "route")
              s.setDefaultAction({
                kind: "route",
                model: s.recentModels[0] ?? s.models[0]?.id ?? "mock-fast",
                provider:
                  s.models.find((m) => m.id === (s.recentModels[0] ?? s.models[0]?.id))?.providers[0] ??
                  s.providers[0]?.id ??
                  "mock",
              });
            else s.setDefaultAction({ kind: k as "keep" | "passthrough" });
          }}
          options={[
            { value: "keep", label: "保持原模型" },
            { value: "route", label: "指定模型" },
            { value: "passthrough", label: "透传" },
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
        <span className="text-[11.5px] text-fg-2 tabular">{rule.hits24h} 次 / 24h</span>
      </div>
    </div>
  );
}

function RuleEditor({ rule, onClose }: { rule: Rule | null; onClose: () => void }) {
  const s = useQio();
  const [draft, setDraft] = React.useState<Rule | null>(rule);
  React.useEffect(() => setDraft(rule), [rule]);
  const [sim, setSim] = React.useState({
    app: "",
    host: "api.anthropic.com",
    port: "443",
    ingress: "system_proxy" as IngressMode,
  });
  const [simRunning, setSimRunning] = React.useState(false);
  const [simResult, setSimResult] = React.useState<PolicyDecision | null>(null);
  const [simError, setSimError] = React.useState<string | null>(null);
  const runSim = async () => {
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
  if (!draft)
    return (
      <Drawer open={false} onOpenChange={onClose} label="编辑规则">
        {null}
      </Drawer>
    );
  const isDefault = draft.origin === "default";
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
        reason: "只有指定了 CLI Agent 的规则才能绕过；其他流量请用「绕过列表」按域名绕过。",
      };
  const setMatch = (k: keyof Rule["match"], v: string) =>
    setDraft({ ...draft, match: { ...draft.match, [k]: v || undefined } });
  const def = defaultRule(s.rules).action;
  const appOptions = [
    { value: "", label: "任意应用" },
    ...s.agents.map((a) => ({ value: a.id, label: a.name })),
    { value: UNKNOWN_ID, label: "未知来源" },
  ];

  return (
    <Drawer open={!!rule} onOpenChange={(v) => !v && onClose()} label="编辑规则" width={460}>
      <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
        <DialogTitle className="flex-1 text-[15px] font-semibold">
          {isDefault ? "Dry-Run 规则模拟" : exists ? "编辑规则" : "新建规则"}
        </DialogTitle>
        <DialogClose
          aria-label="关闭"
          className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
        >
          <X className="size-4" />
        </DialogClose>
      </div>
      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12.5px]">
        {!isDefault && (
          <>
            {isAgent && (
              <div className="mb-3 rounded-[9px] bg-accent-soft px-3 py-2 text-[12px]">
                这是 Agent 规则，与 Agents 页快捷策略共用同一份配置。匹配条件固定为该 Agent。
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
              <span className="col-span-2 pt-2 text-[11px] font-semibold text-fg-3">
                匹配条件（全部满足，支持 * 通配和逗号分隔）
              </span>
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
          </>
        )}

        <div className={cn("rounded-[10px] bg-black/[0.03] p-3 dark:bg-white/[0.04]", !isDefault && "mt-5")}>
          <div className="mb-2 flex items-center gap-1.5 text-[12px] font-semibold">
            <Sparkles className="size-3.5 text-accent" /> 模拟匹配
            <span className="ml-auto font-normal text-[10.5px] text-fg-3">
              调用后端 POST /api/rules/dry-run
            </span>
          </div>
          <div className="grid grid-cols-3 gap-2">
            <Select
              value={sim.app}
              onChange={(v) => setSim({ ...sim, app: v })}
              options={appOptions}
              className="w-full"
              ariaLabel="模拟应用"
            />
            <Input
              value={sim.host}
              onChange={(e) => setSim({ ...sim, host: e.target.value })}
              className="font-mono"
              aria-label="模拟 Endpoint 主机"
            />
            <Input
              value={sim.port}
              onChange={(e) => setSim({ ...sim, port: e.target.value.replace(/\D/g, "") })}
              className="font-mono"
              aria-label="模拟端口"
              placeholder="443"
            />
          </div>
          <div className="mt-2 flex items-center gap-2">
            <Select
              value={sim.ingress}
              onChange={(v) => setSim({ ...sim, ingress: v as IngressMode })}
              options={[
                { value: "system_proxy", label: "入口：系统代理" },
                { value: "cli_wrapper", label: "入口：CLI Shell 集成" },
                { value: "console_launch", label: "入口：控制台启动" },
                { value: "network_extension", label: "入口：Network Extension" },
              ]}
              className="w-[180px]"
              ariaLabel="模拟接入入口"
            />
            <Button size="sm" disabled={simRunning} onClick={() => void runSim()}>
              {simRunning ? <Spinner className="size-3" /> : null} 运行模拟
            </Button>
          </div>
          {simError && (
            <div className="mt-2 text-[12px] text-err">dry-run 失败：{simError}</div>
          )}
          {simResult && (
            <>
              <div className="mt-2.5 text-[12px]">
                决策 <b>{simResult.decision}</b>
                {simResult.strategy.kind !== "inherit" && (
                  <>
                    {" "}
                    → {STRATEGY_META[simResult.strategy.kind].label}
                    {simResult.strategy.kind === "route" &&
                      `（${actionLabel(simResult.strategy, s.models, s.providers)}）`}
                  </>
                )}
                <span className="text-fg-3"> · 阶段 {simResult.phase}</span>
                {simResult.endpointId && (
                  <span className="text-fg-3"> · Endpoint {simResult.endpointId}</span>
                )}
              </div>
              <div className="mt-0.5 text-[11.5px] text-fg-2">{simResult.reason}</div>
              <ol className="mt-1.5 flex flex-col gap-0.5 text-[11px] text-fg-3">
                {simResult.trace.map((t, i) => (
                  <li key={t.ruleId + i}>
                    {t.matched ? "✓" : "·"} {t.name}：{t.note}
                  </li>
                ))}
              </ol>
            </>
          )}
          {!simResult && !simError && (
            <div className="mt-2 text-[11px] text-fg-3">
              输入连接特征，由后台真实 PolicyEvaluator 返回命中规则与解释链。
            </div>
          )}
        </div>
      </div>
      <div className="flex items-center gap-2 border-t border-line bg-sunken/60 px-5 py-3">
        {!isDefault && exists && (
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
          {isDefault ? "关闭" : "取消"}
        </Button>
        {!isDefault && (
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
        )}
      </div>
    </Drawer>
  );
}
