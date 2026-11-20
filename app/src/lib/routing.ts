import type {
  Agent,
  HostEntry,
  Model,
  Provider,
  Rule,
  RuleAction,
  RuleMatch,
  Settings,
  Strategy,
  StrategyKind,
  TraceStep,
} from "@/data/types";

export const UNKNOWN_ID = "unknown";

export function agentRuleId(agentId: string) {
  return `r-agent-${agentId}`;
}

export function glob(pattern: string | undefined, value: string | null | undefined) {
  if (!pattern) return true;
  if (value == null) return false;
  return pattern
    .split(",")
    .map((p) => p.trim())
    .filter(Boolean)
    .some((p) => {
      const re = new RegExp(
        "^" + p.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*") + "$",
        "i",
      );
      return re.test(value);
    });
}

export type RouteInput = { app: string; endpoint: string; model: string | null; process: string };

function mismatchNote(m: RuleMatch, r: RouteInput) {
  if (m.app && m.app !== r.app) return `应用 ≠ ${m.app}`;
  if (!glob(m.endpoint, r.endpoint)) return `Endpoint 不匹配 ${m.endpoint}`;
  if (m.model && !glob(m.model, r.model)) return r.model ? `模型不匹配 ${m.model}` : "模型未知";
  if (!glob(m.process, r.process)) return `进程不匹配 ${m.process}`;
  return null;
}

export function resolveRoute(input: RouteInput, rules: Rule[]): { rule: Rule; trace: TraceStep[] } {
  const trace: TraceStep[] = [];
  for (const rule of rules) {
    if (!rule.enabled) {
      trace.push({ ruleId: rule.id, name: rule.name, matched: false, note: "已禁用" });
      continue;
    }
    const miss = rule.origin === "default" ? null : mismatchNote(rule.match, input);
    if (miss) {
      trace.push({ ruleId: rule.id, name: rule.name, matched: false, note: miss });
      continue;
    }
    trace.push({
      ruleId: rule.id,
      name: rule.name,
      matched: true,
      note: rule.origin === "default" ? "未命中其他规则" : "全部条件匹配",
    });
    return { rule, trace };
  }
  // There is always a default rule; this is a defensive fallback.
  const def = rules[rules.length - 1];
  return { rule: def, trace };
}

export function providerForHost(host: string, providers: Provider[]) {
  return providers.find((p) => p.hosts.includes(host));
}

export function isParsedEndpoint(host: string, endpoints: HostEntry[]) {
  return endpoints.some((e) => e.enabled && glob(e.host, host));
}

export function defaultRule(rules: Rule[]) {
  return rules.find((r) => r.origin === "default")!;
}

export function agentStrategy(agentId: string, rules: Rule[]): Strategy {
  const r = rules.find((x) => x.id === agentRuleId(agentId));
  return r ? r.action : { kind: "inherit" };
}

export function effectiveAction(agentId: string, rules: Rule[]): RuleAction {
  const r = rules.find((x) => x.id === agentRuleId(agentId) && x.enabled);
  return r ? r.action : defaultRule(rules).action;
}

/** Enabled custom rules evaluated before this agent's own rule that can capture some of its requests. */
export function overridingRules(agentId: string, rules: Rule[]) {
  const own = rules.findIndex((x) => x.id === agentRuleId(agentId));
  const limit = own === -1 ? rules.findIndex((x) => x.origin === "default") : own;
  return rules
    .slice(0, limit)
    .filter((r) => r.enabled && r.origin === "custom" && (!r.match.app || r.match.app === agentId));
}

export function describeMatch(m: RuleMatch, agents: Agent[]) {
  const parts: { k: string; v: string }[] = [];
  if (m.app)
    parts.push({
      k: "应用",
      v: m.app === UNKNOWN_ID ? "未知来源" : (agents.find((a) => a.id === m.app)?.name ?? m.app),
    });
  if (m.process) parts.push({ k: "进程", v: m.process });
  if (m.endpoint) parts.push({ k: "Endpoint", v: m.endpoint });
  if (m.model) parts.push({ k: "模型", v: m.model });
  return parts;
}

export type Caps = { gateway: boolean | null; parse: boolean | null; rewrite: boolean | null };

export const STRATEGY_META: Record<StrategyKind, { label: string; desc: string; caps: Caps }> = {
  inherit: {
    label: "继承默认",
    desc: "使用全局默认路由规则",
    caps: { gateway: null, parse: null, rewrite: null },
  },
  route: {
    label: "指定模型",
    desc: "兼容请求改写到指定模型和 Provider",
    caps: { gateway: true, parse: true, rewrite: true },
  },
  keep: {
    label: "保持原模型",
    desc: "经过 Gateway 并记录，不替换模型，发往原始上游",
    caps: { gateway: true, parse: true, rewrite: false },
  },
  passthrough: {
    label: "透传",
    desc: "隧道直通，不解密：只记录主机、字节数和时长",
    caps: { gateway: true, parse: false, rewrite: false },
  },
  bypass: {
    label: "绕过 Gateway",
    desc: "流量不进入 Gateway，QioQio 不可见",
    caps: { gateway: false, parse: false, rewrite: false },
  },
};

export function capsFor(s: Strategy, def: RuleAction): Caps {
  return s.kind === "inherit" ? STRATEGY_META[def.kind].caps : STRATEGY_META[s.kind].caps;
}

export function modelName(id: string, models: Model[]) {
  const m = models.find((x) => x.id === id);
  return m?.label ?? id;
}

export function shortModel(id: string, models: Model[]) {
  const m = models.find((x) => x.id === id);
  if (m?.alias) return m.alias;
  return id.replace(/^claude-/, "");
}

export function actionLabel(a: Strategy, models: Model[], providers: Provider[]) {
  switch (a.kind) {
    case "route": {
      const p = providers.find((x) => x.id === a.provider)?.name ?? a.provider;
      return `${modelName(a.model, models)} · ${p}`;
    }
    default:
      return STRATEGY_META[a.kind].label;
  }
}

export function bypassAvailability(
  agent: Agent,
  settings: Settings,
): { ok: boolean; reason?: string } {
  if (agent.kind === "unknown")
    return {
      ok: false,
      reason: "未知来源无法单独绕过：系统代理不支持按进程设置例外。可按域名加入绕过列表。",
    };
  if (agentAccess(agent, settings) === "env-proxy") return { ok: true };
  return {
    ok: false,
    reason: `${agent.name} 通过系统代理接入，而系统代理无法按应用设置例外。可改用「透传」，或把它的域名加入绕过列表。`,
  };
}

/** Whether the agent's traffic reaches the gateway at all given the global access mode. */
export function agentAccess(agent: Agent, settings: Settings): Agent["access"] | "none" {
  if (agent.access === "system-proxy" && settings.accessMode === "cli") return "none";
  return agent.access;
}

export const ACCESS_LABEL: Record<Agent["access"] | "none", string> = {
  "system-proxy": "系统代理",
  "env-proxy": "Shell 集成（环境变量）",
  none: "未接入",
};

export const PROTOCOL_LABEL: Record<string, string> = {
  anthropic: "Anthropic Messages",
  "openai-chat": "OpenAI Chat",
  "openai-responses": "OpenAI Responses",
  gemini: "Gemini",
  "openai-compat": "OpenAI 兼容",
};
