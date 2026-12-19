import {
  MemoryStorageAdapter,
  QioClient,
  type TransportAdapter,
  noopNotificationAdapter,
} from "@qioqio/client-core";
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { App } from "../App";

describe("App mount #fragment security scrubbing", () => {
  it("scrubs #v=2&h=...&p=...&bs=... from window.location.hash before network calls", () => {
    const secret = "b".repeat(64);
    window.history.replaceState(
      null,
      "",
      `/?keep=1#v=2&h=host-qr1&p=pair-qr1&bs=${secret}`
    );

    const connectUrls: string[] = [];
    const transport: TransportAdapter = {
      connectSocket: (url) => {
        connectUrls.push(url);
        return {
          readyState: 1,
          send: () => {},
          close: () => {},
          onopen: null,
          onmessage: null,
          onerror: null,
          onclose: null,
        };
      },
      fetchHttp: async () => ({
        status: 200,
        ok: true,
        json: async () => ({}),
        text: async () => "",
      }),
    };

    const client = new QioClient({
      transport,
      crypto: {
        getRandomValues: (t) => t,
        sha256: async (d) => d,
        hkdfSha256: async (_i, _s, _n, l) => new Uint8Array(l),
        aesGcmEncrypt: async (_k, _iv, _a, p) => p,
        aesGcmDecrypt: async (_k, _iv, _a, c) => c,
      },
      storage: new MemoryStorageAdapter(),
      notifications: noopNotificationAdapter,
    });
    const pairSpy = vi.spyOn(client, "pairWithRelay");

    render(<App client={client} />);

    expect(window.location.hash).toBe("");
    expect(window.location.search).toBe("?keep=1");
    expect(pairSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        hostId: "host-qr1",
        pairId: "pair-qr1",
        bootstrapSecretHex: secret,
        requestedRole: "admin",
      })
    );
    expect(connectUrls.length).toBe(1);
    expect(connectUrls[0]).not.toContain(secret);
    expect(screen.getByText(/Connecting to QioQio Desktop/i)).toBeInTheDocument();
  });
});
