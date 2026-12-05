import type { Agent, Model, Provider, RequestLog, Rule, RuleAction, Settings } from "@/data/types";
import { isPassthroughRequest } from "@/core/requestFilters";
import {
  actionLabel,
  agentAccess,
  effectiveAction,
  shortModel,
  STRATEGY_META,
} from "@/lib/routing";
import type { Tone } from "@/components/ui/controls";

export type ResolvedNativeModel = {
  model: string;
  source: "observed" | "local_config";
};

function latestObservedModelFromRequests(
  agentId: string,
  requests?: RequestLog[],
): { model: string; ts: number } | null {
  if (!requests?.length) return null;
  let best: { model: string; ts: number } | null = null;
  for (const r of requests) {
    if (r.app !== agentId || isPassthroughRequest(r)) continue;
    const model = r.actualModel?.trim() || r.originalModel?.trim();
    if (!model) continue;
    if (!best || r.ts > best.ts) {
      best = { model, ts: r.ts };
    }
  }
  return best;
}

/**
 * 解析 Agent 当前真实使用的原生/实测模型：
 * 优先取比后台采样更新的实时非透传请求，其次使用后台综合规则/配置给出的非改写模型。
 */
export function resolveAgentNativeModel(
  agent: Agent,
  requests?: RequestLog[],
): ResolvedNativeModel | null {
  if (agent.kind === "web") {
    return null;
  }
  const latestReq = latestObservedModelFromRequests(agent.id, requests);
  if (latestReq && latestReq.ts > (agent.lastUsedAt ?? 0)) {
    return { model: latestReq.model, source: "observed" };
  }
  if (
    agent.currentModel?.trim() &&
    agent.currentModelSource !== "route_rule" &&
    agent.currentModelSource !== "default_rule"
  ) {
    return {
      model: agent.currentModel.trim(),
      source: agent.currentModelSource === "observed" ? "observed" : "local_config",
    };
  }
  if (latestReq) {
    return { model: latestReq.model, source: "observed" };
  }
  const fallback = agent.nativeModels?.[agent.nativeModels.length - 1]?.trim();
  if (fallback) {
    return { model: fallback, source: "observed" };
  }
  return null;
}

/**
 * 生成“跟随全局规则”选项的具体语义文案，明确指出实际使用的模型或动作。
 */
export function followGlobalLabel(
  defaultAction: RuleAction,
  agent: Agent | undefined,
  models: Model[],
  providers: Provider[],
  requests?: RequestLog[],
): { label: string; desc: string } {
  switch (defaultAction.kind) {
    case "route":
      return {
        label: `跟随全局 · ${shortModel(defaultAction.model, models)}`,
        desc: `全局规则指定：${actionLabel(defaultAction, models, providers)}`,
      };
    case "keep": {
      const m = agent ? resolveAgentNativeModel(agent, requests) : null;
      if (m) {
        return {
          label: `使用原模型 · ${shortModel(m.model, models)}`,
          desc: `保持原模型 · 当前 ${m.model}`,
        };
      }
      return {
        label: "跟随全局 · 保持原模型",
        desc: "按 Agent 自身配置的模型请求",
      };
    }
    case "passthrough":
      return {
        label: "跟随全局 · 透传",
        desc: "全局规则透传，不解密不改写",
      };
    case "bypass":
      return {
        label: "跟随全局 · 绕过 Gateway",
        desc: "全局规则绕过 Gateway",
      };
  }
}

export function strategyTag(
  agent: Agent,
  rules: Rule[],
  models: Model[],
  settings: Settings,
  requests?: RequestLog[],
): { text: string; tone: Tone | "plain"; title: string } {
  if (agent.kind === "web") {
    return {
      text: "原站模型",
      tone: "off",
      title: "网页版站点使用原站模型，不支持切换模型",
    };
  }
  const noProxySuffix =
    agent.kind !== "unknown" && agentAccess(agent, settings) === "none"
      ? "（当前未经过系统代理）"
      : "";
  const eff = effectiveAction(agent, rules);
  switch (eff.kind) {
    case "route":
      return {
        text: `→ ${shortModel(eff.model, models)}`,
        tone: "info",
        title: `指定模型 ${eff.model}${noProxySuffix}`,
      };
    case "keep": {
      const m = resolveAgentNativeModel(agent, requests);
      if (m) {
        const src = m.source === "local_config" ? "本机配置" : "最近请求实测";
        return {
          text: shortModel(m.model, models),
          tone: "plain",
          title: `当前模型：${m.model}（${src}）${noProxySuffix}`,
        };
      }
      return {
        text: "未检测到模型",
        tone: "off",
        title: `保持原模型，暂未从本机配置或请求中检测到模型${noProxySuffix}`,
      };
    }
    case "passthrough":
      return {
        text: STRATEGY_META.passthrough.label,
        tone: "violet",
        title: `透传：不解密，不改写${noProxySuffix}`,
      };
    case "bypass": {
      const m = resolveAgentNativeModel(agent, requests);
      if (m) {
        return {
          text: `${shortModel(m.model, models)} · 已绕过`,
          tone: "warn",
          title: `已绕过 Gateway（当前模型：${m.model}）${noProxySuffix}`,
        };
      }
      return {
        text: "已绕过",
        tone: "warn",
        title: `绕过 Gateway${noProxySuffix}`,
      };
    }
  }
}
