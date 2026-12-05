import { afterEach, describe, expect, it, mock } from "bun:test";
import { api } from "../src/lib/api/client";
import { useQio } from "../src/store/useQio";

async function waitForPendingClear(timeoutMs = 500) {
  const deadline = Date.now() + timeoutMs;
  while (useQio.getState().takeoverPending && Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 10));
  }
}

describe("takeover concurrency guard in useQio", () => {
  const originalTakeover = api.takeover;
  const originalPatchIngress = api.patchIngress;
  const originalHealth = api.health;
  const originalStatus = api.status;
  const originalIngress = api.ingress;
  const originalDiagnosticsEvents = api.diagnosticsEvents;
  const originalWindow = (globalThis as { window?: unknown }).window;

  afterEach(() => {
    api.takeover = originalTakeover;
    api.patchIngress = originalPatchIngress;
    api.health = originalHealth;
    api.status = originalStatus;
    api.ingress = originalIngress;
    api.diagnosticsEvents = originalDiagnosticsEvents;
    if (originalWindow === undefined) {
      delete (globalThis as { window?: unknown }).window;
    } else {
      (globalThis as { window?: unknown }).window = originalWindow;
    }
    useQio.setState({ takeoverPending: false });
  });

  it("ignores duplicate setTakeover(true) calls while a takeover request is in flight", async () => {
    if (originalWindow === undefined) {
      (globalThis as { window?: unknown }).window = globalThis;
    }
    api.health = mock(async () => {
      throw new Error("offline");
    });
    api.status = mock(async () => {
      throw new Error("offline");
    });
    api.ingress = mock(async () => ({ ingress: [] }));
    api.diagnosticsEvents = mock(async () => []);

    let resolveTakeover: ((value: Awaited<ReturnType<typeof api.takeover>>) => void) | undefined;
    const takeoverSpy = mock(
      () =>
        new Promise<Awaited<ReturnType<typeof api.takeover>>>((resolve) => {
          resolveTakeover = resolve;
        }),
    );
    const patchIngressSpy = mock(async () => ({
      mode: "system_proxy" as const,
      enabled: true,
      active: true,
    }));

    api.takeover = takeoverSpy;
    api.patchIngress = patchIngressSpy;

    useQio.setState({ takeoverPending: false });

    useQio.getState().setTakeover(true);
    expect(useQio.getState().takeoverPending).toBe(true);

    // Concurrent duplicate calls (e.g., WebKit synthetic label double-fire or rapid click)
    useQio.getState().setTakeover(true);
    useQio.getState().setTakeover(false);
    expect(takeoverSpy).toHaveBeenCalledTimes(1);

    resolveTakeover?.({
      systemProxy: { state: "ok", services: ["Wi-Fi"], externalChange: null },
      phase: "active",
    });
    await waitForPendingClear();

    expect(useQio.getState().takeoverPending).toBe(false);

    // After settling, a subsequent call proceeds normally
    useQio.getState().setTakeover(true);
    expect(takeoverSpy).toHaveBeenCalledTimes(2);
    resolveTakeover?.({
      systemProxy: { state: "ok", services: ["Wi-Fi"], externalChange: null },
      phase: "active",
    });
    await waitForPendingClear();
    expect(useQio.getState().takeoverPending).toBe(false);
  });
});
