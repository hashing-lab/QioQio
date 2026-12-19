import { describe, expect, it, vi } from "vitest";
import { parseAndScrubPairingUrl, parsePairingInput } from "../adapters/hashFragment";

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

  it("parses pasted 6-digit codes, direct #p= links, and full relay links", () => {
    const code = parsePairingInput("482 910", "http://192.168.1.10:8788");
    expect(code).toEqual({
      mode: "direct",
      hostId: "",
      pairId: "482910",
      bootstrapSecretHex: "",
      baseUrl: "http://192.168.1.10:8788",
    });

    const directLink = parsePairingInput(
      "http://192.168.1.10:8788/#p=pair-abc123",
      "http://localhost:8788"
    );
    expect(directLink).toEqual({
      mode: "direct",
      hostId: "",
      pairId: "pair-abc123",
      bootstrapSecretHex: "",
      baseUrl: "http://192.168.1.10:8788",
    });

    const bs = "f".repeat(64);
    const relayLink = parsePairingInput(
      `https://qioqio-remote.hashing.cn/#v=2&h=host-01&p=pair-01&bs=${bs}`,
      "http://localhost:8788"
    );
    expect(relayLink?.mode).toBe("relay");
    expect(relayLink?.baseUrl).toBe("https://qioqio-remote.hashing.cn");
    expect(relayLink?.hostId).toBe("host-01");
    expect(relayLink?.pairId).toBe("pair-01");
    expect(relayLink?.bootstrapSecretHex).toBe(bs);
  });
});
