import { describe, expect, test } from "bun:test";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultBlock,
  formatToolResultsBatch,
  hasCompletedToolCalls,
  normalizeExtensionLoginUri,
  normalizeExtensionPrefs,
  parseToolCallsFromText,
  selectDefaultToolIds,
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
    expect(detectSiteFromUrl("https://claude.ai/new")).toEqual({
      siteId: "claude",
      label: "Claude",
      siteDomain: "claude.ai",
    });
    expect(detectSiteFromUrl("https://www.doubao.com/chat")).toEqual({
      siteId: "doubao",
      label: "豆包",
      siteDomain: "www.doubao.com",
    });
    expect(detectSiteFromUrl("https://kimi.moonshot.cn/")).toEqual({
      siteId: "kimi",
      label: "Kimi",
      siteDomain: "kimi.moonshot.cn",
    });
    expect(detectSiteFromUrl("https://chat.qwen.ai/")).toEqual({
      siteId: "qwen",
      label: "通义千问",
      siteDomain: "chat.qwen.ai",
    });
    expect(detectSiteFromUrl("https://yuanbao.tencent.com/")).toEqual({
      siteId: "yuanbao",
      label: "腾讯元宝",
      siteDomain: "yuanbao.tencent.com",
    });
    expect(detectSiteFromUrl("https://www.perplexity.ai/")).toEqual({
      siteId: "perplexity",
      label: "Perplexity",
      siteDomain: "www.perplexity.ai",
    });
    expect(detectSiteFromUrl("https://grok.com/")).toEqual({
      siteId: "grok",
      label: "Grok",
      siteDomain: "grok.com",
    });
    expect(detectSiteFromUrl("https://example.com")).toBeNull();
    expect(detectSiteFromUrl("not-a-url")).toBeNull();
  });

  test("builds compact QioQio capability preamble", () => {
    const text = buildCapabilityPreamble({
      revision: 7,
      defaultWorkspace: "/Volumes/data/git/qioqio",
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
    expect(text).toContain("Active Workspace Directory: /Volumes/data/git/qioqio");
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

  test("hasCompletedToolCalls waits until every call block is closed and valid", () => {
    const partial = `${TOOL_CALL_START}\n{"id":"c1","name":"qioqio.fs.list_dir","arguments":{}}`;
    expect(hasCompletedToolCalls(partial)).toBe(false);

    const complete = `${partial}\n${TOOL_CALL_END}`;
    expect(hasCompletedToolCalls(complete)).toBe(true);

    const oneClosedOneOpen = `${complete}\n${TOOL_CALL_START}\n{"id":"c2","name":"qioqio.git.status"`;
    expect(hasCompletedToolCalls(oneClosedOneOpen)).toBe(false);
  });

  test("formats batched tool results and normalizes extension preferences and default tools", () => {
    const batched = formatToolResultsBatch([
      {
        call: { id: "c1", name: "qioqio.fs.list_dir" },
        result: { ok: true, toolName: "qioqio.fs.list_dir", output: { entries: [] } },
      },
      {
        call: { id: "c2", name: "qioqio.git.status" },
        result: { ok: true, toolName: "qioqio.git.status", output: { clean: true } },
      },
    ]);
    expect(batched).toContain(TOOL_RESULT_START);
    expect(batched).toContain("qioqio.fs.list_dir");
    expect(batched).toContain("qioqio.git.status");
    expect(batched).toContain("these real tool results");

    expect(normalizeExtensionPrefs({ autoSendResults: false })).toEqual({
      autoInjectOnFirstTurn: true,
      autoExecuteCalls: true,
      autoSendResults: false,
    });

    const ids = selectDefaultToolIds([
      { id: "t-other", name: "qioqio.runtime.status" },
      { id: "t-fs", name: "qioqio.fs.read_file" },
      { id: "t-git", name: "qioqio.git.status" },
    ]);
    expect(ids[0]).toBe("t-fs");
    expect(ids).toContain("t-git");
  });
});
