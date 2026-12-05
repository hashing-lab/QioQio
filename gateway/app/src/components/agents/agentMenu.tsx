import {
  ArrowUpRight,
  EyeOff,
  List,
  Pencil,
  Pin,
  PinOff,
  SlidersHorizontal,
  UserPlus,
} from "lucide-react";
import type { Agent, Strategy } from "@/data/types";
import type { MenuEntry } from "@/components/ui/menu";
import { useQio, type Store } from "@/store/useQio";
import {
  agentRuleId,
  agentStrategy,
  actionLabel,
  bypassAvailability,
  defaultRule,
  findAgentRule,
  modelName,
  UNKNOWN_ID,
} from "@/lib/routing";
import { followGlobalLabel } from "./strategyTag";

/** One menu definition for both right-click and the ··· button. */
export function buildAgentMenu(agent: Agent, s: Store): MenuEntry[] {
  const isUnknown = agent.id === UNKNOWN_ID;
  if (agent.kind === "web") {
    return [
      {
        type: "item",
        label: agent.pinned ? "取消置顶" : "置顶",
        icon: agent.pinned ? <PinOff /> : <Pin />,
        onSelect: () => s.togglePin(agent.id),
        hint: "P",
      },
      { type: "separator" },
      {
        type: "item",
        label: "编辑…",
        icon: <Pencil />,
        onSelect: () => s.setEditAgent(agent.id),
      },
      {
        type: "item",
        label: agent.hiddenFromDock ? "显示在列表" : "在列表隐藏",
        icon: <EyeOff />,
        onSelect: () => s.setHidden(agent.id, !agent.hiddenFromDock),
      },
    ];
  }
  const matchedRule = findAgentRule(agent, s.rules);
  const current = agentStrategy(agent, s.rules);
  const def = defaultRule(s.rules).action;
  const set = (st: Strategy) => s.setAgentStrategy(agent.id, st);
  const bp = bypassAvailability(agent, s.settings);
  const routeHint =
    current.kind === "route" ? actionLabel(current, s.models, s.providers) : undefined;
  const providerName = (id: string) => s.providers.find((p) => p.id === id)?.name ?? id;

  const quickModels = [
    ...s.recentModels.filter((mid) => s.models.some((m) => m.id === mid && m.enabled)),
    ...s.models
      .filter((m) => m.enabled && !s.recentModels.includes(m.id))
      .map((m) => m.id),
  ].slice(0, 6);
  const fallbackProviderId =
    s.providers.find((p) => p.enabled)?.id ?? s.providers[0]?.id ?? "";

  const modelEntries: MenuEntry[] = [
    { type: "label", label: quickModels.length ? "可用模型" : "暂无启用模型" },
    ...quickModels.map((mid): MenuEntry => {
      const m = s.models.find((x) => x.id === mid);
      const provider =
        current.kind === "route" && m?.providers.includes(current.provider)
          ? current.provider
          : (m?.providers[0] ?? fallbackProviderId);
      const isCur = current.kind === "route" && current.model === mid;
      return {
        type: "item",
        label: modelName(mid, s.models),
        hint: (provider ? providerName(provider) : "未绑定 Provider") + (isCur ? " ✓" : ""),
        disabled: !provider,
        onSelect: () => {
          if (!provider) return;
          set({
            kind: "route",
            model: mid,
            provider,
            fallbackProvider: current.kind === "route" ? current.fallbackProvider : undefined,
          });
        },
      };
    }),
    { type: "separator" },
    {
      type: "item",
      label: "选择其他模型与 Provider…",
      icon: <SlidersHorizontal />,
      onSelect: () => s.selectAgent(agent.id, true),
    },
  ];

  const entries: MenuEntry[] = [
    {
      type: "radio",
      label: "路由策略",
      value: current.kind,
      onChange: (v) => {
        if (v === "inherit") set({ kind: "inherit" });
        if (v === "keep") set({ kind: "keep" });
        if (v === "passthrough") set({ kind: "passthrough" });
        if (v === "bypass") set({ kind: "bypass" });
      },
      options: [
        {
          value: "inherit",
          label: followGlobalLabel(def, agent, s.models, s.providers, s.requests).label,
          hint: followGlobalLabel(def, agent, s.models, s.providers, s.requests).desc,
        },
        { value: "route", label: "指定模型", hint: routeHint, sub: modelEntries },
        { value: "keep", label: "保持原模型" },
        { value: "passthrough", label: "透传", hint: "不解密" },
        {
          value: "bypass",
          label: "绕过 Gateway",
          hint: bp.ok ? undefined : "当前接入不支持",
          disabled: !bp.ok,
        },
      ],
    },
    { type: "separator" },
  ];
  if (!isUnknown)
    entries.push({
      type: "item",
      label: agent.pinned ? "取消置顶" : "置顶",
      icon: agent.pinned ? <PinOff /> : <Pin />,
      onSelect: () => s.togglePin(agent.id),
      hint: "P",
    });
  entries.push(
    {
      type: "item",
      label: "查看请求记录",
      icon: <List />,
      onSelect: () => s.showTraffic(agent.id),
    },
    {
      type: "item",
      label: current.kind === "inherit" ? "查看默认规则" : "查看路由规则",
      icon: <ArrowUpRight />,
      onSelect: () =>
        s.showRule(current.kind === "inherit" ? "r-default" : (matchedRule?.id ?? agentRuleId(agent.id))),
    },
    { type: "separator" },
  );
  if (isUnknown)
    entries.push({
      type: "item",
      label: "创建 Agent…",
      icon: <UserPlus />,
      onSelect: () => useQio.setState({ page: "agents", agentsTab: "unknown" }),
    });
  else
    entries.push(
      {
        type: "item",
        label: "编辑…",
        icon: <Pencil />,
        onSelect: () => s.setEditAgent(agent.id),
      },
      {
        type: "item",
        label: agent.hiddenFromDock ? "显示在列表" : "在列表隐藏",
        icon: <EyeOff />,
        onSelect: () => s.setHidden(agent.id, !agent.hiddenFromDock),
      },
    );
  return entries;
}
