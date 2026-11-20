import type { Agent, Model, Rule, Settings } from "@/data/types";
import { agentAccess, agentStrategy, defaultRule, shortModel, STRATEGY_META } from "@/lib/routing";
import type { Tone } from "@/components/ui/controls";

export function strategyTag(
  agent: Agent,
  rules: Rule[],
  models: Model[],
  settings: Settings,
): { text: string; tone: Tone | "plain"; title: string } {
  if (agent.kind !== "unknown" && agentAccess(agent, settings) === "none")
    return { text: "未接入", tone: "off", title: "仅 CLI 模式下，应用流量不经过 QioQio" };
  const s = agentStrategy(agent.id, rules);
  switch (s.kind) {
    case "inherit": {
      const d = defaultRule(rules).action;
      const dl =
        d.kind === "route" ? "→ " + shortModel(d.model, models) : STRATEGY_META[d.kind].label;
      return { text: "继承默认", tone: "plain", title: `继承默认策略（当前：${dl}）` };
    }
    case "route":
      return {
        text: "→ " + shortModel(s.model, models),
        tone: "info",
        title: `指定模型 ${s.model}`,
      };
    case "keep":
      return { text: "保持原模型", tone: "neutral", title: "保持原模型" };
    case "passthrough":
      return { text: "透传", tone: "violet", title: "透传：不解密，不改写" };
    case "bypass":
      return { text: "已绕过", tone: "warn", title: "绕过 Gateway" };
  }
}
