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

/**
 * ⚠仅 Demo 模拟器使用的前端路由模拟（原型的第二套规则引擎）。
 * 生产路径一律调用 `POST /api/rules/dry-run`（唯一 PolicyEvaluator，00-api-contract.md §2）；
 * 本函数不得出现在生产数据流中（store 的生产分支不引用它）。
 */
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

/** 后端未连接（rules 为空）时的兜底默认规则：默认策略 = keep（ARCH §9 首次接入先观察不改写）。 */
export const FALLBACK_DEFAULT_RULE: Rule = {
  id: "r-default",
  name: "全局默认",
  enabled: true,
  origin: "default",
  match: {},
  action: { kind: "keep" },
  hits24h: 0,
};

export function defaultRule(rules: Rule[]) {
  return rules.find((r) => r.origin === "default") ?? FALLBACK_DEFAULT_RULE;
}

export function findAgentRule(
  agentOrId: string | Pick<Agent, "id" | "stableKey">,
  rules: Rule[],
): Rule | undefined {
  const id = typeof agentOrId === "string" ? agentOrId : agentOrId.id;
  const stableKey = typeof agentOrId === "string" ? undefined : agentOrId.stableKey;
  return rules.find(
    (x) =>
      x.id === agentRuleId(id) ||
      (x.origin === "agent" &&
        ((stableKey != null && x.match.app === stableKey) || x.match.app === id)),
  );
}

export function agentStrategy(
  agentOrId: string | Pick<Agent, "id" | "stableKey">,
  rules: Rule[],
): Strategy {
  const r = findAgentRule(agentOrId, rules);
  return r ? r.action : { kind: "inherit" };
}

export function effectiveAction(
  agentOrId: string | Pick<Agent, "id" | "stableKey">,
  rules: Rule[],
): RuleAction {
  const r = findAgentRule(agentOrId, rules);
  return r && r.enabled ? r.action : defaultRule(rules).action;
}

/** Enabled custom rules evaluated before this agent's own rule that can capture some of its requests. */
export function overridingRules(
  agentOrId: string | Pick<Agent, "id" | "stableKey">,
  rules: Rule[],
) {
  const id = typeof agentOrId === "string" ? agentOrId : agentOrId.id;
  const stableKey = typeof agentOrId === "string" ? undefined : agentOrId.stableKey;
  const matched = findAgentRule(agentOrId, rules);
  const own = matched ? rules.findIndex((x) => x.id === matched.id) : -1;
  const limit = own === -1 ? rules.findIndex((x) => x.origin === "default") : own;
  return rules
    .slice(0, limit)
    .filter(
      (r) =>
        r.enabled &&
        r.origin === "custom" &&
        (!r.match.app ||
          r.match.app === id ||
          (stableKey != null && r.match.app === stableKey)),
    );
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
    label: "跟随全局",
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
    desc: "入口层（pre-TLS）直通不解密：只记录主机、字节数和时长。命中已知 Endpoint 后的 request 阶段透传发生在 TLS 终止之后，仍会解析主机与请求元数据",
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
      if (a.provider === "intent:auto") {
        return a.model ? `${modelName(a.model, models)} · 自动意图路由` : "自动意图路由 (intent:auto)";
      }
      if (a.provider.startsWith("group:")) {
        const gid = a.provider.slice("group:".length);
        return a.model ? `${modelName(a.model, models)} · 路由组 ${gid}` : `路由组 ${gid}`;
      }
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
  if (agent.kind === "web")
    return {
      ok: false,
      reason: `${agent.name} 通过浏览器接入系统代理，不支持按进程设置例外；可按域名加入绕过列表或调整站点策略。`,
    };
  const access = agentAccess(agent, settings);
  if (access === "env-proxy") return { ok: true };
  if (access === "none") {
    // 该 Agent 尚未经过任何接入入口（如手动登记后未产生流量）：
    // 「通过系统代理接入」的旧理由在这里是虚假陈述。
    return {
      ok: false,
      reason: `${agent.name} 目前没有经过任何接入入口（系统代理 / CLI 集成 / 控制台启动）。先让它产生一次经 QioQio 的流量，或把它的域名加入绕过列表。`,
    };
  }
  return {
    ok: false,
    reason: `${agent.name} 通过系统代理接入，而系统代理无法按应用设置例外。可改用「透传」，或把它的域名加入绕过列表（ARCH §5）。`,
  };
}

/**
 * Agent 流量是否、以及如何到达 Gateway。
 * 接入方式可并存（ARCH §3）：按 `ingressSources` 判定；无 canonical 数据的 Demo
 * Agent 回退到 deprecated `access` + deprecated `settings.accessMode`。
 */
export function agentAccess(agent: Agent, settings: Settings): Agent["access"] | "none" {
  if (agent.ingressSources) {
    if (agent.ingressSources.includes("system_proxy")) return "system-proxy";
    if (agent.ingressSources.includes("cli_wrapper") || agent.ingressSources.includes("console_launch"))
      return "env-proxy";
    return "none";
  }
  // Demo / 旧数据回退路径（生产 canonical Agent 一定带 ingressSources）。
  if (agent.access === "system-proxy" && settings.accessMode === "cli") return "none";
  return agent.access;
}

export const ACCESS_LABEL: Record<Agent["access"] | "none", string> = {
  "system-proxy": "系统代理",
  "env-proxy": "Shell 集成（环境变量）",
  none: "未接入",
};

const INGRESS_SOURCE_LABEL: Record<string, string> = {
  system_proxy: "系统代理",
  cli_wrapper: "CLI Shell 集成",
  console_launch: "控制台启动",
  network_extension: "Network Extension",
};

/** Agent 实际经过的入口（可多个，ARCH §3）；无 canonical 数据时回退二值 access。 */
export function agentIngressText(agent: Agent, settings: Settings): string {
  const src = agent.ingressSources ?? [];
  if (src.length) return src.map((m) => INGRESS_SOURCE_LABEL[m] ?? m).join(" + ");
  return ACCESS_LABEL[agentAccess(agent, settings)];
}

export const PROTOCOL_LABEL: Record<string, string> = {
  anthropic: "Anthropic Messages",
  "openai-chat": "OpenAI Chat",
  "openai-responses": "OpenAI Responses",
  gemini: "Gemini",
  "openai-compat": "OpenAI 兼容",
  "custom-web": "自定义 Web/LLM",
};
