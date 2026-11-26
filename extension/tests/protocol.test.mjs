import { describe, expect, test } from "bun:test";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultBlock,
  normalizeExtensionLoginUri,
  parseToolCallsFromText,
  TOOL_CALL_END,
  TOOL_CALL_START,
  TOOL_RESULT_END,
  TOOL_RESULT_START,
} from "../lib/protocol.js";

describe("extension protocol helpers", () => {
  test("detects supported AI web sites accurately", () => {
    expect(detectSiteFromUrl("https://chat.deepseek.com/a/chat/s/123")).toEqual({
      siteId: "deepseek",
      label: "DeepSeek",
      siteDomain: "chat.deepseek.com",
    });
    expect(detectSiteFromUrl("https://chatgpt.com/c/abc")).toEqual({
      siteId: "chatgpt",
      label: "ChatGPT",
      siteDomain: "chatgpt.com",
    });
    expect(detectSiteFromUrl("https://chat.openai.com/")).toEqual({
      siteId: "chatgpt",
      label: "ChatGPT",
      siteDomain: "chatgpt.com",
    });
    expect(detectSiteFromUrl("https://gemini.google.com/app")).toEqual({
      siteId: "gemini",
      label: "Gemini",
      siteDomain: "gemini.google.com",
    });
    expect(detectSiteFromUrl("https://example.com")).toBeNull();
    expect(detectSiteFromUrl("not-a-url")).toBeNull();
  });

  test("builds compact QioQio capability preamble", () => {
    const text = buildCapabilityPreamble({
      revision: 7,
      tools: [
        {
          name: "qioqio.skills.search",
          origin: "builtin",
          description: "Search skills",
          effectivePolicy: "allow",
          requiresApproval: false,
        },
        {
          name: "mcp.fs.write",
          origin: "mcp",
          description: "Write file",
          effectivePolicy: "ask",
          requiresApproval: true,
        },
      ],
      skills: [{ id: "pdf", name: "PDF Helper", effectivePolicy: "allow" }],
    });
    expect(text).toContain("[QioQio Dynamic Capabilities v1 (rev 7)]");
    expect(text).toContain(TOOL_CALL_START);
    expect(text).toContain("- qioqio.skills.search (builtin) : Search skills");
    expect(text).toContain("- mcp.fs.write (mcp) [requires approval] : Write file");
    expect(text).toContain("PDF Helper [pdf]");
  });

  test("parses plain, fenced, and multi-block tool calls safely with dedup", () => {
    const sample = [
      "Let me check your skills.",
      TOOL_CALL_START,
      '{"protocol":"qioqio.tool.v1","id":"c1","name":"qioqio.skills.search","arguments":{"query":"pdf"}}',
      TOOL_CALL_END,
      "Also run a fenced call:",
      TOOL_CALL_START,
      "```json",
      '{"protocol":"qioqio.tool.v1","id":"c2","name":"qioqio.tools.search","arguments":{"query":"git"}}',
      "```",
      TOOL_CALL_END,
      // Duplicate of c1
      TOOL_CALL_START,
      '{"protocol":"qioqio.tool.v1","id":"c1","name":"qioqio.skills.search","arguments":{"query":"pdf"}}',
      TOOL_CALL_END,
      // Malformed JSON skipped safely
      TOOL_CALL_START,
      "{not json",
      TOOL_CALL_END,
    ].join("\n");

    const parsed = parseToolCallsFromText(sample);
    expect(parsed).toHaveLength(2);
    expect(parsed[0].id).toBe("c1");
    expect(parsed[0].name).toBe("qioqio.skills.search");
    expect(parsed[0].arguments).toEqual({ query: "pdf" });
    expect(parsed[1].id).toBe("c2");
    expect(parsed[1].name).toBe("qioqio.tools.search");
    expect(parsed[1].arguments).toEqual({ query: "git" });
  });

  test("formats tool result block cleanly and neutralizes nested sentinels", () => {
    const formatted = formatToolResultBlock(
      { id: "c1", name: "echo" },
      { ok: true, toolName: "echo", output: { msg: `${TOOL_CALL_START} nested` }, truncated: false },
    );
    expect(formatted.startsWith(TOOL_RESULT_START)).toBe(true);
    expect(formatted).toContain(TOOL_RESULT_END);
    expect(formatted).not.toContain(`"msg":"${TOOL_CALL_START}`);
  });

  test("validates qioqio:// extension login URIs", () => {
    expect(normalizeExtensionLoginUri("qioqio://extension/login?pairId=pair-abc123")).toBe(
      "qioqio://extension/login?pairId=pair-abc123",
    );
    expect(normalizeExtensionLoginUri("https://evil.com/login?pairId=pair-abc123")).toBeNull();
    expect(normalizeExtensionLoginUri("qioqio://extension/login?pairId=bad/id")).toBeNull();
    expect(normalizeExtensionLoginUri("qioqio://extension/login")).toBeNull();
  });
});
