import { describe, expect, it, vi } from "vitest";
import { parseAndScrubPairingUrl } from "../adapters/hashFragment";

describe("hashFragment pairing & security scrubbing", () => {
  it("parses #v=2 relay fragment and immediately scrubs hash via history.replaceState", () => {
    const secret = "a".repeat(64);
    const loc = {
      origin: "https://relay.qioqio.dev",
      pathname: "/companion",
      search: "?foo=1",
      hash: `#v=2&h=host-9988&p=pair-7766&bs=${secret}`,
    };
    const replaceState = vi.fn();

    const parsed = parseAndScrubPairingUrl(loc, { replaceState });

    expect(parsed).toEqual({
      mode: "relay",
      hostId: "host-9988",
      pairId: "pair-7766",
      bootstrapSecretHex: secret,
      baseUrl: "https://relay.qioqio.dev",
    });
    expect(replaceState).toHaveBeenCalledTimes(1);
    expect(replaceState).toHaveBeenCalledWith(null, "", "/companion?foo=1");
  });

  it("parses ?pair=... query param for direct pairing and scrubs it", () => {
    const loc = {
      origin: "http://127.0.0.1:9443",
      pathname: "/",
      search: "?pair=pair-direct1&keep=yes",
      hash: "",
    };
    const replaceState = vi.fn();

    const parsed = parseAndScrubPairingUrl(loc, { replaceState });

    expect(parsed.mode).toBe("direct");
    expect(parsed.pairId).toBe("pair-direct1");
    expect(replaceState).toHaveBeenCalledWith(null, "", "/?keep=yes");
  });

  it("does not invoke replaceState when neither hash nor pair query is present", () => {
    const loc = {
      origin: "https://relay.qioqio.dev",
      pathname: "/",
      search: "",
      hash: "",
    };
    const replaceState = vi.fn();

    const parsed = parseAndScrubPairingUrl(loc, { replaceState });

    expect(parsed.mode).toBeNull();
    expect(replaceState).not.toHaveBeenCalled();
  });
});
