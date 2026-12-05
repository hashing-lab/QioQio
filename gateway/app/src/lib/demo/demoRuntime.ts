/**
 * ⚠ Demo / Development 专用运行时（仅 `VITE_DEMO_MODE=1` 可达）。
 *
 * 本文件集中原型时代的全部模拟业务行为：mock.ts 种子数据、simulator.ts 定时请求生成、
 * 假 takeover、假健康检查、假 provider 测试、假场景切换。它只被 `App.tsx` 在
 * `DEMO_MODE` 为真时动态 import（生产构建被静态消除，bundle 中不含这些符号）。
 *
 * Demo 模式仅供 UI 开发与截图：
 * - 不发起真实网络请求、不写任何真实配置、不触碰系统代理；
 * - 演示数据仅存在于内存 store，不写 localStorage（persist 只留 UI 暂态）；
 * - 7890 等「QioQio 端口」语义已删除：演示接管展示使用真实 Frontend 默认端口 18080。
 */
import type { Store, CheckItem, Data } from "@/store/useQio";
import { useQio } from "@/store/useQio";
import { setDemoImpl, type DemoImpl } from "./demoMode";
import type { Agent, DiagEvent, Scenario, Strategy } from "@/data/types";
import {
  BYPASS,
  conflictProxy,
  DEFAULT_SETTINGS,
  ENDPOINTS,
  MODELS,
  NEW_AGENT_TEMPLATE,
  ORIGINAL_PROXY,
  PROVIDERS,
  seedAgents,
  seedEvents,
  seedRules,
  seedUnknown,
  takeoverProxy,
} from "@/data/mock";
import { makeRequest, seedRequests, type Source } from "@/lib/simulator";
import {
  agentAccess,
  agentRuleId,
  agentStrategy,
  actionLabel,
  defaultRule,
  UNKNOWN_ID,
} from "@/lib/routing";
import { DEFAULT_PORTS, type IngressState } from "@/lib/api/schema";

const DEMO_FRONTEND_PORT = DEFAULT_PORTS.frontend; // 18080，绝不使用 7890

const timers: number[] = [];
const later = (fn: () => void, ms: number) => timers.push(window.setTimeout(fn, ms));
const clearTimers = () => {
  timers.splice(0).forEach((t) => clearTimeout(t));
};

const DEMO_INGRESS: IngressState[] = [
  { mode: "system_proxy", enabled: true, active: true },
  { mode: "cli_wrapper", enabled: true, active: true },
  { mode: "console_launch", enabled: false, active: false },
  { mode: "network_extension", enabled: false, active: false, detail: "本轮只读展示" },
];

const DEMO_SETTINGS = {
  ...DEFAULT_SETTINGS,
  port: DEMO_FRONTEND_PORT,
  ports: DEFAULT_PORTS,
  ingress: DEMO_INGRESS,
};

function sourcesFor(s: Data): { src: Source; w: number }[] {
  if (s.gateway.status !== "running") return [];
  const out: { src: Source; w: number }[] = [];
  for (const a of s.agents) {
    if (!a.running || a.weight <= 0) continue;
    const access = agentAccess(a, s.settings);
    if (access === "none") continue;
    if (access === "system-proxy" && s.proxy.status !== "active") continue;
    out.push({ src: { kind: "agent", agent: a }, w: a.weight });
  }
  if (s.proxy.status === "active" && s.settings.accessMode === "system") {
    const u = s.unknown.find((x) => x.id === "u-python" && !x.ignored);
    if (u) out.push({ src: { kind: "unknown", proc: u }, w: 0.8 });
  }
  return out;
}

function weighted<T extends { w: number }>(xs: T[]) {
  const total = xs.reduce((n, x) => n + x.w, 0);
  let r = Math.random() * total;
  for (const x of xs) {
    r -= x.w;
    if (r <= 0) return x;
  }
  return xs[xs.length - 1];
}

function insertAgentRule(rules: Store["rules"], rule: Store["rules"][number]) {
  const lastAgent = rules.map((r) => r.origin).lastIndexOf("agent");
  const idx = lastAgent >= 0 ? lastAgent + 1 : rules.findIndex((r) => r.origin === "default");
  const next = [...rules];
  next.splice(idx, 0, rule);
  return next;
}

let nextSpawnAt = 0;

function seed() {
  const now = Date.now();
  const agents = seedAgents(now);
  const unknown = seedUnknown(now);
  const rules = seedRules(now);
  const requests = seedRequests(now, agents, unknown, {
    rules,
    providers: PROVIDERS,
    models: MODELS,
    endpoints: ENDPOINTS,
  });
  nextSpawnAt = now + 1500;
  useQio.setState({
    now,
    selectedAgentId: "claude-code",
    agents,
    unknown,
    rules,
    providers: PROVIDERS.map((p) => ({ ...p, latency: [...p.latency] })),
    models: MODELS.map((m) => ({ ...m })),
    endpoints: ENDPOINTS.map((e) => ({ ...e })),
    bypass: BYPASS.map((e) => ({ ...e })),
    requests,
    events: seedEvents(now),
    settings: { ...DEMO_SETTINGS },
    gateway: { status: "running", startedAt: now - (3 * 60 + 12) * 60_000 },
    gatewayRunningAt: now - (3 * 60 + 12) * 60_000,
    proxy: {
      status: "active",
      current: takeoverProxy(DEMO_FRONTEND_PORT),
      backup: ORIGINAL_PROXY,
      backupAt: now - (3 * 60 + 12) * 60_000,
    },
    scenario: "normal",
    pausedAt: null,
    commits: {},
    checks: { running: false, items: [] },
    recentModels: ["claude-sonnet-4.5", "gpt-5", "qwen3-coder", "deepseek-chat"],
    connection: "open",
  });
}

function tick() {
  const s = useQio.getState();
  const now = Date.now();
  let requests = s.requests;
  let changed = false;
  if (requests.some((r) => r.status === "streaming" && r.endAt <= now)) {
    requests = requests.map((r) =>
      r.status === "streaming" && r.endAt <= now
        ? { ...r, status: r.final.status, code: r.final.code, error: r.final.error }
        : r,
    );
    changed = true;
  }
  const patch: Partial<Data> = { now };
  if (now >= nextSpawnAt) {
    nextSpawnAt = now + 2200 + Math.random() * 3200;
    const sources = sourcesFor(s);
    if (sources.length) {
      const { src } = weighted(sources);
      const req = makeRequest(src, now, s, { live: true });
      const appId = src.kind === "agent" ? src.agent.id : UNKNOWN_ID;
      patch.agents = s.agents.map((a) => (a.id === appId ? { ...a, lastUsedAt: now } : a));
      if (req) {
        requests = [req, ...requests].slice(0, 400);
        changed = true;
        patch.rules = s.rules.map((r) =>
          r.id === req.ruleId ? { ...r, hits24h: r.hits24h + 1, lastHitAt: now } : r,
        );
        if (src.kind === "unknown")
          patch.unknown = s.unknown.map((u) =>
            u.id === src.proc.id ? { ...u, requests: u.requests + 1, lastSeenAt: now } : u,
          );
        const c = s.commits[appId];
        if (c && !c.verifiedReqId) {
          const ownRule = s.rules.find((r) => r.id === agentRuleId(appId));
          const expected = ownRule ? req.ruleId === ownRule.id : req.ruleId === "r-default";
          patch.commits = {
            ...s.commits,
            [appId]: {
              ...c,
              verifiedReqId: req.id,
              verifiedAt: now,
              verifiedRule: req.ruleName,
              expected,
            },
          };
        }
        const prov = s.providers.find((p) => p.id === req.provider);
        if (prov && req.final.status === "ok")
          patch.providers = s.providers.map((p) =>
            p.id === prov.id
              ? { ...p, latency: [...p.latency.slice(1), Math.min(req.ttft, 4000)] }
              : p,
          );
      }
    }
  }
  if (changed) patch.requests = requests;
  useQio.setState(patch);
}

function setTakeover(on: boolean) {
  const s = useQio.getState();
  if (on) {
    useQio.setState({
      gateway: { ...s.gateway, status: "starting", step: "备份系统代理…" },
      scenario: s.scenario === "stopped" ? "normal" : s.scenario,
    });
    later(() => useQio.setState({ gateway: { ...useQio.getState().gateway, step: "写入系统代理…" } }), 450);
    later(() => useQio.setState({ gateway: { ...useQio.getState().gateway, step: "检查网络…" } }), 900);
    later(() => {
      useQio.setState({
        gateway: { status: "running", startedAt: Date.now() },
        proxy: {
          status: "active",
          current: takeoverProxy(DEMO_FRONTEND_PORT),
          backup: useQio.getState().proxy.backup,
          backupAt: Date.now(),
        },
      });
      nextSpawnAt = Date.now() + 1500;
      useQio.getState().toast({
        tone: "ok",
        title: "已启用接管",
        detail: `Gateway 监听 127.0.0.1:${DEMO_FRONTEND_PORT}，原始代理配置已备份（演示）`,
      });
    }, 1300);
  } else {
    useQio.setState({
      gateway: { ...s.gateway, status: "stopped" },
      proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
      scenario: "stopped",
      requests: s.requests.map((r) =>
        r.status === "streaming" ? { ...r, endAt: Math.min(r.endAt, Date.now() + 800) } : r,
      ),
    });
    useQio.getState().toast({
      tone: "info",
      title: "已停止接管（演示）",
      detail: "系统代理已恢复为原始配置",
    });
  }
}

function setScenario(sc: Scenario) {
  clearTimers();
  const s = useQio.getState();
  const now = Date.now();
  const agents = seedAgents(now);
  const unknown = seedUnknown(now);
  const rules = seedRules(now);
  const providers = s.providers.map((p) => {
    const seed = PROVIDERS.find((b) => b.id === p.id);
    return seed ? { ...p, health: seed.health, errRate: seed.errRate, p50: seed.p50 } : p;
  });
  const running: Partial<Data> = {
    scenario: sc,
    providers,
    gateway: {
      status: "running",
      startedAt: s.gateway.status === "running" ? s.gateway.startedAt : Date.now(),
    },
    proxy: {
      status: "active",
      current: takeoverProxy(DEMO_FRONTEND_PORT),
      backup: ORIGINAL_PROXY,
      backupAt: s.proxy.backupAt,
    },
    // 场景重置会重建请求流所依赖的种子
    ...(sc === "normal"
      ? {
          agents,
          unknown,
          rules,
          requests: seedRequests(now, agents, unknown, {
            rules,
            providers: PROVIDERS,
            models: MODELS,
            endpoints: ENDPOINTS,
          }),
        }
      : {}),
  };
  if (sc === "normal") {
    useQio.setState(running);
  }
  if (sc === "stopped") {
    useQio.setState(running);
    setTakeover(false);
  }
  if (sc === "provider-outage") {
    useQio.setState({
      ...running,
      providers: providers.map((p) =>
        p.id === "anthropic" ? { ...p, health: "down", errRate: 64, p50: 10_000 } : p,
      ),
    });
    useQio.setState({
      events: [
        {
          id: "e" + Date.now(),
          at: Date.now(),
          level: "error",
          kind: "incident",
          title: "Anthropic 连接超时（演示场景）",
          detail: "连续 5 次健康检查失败；配置了备用 Provider 的规则已自动切换，其余请求返回 504。",
        },
        ...useQio.getState().events,
      ],
    });
  }
  if (sc === "proxy-conflict") {
    useQio.setState({
      ...running,
      proxy: {
        status: "conflict",
        current: conflictProxy(DEMO_FRONTEND_PORT),
        backup: ORIGINAL_PROXY,
        backupAt: s.proxy.backupAt,
        changedAt: Date.now(),
      },
    });
    useQio.setState({
      events: [
        {
          id: "e" + Date.now(),
          at: Date.now(),
          level: "warn",
          kind: "incident",
          title: "系统代理被其他程序修改（演示场景，Wi‑Fi → 127.0.0.1:7897）",
          detail: "QioQio 未自动覆盖新设置，等待用户确认。",
        },
        ...useQio.getState().events,
      ],
    });
  }
  if (sc === "gateway-hang") {
    useQio.setState({
      ...running,
      gateway: {
        status: "unresponsive",
        startedAt: s.gateway.startedAt,
        step: "健康检查连续 3 次超时",
      },
    });
    const ev = (level: DiagEvent["level"], title: string, kind: DiagEvent["kind"] = "repair") =>
      useQio.setState({
        events: [
          { id: "e" + Date.now() + Math.random(), at: Date.now(), level, kind, title },
          ...useQio.getState().events,
        ],
      });
    ev("error", "Gateway 无响应（健康检查连续 3 次超时，演示场景）", "incident");
    later(() => {
      useQio.setState({
        proxy: { ...useQio.getState().proxy, status: "temp-restored", current: ORIGINAL_PROXY },
        gateway: { ...useQio.getState().gateway, step: "已临时恢复原始代理，正在重启 Gateway…" },
      });
      ev("warn", "自动修复：已临时恢复原始系统代理，避免断网");
    }, 2200);
    later(() => {
      useQio.setState({
        gateway: { status: "running", startedAt: Date.now() },
        proxy: {
          ...useQio.getState().proxy,
          status: "active",
          current: takeoverProxy(DEMO_FRONTEND_PORT),
        },
        scenario: "normal",
      });
      ev("ok", "自动修复：Gateway 已重启（PID 6120），重新接管系统代理");
      useQio.getState().toast({
        tone: "ok",
        title: "Gateway 已自动恢复",
        detail: "网络中断约 5 秒，详情见网络诊断 › 自动修复记录",
      });
    }, 5200);
  }
}

function runChecks() {
  const s = useQio.getState();
  const items: CheckItem[] = [
    { id: "listen", label: `Gateway 监听 127.0.0.1:${s.settings.port}`, state: "pending" },
    { id: "proxy", label: "系统代理与期望配置一致", state: "pending" },
    { id: "backup", label: "原始代理配置备份完整", state: "pending" },
    { id: "dns", label: "DNS 解析（api.anthropic.com 等 5 个主机）", state: "pending" },
    { id: "tls", label: "上游 TLS 握手", state: "pending" },
    { id: "cert", label: "HTTPS 解析证书已被系统信任", state: "pending" },
    { id: "probe", label: "测试请求：Gateway → Anthropic", state: "pending" },
  ];
  const result = (id: string): Pick<CheckItem, "state" | "detail"> => {
    const g = useQio.getState();
    switch (id) {
      case "listen":
        return g.gateway.status === "running"
          ? {
              state: "ok",
              detail: `PID 5012 · 已运行 ${Math.round((Date.now() - g.gateway.startedAt) / 60000)} 分钟`,
            }
          : {
              state: "err",
              detail: g.gateway.status === "stopped" ? "Gateway 已停止（接管关闭）" : "无响应",
            };
      case "proxy":
        if (g.proxy.status === "conflict")
          return { state: "warn", detail: "Wi‑Fi 的 HTTP/HTTPS 代理为 127.0.0.1:7897（不是 QioQio）" };
        if (g.proxy.status !== "active") return { state: "warn", detail: "当前未接管，系统代理为原始配置" };
        return { state: "ok", detail: "3 个网络服务均指向 QioQio" };
      case "backup":
        return {
          state: "ok",
          detail: `保存于 ${new Date(g.proxy.backupAt).toLocaleString("zh-CN", { hour12: false })}`,
        };
      case "dns":
        return { state: "ok", detail: "平均 18 ms" };
      case "tls": {
        const down = g.providers.filter((p) => p.health === "down");
        return down.length
          ? { state: "err", detail: `${down.map((d) => d.name).join("、")} 握手超时` }
          : { state: "ok", detail: `${g.providers.length} 个上游正常` };
      }
      case "cert":
        return g.settings.httpsInspection
          ? { state: "ok", detail: "QioQio Local CA · 有效期至 2027-03" }
          : { state: "warn", detail: "HTTPS 解析已关闭，仅能透传" };
      default:
        return g.gateway.status === "running"
          ? { state: "ok", detail: "200 · TTFT 640 ms · 模型 claude-haiku-4.5" }
          : { state: "err", detail: "无法连接 Gateway" };
    }
  };
  useQio.setState({ checks: { running: true, at: Date.now(), items } });
  items.forEach((it, i) => {
    later(
      () =>
        useQio.setState({
          checks: {
            ...useQio.getState().checks,
            items: useQio.getState().checks.items.map((x) =>
              x.id === it.id ? { ...x, state: "running" } : x,
            ),
          },
        }),
      i * 420,
    );
    later(
      () => {
        const r = result(it.id);
        const last = i === items.length - 1;
        useQio.setState({
          checks: {
            running: !last,
            at: useQio.getState().checks.at,
            items: useQio.getState().checks.items.map((x) => (x.id === it.id ? { ...x, ...r } : x)),
          },
        });
        if (last) {
          const bad = useQio.getState().checks.items.filter((x) => x.state !== "ok").length;
          useQio.getState().toast({
            tone: bad ? "warn" : "ok",
            title: bad ? `网络检查完成：${bad} 项需要注意` : "网络检查完成：全部正常",
          });
        }
      },
      i * 420 + 380,
    );
  });
}

function testProvider(id: string) {
  const p = useQio.getState().providers.find((x) => x.id === id);
  return new Promise<{ ok: boolean; latency: number; detail: string }>((resolve) => {
    window.setTimeout(() => {
      let res: { ok: boolean; latency: number; detail: string };
      if (p?.health === "down")
        res = { ok: false, latency: 10_000, detail: "TLS 握手后 10s 无响应（ETIMEDOUT）" };
      else if (p && !p.keyStored && !p.local)
        res = { ok: false, latency: 0, detail: "401 Unauthorized：钥匙串中没有 API Key" };
      else {
        const latency = Math.round((p?.p50 ?? 700) * (0.8 + Math.random() * 0.4));
        res = {
          ok: true,
          latency,
          detail: `GET /models 200 · 返回 ${useQio.getState().models.filter((m) => m.providers.includes(id)).length} 个模型`,
        };
        useQio.setState({
          providers: useQio.getState().providers.map((x) =>
            x.id === id
              ? { ...x, lastCheckAt: Date.now(), latency: [...(p?.latency ?? []).slice(1), latency], health: "ok" }
              : x,
          ),
        });
      }
      resolve(res);
    }, 1200);
  });
}

function restoreProxy() {
  const s = useQio.getState();
  useQio.setState({
    proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
    scenario: s.scenario === "proxy-conflict" ? "normal" : s.scenario,
  });
  useQio.setState({
    events: [
      {
        id: "e" + Date.now(),
        at: Date.now(),
        level: "ok",
        kind: "repair",
        title: "用户操作：已恢复原始系统代理配置",
      },
      ...useQio.getState().events,
    ],
  });
  useQio.getState().toast({
    tone: "ok",
    title: "已恢复原始代理配置",
    detail: "Gateway 仍在运行，CLI Agent 可继续通过环境变量接入",
  });
}

function retakeProxy() {
  useQio.setState({
    proxy: { ...useQio.getState().proxy, status: "active", current: takeoverProxy(DEMO_FRONTEND_PORT) },
  });
  useQio.getState().toast({ tone: "ok", title: "已重新接管系统代理" });
}

function resolveConflict(c: "keep_user" | "retake" | "restore_backup") {
  const s = useQio.getState();
  if (c === "keep_user") {
    useQio.setState({ proxy: { ...s.proxy, status: "inactive" }, scenario: "normal" });
    useQio.getState().toast({
      tone: "info",
      title: "已保留你的新代理设置",
      detail: "QioQio 停止接管系统代理；Gateway 仍服务 CLI Agent",
    });
  } else if (c === "retake") {
    const backup = s.proxy.current.map((x) => ({
      ...x,
      bypass: x.bypass.replace(", *.apple.com, localhost …", ""),
    }));
    useQio.setState({
      proxy: {
        status: "active",
        current: takeoverProxy(DEMO_FRONTEND_PORT),
        backup,
        backupAt: Date.now(),
      },
      scenario: "normal",
    });
    useQio.getState().toast({
      tone: "ok",
      title: "已基于新设置重新接管",
      detail: "备份已更新为你的新配置，退出时将恢复到它",
    });
  } else {
    useQio.setState({
      proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
      scenario: "normal",
    });
    useQio.getState().toast({
      tone: "ok",
      title: "已恢复到旧备份",
      detail: "注意：另一程序的代理设置已被替换",
    });
  }
  useQio.setState({
    events: [
      {
        id: "e" + Date.now(),
        at: Date.now(),
        level: "ok",
        kind: "repair",
        title: `代理冲突已处理：${c === "keep_user" ? "保留新设置" : c === "retake" ? "基于新设置重新接管" : "恢复旧备份"}`,
      },
      ...useQio.getState().events,
    ],
  });
}

function updateSettings(p: Partial<Store["settings"]>) {
  const s = useQio.getState();
  useQio.setState({ settings: { ...s.settings, ...p } });
  if (p.port && p.port !== s.settings.port && s.proxy.status === "active")
    useQio.setState({ proxy: { ...useQio.getState().proxy, current: takeoverProxy(p.port) } });
}

function discoverNewAgent() {
  if (useQio.getState().agents.some((a) => a.id === "crush")) {
    useQio.getState().toast({ tone: "info", title: "Crush 已在 Dock 中" });
    return;
  }
  useQio.setState({
    agents: [...useQio.getState().agents, { ...NEW_AGENT_TEMPLATE, lastUsedAt: Date.now() }],
  });
  useQio.getState().toast({
    tone: "info",
    title: "发现新 Agent：Crush",
    detail: "CLI · /opt/homebrew/bin/crush · 正在运行，跟随全局路由规则",
    action: { label: "设置策略", run: () => useQio.getState().selectAgent("crush") },
  });
}

function resetDemo() {
  clearTimers();
  seed();
  useQio.setState({ onboarded: true });
  useQio.getState().toast({ tone: "info", title: "演示数据已重置" });
}

function setAgentStrategy(id: string, strategy: Strategy, opts?: { silent?: boolean }) {
  const s = useQio.getState();
  const agentObj = s.agents.find((a) => a.id === id);
  const prev = agentStrategy(agentObj ?? id, s.rules);
  const rid = agentRuleId(id);
  const name = id === UNKNOWN_ID ? "未知来源" : (agentObj?.name ?? id);
  let rules = s.rules;
  if (strategy.kind === "inherit") rules = rules.filter((r) => r.id !== rid);
  else if (rules.some((r) => r.id === rid))
    rules = rules.map((r) =>
      r.id === rid ? { ...r, action: strategy, enabled: true, updatedAt: s.now } : r,
    );
  else
    rules = insertAgentRule(rules, {
      id: rid,
      name: `Agent · ${name}`,
      enabled: true,
      origin: "agent",
      match: { app: id },
      action: strategy,
      hits24h: 0,
      updatedAt: s.now,
    });
  const inFlight = s.requests.filter((r) => r.app === id && r.status === "streaming").length;
  const recentModels =
    strategy.kind === "route"
      ? [strategy.model, ...s.recentModels.filter((m) => m !== strategy.model)].slice(0, 4)
      : s.recentModels;
  useQio.setState({
    rules,
    recentModels,
    commits: { ...s.commits, [id]: { at: Date.now(), inFlight, expected: true } },
  });
  if (!opts?.silent) {
    const def = defaultRule(rules).action;
    const label =
      strategy.kind === "inherit"
        ? `跟随全局（${actionLabel(def, s.models, s.providers)}）`
        : actionLabel(strategy, s.models, s.providers);
    useQio.getState().toast({
      tone: "ok",
      title: `已保存 · ${name} → ${label}`,
      detail: inFlight ? `对新请求生效，${inFlight} 个进行中的请求按原策略完成` : "对新请求生效",
      action: {
        label: "撤销",
        run: () => useQio.getState().setAgentStrategy(id, prev, { silent: true }),
      },
    });
  }
}

function addAgent({ name, kind, path }: { name: string; kind: Agent["kind"]; path: string }) {
  const id =
    "custom-" + name.toLowerCase().replace(/[^a-z0-9]+/g, "-") + "-" + Date.now().toString(36).slice(-3);
  const agent: Agent = {
    id,
    name,
    kind,
    discovery: "manual",
    path,
    access: kind === "cli" ? "env-proxy" : "system-proxy",
    running: false,
    pids: [],
    attribution: "high",
    attributionMethod: "手动添加",
    pinned: false,
    hiddenFromDock: false,
    endpoint: "api.openai.com",
    apiPath: "/v1/chat/completions",
    nativeModels: ["gpt-5-mini"],
    weight: 1,
  };
  useQio.setState({
    agents: [...useQio.getState().agents, agent],
    selectedAgentId: id,
    inspectorOpen: true,
    addAgentOpen: false,
  });
  useQio.getState().toast({ tone: "ok", title: `已添加 ${name}`, detail: "跟随全局路由规则" });
}

function removeAgent(id: string) {
  const a = useQio.getState().agents.find((x) => x.id === id);
  useQio.setState({
    agents: useQio.getState().agents.filter((x) => x.id !== id),
    rules: useQio.getState().rules.filter((r) => r.id !== agentRuleId(id)),
    selectedAgentId: useQio.getState().selectedAgentId === id ? "claude-code" : useQio.getState().selectedAgentId,
  });
  if (a)
    useQio.getState().toast({
      tone: "info",
      title: `已移除 ${a.name}`,
      detail: "其请求将显示为未知来源，并按默认规则处理",
    });
}

function createAgentFromUnknown(uid: string) {
  const u = useQio.getState().unknown.find((x) => x.id === uid);
  if (!u) return;
  useQio.setState({
    unknown: useQio.getState().unknown.map((x) => (x.id === uid ? { ...x, ignored: true } : x)),
  });
  addAgent({ name: `${u.process} 脚本`, kind: "cli", path: u.path });
}

/** 启动演示模式：注入模拟实现 + 种子数据 + 1s tick。返回清理函数。 */
export function startDemo(): () => void {
  const impl: DemoImpl = {
    seed,
    tick,
    setAgentStrategy,
    setTakeover,
    setScenario,
    runChecks,
    testProvider,
    restoreProxy,
    retakeProxy,
    resolveConflict,
    updateRule: (id, patch) => {
      useQio.setState({
        rules: useQio.getState().rules.map((r) =>
          r.id === id ? { ...r, ...patch, updatedAt: Date.now() } : r,
        ),
      });
    },
    moveRule: (id, dir) => {
      const rules = [...useQio.getState().rules];
      const i = rules.findIndex((r) => r.id === id);
      const j = i + dir;
      if (i < 0 || j < 0 || !rules[j]) return;
      if (rules[j]?.origin === "default" || rules[i].origin === "default") return;
      [rules[i], rules[j]] = [rules[j], rules[i]];
      useQio.setState({ rules });
    },
    reorderRule: (id, toIndex) => {
      const rules = [...useQio.getState().rules];
      const i = rules.findIndex((r) => r.id === id);
      const max = rules.findIndex((r) => r.origin === "default");
      if (i < 0 || rules[i].origin === "default") return;
      const [r] = rules.splice(i, 1);
      rules.splice(Math.min(toIndex, max - 1 + (i < max ? 0 : 1)), 0, r);
      useQio.setState({ rules });
    },
    saveRule: (rule) => {
      const s = useQio.getState();
      const exists = s.rules.some((r) => r.id === rule.id);
      if (exists)
        useQio.setState({
          rules: s.rules.map((r) => (r.id === rule.id ? { ...rule, updatedAt: Date.now() } : r)),
        });
      else {
        const rules = [...s.rules];
        rules.splice(0, 0, { ...rule, updatedAt: Date.now() });
        useQio.setState({ rules });
      }
      if (rule.origin === "agent" && rule.match.app) {
        const app = rule.match.app;
        useQio.setState({
          commits: { ...useQio.getState().commits, [app]: { at: Date.now(), inFlight: 0, expected: true } },
        });
      }
      useQio.getState().toast({
        tone: "ok",
        title: exists ? `已保存规则「${rule.name}」` : `已新建规则「${rule.name}」`,
        detail: "对新请求生效",
      });
    },
    deleteRule: (id) => {
      const s = useQio.getState();
      const idx = s.rules.findIndex((r) => r.id === id);
      const rule = s.rules[idx];
      if (!rule || rule.origin === "default") return;
      useQio.setState({ rules: s.rules.filter((r) => r.id !== id) });
      useQio.getState().toast({
        tone: "info",
        title: `已删除规则「${rule.name}」`,
        detail: rule.origin === "agent" ? "该 Agent 恢复跟随全局路由规则" : undefined,
        action: {
          label: "撤销",
          run: () => {
            const rules = [...useQio.getState().rules];
            rules.splice(idx, 0, rule);
            useQio.setState({ rules });
          },
        },
      });
    },
    setDefaultAction: (a) => {
      useQio.setState({
        rules: useQio.getState().rules.map((r) =>
          r.origin === "default" ? { ...r, action: a, updatedAt: Date.now() } : r,
        ),
      });
      useQio.getState().toast({
        tone: "ok",
        title: `默认策略 → ${actionLabel(a, useQio.getState().models, useQio.getState().providers)}`,
        detail: "所有跟随全局规则的 Agent 与未匹配请求随之改变",
      });
    },
    updateSettings,
    updateProvider: (id, p) => {
      useQio.setState({
        providers: useQio.getState().providers.map((x) => (x.id === id ? { ...x, ...p } : x)),
      });
    },
    addProvider: (p) => {
      useQio.setState({ providers: [...useQio.getState().providers, p] });
      return Promise.resolve(true);
    },
    updateModel: (id, p) => {
      useQio.setState({
        models: useQio.getState().models.map((m) => (m.id === id ? { ...m, ...p } : m)),
      });
    },
    setHosts: (list, hosts) =>
      useQio.setState({ [list]: hosts } as unknown as Partial<Data>),
    addAgent,
    removeAgent,
    updateAgent: (id, patch) => {
      useQio.setState({
        agents: useQio.getState().agents.map((a) => (a.id === id ? { ...a, ...patch } : a)),
      });
    },
    createAgentFromUnknown,
    ignoreUnknown: (uid, ignored) => {
      useQio.setState({
        unknown: useQio.getState().unknown.map((x) =>
          x.id === uid ? { ...x, ignored: ignored ?? !x.ignored } : x,
        ),
      });
    },
    togglePin: (id) => {
      const a = useQio.getState().agents.find((x) => x.id === id);
      useQio.setState({
        agents: useQio.getState().agents.map((x) => (x.id === id ? { ...x, pinned: !x.pinned } : x)),
      });
      if (a)
        useQio.getState().toast({
          tone: "info",
          title: a.pinned ? `已取消置顶 ${a.name}` : `已置顶 ${a.name}`,
        });
    },
    setHidden: (id, hidden) => {
      const a = useQio.getState().agents.find((x) => x.id === id);
      useQio.setState({
        agents: useQio.getState().agents.map((x) => (x.id === id ? { ...x, hiddenFromDock: hidden } : x)),
      });
      if (hidden && a)
        useQio.getState().toast({
          tone: "info",
          title: `已从 Dock 隐藏 ${a.name}`,
          detail: "它仍出现在「Agent 与接入」中，策略不变",
          action: { label: "撤销", run: () => useQio.getState().setHidden(id, false) },
        });
    },
    discoverNewAgent,
    resetDemo,
  };
  setDemoImpl(impl);
  impl.seed();
  const interval = window.setInterval(() => impl.tick(), 1000);
  return () => {
    window.clearInterval(interval);
    clearTimers();
    setDemoImpl(null);
  };
}
