import * as React from "react";
import { ArrowDown, ArrowUp, GripVertical, MoreHorizontal, Plus, Sparkles, X } from "lucide-react";
import type { Rule, RuleAction, Strategy } from "@/data/types";
import { useQio } from "@/store/useQio";
import { UNKNOWN_AGENT } from "@/store/selectors";
import {
  actionLabel,
  bypassAvailability,
  describeMatch,
  resolveRoute,
  UNKNOWN_ID,
} from "@/lib/routing";
import { ago } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch, Tip } from "@/components/ui/controls";
import { DropdownMenu } from "@/components/ui/menu";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { StrategyPicker, modelGroups } from "@/components/agents/StrategyPicker";

export function Routing() {
  const s = useQio();
  const [editing, setEditing] = React.useState<Rule | null>(null);
  const [dragId, setDragId] = React.useState<string | null>(null);
  const [overIdx, setOverIdx] = React.useState<number | null>(null);
  const rules = s.rules.filter((r) => r.origin !== "default");
  const def = s.rules.find((r) => r.origin === "default")!;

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
    <div className="thin-scroll h-full overflow-y-auto px-5 pt-4 pb-8">
      <div className="mb-4 flex flex-wrap items-start gap-3">
        <p className="max-w-[640px] flex-1 text-[12.5px] leading-relaxed text-fg-2">
          规则从上到下依次匹配，第一条全部条件吻合的规则生效。控制中心里的 Agent 快捷策略就是这里的{" "}
          <Chip tone="info">Agent 规则</Chip>
          ，两边修改实时同步。修改对新请求生效，不影响进行中的请求。
        </p>
        <Button
          size="md"
          variant="primary"
          className="ml-auto"
          onClick={() => setEditing(newRule())}
        >
          <Plus className="size-3.5" /> 新建规则
        </Button>
      </div>

      <div className="overflow-hidden rounded-[12px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <div className="grid h-7 grid-cols-[52px_minmax(150px,1.2fr)_minmax(160px,1.4fr)_minmax(150px,1.1fr)_96px_44px_32px] items-center gap-3 border-b border-line bg-black/[0.02] px-3 text-[11px] font-medium text-fg-3 dark:bg-white/[0.02]">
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
      <p className="mt-3 text-[11.5px] text-fg-3">
        拖动行或使用箭头调整优先级。全局默认规则固定在最后，不能禁用或绕过（停止接管请使用工具栏开关）。
      </p>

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
        "group grid min-h-[44px] grid-cols-[52px_minmax(150px,1.2fr)_minmax(160px,1.4fr)_minmax(150px,1.1fr)_96px_44px_32px] items-center gap-3 border-b border-line px-3 py-1.5 text-[12.5px] transition-colors",
        !rule.enabled && "text-fg-3",
        focused && "bg-accent-soft",
        dragging && "opacity-40",
        dropTarget && "shadow-[inset_0_2px_0_var(--qq-accent)]",
      )}
    >
      <span className="flex items-center gap-0.5 text-fg-3">
        <GripVertical
          className="size-3.5 cursor-grab opacity-50 group-hover:opacity-100"
          aria-hidden
        />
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
            <span className="block text-[10.5px] text-accent-fg">来自控制中心</span>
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
                model: s.recentModels[0],
                provider:
                  s.models.find((m) => m.id === s.recentModels[0])?.providers[0] ?? "anthropic",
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
                provider: s.models.find((m) => m.id === mid)!.providers[0],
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
    app: "claude-code",
    endpoint: "api.anthropic.com",
    model: "claude-opus-4.1",
  });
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
        reason: "只有指定了 CLI Agent 的规则才能绕过；其他流量请用「绕过列表」按域名绕过。",
      };
  const setMatch = (k: keyof Rule["match"], v: string) =>
    setDraft({ ...draft, match: { ...draft.match, [k]: v || undefined } });
  const simRules = exists
    ? s.rules.map((r) => (r.id === draft.id ? draft : r))
    : [draft, ...s.rules];
  const result = resolveRoute(
    { app: sim.app, endpoint: sim.endpoint, model: sim.model || null, process: "" },
    simRules,
  );
  const def = s.rules.find((r) => r.origin === "default")!.action;
  const appOptions = [
    { value: "", label: "任意应用" },
    ...s.agents.map((a) => ({ value: a.id, label: a.name })),
    { value: UNKNOWN_ID, label: "未知来源" },
  ];

  return (
    <Drawer open={!!rule} onOpenChange={(v) => !v && onClose()} label="编辑规则" width={460}>
      <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
        <DialogTitle className="flex-1 text-[15px] font-semibold">
          {exists ? "编辑规则" : "新建规则"}
        </DialogTitle>
        <DialogClose
          aria-label="关闭"
          className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
        >
          <X className="size-4" />
        </DialogClose>
      </div>
      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12.5px]">
        {isAgent && (
          <div className="mb-3 rounded-[9px] bg-accent-soft px-3 py-2 text-[12px]">
            这是 Agent 规则，与控制中心的快捷策略是同一份配置。匹配条件固定为该 Agent。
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
        <div className="mt-5 rounded-[10px] bg-black/[0.03] p-3 dark:bg-white/[0.04]">
          <div className="mb-2 flex items-center gap-1.5 text-[12px] font-semibold">
            <Sparkles className="size-3.5 text-accent" /> 模拟匹配
          </div>
          <div className="grid grid-cols-3 gap-2">
            <Select
              value={sim.app}
              onChange={(v) => setSim({ ...sim, app: v })}
              options={appOptions.slice(1)}
              className="w-full"
              ariaLabel="模拟应用"
            />
            <Input
              value={sim.endpoint}
              onChange={(e) => setSim({ ...sim, endpoint: e.target.value })}
              className="font-mono"
              aria-label="模拟 Endpoint"
            />
            <Input
              value={sim.model}
              onChange={(e) => setSim({ ...sim, model: e.target.value })}
              className="font-mono"
              aria-label="模拟模型"
            />
          </div>
          <div className="mt-2.5 text-[12px]">
            命中{" "}
            <b className={result.rule.id === draft.id ? "text-accent-fg" : ""}>
              {result.rule.id === draft.id ? "本规则" : result.rule.name}
            </b>{" "}
            → {actionLabel(result.rule.action, s.models, s.providers)}
          </div>
          <div className="mt-1 text-[11px] text-fg-3">
            {result.trace
              .filter((t) => !t.matched)
              .slice(0, 3)
              .map((t) => `${t.name}：${t.note}`)
              .join("；")}
          </div>
        </div>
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
