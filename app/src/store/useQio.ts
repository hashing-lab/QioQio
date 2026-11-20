import { create } from "zustand";
import { persist, createJSONStorage, type StateStorage } from "zustand/middleware";
import type {
  Agent,
  DiagEvent,
  HostEntry,
  Model,
  Page,
  Provider,
  ProxyService,
  RequestLog,
  Rule,
  RuleAction,
  Scenario,
  Settings,
  Strategy,
  UnknownProcess,
} from "@/data/types";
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
import {
  agentAccess,
  agentRuleId,
  agentStrategy,
  actionLabel,
  STRATEGY_META,
  UNKNOWN_ID,
} from "@/lib/routing";
import { makeRequest, seedRequests, type Source } from "@/lib/simulator";

export type Toast = {
  id: number;
  title: string;
  detail?: string;
  tone?: "ok" | "warn" | "err" | "info";
  action?: { label: string; run: () => void };
};

export type Commit = {
  at: number;
  inFlight: number;
  verifiedReqId?: string;
  verifiedAt?: number;
  verifiedRule?: string;
  expected: boolean;
};

export type CheckItem = {
  id: string;
  label: string;
  state: "pending" | "running" | "ok" | "warn" | "err";
  detail?: string;
};

type GatewayState = {
  status: "running" | "starting" | "unresponsive" | "stopped";
  startedAt: number;
  step?: string;
};
type ProxyState = {
  status: "active" | "inactive" | "conflict" | "temp-restored";
  current: ProxyService[];
  backup: ProxyService[];
  backupAt: number;
  changedAt?: number;
};

type Data = {
  now: number;
  page: Page;
  selectedAgentId: string;
  inspectorOpen: boolean;
  agents: Agent[];
  unknown: UnknownProcess[];
  rules: Rule[];
  providers: Provider[];
  models: Model[];
  endpoints: HostEntry[];
  bypass: HostEntry[];
  requests: RequestLog[];
  events: DiagEvent[];
  settings: Settings;
  gateway: GatewayState;
  proxy: ProxyState;
  scenario: Scenario;
  pausedAt: number | null;
  toasts: Toast[];
  drawerReqId: string | null;
  onboarded: boolean;
  onboardingOpen: boolean;
  windowState: "open" | "closed" | "quit";
  maximized: boolean;
  paletteOpen: boolean;
  commits: Record<string, Commit>;
  checks: { running: boolean; at?: number; items: CheckItem[] };
  recentModels: string[];
  focusRuleId: string | null;
  trafficApp: string | null;
  nextSpawnAt: number;
  menubarOpen: boolean;
  addAgentOpen: boolean;
  editAgentId: string | null;
  agentsTab: "agents" | "unknown" | "endpoints" | "bypass";
  trafficTab: "requests" | "usage";
};

type Actions = {
  tick: () => void;
  setPage: (p: Page) => void;
  selectAgent: (id: string, open?: boolean) => void;
  setInspectorOpen: (v: boolean) => void;
  setAgentStrategy: (id: string, s: Strategy, opts?: { silent?: boolean }) => void;
  togglePin: (id: string) => void;
  setHidden: (id: string, hidden: boolean) => void;
  addAgent: (a: Pick<Agent, "name" | "kind" | "path"> & { match: string }) => void;
  updateAgent: (id: string, patch: Partial<Agent>) => void;
  removeAgent: (id: string) => void;
  createAgentFromUnknown: (uid: string) => void;
  ignoreUnknown: (uid: string) => void;
  setTakeover: (on: boolean) => void;
  setScenario: (s: Scenario) => void;
  openRequest: (id: string | null) => void;
  toast: (t: Omit<Toast, "id">) => void;
  dismissToast: (id: number) => void;
  updateRule: (id: string, patch: Partial<Rule>) => void;
  moveRule: (id: string, dir: -1 | 1) => void;
  reorderRule: (id: string, toIndex: number) => void;
  saveRule: (r: Rule) => void;
  deleteRule: (id: string) => void;
  setDefaultAction: (a: RuleAction) => void;
  updateSettings: (p: Partial<Settings>) => void;
  updateProvider: (id: string, p: Partial<Provider>) => void;
  addProvider: (p: Provider) => void;
  testProvider: (id: string) => Promise<{ ok: boolean; latency: number; detail: string }>;
  updateModel: (id: string, p: Partial<Model>) => void;
  setHosts: (list: "endpoints" | "bypass", hosts: HostEntry[]) => void;
  runChecks: () => void;
  restoreProxy: () => void;
  retakeProxy: () => void;
  resolveConflict: (c: "keep-user" | "retake" | "restore-backup") => void;
  setWindow: (w: Data["windowState"]) => void;
  setMaximized: (v: boolean) => void;
  setPalette: (v: boolean) => void;
  setOnboarding: (v: boolean) => void;
  finishOnboarding: () => void;
  setPaused: (v: boolean) => void;
  discoverNewAgent: () => void;
  resetDemo: () => void;
  showRule: (id: string) => void;
  showTraffic: (app: string | null) => void;
  setMenubar: (v: boolean) => void;
  setAddAgent: (v: boolean) => void;
  setEditAgent: (id: string | null) => void;
};

export type Store = Data & Actions;

let toastSeq = 1;
const timers: number[] = [];
const later = (fn: () => void, ms: number) => timers.push(window.setTimeout(fn, ms));

function initialData(): Data {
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
  return {
    now,
    page: "home",
    selectedAgentId: "claude-code",
    inspectorOpen: false,
    agents,
    unknown,
    rules,
    providers: PROVIDERS.map((p) => ({ ...p, latency: [...p.latency] })),
    models: MODELS.map((m) => ({ ...m })),
    endpoints: ENDPOINTS.map((e) => ({ ...e })),
    bypass: BYPASS.map((e) => ({ ...e })),
    requests,
    events: seedEvents(now),
    settings: { ...DEFAULT_SETTINGS },
    gateway: { status: "running", startedAt: now - (3 * 60 + 12) * 60_000 },
    proxy: {
      status: "active",
      current: takeoverProxy(DEFAULT_SETTINGS.port),
      backup: ORIGINAL_PROXY,
      backupAt: now - (3 * 60 + 12) * 60_000,
    },
    scenario: "normal",
    pausedAt: null,
    toasts: [],
    drawerReqId: null,
    onboarded: false,
    onboardingOpen: false,
    windowState: "open",
    maximized: true,
    paletteOpen: false,
    commits: {},
    checks: { running: false, items: [] },
    recentModels: ["claude-sonnet-4.5", "gpt-5", "qwen3-coder", "deepseek-chat"],
    focusRuleId: null,
    trafficApp: null,
    nextSpawnAt: now + 1500,
    menubarOpen: false,
    addAgentOpen: false,
    editAgentId: null,
    agentsTab: "agents",
    trafficTab: "requests",
  };
}

const safeStorage: StateStorage = {
  getItem: (k) => {
    try {
      return localStorage.getItem(k);
    } catch {
      return null;
    }
  },
  setItem: (k, v) => {
    try {
      // Skip no-op writes so idle tabs don't clobber changes made in another tab.
      if (localStorage.getItem(k) !== v) localStorage.setItem(k, v);
    } catch {
      /* storage unavailable (file:// in some browsers) */
    }
  },
  removeItem: (k) => {
    try {
      localStorage.removeItem(k);
    } catch {
      /* ignore */
    }
  },
};

function sourcesFor(s: Data): { src: Source; w: number }[] {
  if (s.gateway.status !== "running") return [];
  const out: { src: Source; w: number }[] = [];
  for (const a of s.agents) {
    if (!a.running || a.weight <= 0) continue;
    const access = agentAccess(a, s.settings);
    if (access === "none") continue;
    // System-proxy apps only reach the gateway while QioQio owns the system proxy.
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

function insertAgentRule(rules: Rule[], rule: Rule) {
  const lastAgent = rules.map((r) => r.origin).lastIndexOf("agent");
  const idx = lastAgent >= 0 ? lastAgent + 1 : rules.findIndex((r) => r.origin === "default");
  const next = [...rules];
  next.splice(idx, 0, rule);
  return next;
}

export const useQio = create<Store>()(
  persist(
    (set, get) => ({
      ...initialData(),

      tick: () => {
        const s = get();
        const now = Date.now();
        let requests = s.requests;
        let changed = false;
        // Finish streams.
        if (requests.some((r) => r.status === "streaming" && r.endAt <= now)) {
          requests = requests.map((r) =>
            r.status === "streaming" && r.endAt <= now
              ? { ...r, status: r.final.status, code: r.final.code, error: r.final.error }
              : r,
          );
          changed = true;
        }
        const patch: Partial<Data> = { now };
        if (now >= s.nextSpawnAt) {
          patch.nextSpawnAt = now + 2200 + Math.random() * 3200;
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
        set(patch);
      },

      setPage: (page) => set({ page, menubarOpen: false }),
      selectAgent: (id, open = true) =>
        set({
          selectedAgentId: id,
          inspectorOpen: open,
          agents: get().agents.map((a) => (a.id === id && a.isNew ? { ...a, isNew: false } : a)),
        }),
      setInspectorOpen: (v) => set({ inspectorOpen: v }),

      setAgentStrategy: (id, strategy, opts) => {
        const s = get();
        const prev = agentStrategy(id, s.rules);
        const rid = agentRuleId(id);
        const name =
          id === UNKNOWN_ID ? "未知来源" : (s.agents.find((a) => a.id === id)?.name ?? id);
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
        set({
          rules,
          recentModels,
          commits: { ...s.commits, [id]: { at: Date.now(), inFlight, expected: true } },
        });
        if (!opts?.silent) {
          const label =
            strategy.kind === "inherit" ? "继承默认" : actionLabel(strategy, s.models, s.providers);
          get().toast({
            tone: "ok",
            title: `已保存 · ${name} → ${label}`,
            detail: inFlight
              ? `对新请求生效，${inFlight} 个进行中的请求按原策略完成`
              : "对新请求生效",
            action: {
              label: "撤销",
              run: () => get().setAgentStrategy(id, prev, { silent: true }),
            },
          });
        }
      },

      togglePin: (id) => {
        const a = get().agents.find((x) => x.id === id);
        set({ agents: get().agents.map((x) => (x.id === id ? { ...x, pinned: !x.pinned } : x)) });
        if (a)
          get().toast({
            tone: "info",
            title: a.pinned ? `已取消置顶 ${a.name}` : `已置顶 ${a.name}`,
          });
      },
      setHidden: (id, hidden) => {
        const a = get().agents.find((x) => x.id === id);
        set({
          agents: get().agents.map((x) => (x.id === id ? { ...x, hiddenFromDock: hidden } : x)),
        });
        if (hidden && a)
          get().toast({
            tone: "info",
            title: `已从 Dock 隐藏 ${a.name}`,
            detail: "它仍出现在「Agent 与接入」中，策略不变",
            action: { label: "撤销", run: () => get().setHidden(id, false) },
          });
      },
      addAgent: ({ name, kind, path, match }) => {
        const id =
          "custom-" +
          name.toLowerCase().replace(/[^a-z0-9]+/g, "-") +
          "-" +
          Date.now().toString(36).slice(-3);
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
          attributionMethod: `手动规则：${match}`,
          pinned: false,
          hiddenFromDock: false,
          endpoint: "api.openai.com",
          apiPath: "/v1/chat/completions",
          nativeModels: ["gpt-5-mini"],
          weight: 1,
        };
        set({
          agents: [...get().agents, agent],
          selectedAgentId: id,
          inspectorOpen: true,
          addAgentOpen: false,
        });
        get().toast({ tone: "ok", title: `已添加 ${name}`, detail: "默认继承全局策略" });
      },
      removeAgent: (id) => {
        const a = get().agents.find((x) => x.id === id);
        set({
          agents: get().agents.filter((x) => x.id !== id),
          rules: get().rules.filter((r) => r.id !== agentRuleId(id)),
          selectedAgentId: get().selectedAgentId === id ? "claude-code" : get().selectedAgentId,
        });
        if (a)
          get().toast({
            tone: "info",
            title: `已移除 ${a.name}`,
            detail: "其请求将显示为未知来源，并按默认规则处理",
          });
      },
      updateAgent: (id, patch) =>
        set({ agents: get().agents.map((a) => (a.id === id ? { ...a, ...patch } : a)) }),
      createAgentFromUnknown: (uid) => {
        const u = get().unknown.find((x) => x.id === uid);
        if (!u) return;
        set({ unknown: get().unknown.map((x) => (x.id === uid ? { ...x, ignored: true } : x)) });
        get().addAgent({
          name: `${u.process} 脚本`,
          kind: "cli",
          path: u.path,
          match: `进程 ${u.process} · 参数包含 …`,
        });
      },
      ignoreUnknown: (uid) =>
        set({
          unknown: get().unknown.map((x) => (x.id === uid ? { ...x, ignored: !x.ignored } : x)),
        }),

      setTakeover: (on) => {
        const s = get();
        if (on) {
          set({
            gateway: { ...s.gateway, status: "starting", step: "备份系统代理…" },
            scenario: s.scenario === "stopped" ? "normal" : s.scenario,
          });
          later(() => set({ gateway: { ...get().gateway, step: "写入系统代理…" } }), 450);
          later(() => set({ gateway: { ...get().gateway, step: "检查网络…" } }), 900);
          later(() => {
            const port = get().settings.port;
            set({
              gateway: { status: "running", startedAt: Date.now() },
              proxy: {
                status: "active",
                current: takeoverProxy(port),
                backup: get().proxy.backup,
                backupAt: Date.now(),
              },
              nextSpawnAt: Date.now() + 1500,
            });
            get().toast({
              tone: "ok",
              title: "已启用接管",
              detail: `Gateway 监听 127.0.0.1:${port}，原始代理配置已备份`,
            });
          }, 1300);
        } else {
          set({
            gateway: { ...s.gateway, status: "stopped" },
            proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
            scenario: "stopped",
            requests: s.requests.map((r) =>
              r.status === "streaming" ? { ...r, endAt: Math.min(r.endAt, Date.now() + 800) } : r,
            ),
          });
          get().toast({
            tone: "info",
            title: "已停止接管",
            detail: "系统代理已恢复为原始配置（Wi‑Fi、Ethernet、Thunderbolt Bridge）",
          });
        }
      },

      setScenario: (sc) => {
        timers.splice(0).forEach((t) => clearTimeout(t));
        const base = initialData();
        const s = get();
        const port = s.settings.port;
        const providers = s.providers.map((p) => {
          const seed = base.providers.find((b) => b.id === p.id);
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
            current: takeoverProxy(port),
            backup: ORIGINAL_PROXY,
            backupAt: s.proxy.backupAt,
          },
        };
        if (sc === "normal") set(running);
        if (sc === "stopped") {
          set(running);
          get().setTakeover(false);
        }
        if (sc === "provider-outage") {
          // Uses the existing config: Claude Code fails over to its backup provider; Zed and the Opus rule have none and fail.
          set({
            ...running,
            providers: providers.map((p) =>
              p.id === "anthropic" ? { ...p, health: "down", errRate: 64, p50: 10_000 } : p,
            ),
            nextSpawnAt: Date.now() + 300,
          });
          set({
            events: [
              {
                id: "e" + Date.now(),
                at: Date.now(),
                level: "error",
                kind: "incident",
                title: "Anthropic 连接超时",
                detail:
                  "连续 5 次健康检查失败；配置了备用 Provider 的规则已自动切换，其余请求返回 504。",
              },
              ...get().events,
            ],
          });
        }
        if (sc === "proxy-conflict") {
          set({
            ...running,
            proxy: {
              status: "conflict",
              current: conflictProxy(port),
              backup: ORIGINAL_PROXY,
              backupAt: s.proxy.backupAt,
              changedAt: Date.now(),
            },
          });
          set({
            events: [
              {
                id: "e" + Date.now(),
                at: Date.now(),
                level: "warn",
                kind: "incident",
                title: "系统代理被其他程序修改（Wi‑Fi → 127.0.0.1:7897）",
                detail: "QioQio 未自动覆盖新设置，等待用户确认。",
              },
              ...get().events,
            ],
          });
        }
        if (sc === "gateway-hang") {
          set({
            ...running,
            gateway: {
              status: "unresponsive",
              startedAt: s.gateway.startedAt,
              step: "健康检查连续 3 次超时",
            },
          });
          const ev = (
            level: DiagEvent["level"],
            title: string,
            kind: DiagEvent["kind"] = "repair",
          ) =>
            set({
              events: [
                { id: "e" + Date.now() + Math.random(), at: Date.now(), level, kind, title },
                ...get().events,
              ],
            });
          ev("error", "Gateway 无响应（健康检查连续 3 次超时）", "incident");
          later(() => {
            set({
              proxy: { ...get().proxy, status: "temp-restored", current: ORIGINAL_PROXY },
              gateway: { ...get().gateway, step: "已临时恢复原始代理，正在重启 Gateway…" },
            });
            ev("warn", "自动修复：已临时恢复原始系统代理，避免断网");
          }, 2200);
          later(() => {
            set({
              gateway: { status: "running", startedAt: Date.now() },
              proxy: {
                ...get().proxy,
                status: "active",
                current: takeoverProxy(get().settings.port),
              },
              scenario: "normal",
            });
            ev("ok", "自动修复：Gateway 已重启（PID 6120），重新接管系统代理");
            get().toast({
              tone: "ok",
              title: "Gateway 已自动恢复",
              detail: "网络中断约 5 秒，详情见网络诊断 › 自动修复记录",
            });
          }, 5200);
        }
      },

      openRequest: (id) => set({ drawerReqId: id }),
      toast: (t) => {
        const id = toastSeq++;
        set({ toasts: [...get().toasts.slice(-2), { ...t, id }] });
        window.setTimeout(() => get().dismissToast(id), t.action ? 6500 : 4200);
      },
      dismissToast: (id) => set({ toasts: get().toasts.filter((t) => t.id !== id) }),

      updateRule: (id, patch) =>
        set({
          rules: get().rules.map((r) =>
            r.id === id ? { ...r, ...patch, updatedAt: Date.now() } : r,
          ),
        }),
      moveRule: (id, dir) => {
        const rules = [...get().rules];
        const i = rules.findIndex((r) => r.id === id);
        const j = i + dir;
        if (j < 0 || rules[j]?.origin === "default" || rules[i].origin === "default") return;
        [rules[i], rules[j]] = [rules[j], rules[i]];
        set({ rules });
      },
      reorderRule: (id, toIndex) => {
        const rules = [...get().rules];
        const i = rules.findIndex((r) => r.id === id);
        const max = rules.findIndex((r) => r.origin === "default");
        if (i < 0 || rules[i].origin === "default") return;
        const [r] = rules.splice(i, 1);
        rules.splice(Math.min(toIndex, max - 1 + (i < max ? 0 : 1)), 0, r);
        set({ rules });
      },
      saveRule: (rule) => {
        const s = get();
        const exists = s.rules.some((r) => r.id === rule.id);
        if (exists)
          set({
            rules: s.rules.map((r) => (r.id === rule.id ? { ...rule, updatedAt: Date.now() } : r)),
          });
        else {
          const rules = [...s.rules];
          rules.splice(0, 0, { ...rule, updatedAt: Date.now() });
          set({ rules });
        }
        if (rule.origin === "agent" && rule.match.app)
          set({
            commits: {
              ...get().commits,
              [rule.match.app]: { at: Date.now(), inFlight: 0, expected: true },
            },
          });
        get().toast({
          tone: "ok",
          title: exists ? `已保存规则「${rule.name}」` : `已新建规则「${rule.name}」`,
          detail: "对新请求生效",
        });
      },
      deleteRule: (id) => {
        const s = get();
        const idx = s.rules.findIndex((r) => r.id === id);
        const rule = s.rules[idx];
        if (!rule || rule.origin === "default") return;
        set({ rules: s.rules.filter((r) => r.id !== id) });
        get().toast({
          tone: "info",
          title: `已删除规则「${rule.name}」`,
          detail: rule.origin === "agent" ? "该 Agent 改为继承默认策略" : undefined,
          action: {
            label: "撤销",
            run: () => {
              const rules = [...get().rules];
              rules.splice(idx, 0, rule);
              set({ rules });
            },
          },
        });
      },
      setDefaultAction: (a) => {
        set({
          rules: get().rules.map((r) =>
            r.origin === "default" ? { ...r, action: a, updatedAt: Date.now() } : r,
          ),
        });
        get().toast({
          tone: "ok",
          title: `默认策略 → ${actionLabel(a, get().models, get().providers)}`,
          detail: "所有「继承默认」的 Agent 与未匹配请求随之改变",
        });
      },
      updateSettings: (p) => {
        const s = get();
        set({ settings: { ...s.settings, ...p } });
        if (p.port && p.port !== s.settings.port && s.proxy.status === "active")
          set({ proxy: { ...get().proxy, current: takeoverProxy(p.port) } });
      },
      updateProvider: (id, p) =>
        set({ providers: get().providers.map((x) => (x.id === id ? { ...x, ...p } : x)) }),
      addProvider: (p) => set({ providers: [...get().providers, p] }),
      testProvider: (id) =>
        new Promise((resolve) => {
          const p = get().providers.find((x) => x.id === id)!;
          window.setTimeout(() => {
            let res: { ok: boolean; latency: number; detail: string };
            if (p.health === "down")
              res = { ok: false, latency: 10_000, detail: "TLS 握手后 10s 无响应（ETIMEDOUT）" };
            else if (!p.keyStored && !p.local)
              res = { ok: false, latency: 0, detail: "401 Unauthorized：钥匙串中没有 API Key" };
            else {
              const latency = Math.round(p.p50 * (0.8 + Math.random() * 0.4));
              res = {
                ok: true,
                latency,
                detail: `GET /models 200 · 返回 ${get().models.filter((m) => m.providers.includes(id)).length} 个模型`,
              };
              get().updateProvider(id, {
                lastCheckAt: Date.now(),
                latency: [...p.latency.slice(1), latency],
                health: "ok",
              });
            }
            resolve(res);
          }, 1200);
        }),
      updateModel: (id, p) =>
        set({ models: get().models.map((m) => (m.id === id ? { ...m, ...p } : m)) }),
      setHosts: (list, hosts) => set({ [list]: hosts } as Partial<Data>),

      runChecks: () => {
        const s = get();
        const port = s.settings.port;
        const down = s.providers.filter((p) => p.health === "down");
        const items: CheckItem[] = [
          { id: "listen", label: `Gateway 监听 127.0.0.1:${port}`, state: "pending" },
          { id: "proxy", label: "系统代理与期望配置一致", state: "pending" },
          { id: "backup", label: "原始代理配置备份完整", state: "pending" },
          { id: "dns", label: "DNS 解析（api.anthropic.com 等 5 个主机）", state: "pending" },
          { id: "tls", label: "上游 TLS 握手", state: "pending" },
          { id: "cert", label: "HTTPS 解析证书已被系统信任", state: "pending" },
          { id: "probe", label: "测试请求：Gateway → Anthropic", state: "pending" },
        ];
        const result = (id: string): Pick<CheckItem, "state" | "detail"> => {
          const g = get();
          switch (id) {
            case "listen":
              return g.gateway.status === "running"
                ? {
                    state: "ok",
                    detail: `PID 5012 · 已运行 ${Math.round((Date.now() - g.gateway.startedAt) / 60000)} 分钟`,
                  }
                : {
                    state: "err",
                    detail:
                      g.gateway.status === "stopped" ? "Gateway 已停止（接管关闭）" : "无响应",
                  };
            case "proxy":
              if (g.proxy.status === "conflict")
                return {
                  state: "warn",
                  detail: "Wi‑Fi 的 HTTP/HTTPS 代理为 127.0.0.1:7897（不是 QioQio）",
                };
              if (g.proxy.status !== "active")
                return { state: "warn", detail: "当前未接管，系统代理为原始配置" };
              return { state: "ok", detail: "3 个网络服务均指向 QioQio" };
            case "backup":
              return {
                state: "ok",
                detail: `保存于 ${new Date(g.proxy.backupAt).toLocaleString("zh-CN", { hour12: false })}`,
              };
            case "dns":
              return { state: "ok", detail: "平均 18 ms" };
            case "tls":
              return down.length
                ? { state: "err", detail: `${down.map((d) => d.name).join("、")} 握手超时` }
                : { state: "ok", detail: `${g.providers.length} 个上游正常` };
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
        set({ checks: { running: true, at: Date.now(), items } });
        items.forEach((it, i) => {
          later(
            () =>
              set({
                checks: {
                  ...get().checks,
                  items: get().checks.items.map((x) =>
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
              set({
                checks: {
                  running: !last,
                  at: get().checks.at,
                  items: get().checks.items.map((x) => (x.id === it.id ? { ...x, ...r } : x)),
                },
              });
              if (last) {
                const bad = get().checks.items.filter((x) => x.state !== "ok").length;
                get().toast({
                  tone: bad ? "warn" : "ok",
                  title: bad ? `网络检查完成：${bad} 项需要注意` : "网络检查完成：全部正常",
                });
              }
            },
            i * 420 + 380,
          );
        });
      },
      restoreProxy: () => {
        const s = get();
        set({
          proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
          scenario: s.scenario === "proxy-conflict" ? "normal" : s.scenario,
        });
        set({
          events: [
            {
              id: "e" + Date.now(),
              at: Date.now(),
              level: "ok",
              kind: "repair",
              title: "用户操作：已恢复原始系统代理配置",
            },
            ...get().events,
          ],
        });
        get().toast({
          tone: "ok",
          title: "已恢复原始代理配置",
          detail: "Gateway 仍在运行，CLI Agent 可继续通过环境变量接入",
        });
      },
      retakeProxy: () => {
        set({
          proxy: { ...get().proxy, status: "active", current: takeoverProxy(get().settings.port) },
        });
        get().toast({ tone: "ok", title: "已重新接管系统代理" });
      },
      resolveConflict: (c) => {
        const s = get();
        if (c === "keep-user") {
          set({ proxy: { ...s.proxy, status: "inactive" }, scenario: "normal" });
          get().toast({
            tone: "info",
            title: "已保留你的新代理设置",
            detail: "QioQio 停止接管系统代理；Gateway 仍服务 CLI Agent",
          });
        } else if (c === "retake") {
          const backup = s.proxy.current.map((x) => ({
            ...x,
            bypass: x.bypass.replace(", *.apple.com, localhost …", ""),
          }));
          set({
            proxy: {
              status: "active",
              current: takeoverProxy(s.settings.port),
              backup,
              backupAt: Date.now(),
            },
            scenario: "normal",
          });
          get().toast({
            tone: "ok",
            title: "已基于新设置重新接管",
            detail: "备份已更新为你的新配置，退出时将恢复到它",
          });
        } else {
          set({
            proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
            scenario: "normal",
          });
          get().toast({
            tone: "ok",
            title: "已恢复到旧备份",
            detail: "注意：另一程序的代理设置已被替换",
          });
        }
        set({
          events: [
            {
              id: "e" + Date.now(),
              at: Date.now(),
              level: "ok",
              kind: "repair",
              title: `代理冲突已处理：${c === "keep-user" ? "保留新设置" : c === "retake" ? "基于新设置重新接管" : "恢复旧备份"}`,
            },
            ...get().events,
          ],
        });
      },
      setWindow: (w) => {
        set({ windowState: w, menubarOpen: false });
        if (w === "quit") {
          const s = get();
          set({
            gateway: { ...s.gateway, status: "stopped" },
            proxy: { ...s.proxy, status: "inactive", current: s.proxy.backup },
          });
        }
      },
      setMaximized: (v) => set({ maximized: v }),
      setPalette: (v) => set({ paletteOpen: v }),
      setOnboarding: (v) => set({ onboardingOpen: v }),
      finishOnboarding: () => {
        set({ onboarded: true, onboardingOpen: false });
        if (get().gateway.status !== "running") get().setTakeover(true);
      },
      setPaused: (v) => set({ pausedAt: v ? Date.now() : null }),
      discoverNewAgent: () => {
        if (get().agents.some((a) => a.id === "crush")) {
          get().toast({ tone: "info", title: "Crush 已在 Dock 中" });
          return;
        }
        set({
          agents: [...get().agents, { ...NEW_AGENT_TEMPLATE, lastUsedAt: Date.now() }],
          nextSpawnAt: Date.now() + 600,
        });
        get().toast({
          tone: "info",
          title: "发现新 Agent：Crush",
          detail: "CLI · /opt/homebrew/bin/crush · 正在运行，默认继承全局策略",
          action: { label: "设置策略", run: () => get().selectAgent("crush") },
        });
      },
      resetDemo: () => {
        timers.splice(0).forEach((t) => clearTimeout(t));
        set({ ...initialData(), onboarded: true });
        get().toast({ tone: "info", title: "演示数据已重置" });
      },
      showRule: (id) => set({ page: "routing", focusRuleId: id, inspectorOpen: false }),
      showTraffic: (app) =>
        set({
          page: "traffic",
          trafficTab: "requests",
          trafficApp: app,
          inspectorOpen: false,
          drawerReqId: null,
        }),
      setMenubar: (v) => set({ menubarOpen: v }),
      setAddAgent: (v) => set({ addAgentOpen: v }),
      setEditAgent: (id) => set({ editAgentId: id }),
    }),
    {
      name: "qioqio-prototype-v1",
      storage: createJSONStorage(() => safeStorage),
      partialize: (s) => ({
        rules: s.rules,
        settings: s.settings,
        onboarded: s.onboarded,
        models: s.models,
        endpoints: s.endpoints,
        bypass: s.bypass,
        recentModels: s.recentModels,
        agentPrefs: Object.fromEntries(
          s.agents.map((a) => [
            a.id,
            { pinned: a.pinned, hiddenFromDock: a.hiddenFromDock, name: a.name },
          ]),
        ),
        customAgents: s.agents.filter((a) => a.discovery === "manual" || a.id === "crush"),
      }),
      merge: (persisted, current) => {
        const p = (persisted ?? {}) as Partial<Data> & {
          agentPrefs?: Record<string, Partial<Agent>>;
          customAgents?: Agent[];
        };
        const agents = [
          ...current.agents,
          ...(p.customAgents ?? []).filter((c) => !current.agents.some((a) => a.id === c.id)),
        ].map((a) => ({
          ...a,
          ...(p.agentPrefs?.[a.id] ?? {}),
        }));
        const { agentPrefs: _a, customAgents: _c, ...rest } = p;
        return {
          ...current,
          ...rest,
          agents,
          settings: { ...current.settings, ...(rest.settings ?? {}) },
        };
      },
    },
  ),
);

export function strategyKindLabel(kind: Strategy["kind"]) {
  return STRATEGY_META[kind].label;
}
