import * as React from "react";
import { Info, ArrowUpRight } from "lucide-react";
import type { Agent, Model, Provider, RequestLog, RuleAction, Strategy, StrategyKind } from "@/data/types";
import { cn } from "@/lib/cn";
import { STRATEGY_META, type Caps } from "@/lib/routing";
import { followGlobalLabel } from "./strategyTag";
import { Select, type OptGroup } from "@/components/ui/controls";

export function CapabilityRow(_props: { caps: Caps; size?: "sm" | "xs" }) {
  return null;
}

export function modelGroups(models: Model[], providers: Provider[]): OptGroup[] {
  const vendor = (m: Model) =>
    m.id.startsWith("claude")
      ? "Anthropic"
      : m.id.startsWith("gpt")
        ? "OpenAI"
        : m.id.startsWith("deepseek")
          ? "DeepSeek"
          : m.providers.includes("ollama")
            ? "本机模型"
            : "开放模型";
  const groups: Record<string, OptGroup> = {};
  for (const m of models.filter((x) => x.enabled)) {
    const g = (groups[vendor(m)] ??= { label: vendor(m), options: [] });
    g.options.push({
      value: m.id,
      label: m.label,
      hint: m.alias
        ? `@${m.alias}`
        : m.providers.map((p) => providers.find((x) => x.id === p)?.name.slice(0, 10)).join(" / "),
    });
  }
  return Object.values(groups);
}

export function StrategyPicker({
  value,
  onChange,
  defaultAction,
  models,
  providers,
  allowInherit = true,
  bypass,
  onBypassAlternative,
  recentModel,
  agent,
  requests,
}: {
  value: Strategy;
  onChange: (s: Strategy) => void;
  defaultAction: RuleAction;
  models: Model[];
  providers: Provider[];
  allowInherit?: boolean;
  bypass: { ok: boolean; reason?: string };
  onBypassAlternative?: () => void;
  recentModel?: string;
  agent?: Agent;
  requests?: RequestLog[];
}) {
  const kinds: StrategyKind[] = allowInherit
    ? ["inherit", "route", "keep", "passthrough", "bypass"]
    : ["route", "keep", "passthrough", "bypass"];
  const choose = (k: StrategyKind) => {
    if (k === value.kind) return;
    if (k === "route") {
      const mid = recentModel ?? models.find((x) => x.enabled)?.id ?? models[0]?.id ?? "";
      const m = models.find((x) => x.id === mid);
      onChange({
        kind: "route",
        model: mid,
        provider: m?.providers[0] ?? providers.find((p) => p.enabled)?.id ?? providers[0]?.id ?? "",
      });
    } else onChange({ kind: k } as Strategy);
  };
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    e.preventDefault();
    const enabled = kinds.filter((k) => k !== "bypass" || bypass.ok);
    const i = enabled.indexOf(value.kind);
    const next = enabled[(i + (e.key === "ArrowDown" ? 1 : -1) + enabled.length) % enabled.length];
    choose(next);
    requestAnimationFrame(() =>
      (document.querySelector(`[data-strategy="${next}"]`) as HTMLElement | null)?.focus(),
    );
  };

  return (
    <div role="radiogroup" aria-label="路由策略" className="flex flex-col gap-0.5" onKeyDown={onKey}>
      {kinds.map((k) => {
        const meta = STRATEGY_META[k];
        const selected = value.kind === k;
        const disabled = k === "bypass" && !bypass.ok;
        const followGlobal =
          k === "inherit"
            ? followGlobalLabel(defaultAction, agent, models, providers, requests)
            : null;
        const title = followGlobal ? followGlobal.label : meta.label;
        const desc = followGlobal ? followGlobal.desc : meta.desc;
        return (
          <div
            key={k}
            className={cn(
              "rounded-[8px] transition-colors duration-100",
              selected
                ? "bg-accent-soft shadow-[inset_0_0_0_1px_var(--qq-accent)]"
                : "hover:bg-hover",
              disabled && "hover:bg-transparent",
            )}
          >
            <button
              role="radio"
              aria-checked={selected}
              aria-disabled={disabled}
              data-strategy={k}
              tabIndex={selected ? 0 : -1}
              onClick={() => !disabled && choose(k)}
              className={cn(
                "flex w-full items-start gap-2 px-2.5 py-1.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/50 rounded-[8px]",
                disabled && "opacity-50",
              )}
            >
              <span
                className={cn(
                  "mt-[2px] flex size-[13px] shrink-0 items-center justify-center rounded-full",
                  selected
                    ? "bg-accent"
                    : "bg-surface shadow-[inset_0_0_0_1px_var(--qq-line-strong)] dark:bg-white/5",
                )}
              >
                {selected && <span className="size-[5px] rounded-full bg-white" />}
              </span>
              <span className="min-w-0 flex-1">
                <span className="block text-[12.5px] font-medium text-fg">{title}</span>
                {k === "inherit" && (
                  <span className="mt-0.5 block text-[11px] leading-snug text-fg-2">{desc}</span>
                )}
              </span>
            </button>
            {selected && value.kind === "route" && (
              <RouteFields
                value={value}
                onChange={onChange}
                models={models}
                providers={providers}
              />
            )}
            {disabled && bypass.reason && (
              <div className="flex gap-1.5 px-2.5 pb-1.5 pl-[30px] text-[11px] leading-snug text-fg-2">
                <Info className="mt-px size-3 shrink-0 text-fg-3" />
                <span>
                  {bypass.reason}{" "}
                  {onBypassAlternative && (
                    <>
                      <button
                        className="font-medium text-accent-fg hover:underline"
                        onClick={() => choose("passthrough")}
                      >
                        改用透传
                      </button>{" "}
                      ·{" "}
                      <button
                        className="inline-flex items-center font-medium text-accent-fg hover:underline"
                        onClick={onBypassAlternative}
                      >
                        按域名绕过 <ArrowUpRight className="size-3" />
                      </button>
                    </>
                  )}
                </span>
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}

function RouteFields({
  value,
  onChange,
  models,
  providers,
}: {
  value: Extract<Strategy, { kind: "route" }>;
  onChange: (s: Strategy) => void;
  models: Model[];
  providers: Provider[];
}) {
  const model = models.find((m) => m.id === value.model);
  const serving = (model?.providers ?? [])
    .map((id) => providers.find((p) => p.id === id))
    .filter(Boolean) as Provider[];
  const fallbacks = serving.filter((p) => p.id !== value.provider);
  return (
    <div className="grid grid-cols-[64px_1fr] items-center gap-x-2 gap-y-1.5 px-2.5 pt-0.5 pb-2.5 pl-[34px] text-[12px]">
      <label className="text-fg-2">目标模型</label>
      <Select
        ariaLabel="目标模型"
        value={value.model}
        groups={modelGroups(models, providers)}
        onChange={(mid) => {
          const m = models.find((x) => x.id === mid)!;
          const provider = m.providers.includes(value.provider) ? value.provider : m.providers[0];
          const fb =
            value.fallbackProvider &&
            m.providers.includes(value.fallbackProvider) &&
            value.fallbackProvider !== provider
              ? value.fallbackProvider
              : undefined;
          onChange({ kind: "route", model: mid, provider, fallbackProvider: fb });
        }}
        className="w-full"
      />
      <label className="text-fg-2">Provider</label>
      <Select
        ariaLabel="Provider"
        value={value.provider}
        options={serving.map((p) => ({
          value: p.id,
          label: p.name,
          hint: p.health === "down" ? "异常" : `${p.p50} ms`,
        }))}
        onChange={(pid) =>
          onChange({
            ...value,
            provider: pid,
            fallbackProvider: value.fallbackProvider === pid ? undefined : value.fallbackProvider,
          })
        }
        className="w-full"
      />
      {fallbacks.length > 0 && (
        <>
          <label className="text-fg-2">备用</label>
          <Select
            ariaLabel="备用 Provider"
            value={value.fallbackProvider ?? "__none"}
            options={[
              { value: "__none", label: "无" },
              ...fallbacks.map((p) => ({ value: p.id, label: p.name })),
            ]}
            onChange={(pid) =>
              onChange({ ...value, fallbackProvider: pid === "__none" ? undefined : pid })
            }
            className="w-full"
          />
        </>
      )}
    </div>
  );
}
