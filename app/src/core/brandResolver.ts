export type LobeBrandKey =
  | "openai"
  | "codex"
  | "claude"
  | "claudecode"
  | "anthropic"
  | "gemini"
  | "deepseek"
  | "doubao"
  | "cursor"
  | "opencode"
  | "openrouter"
  | "copilot"
  | "perplexity"
  | "kimi"
  | "qwen"
  | "ollama"
  | "mistral"
  | "grok"
  | "zhipu"
  | "groq"
  | "azure"
  | "bedrock"
  | "vertexai"
  | "windsurf"
  | "cline"
  | "trae"
  | "meta"
  | "cohere"
  | "huggingface";

export interface BrandLookupInput {
  brand?: string;
  name?: string;
  domainHint?: string;
  modelId?: string;
  baseUrl?: string;
}

/**
 * Pure brand resolver mapping agent brands, provider names/URLs, Web domains,
 * and model IDs onto canonical @lobehub/icons keys.
 */
export function resolveLobeBrandKey(input: BrandLookupInput): LobeBrandKey | null {
  const brand = (input.brand || "").trim().toLowerCase();
  const hay = [input.name, input.domainHint, input.modelId, input.baseUrl]
    .filter(Boolean)
    .join(" ")
    .toLowerCase();

  // 1. Specific coding-agent / client matches take priority when clearly identified
  if (
    brand === "claude-code" ||
    brand === "claudecode" ||
    hay.includes("claude code") ||
    hay.includes("claudecode")
  ) {
    return "claudecode";
  }
  if (brand === "codex" || hay.includes("codex")) {
    return "codex";
  }
  if (brand === "opencode" || hay.includes("opencode")) {
    return "opencode";
  }
  if (brand === "cursor" || hay.includes("cursor")) {
    return "cursor";
  }
  if (brand === "windsurf" || hay.includes("windsurf") || hay.includes("codeium")) {
    return "windsurf";
  }
  if (brand === "cline" || /\bcline\b/.test(hay)) {
    return "cline";
  }
  if (brand === "trae" || /\btrae\b/.test(hay)) {
    return "trae";
  }
  if (brand === "copilot" || hay.includes("copilot")) {
    return "copilot";
  }

  // 2. Explicit brand tokens
  if (brand === "deepseek" || brand === "deepseek-web" || brand === "deepseek_web") {
    return "deepseek";
  }
  if (brand === "doubao" || brand === "doubao-web" || brand === "doubao_web") {
    return "doubao";
  }
  if (brand === "chatgpt" || brand === "chatgpt-web" || brand === "chatgpt_web" || brand === "openai") {
    return "openai";
  }
  if (brand === "claude" || brand === "claude-web" || brand === "claude_web") return "claude";
  if (brand === "anthropic") return "anthropic";
  if (brand === "gemini" || brand === "gemini-cli" || brand === "gemini-web" || brand === "gemini_web") {
    return "gemini";
  }
  if (brand === "openrouter") return "openrouter";

  // 3. Domain, URL, model ID, or provider name heuristics (covers custom providers & Web agents)
  if (hay.includes("deepseek")) return "deepseek";
  if (
    hay.includes("doubao") ||
    hay.includes("豆包") ||
    hay.includes("volces.com") ||
    hay.includes("bytedance")
  ) {
    return "doubao";
  }
  if (hay.includes("perplexity")) return "perplexity";
  if (hay.includes("kimi") || hay.includes("moonshot")) return "kimi";
  if (hay.includes("qwen") || hay.includes("dashscope") || hay.includes("通义")) return "qwen";
  if (hay.includes("openrouter")) return "openrouter";
  if (hay.includes("claude")) return "claude";
  if (hay.includes("anthropic")) return "anthropic";
  if (hay.includes("vertexai") || hay.includes("aiplatform.googleapis")) return "vertexai";
  if (
    hay.includes("gemini") ||
    hay.includes("generativelanguage.googleapis") ||
    hay.includes("aistudio.google")
  ) {
    return "gemini";
  }
  if (hay.includes("azure") || hay.includes("openai.azure.com")) return "azure";
  if (hay.includes("bedrock") || hay.includes("amazonaws.com")) return "bedrock";
  if (hay.includes("ollama") || hay.includes(":11434")) return "ollama";
  if (hay.includes("groq")) return "groq";
  if (hay.includes("grok") || hay.includes("x.ai")) return "grok";
  if (hay.includes("mistral") || hay.includes("codestral") || hay.includes("pixtral")) {
    return "mistral";
  }
  if (hay.includes("zhipu") || hay.includes("bigmodel.cn") || /\bglm[-_0-9]/.test(hay)) {
    return "zhipu";
  }
  if (hay.includes("llama") || hay.includes("meta-llama")) return "meta";
  if (hay.includes("cohere") || hay.includes("command-r")) return "cohere";
  if (hay.includes("huggingface") || hay.includes("hf.co")) return "huggingface";
  if (
    hay.includes("openai") ||
    hay.includes("chatgpt") ||
    /(^|[\s/:_-])(gpt-|o1|o3|o4)/.test(hay)
  ) {
    return "openai";
  }

  return null;
}
