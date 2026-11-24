import type { ComponentType } from "react";
import { KeyRound, Server } from "lucide-react";
import AnthropicMono from "@lobehub/icons/es/Anthropic/components/Mono.js";
import AzureColor from "@lobehub/icons/es/Azure/components/Color.js";
import BedrockColor from "@lobehub/icons/es/Bedrock/components/Color.js";
import ClaudeColor from "@lobehub/icons/es/Claude/components/Color.js";
import ClaudeCodeColor from "@lobehub/icons/es/ClaudeCode/components/Color.js";
import ClineMono from "@lobehub/icons/es/Cline/components/Mono.js";
import CodexColor from "@lobehub/icons/es/Codex/components/Color.js";
import CohereColor from "@lobehub/icons/es/Cohere/components/Color.js";
import CursorMono from "@lobehub/icons/es/Cursor/components/Mono.js";
import DeepSeekColor from "@lobehub/icons/es/DeepSeek/components/Color.js";
import DoubaoColor from "@lobehub/icons/es/Doubao/components/Color.js";
import GeminiColor from "@lobehub/icons/es/Gemini/components/Color.js";
import GithubCopilotMono from "@lobehub/icons/es/GithubCopilot/components/Mono.js";
import GrokMono from "@lobehub/icons/es/Grok/components/Mono.js";
import GroqMono from "@lobehub/icons/es/Groq/components/Mono.js";
import HuggingFaceColor from "@lobehub/icons/es/HuggingFace/components/Color.js";
import KimiColor from "@lobehub/icons/es/Kimi/components/Color.js";
import MetaColor from "@lobehub/icons/es/Meta/components/Color.js";
import MistralColor from "@lobehub/icons/es/Mistral/components/Color.js";
import OllamaMono from "@lobehub/icons/es/Ollama/components/Mono.js";
import OpenAIMono from "@lobehub/icons/es/OpenAI/components/Mono.js";
import OpenCodeMono from "@lobehub/icons/es/OpenCode/components/Mono.js";
import OpenRouterColor from "@lobehub/icons/es/OpenRouter/components/Color.js";
import PerplexityColor from "@lobehub/icons/es/Perplexity/components/Color.js";
import QwenColor from "@lobehub/icons/es/Qwen/components/Color.js";
import TraeColor from "@lobehub/icons/es/Trae/components/Color.js";
import VertexAIColor from "@lobehub/icons/es/VertexAI/components/Color.js";
import WindsurfMono from "@lobehub/icons/es/Windsurf/components/Mono.js";
import ZhipuColor from "@lobehub/icons/es/Zhipu/components/Color.js";
import { resolveLobeBrandKey, type LobeBrandKey } from "@/core/brandResolver";
import { cn } from "@/lib/cn";

type LobeIconComp = ComponentType<{ size?: number | string; className?: string }>;

interface LobeBrandSpec {
  Icon: LobeIconComp;
  title: string;
  surfaceClass: string;
}

const COLOR_TILE =
  "bg-white dark:bg-[#1E222B] border border-zinc-200/90 dark:border-white/[0.11] text-zinc-900 dark:text-zinc-100";
const MONO_DARK_TILE =
  "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-900 border border-zinc-900/10 dark:border-white/20";
const MONO_SOFT_TILE =
  "bg-zinc-100/95 text-zinc-900 dark:bg-white/[0.09] dark:text-zinc-100 border border-zinc-200/90 dark:border-white/[0.12]";

export const LOBE_BRAND_REGISTRY: Record<LobeBrandKey, LobeBrandSpec> = {
  openai: { Icon: OpenAIMono, title: "OpenAI / ChatGPT", surfaceClass: MONO_DARK_TILE },
  codex: { Icon: CodexColor, title: "OpenAI Codex", surfaceClass: COLOR_TILE },
  claude: { Icon: ClaudeColor, title: "Claude (Anthropic)", surfaceClass: COLOR_TILE },
  claudecode: { Icon: ClaudeCodeColor, title: "Claude Code", surfaceClass: COLOR_TILE },
  anthropic: { Icon: AnthropicMono, title: "Anthropic", surfaceClass: MONO_SOFT_TILE },
  gemini: { Icon: GeminiColor, title: "Google Gemini", surfaceClass: COLOR_TILE },
  deepseek: { Icon: DeepSeekColor, title: "DeepSeek", surfaceClass: COLOR_TILE },
  doubao: { Icon: DoubaoColor, title: "豆包 (Doubao)", surfaceClass: COLOR_TILE },
  cursor: { Icon: CursorMono, title: "Cursor", surfaceClass: MONO_DARK_TILE },
  opencode: { Icon: OpenCodeMono, title: "OpenCode", surfaceClass: MONO_SOFT_TILE },
  openrouter: { Icon: OpenRouterColor, title: "OpenRouter", surfaceClass: COLOR_TILE },
  copilot: { Icon: GithubCopilotMono, title: "GitHub Copilot", surfaceClass: MONO_SOFT_TILE },
  perplexity: { Icon: PerplexityColor, title: "Perplexity", surfaceClass: COLOR_TILE },
  kimi: { Icon: KimiColor, title: "Kimi (Moonshot)", surfaceClass: COLOR_TILE },
  qwen: { Icon: QwenColor, title: "Qwen (通义千问)", surfaceClass: COLOR_TILE },
  ollama: { Icon: OllamaMono, title: "Ollama", surfaceClass: MONO_SOFT_TILE },
  mistral: { Icon: MistralColor, title: "Mistral AI", surfaceClass: COLOR_TILE },
  grok: { Icon: GrokMono, title: "xAI Grok", surfaceClass: MONO_DARK_TILE },
  zhipu: { Icon: ZhipuColor, title: "Zhipu AI (智谱)", surfaceClass: COLOR_TILE },
  groq: { Icon: GroqMono, title: "Groq", surfaceClass: MONO_SOFT_TILE },
  azure: { Icon: AzureColor, title: "Azure OpenAI", surfaceClass: COLOR_TILE },
  bedrock: { Icon: BedrockColor, title: "AWS Bedrock", surfaceClass: COLOR_TILE },
  vertexai: { Icon: VertexAIColor, title: "Google Vertex AI", surfaceClass: COLOR_TILE },
  windsurf: { Icon: WindsurfMono, title: "Windsurf", surfaceClass: MONO_SOFT_TILE },
  cline: { Icon: ClineMono, title: "Cline", surfaceClass: MONO_SOFT_TILE },
  trae: { Icon: TraeColor, title: "Trae", surfaceClass: COLOR_TILE },
  meta: { Icon: MetaColor, title: "Meta Llama", surfaceClass: COLOR_TILE },
  cohere: { Icon: CohereColor, title: "Cohere", surfaceClass: COLOR_TILE },
  huggingface: { Icon: HuggingFaceColor, title: "Hugging Face", surfaceClass: COLOR_TILE },
};

const GLYPH_DIMS = {
  xs: { sizePx: 18, boxClass: "size-[18px] rounded", iconClass: "size-2.5" },
  sm: { sizePx: 22, boxClass: "size-[22px] rounded-md", iconClass: "size-3" },
  md: { sizePx: 28, boxClass: "size-7 rounded-lg", iconClass: "size-4" },
} as const;

export function LobeBrandBadge({
  brandKey,
  sizePx,
  className,
}: {
  brandKey: LobeBrandKey;
  sizePx: number;
  className?: string;
}) {
  const spec = LOBE_BRAND_REGISTRY[brandKey];
  const Icon = spec.Icon;
  const iconPx = Math.max(11, Math.round(sizePx * 0.62));
  const radiusClass =
    sizePx <= 18 ? "rounded" : sizePx <= 28 ? "rounded-md" : "rounded-xl";

  return (
    <span
      style={{ width: sizePx, height: sizePx }}
      className={cn(
        "inline-flex shrink-0 items-center justify-center select-none",
        radiusClass,
        spec.surfaceClass,
        className,
      )}
      aria-hidden="true"
      title={spec.title}
    >
      <Icon size={iconPx} />
    </span>
  );
}

export function ProviderGlyph({
  brand,
  name,
  baseUrl,
  protocol,
  size = "sm",
  className,
}: {
  brand?: string;
  name?: string;
  baseUrl?: string;
  protocol?: string;
  size?: "xs" | "sm" | "md";
  className?: string;
}) {
  const dims = GLYPH_DIMS[size];
  const explicitBrand = brand ?? (protocol === "anthropic" ? "claude" : undefined);
  const lobeKey = resolveLobeBrandKey({
    brand: explicitBrand,
    name,
    baseUrl,
  });

  if (lobeKey) {
    return <LobeBrandBadge brandKey={lobeKey} sizePx={dims.sizePx} className={className} />;
  }

  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center border border-zinc-300/70 bg-zinc-200/80 text-zinc-600 select-none dark:border-white/[0.1] dark:bg-white/[0.07] dark:text-zinc-300",
        dims.boxClass,
        className,
      )}
      aria-hidden="true"
      title={name || "Provider"}
    >
      <Server className={dims.iconClass} />
    </span>
  );
}

export function ModelGlyph({
  modelId,
  providerBrand,
  providerName,
  providerBaseUrl,
  size = "xs",
  className,
}: {
  modelId: string;
  providerBrand?: string;
  providerName?: string;
  providerBaseUrl?: string;
  size?: "xs" | "sm" | "md";
  className?: string;
}) {
  const dims = GLYPH_DIMS[size];
  const lobeKey =
    resolveLobeBrandKey({ modelId }) ||
    resolveLobeBrandKey({
      brand: providerBrand === "anthropic" ? "claude" : providerBrand,
      name: providerName,
      baseUrl: providerBaseUrl,
    });

  if (lobeKey) {
    return <LobeBrandBadge brandKey={lobeKey} sizePx={dims.sizePx} className={className} />;
  }

  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center border border-zinc-300/70 bg-zinc-200/80 text-zinc-600 select-none dark:border-white/[0.1] dark:bg-white/[0.07] dark:text-zinc-300",
        dims.boxClass,
        className,
      )}
      aria-hidden="true"
      title={modelId}
    >
      <Server className={dims.iconClass} />
    </span>
  );
}

export function SubscriptionGlyph({
  adapterId,
  providerId,
  label,
  size = "sm",
  className,
}: {
  adapterId?: string;
  providerId?: string;
  label?: string;
  size?: "xs" | "sm" | "md";
  className?: string;
}) {
  const dims = GLYPH_DIMS[size];
  const raw = `${adapterId ?? ""} ${providerId ?? ""}`.toLowerCase();
  const mappedBrand: LobeBrandKey | null =
    raw.includes("codex")
      ? "codex"
      : raw.includes("claude")
        ? "claudecode"
        : raw.includes("opencode")
          ? "opencode"
          : raw.includes("gemini")
            ? "gemini"
            : raw.includes("copilot")
              ? "copilot"
              : resolveLobeBrandKey({
                  brand: providerId,
                  name: [adapterId, providerId, label].filter(Boolean).join(" "),
                });

  if (mappedBrand) {
    return <LobeBrandBadge brandKey={mappedBrand} sizePx={dims.sizePx} className={className} />;
  }

  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-center border border-zinc-200 bg-zinc-100 text-zinc-600 select-none dark:border-white/[0.1] dark:bg-white/[0.07] dark:text-zinc-300",
        dims.boxClass,
        className,
      )}
      aria-hidden="true"
      title={label || adapterId || "Subscription"}
    >
      <KeyRound className={dims.iconClass} />
    </span>
  );
}
