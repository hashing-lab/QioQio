import { describe, expect, test } from "bun:test";
import { isPassthroughRequest } from "@/core/requestFilters";

describe("isPassthroughRequest", () => {
  test("classifies passthrough strategy, tunnel status/protocol, and CONNECT method as passthrough", () => {
    expect(isPassthroughRequest({ action: "passthrough", status: "ok" })).toBe(true);
    expect(isPassthroughRequest({ action: "passthrough", status: "error" })).toBe(true);
    expect(isPassthroughRequest({ action: "passthrough", status: "streaming" })).toBe(true);
    expect(isPassthroughRequest({ action: "keep", status: "tunnel" })).toBe(true);
    expect(isPassthroughRequest({ action: "route", status: "ok", protocol: "tunnel" })).toBe(true);
    expect(isPassthroughRequest({ action: "keep", status: "ok", protocol: "TUNNEL" })).toBe(true);
    expect(isPassthroughRequest({ action: "keep", status: "ok", method: "CONNECT" })).toBe(true);
    expect(isPassthroughRequest({ action: "bypass", status: "ok", method: " connect " })).toBe(true);
  });

  test("keeps routed, kept, and bypassed non-tunnel HTTP/SSE requests", () => {
    expect(
      isPassthroughRequest({ action: "route", status: "ok", protocol: "http", method: "POST" }),
    ).toBe(false);
    expect(
      isPassthroughRequest({ action: "keep", status: "streaming", protocol: "sse", method: "POST" }),
    ).toBe(false);
    expect(
      isPassthroughRequest({ action: "bypass", status: "error", protocol: "http", method: "GET" }),
    ).toBe(false);
    expect(isPassthroughRequest({ action: "route", status: "ok" })).toBe(false);
  });
});
