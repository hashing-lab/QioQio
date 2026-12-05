import type {
  Agent,
  HostEntry,
  Model,
  Provider,
  RequestLog,
  Rule,
  UnknownProcess,
} from "@/data/types";
import { isParsedEndpoint, providerForHost, resolveRoute, UNKNOWN_ID } from "./routing";

let seq = 0;
const rnd = (a: number, b: number) => a + Math.random() * (b - a);
const pick = <T>(xs: T[]) => xs[Math.floor(Math.random() * xs.length)];

export type Source = { kind: "agent"; agent: Agent } | { kind: "unknown"; proc: UnknownProcess };

type Ctx = { rules: Rule[]; providers: Provider[]; models: Model[]; endpoints: HostEntry[] };

const UNKNOWN_MODELS: Record<string, string[]> = {
  "api.openai.com": ["gpt-5-mini", "gpt-5-mini", "gpt-5"],
  "api.anthropic.com": ["claude-haiku-4.5"],
  "openrouter.ai": ["kimi-k2"],
};

const PATHS: Record<string, string> = {
  "api.openai.com": "/v1/chat/completions",
  "api.anthropic.com": "/v1/messages",
  "openrouter.ai": "/api/v1/chat/completions",
};

/**
 * Builds a simulated request. The route is resolved at start time so requests already in flight
 * keep the strategy they started with. Returns null for bypassed traffic (never reaches the gateway).
 */
export function makeRequest(
  src: Source,
  ts: number,
  ctx: Ctx,
  opts: { live: boolean },
): RequestLog | null {
  const app = src.kind === "agent" ? src.agent.id : UNKNOWN_ID;
  const endpoint = src.kind === "agent" ? src.agent.endpoint : pick(src.proc.hosts);
  const path =
    src.kind === "agent" ? src.agent.apiPath : (PATHS[endpoint] ?? "/v1/chat/completions");
  const process = src.kind === "agent" ? src.agent.path.split("/").pop()! : src.proc.process;
  const processLabel =
    src.kind === "agent"
      ? `${process} · ${pick(src.agent.pids.length ? src.agent.pids : [0])}`
      : `${src.proc.process} · ${src.proc.pid}`;
  const parsed = isParsedEndpoint(endpoint, ctx.endpoints);
  const nativeModel =
    src.kind === "agent"
      ? pick(src.agent.nativeModels)
      : pick(UNKNOWN_MODELS[endpoint] ?? ["gpt-5-mini"]);
  const originalModel = parsed ? nativeModel : null;

  const { rule, trace } = resolveRoute({ app, endpoint, model: originalModel, process }, ctx.rules);
  let action = rule.action;
  if (action.kind === "bypass") return null;

  const id = `req-${ts.toString(36)}-${(seq++).toString(36)}`;
  const dur = opts.live ? rnd(1200, 5200) : 0;
  const base = {
    id,
    ts,
    endAt: ts + dur,
    app,
    processLabel,
    endpoint,
    path,
    ruleId: rule.id,
    ruleName: rule.name,
    trace,
    cached: 0,
    tokensIn: 0,
    tokensOut: 0,
    ttft: 0,
  };

  // Unparseable endpoint or explicit passthrough → opaque tunnel, never rewritten.
  if (!parsed || action.kind === "passthrough") {
    const latency = Math.round(rnd(800, 9000));
    const note = !parsed ? "非 LLM Endpoint 白名单：无法解析，已安全透传" : undefined;
    return {
      ...base,
      trace: note ? [...trace, { ruleId: "-", name: "安全透传", matched: true, note }] : trace,
      action: "passthrough",
      originalModel: null,
      actualModel: null,
      provider: endpoint,
      status: opts.live ? "streaming" : "tunnel",
      latency,
      bytes: Math.round(rnd(4, 220)) * 1024,
      final: { status: "tunnel" },
    };
  }

  let provider: string;
  let actualModel: string;
  if (action.kind === "route") {
    provider = action.provider;
    actualModel = action.model;
  } else {
    action = { kind: "keep" };
    provider = providerForHost(endpoint, ctx.providers)?.id ?? endpoint;
    actualModel = nativeModel;
  }

  const prov = ctx.providers.find((p) => p.id === provider);
  const tokensIn = Math.round(rnd(1.5, 42) * 1000);
  const tokensOut = Math.round(rnd(80, 2800));
  const cached = Math.round(tokensIn * rnd(0.2, 0.85));
  const p50 = prov?.p50 ?? 700;
  let ttft = Math.round(p50 * rnd(0.7, 1.4));
  let latency = Math.round(ttft + tokensOut * rnd(8, 16));
  let final: RequestLog["final"] = { status: "ok", code: 200 };
  let fallback: RequestLog["fallback"];

  if (prov && prov.health === "down") {
    const fb = action.kind === "route" ? action.fallbackProvider : undefined;
    const fbProv = fb ? ctx.providers.find((p) => p.id === fb) : undefined;
    if (fbProv && fbProv.health !== "down") {
      fallback = { from: prov.name, to: fbProv.name, reason: `${prov.name} 连接超时（10s）` };
      provider = fbProv.id;
      ttft += 10_000;
      latency += 10_000;
    } else {
      final = {
        status: "error",
        code: 504,
        error: `上游超时：${prov.name} 10s 内无响应，且未配置可用的备用 Provider`,
      };
      latency = 10_000;
      ttft = 0;
    }
  } else if (Math.random() < 0.035) {
    final = {
      status: "error",
      code: 429,
      error: "上游限流：rate_limit_exceeded（已按设置重试 1 次）",
    };
    latency = Math.round(rnd(300, 900));
    ttft = 0;
  }

  return {
    ...base,
    action: action.kind,
    originalModel,
    actualModel,
    provider,
    status: opts.live ? "streaming" : final.status,
    code: opts.live ? undefined : final.code,
    error: opts.live ? undefined : final.error,
    latency,
    ttft,
    tokensIn: final.status === "error" ? Math.round(tokensIn * 0.2) : tokensIn,
    tokensOut: final.status === "error" ? 0 : tokensOut,
    cached: final.status === "error" ? 0 : cached,
    bytes: 0,
    fallback,
    final,
  };
}

export function seedRequests(now: number, agents: Agent[], unknown: UnknownProcess[], ctx: Ctx) {
  const out: RequestLog[] = [];
  const src = (id: string): Source => ({ kind: "agent", agent: agents.find((a) => a.id === id)! });
  const plan: [Source, number][] = [];
  for (let i = 0; i < 18; i++) plan.push([src("claude-code"), now - rnd(25, 3000) * 1000]);
  for (let i = 0; i < 11; i++) plan.push([src("codex"), now - rnd(50, 3000) * 1000]);
  for (let i = 0; i < 4; i++) plan.push([src("zed"), now - rnd(240, 2400) * 1000]);
  for (let i = 0; i < 5; i++)
    plan.push([{ kind: "unknown", proc: unknown[0] }, now - rnd(70, 2900) * 1000]);
  plan.push([{ kind: "unknown", proc: unknown[1] }, now - 9 * 60_000]);
  for (let i = 0; i < 3; i++)
    plan.push([src("gemini-cli"), now - (2 * 3600 + 12 * 60 + i * 50) * 1000]);
  plan.push([src("cursor"), now - 3 * 3600 * 1000]);
  plan.push([src("cursor"), now - 3 * 3600 * 1000 - 40_000]);
  for (const [s, ts] of plan) {
    const r = makeRequest(s, Math.round(ts), ctx, { live: false });
    if (r) out.push(r);
  }
  return out.sort((a, b) => b.ts - a.ts);
}
