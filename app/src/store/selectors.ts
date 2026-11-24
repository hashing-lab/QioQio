import type { Agent, RequestLog } from "@/data/types";
import type { Store } from "./useQio";
import { UNKNOWN_ID } from "@/lib/routing";
import type { Tone } from "@/components/ui/controls";

export const UNKNOWN_AGENT: Agent = {
  id: UNKNOWN_ID,
  name: "未知来源",
  kind: "unknown",
  discovery: "unattributed",
  path: "无法可靠关联到具体应用的请求",
  access: "system-proxy",
  running: false,
  pids: [],
  attribution: "unknown",
  attributionMethod: "无可靠信号",
  pinned: false,
  hiddenFromDock: false,
  endpoint: "",
  apiPath: "",
  nativeModels: [],
  weight: 0,
  ingressSources: [],
};

export type Traffic = { last60s: number; lastHour: number; lastAt?: number; streaming: number };

export function trafficOf(id: string, requests: RequestLog[], now: number): Traffic {
  let last60s = 0;
  let lastHour = 0;
  let streaming = 0;
  let lastAt: number | undefined;
  for (const r of requests) {
    if (r.app !== id) continue;
    if (lastAt === undefined) lastAt = r.ts;
    if (r.status === "streaming") streaming++;
    const age = now - r.ts;
    if (age <= 60_000) last60s++;
    if (age <= 3_600_000) lastHour++;
    else break;
  }
  return { last60s, lastHour, lastAt, streaming };
}

export function getAgent(s: Pick<Store, "agents">, id: string): Agent | undefined {
  return id === UNKNOWN_ID ? UNKNOWN_AGENT : s.agents.find((a) => a.id === id);
}

/** Dock ordering: pinned → active (running + observed requests in 5 min) → others (running, recency, discovered). */
export function dockGroups(agents: Agent[], requests: RequestLog[], now: number) {
  const visible = agents.filter((a) => !a.hiddenFromDock);
  const active = (a: Agent) =>
    a.running && (trafficOf(a.id, requests, now).lastAt ?? 0) > now - 5 * 60_000;
  const score = (a: Agent) => (active(a) ? 3e13 : 0) + (a.running ? 2e13 : 0) + (a.lastUsedAt ?? 0);
  const sorted = [...visible].sort((a, b) => score(b) - score(a));
  return {
    pinned: sorted.filter((a) => a.pinned),
    active: sorted.filter((a) => !a.pinned && active(a)),
    others: sorted.filter((a) => !a.pinned && !active(a)),
  };
}

export type Status = { tone: Tone; label: string; detail: string };

/**
 * 三个状态胶囊（ARCH §8「分别显示」）：数据来自 RuntimeStatus 分项健康，
 * 不再共用一个「端口」，也不在前端推断健康（GatewayStatus 的 gateway 与 frontend 分开）。
 */
export function gatewayStatus(s: Store): Status {
  switch (s.gateway.status) {
    case "running":
      return { tone: "ok", label: "运行中", detail: `127.0.0.1:${s.settings.ports.gateway}` };
    case "starting":
      return { tone: "info", label: "启动中", detail: s.gateway.step ?? "" };
    case "unresponsive":
      return { tone: "err", label: "无响应", detail: s.gateway.step ?? "" };
    default:
      return { tone: "neutral", label: "已停止", detail: "未处理任何流量" };
  }
}

export function proxyStatus(s: Store): Status {
  const rt = s.runtime;
  const services = rt?.systemProxy.services ?? [];
  switch (s.proxy.status) {
    case "active":
      return {
        tone: "ok",
        label: "已接管",
        detail: services.length ? services.slice(0, 3).join(" · ") : "系统代理指向 QioQio",
      };
    case "conflict":
      return {
        tone: "warn",
        label: "被外部修改",
        detail: rt?.systemProxy.externalChange ? "等待用户确认" : "与期望配置不一致",
      };
    case "temp-restored":
      return { tone: "warn", label: "已临时恢复", detail: "自动修复中" };
    default:
      return { tone: "neutral", label: "未接管", detail: "原始配置" };
  }
}

/** 网络 = 上游（Clash/直连）+ Internet，两个分项独立判定（RuntimeStatus.upstream/internet）。 */
export function networkStatus(s: Store): Status {
  const rt = s.runtime;
  if (rt?.internet.state === "down") return { tone: "err", label: "中断", detail: "Internet 不可达" };
  if (rt?.upstream.state === "down")
    return { tone: "err", label: "中断", detail: `上游不可达${rt.upstream.url ? `（${rt.upstream.url}）` : ""}` };
  const down = s.providers.filter((p) => p.enabled && p.health === "down");
  const total = s.providers.filter((p) => p.enabled).length;
  if (down.length)
    return { tone: "warn", label: "降级", detail: `${down.map((d) => d.name).join("、")} 超时` };
  if (rt?.upstream.state === "degraded" || rt?.internet.state === "degraded")
    return { tone: "warn", label: "降级", detail: "上游或网络质量下降" };
  if (rt?.upstream.state === "disabled")
    return {
      tone: "ok",
      label: "直连",
      detail: total > 0 ? `直连互联网 · 上游 Provider ${total - down.length}/${total} 健康` : "直连互联网（未启用上游代理）",
    };
  if (rt && total > 0)
    return { tone: "ok", label: "正常", detail: `上游 ${total - down.length}/${total} 健康` };
  if (rt) return { tone: "ok", label: "正常", detail: "上游链路健康" };
  return { tone: "neutral", label: "未连接", detail: "后台服务未连接" };
}

export function hasIncident(s: Store) {
  return (
    s.proxy.status === "conflict" ||
    s.gateway.status === "unresponsive" ||
    s.proxy.status === "temp-restored" ||
    s.runtime?.internet.state === "down" ||
    s.runtime?.upstream.state === "down" ||
    s.providers.some((p) => p.health === "down")
  );
}
