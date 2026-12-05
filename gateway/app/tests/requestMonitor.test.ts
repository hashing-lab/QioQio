import { describe, expect, test } from "bun:test";
import {
  formatCostHonest,
  formatSessionSourceLabel,
  parseConversationPayload,
} from "../src/core/requestMonitor";

describe("requestMonitor", () => {
  test("formats missing or non-finite costs strictly as Unknown", () => {
    expect(formatCostHonest(undefined)).toBe("Unknown");
    expect(formatCostHonest(null)).toBe("Unknown");
    expect(formatCostHonest(Number.NaN)).toBe("Unknown");
    expect(formatCostHonest(0.0042)).toBe("$0.0042");
    expect(formatCostHonest(1.25)).toBe("$1.25");
  });

  test("parses OpenAI and Anthropic conversation payloads", () => {
    const openaiReq = JSON.stringify({
      model: "gpt-5",
      messages: [
        { role: "system", content: "be concise" },
        { role: "user", content: "hello" },
      ],
    });
    const parsedReq = parseConversationPayload(openaiReq);
    expect(parsedReq?.length).toBe(2);
    expect(parsedReq?.[0]?.role).toBe("system");
    expect(parsedReq?.[1]?.text).toBe("hello");

    const anthropicResp = JSON.stringify({
      model: "claude-sonnet-4",
      stop_reason: "end_turn",
      content: [{ type: "text", text: "done!" }],
    });
    const parsedResp = parseConversationPayload(anthropicResp);
    expect(parsedResp?.[0]?.role).toBe("assistant");
    expect(parsedResp?.[0]?.text).toBe("done!");
    expect(parsedResp?.[0]?.meta).toContain("claude-sonnet-4");
  });

  test("labels inferred vs authoritative session sources explicitly", () => {
    expect(formatSessionSourceLabel("launch_session").isInferred).toBe(false);
    expect(formatSessionSourceLabel("local_inferred").isInferred).toBe(true);
    expect(formatSessionSourceLabel("local_inferred").label).toBe("本地推断");
  });
});
