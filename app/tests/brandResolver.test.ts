import { describe, expect, test } from "bun:test";
import { resolveLobeBrandKey } from "@/core/brandResolver";

describe("resolveLobeBrandKey", () => {
  test("maps coding agents to dedicated @lobehub/icons keys", () => {
    expect(resolveLobeBrandKey({ brand: "claude", name: "Claude Code" })).toBe("claudecode");
    expect(resolveLobeBrandKey({ brand: "claude-code", name: "Claude Code" })).toBe("claudecode");
    expect(resolveLobeBrandKey({ brand: "codex", name: "Codex CLI" })).toBe("codex");
    expect(resolveLobeBrandKey({ brand: "cursor", name: "Cursor" })).toBe("cursor");
    expect(resolveLobeBrandKey({ brand: "opencode", name: "OpenCode" })).toBe("opencode");
    expect(resolveLobeBrandKey({ brand: "copilot", name: "GitHub Copilot" })).toBe("copilot");
  });

  test("maps Web AI sites and domains accurately", () => {
    expect(resolveLobeBrandKey({ brand: "chatgpt", domainHint: "chatgpt.com" })).toBe("openai");
    expect(resolveLobeBrandKey({ brand: "deepseek-web", domainHint: "chat.deepseek.com" })).toBe("deepseek");
    expect(resolveLobeBrandKey({ brand: "doubao-web", domainHint: "doubao.com" })).toBe("doubao");
    expect(resolveLobeBrandKey({ brand: "web", domainHint: "perplexity.ai" })).toBe("perplexity");
    expect(resolveLobeBrandKey({ brand: "web", domainHint: "kimi.moonshot.cn" })).toBe("kimi");
    expect(resolveLobeBrandKey({ brand: "claude-web", name: "Claude Web", domainHint: "claude.ai" })).toBe("claude");
    expect(resolveLobeBrandKey({ brand: "gemini-web", domainHint: "gemini.google.com" })).toBe("gemini");
  });

  test("infers provider and model logos from model IDs and base URLs", () => {
    expect(resolveLobeBrandKey({ modelId: "gpt-5.4" })).toBe("openai");
    expect(resolveLobeBrandKey({ modelId: "claude-sonnet-4-6" })).toBe("claude");
    expect(resolveLobeBrandKey({ modelId: "gemini-2.5-pro" })).toBe("gemini");
    expect(resolveLobeBrandKey({ modelId: "deepseek-r1" })).toBe("deepseek");
    expect(resolveLobeBrandKey({ modelId: "qwen-max" })).toBe("qwen");
    expect(resolveLobeBrandKey({ modelId: "meta-llama/llama-3.3-70b" })).toBe("meta");
    expect(resolveLobeBrandKey({ brand: "custom", baseUrl: "http://127.0.0.1:11434/v1" })).toBe("ollama");
    expect(resolveLobeBrandKey({ brand: "custom", name: "Azure East US" })).toBe("azure");
    expect(resolveLobeBrandKey({ brand: "custom", name: "Internal Gateway" })).toBeNull();
  });
});
