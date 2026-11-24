import type { Agent, GatewayHookSpec, Model, Provider, Rule, RuleAction } from "@/data/types";
import type { IngressState, RuntimeStatus } from "@/lib/api/schema";
import type { ConnectionState } from "@/store/useQio";

export type TrayAnimationMode = "active" | "sleeping" | "alert" | "connecting";

export type GlobalTrafficPolicy = "normal_routing" | "llm_passthrough" | "full_bypass";

export type MenuBarIconState =
  | "gateway_ok_proxy_on"
  | "gateway_ok_proxy_off"
  | "network_issue"
  | "daemon_offline"
  | "transitioning";

export type MenuBarTone = "emerald" | "amber" | "red" | "zinc";

export interface MenuBarIncident {
  severity: "warning" | "error";
  title: string;
  detail: string;
  canIndependentRestore: boolean;
  isOffline: boolean;
}

export interface MenuBarRuntimeSnapshot {
  iconState: MenuBarIconState;
  compactStatusSummary: string;
  compactStatusTone: MenuBarTone;
  tooltip: string;
  trafficPolicy: GlobalTrafficPolicy;
  trafficPolicyLabel: string;
  proxyTakenOver: boolean;
  activeAgentsCount: number;
  totalAgentsCount: number;
  incident: MenuBarIncident | null;
}

export interface MenuBarDerivationInput {
  connection: ConnectionState;
  gateway: { status: "running" | "starting" | "unresponsive" | "stopped"; step?: string };
  proxy: { status: "active" | "inactive" | "conflict" | "temp-restored"; backupAt?: number };
  runtime: RuntimeStatus | null;
  providers: Provider[];
  agents: Agent[];
  rules: Rule[];
  models?: Model[];
  hooks?: GatewayHookSpec[];
}

export interface TrayModeDerivationInput {
  connection: ConnectionState;
  gateway: { status: "running" | "starting" | "unresponsive" | "stopped"; step?: string };
  proxy: { status: "active" | "inactive" | "conflict" | "temp-restored"; backupAt?: number };
  runtime: RuntimeStatus | null;
  rules: Pick<Rule, "origin" | "action">[];
  ingress?: IngressState[];
  agents: Agent[];
  reconnecting?: boolean;
}

/**
 * 推导原生菜单栏托盘动画主状态（connecting > alert > sleeping > active）：
 * - 连接中（Connecting）：初始化代理、正在重连或临时恢复系统中；
 * - 警觉（Alert）：Daemon 离线、Gateway/Frontend/MITM 不可用、代理冲突/被外部篡改、上游或外网不可达
 *   （普通 HTTP 404/500 或单个供应商超时不触发 Alert，避免误报）；
 * - 休眠（Sleeping）：Gateway 停止、全绕过策略、或全部接管/接入入口均已停用的待机态；
 * - 活跃（Active）：捕获/接管服务正常待命中（即使当前 0 流量也保持睁眼与自然眨眼）。
 */
export function deriveTrayMode(input: TrayModeDerivationInput): TrayAnimationMode {
  const { connection, gateway, proxy, runtime, rules, ingress, agents, reconnecting } = input;

  if (
    reconnecting ||
    connection === "connecting" ||
    connection === "reconnecting" ||
    gateway.status === "starting" ||
    proxy.status === "temp-restored" ||
    runtime?.phase === "applied"
  ) {
    return "connecting";
  }

  if (
    connection === "offline" ||
    gateway.status === "unresponsive" ||
    runtime?.gateway.state === "down" ||
    runtime?.frontend.state === "down" ||
    runtime?.mitm.state === "down" ||
    proxy.status === "conflict" ||
    Boolean(runtime?.systemProxy.externalChange) ||
    runtime?.phase === "external_change" ||
    runtime?.phase === "failed" ||
    runtime?.upstream.state === "down" ||
    runtime?.internet.state === "down"
  ) {
    return "alert";
  }

  const trafficPolicy = trafficPolicyFromDefaultRule(rules);
  const proxyTakenOver = proxy.status === "active";
  const hasActiveIngress =
    (ingress ?? []).some((i) => i.active || i.enabled) || agents.some((a) => a.running);

  if (
    gateway.status === "stopped" ||
    runtime?.phase === "stopped" ||
    runtime?.phase === "stopping" ||
    trafficPolicy === "full_bypass" ||
    (!proxyTakenOver && !hasActiveIngress)
  ) {
    return "sleeping";
  }

  return "active";
}

export function trafficPolicyFromDefaultRule(rules: Pick<Rule, "origin" | "action">[]): GlobalTrafficPolicy {
  const def = rules.find((r) => r.origin === "default");
  if (!def) return "normal_routing";
  if (def.action.kind === "bypass") return "full_bypass";
  if (def.action.kind === "passthrough") return "llm_passthrough";
  return "normal_routing";
}

export function defaultActionForTrafficPolicy(policy: GlobalTrafficPolicy): RuleAction {
  switch (policy) {
    case "llm_passthrough":
      return { kind: "passthrough" };
    case "full_bypass":
      return { kind: "bypass" };
    case "normal_routing":
    default:
      return { kind: "keep" };
  }
}

export function trafficPolicyLabel(policy: GlobalTrafficPolicy): string {
  switch (policy) {
    case "normal_routing":
      return "正常路由";
    case "llm_passthrough":
      return "LLM 流量直通";
    case "full_bypass":
      return "完全绕过";
  }
}

export function deriveMenuBarSnapshot(input: MenuBarDerivationInput): MenuBarRuntimeSnapshot {
  const { connection, gateway, proxy, runtime, providers, agents, rules } = input;

  const trafficPolicy = trafficPolicyFromDefaultRule(rules);
  const policyLabel = trafficPolicyLabel(trafficPolicy);
  const proxyTakenOver = proxy.status === "active" || proxy.status === "conflict";
  const activeAgentsCount = agents.filter((a) => a.running).length;
  const totalAgentsCount = agents.length;

  const isTransitioning =
    connection === "connecting" ||
    connection === "reconnecting" ||
    gateway.status === "starting" ||
    proxy.status === "temp-restored";

  const isOffline =
    connection === "offline" || (connection !== "open" && !runtime && gateway.status === "stopped");

  const internetDown = runtime?.internet.state === "down";
  const upstreamDown = runtime?.upstream.state === "down";
  const proxyConflict =
    proxy.status === "conflict" || Boolean(runtime?.systemProxy.externalChange);
  const gatewayUnresponsive =
    gateway.status === "unresponsive" || runtime?.gateway.state === "down";
  const downProviders = providers.filter((p) => p.enabled && p.health === "down");
  const hasDegraded =
    runtime?.gateway.state === "degraded" ||
    runtime?.upstream.state === "degraded" ||
    runtime?.internet.state === "degraded";

  const hasAnomaly =
    internetDown ||
    upstreamDown ||
    proxyConflict ||
    gatewayUnresponsive ||
    downProviders.length > 0 ||
    hasDegraded;

  let iconState: MenuBarIconState;
  let compactStatusSummary: string;
  let compactStatusTone: MenuBarTone;
  let incident: MenuBarIncident | null = null;

  if (isTransitioning) {
    iconState = "transitioning";
    compactStatusSummary =
      proxy.status === "temp-restored"
        ? "正在恢复系统代理..."
        : connection === "reconnecting"
          ? "正在重新连接..."
          : "正在启动...";
    compactStatusTone = "amber";
  } else if (isOffline || gateway.status === "stopped") {
    iconState = "daemon_offline";
    compactStatusSummary = gateway.status === "stopped" && connection === "open"
      ? "Gateway 已停止"
      : "Daemon 已离线";
    compactStatusTone = "zinc";
    incident = {
      severity: "error",
      title: gateway.status === "stopped" && connection === "open" ? "Gateway 未运行" : "Daemon 未连接",
      detail: "后台服务当前不可达，点击重新连接或在必要时恢复系统代理。",
      canIndependentRestore: proxyTakenOver,
      isOffline: true,
    };
  } else if (hasAnomaly) {
    iconState = "network_issue";
    const severe = internetDown || upstreamDown || gatewayUnresponsive;
    compactStatusTone = severe ? "red" : "amber";
    if (proxyConflict) {
      compactStatusSummary = "异常 · 代理被外部修改";
      incident = {
        severity: "warning",
        title: "系统代理冲突",
        detail: "系统代理配置已被其他程序改动，可立即恢复原始代理或检测网络。",
        canIndependentRestore: true,
        isOffline: false,
      };
    } else if (internetDown) {
      compactStatusSummary = "异常 · Internet 不可达";
      incident = {
        severity: "error",
        title: "Internet 连接中断",
        detail: "无法访问外部网络，请检测网络链路或临时恢复系统代理。",
        canIndependentRestore: proxyTakenOver,
        isOffline: false,
      };
    } else if (upstreamDown) {
      compactStatusSummary = "异常 · 上游不可达";
      incident = {
        severity: "error",
        title: "上游代理不可达",
        detail: runtime?.upstream.url
          ? `无法连接上游 ${runtime.upstream.url}，请检查上游代理状态。`
          : "配置的上游代理不可达，请运行网络诊断。",
        canIndependentRestore: proxyTakenOver,
        isOffline: false,
      };
    } else if (gatewayUnresponsive) {
      compactStatusSummary = "异常 · Gateway 无响应";
      incident = {
        severity: "error",
        title: "Gateway 组件无响应",
        detail: "本地网关健康检查失败，可检测网络或恢复系统代理以避免断网。",
        canIndependentRestore: proxyTakenOver,
        isOffline: false,
      };
    } else if (downProviders.length > 0) {
      compactStatusSummary = "异常 · 供应商超时";
      incident = {
        severity: "warning",
        title: `${downProviders[0].name} 连接异常`,
        detail:
          downProviders.length > 1
            ? `${downProviders.map((d) => d.name).join("、")} 等 ${downProviders.length} 个供应商不可达。`
            : `${downProviders[0].name} 健康检查失败，可检测网络状态。`,
        canIndependentRestore: proxyTakenOver,
        isOffline: false,
      };
    } else {
      compactStatusSummary = "运行降级 · 网络异常";
      incident = {
        severity: "warning",
        title: "网络链路降级",
        detail: "部分路由或上游健康质量下降，建议运行网络诊断确认。",
        canIndependentRestore: proxyTakenOver,
        isOffline: false,
      };
    }
  } else {
    iconState = proxyTakenOver ? "gateway_ok_proxy_on" : "gateway_ok_proxy_off";
    compactStatusSummary = "运行中 · 网络正常";
    compactStatusTone = "emerald";
  }

  const tooltip = `QioQio — ${compactStatusSummary}\n系统代理: ${proxyTakenOver ? "已接管" : "未接管"} · 策略: ${policyLabel}\n活跃 Agent: ${activeAgentsCount}/${totalAgentsCount}`;

  return {
    iconState,
    compactStatusSummary,
    compactStatusTone,
    tooltip,
    trafficPolicy,
    trafficPolicyLabel: policyLabel,
    proxyTakenOver,
    activeAgentsCount,
    totalAgentsCount,
    incident,
  };
}
