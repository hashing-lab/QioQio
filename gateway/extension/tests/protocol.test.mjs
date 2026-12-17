import { describe, test } from "node:test";
import assert from "node:assert/strict";
import {
  buildCapabilityPreamble,
  detectSiteFromUrl,
  formatToolResultBlock,
  formatToolResultsBatch,
  formatToolResultsBatchWithMeta,
  getSiteMaxInputChars,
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
    assert.deepEqual(detectSiteFromUrl("https://chat.deepseek.com/a/chat/s/123"), {
      siteId: "deepseek",
      label: "DeepSeek",
      siteDomain: "chat.deepseek.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://chatgpt.com/c/abc"), {
      siteId: "chatgpt",
      label: "ChatGPT",
      siteDomain: "chatgpt.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://chat.openai.com/"), {
      siteId: "chatgpt",
      label: "ChatGPT",
      siteDomain: "chatgpt.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://gemini.google.com/app"), {
      siteId: "gemini",
      label: "Gemini",
      siteDomain: "gemini.google.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://claude.ai/new"), {
      siteId: "claude",
      label: "Claude",
      siteDomain: "claude.ai",
    });
    assert.deepEqual(detectSiteFromUrl("https://www.doubao.com/chat"), {
      siteId: "doubao",
      label: "豆包",
      siteDomain: "www.doubao.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://kimi.moonshot.cn/"), {
      siteId: "kimi",
      label: "Kimi",
      siteDomain: "kimi.moonshot.cn",
    });
    assert.deepEqual(detectSiteFromUrl("https://chat.qwen.ai/"), {
      siteId: "qwen",
      label: "通义千问",
      siteDomain: "chat.qwen.ai",
    });
    assert.deepEqual(detectSiteFromUrl("https://yuanbao.tencent.com/"), {
      siteId: "yuanbao",
      label: "腾讯元宝",
      siteDomain: "yuanbao.tencent.com",
    });
    assert.deepEqual(detectSiteFromUrl("https://www.perplexity.ai/"), {
      siteId: "perplexity",
      label: "Perplexity",
      siteDomain: "www.perplexity.ai",
    });
    assert.deepEqual(detectSiteFromUrl("https://grok.com/"), {
      siteId: "grok",
      label: "Grok",
      siteDomain: "grok.com",
    });
    assert.equal(detectSiteFromUrl("https://example.com"), null);
    assert.equal(detectSiteFromUrl("not-a-url"), null);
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
    assert.ok(text.includes("[QioQio Dynamic Capabilities v1 (rev 7)]"));
    assert.ok(text.includes("Active Workspace Directory: /Volumes/data/git/qioqio"));
    assert.ok(text.includes(TOOL_CALL_START));
    assert.ok(text.includes("- qioqio.skills.search (builtin) : Search skills"));
    assert.ok(text.includes("- mcp.fs.write (mcp) [requires approval] : Write file"));
    assert.ok(text.includes("PDF Helper [pdf]"));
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
    assert.equal(parsed.length, 2);
    assert.equal(parsed[0].id, "c1");
    assert.equal(parsed[0].name, "qioqio.skills.search");
    assert.deepEqual(parsed[0].arguments, { query: "pdf" });
    assert.equal(parsed[1].id, "c2");
    assert.equal(parsed[1].name, "qioqio.tools.search");
    assert.deepEqual(parsed[1].arguments, { query: "git" });
  });

  test("formats tool result block cleanly and neutralizes nested sentinels", () => {
    const formatted = formatToolResultBlock(
      { id: "c1", name: "echo" },
      { ok: true, toolName: "echo", output: { msg: `${TOOL_CALL_START} nested` }, truncated: false },
    );
    assert.equal(formatted.startsWith(TOOL_RESULT_START), true);
    assert.ok(formatted.includes(TOOL_RESULT_END));
    assert.ok(!formatted.includes(`"msg":"${TOOL_CALL_START}`));
  });

  test("validates qioqio:// extension login URIs", () => {
    assert.equal(
      normalizeExtensionLoginUri("qioqio://extension/login?pairId=pair-abc123"),
      "qioqio://extension/login?pairId=pair-abc123",
    );
    assert.equal(normalizeExtensionLoginUri("https://evil.com/login?pairId=pair-abc123"), null);
    assert.equal(normalizeExtensionLoginUri("qioqio://extension/login?pairId=bad/id"), null);
    assert.equal(normalizeExtensionLoginUri("qioqio://extension/login"), null);
  });

  test("hasCompletedToolCalls waits until every call block is closed and valid", () => {
    const partial = `${TOOL_CALL_START}\n{"id":"c1","name":"qioqio.fs.list_dir","arguments":{}}`;
    assert.equal(hasCompletedToolCalls(partial), false);

    const complete = `${partial}\n${TOOL_CALL_END}`;
    assert.equal(hasCompletedToolCalls(complete), true);

    const oneClosedOneOpen = `${complete}\n${TOOL_CALL_START}\n{"id":"c2","name":"qioqio.git.status"`;
    assert.equal(hasCompletedToolCalls(oneClosedOneOpen), false);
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
    assert.ok(batched.includes(TOOL_RESULT_START));
    assert.ok(batched.includes("qioqio.fs.list_dir"));
    assert.ok(batched.includes("qioqio.git.status"));
    assert.ok(batched.includes("these real tool results"));

    assert.deepEqual(normalizeExtensionPrefs({ autoSendResults: false }), {
      autoInjectOnFirstTurn: true,
      autoExecuteCalls: true,
      autoSendResults: false,
    });

    const ids = selectDefaultToolIds([
      { id: "t-other", name: "qioqio.runtime.status" },
      { id: "t-fs", name: "qioqio.fs.read_file" },
      { id: "t-git", name: "qioqio.git.status" },
    ]);
    assert.equal(ids[0], "t-fs");
    assert.ok(ids.includes("t-git"));
  });

  test("enforces DeepSeek 30,000-char safe budget with head/tail compaction and outputId paging hints", () => {
    assert.equal(getSiteMaxInputChars("chat.deepseek.com"), 30_000);
    assert.equal(getSiteMaxInputChars("https://chat.deepseek.com/a/chat/s/123"), 30_000);
    assert.equal(getSiteMaxInputChars("unknown.example.com"), 30_000);

    const compactPre = buildCapabilityPreamble({
      revision: 3,
      compact: true,
      tools: [
        {
          name: "qioqio.fs.read_file",
          origin: "builtin",
          description: "Very long tool description that should be omitted in compact preamble mode.",
          requiresApproval: false,
        },
        {
          name: "qioqio.tools.read_output",
          origin: "builtin",
          description: "Read paged tool output",
          requiresApproval: false,
        },
      ],
      skills: [{ id: "rust", name: "Rust Expert" }],
    });
    assert.ok(compactPre.includes("- qioqio.fs.read_file"));
    assert.ok(!compactPre.includes("Very long tool description"));
    assert.ok(compactPre.includes("qioqio.tools.read_output"));

    const hugeContent = `HEAD_MARKER\n${"line_content_with_\"quotes\"_and_escapes\n".repeat(1850)}\nTAIL_MARKER`;
    assert.ok(hugeContent.length > 60_000);

    const compacted = formatToolResultsBatchWithMeta(
      [
        {
          call: { id: "c_big", name: "qioqio.fs.read_file" },
          result: {
            ok: true,
            toolName: "qioqio.fs.read_file",
            outputId: "out-42",
            totalChars: hugeContent.length,
            output: { content: hugeContent },
            truncated: false,
          },
        },
      ],
      { maxChars: getSiteMaxInputChars("chat.deepseek.com") },
    );
    assert.equal(compacted.wasCompacted, true);
    assert.ok(compacted.finalChars <= 30_000);
    assert.ok(compacted.text.length <= 30_000);
    assert.ok(compacted.text.includes("HEAD_MARKER"));
    assert.ok(compacted.text.includes("TAIL_MARKER"));
    assert.ok(compacted.text.includes('"outputId":"out-42"'));
    assert.ok(compacted.text.includes("qioqio.tools.read_output"));

    const start = compacted.text.indexOf(TOOL_RESULT_START) + TOOL_RESULT_START.length;
    const end = compacted.text.indexOf(TOOL_RESULT_END);
    const parsed = JSON.parse(compacted.text.slice(start, end).trim());
    assert.equal(parsed.truncated, true);
    assert.equal(parsed.outputId, "out-42");

    const mixed = formatToolResultsBatchWithMeta(
      [
        {
          call: { id: "c_short", name: "qioqio.git.status" },
          result: { ok: true, toolName: "qioqio.git.status", output: { clean: true, branch: "main" } },
        },
        {
          call: { id: "c_big_1", name: "qioqio.shell.exec" },
          result: { ok: true, toolName: "qioqio.shell.exec", outputId: "out-1", output: "A".repeat(26_000) },
        },
        {
          call: { id: "c_big_2", name: "qioqio.shell.exec" },
          result: { ok: true, toolName: "qioqio.shell.exec", outputId: "out-2", output: "B".repeat(26_000) },
        },
      ],
      { maxChars: 30_000 },
    );
    assert.equal(mixed.wasCompacted, true);
    assert.ok(mixed.text.length <= 30_000);
    assert.ok(mixed.text.includes('"branch":"main"'));
    assert.ok(mixed.text.includes('"outputId":"out-1"'));
    assert.ok(mixed.text.includes('"outputId":"out-2"'));
  });
});
