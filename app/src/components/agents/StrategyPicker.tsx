import * as React from "react";
import { ArrowRightLeft, Network, ScanText, Info, ArrowUpRight } from "lucide-react";
import type { Agent, Model, Provider, RuleAction, Strategy, StrategyKind } from "@/data/types";
import { cn } from "@/lib/cn";
import { STRATEGY_META, actionLabel, capsFor, type Caps } from "@/lib/routing";
import { Select, Tip, type OptGroup } from "@/components/ui/controls";

export function CapabilityRow({ caps, size = "sm" }: { caps: Caps; size?: "sm" | "xs" }) {
  const items: { on: boolean | null; icon: React.ReactNode; label: string }[] = [
    { on: caps.gateway, icon: <Network />, label: "经过 Gateway" },
    { on: caps.parse, icon: <ScanText />, label: "解析请求（模型 / Token）" },
    { on: caps.rewrite, icon: <ArrowRightLeft />, label: "改写模型 / Provider" },
  ];
  return (
    <span className="inline-flex items-center gap-[3px]">
      {items.map((it) => (
        <Tip key={it.label} content={`${it.label}：${it.on ? "是" : "否"}`}>
          <span
            aria-label={`${it.label}：${it.on ? "是" : "否"}`}
            className={cn(
              "flex items-center justify-center rounded-[4px] [&_svg]:size-[11px]",
              size === "sm" ? "size-[18px]" : "size-[16px]",
              it.on ? "bg-accent-soft text-accent-fg" : "text-fg-3 opacity-50 [&_svg]:opacity-60",
              it.on === false &&
                "relative after:absolute after:h-px after:w-[13px] after:rotate-[-40deg] after:bg-current",
            )}
          >
            {it.icon}
          </span>
        </Tip>
      ))}
    </span>
  );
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
    <div role="radiogroup" aria-label="路由策略" className="flex flex-col gap-1" onKeyDown={onKey}>
      {kinds.map((k) => {
        const meta = STRATEGY_META[k];
        const selected = value.kind === k;
        const disabled = k === "bypass" && !bypass.ok;
        const desc =
          k === "inherit"
            ? `当前默认：${actionLabel(defaultAction, models, providers)}`
            : meta.desc;
        return (
          <div
            key={k}
            className={cn(
              "rounded-[9px] transition-colors duration-100",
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
                "flex w-full items-start gap-2.5 px-2.5 py-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/50 rounded-[9px]",
                disabled && "opacity-50",
              )}
            >
              <span
                className={cn(
                  "mt-[2px] flex size-[14px] shrink-0 items-center justify-center rounded-full",
                  selected
                    ? "bg-accent"
                    : "bg-surface shadow-[inset_0_0_0_1px_var(--qq-line-strong)] dark:bg-white/5",
                )}
              >
                {selected && <span className="size-[5px] rounded-full bg-white" />}
              </span>
              <span className="min-w-0 flex-1">
                <span className="block text-[13px] font-medium text-fg">{meta.label}</span>
                <span className="mt-0.5 block text-[11.5px] leading-snug text-fg-2">{desc}</span>
              </span>
              <CapabilityRow caps={capsFor({ kind: k } as Strategy, defaultAction)} size="xs" />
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
              <div className="flex gap-1.5 px-2.5 pb-2 pl-[34px] text-[11.5px] leading-snug text-fg-2">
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
  const prov = providers.find((p) => p.id === value.provider);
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
      <label className="text-fg-2">备用</label>
      <Select
        ariaLabel="备用 Provider"
        value={value.fallbackProvider ?? "__none"}
        options={[
          { value: "__none", label: "无" },
          ...fallbacks.map((p) => ({ value: p.id, label: p.name, hint: "上游失败时" })),
        ]}
        onChange={(pid) =>
          onChange({ ...value, fallbackProvider: pid === "__none" ? undefined : pid })
        }
        className="w-full"
        disabled={!fallbacks.length}
      />
      <span />
      <p className="text-[11px] leading-snug text-fg-3">
        仅改写可解析的兼容请求（
        {prov ? (prov.protocol === "anthropic" ? "Anthropic Messages" : "OpenAI 兼容") : ""} ↔
        跨协议自动转换）。无法解析的流量按透传处理。
      </p>
    </div>
  );
}
