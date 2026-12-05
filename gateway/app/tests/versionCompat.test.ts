import { describe, expect, test } from "bun:test";
import { evaluateDaemonCompatibility, type AppBuildInfo } from "../src/core/versionCompat";
import type { LegacyHealth } from "../src/lib/api/schema";

const BASE_APP: AppBuildInfo = {
  name: "qioqio",
  version: "0.1.0",
  gitSha: "abc1234",
  buildId: "0.1.0+abc1234",
  buildProfile: "release",
  expectedApiRevision: 12,
};

function makeHealth(overrides?: Partial<LegacyHealth["daemon"]>): LegacyHealth {
  return {
    status: "ok",
    contractVersion: 1,
    daemon: {
      name: "qioqio-daemon",
      version: "0.1.0",
      gitSha: "abc1234",
      buildId: "0.1.0+abc1234",
      buildProfile: "release",
      buildTimestamp: "1795500000",
      apiRevision: 12,
      pid: 12345,
      binaryPath: "/usr/local/bin/qioqio-daemon",
      ...overrides,
    },
  };
}

describe("versionCompat", () => {
  test("reports unknown when daemon health and runtime are absent", () => {
    const res = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: null,
      runtime: null,
      controlOrigin: "http://127.0.0.1:18082",
    });
    expect(res.status).toBe("unknown");
    expect(res.compatible).toBe(false);
  });

  test("detects outdated daemon missing build metadata", () => {
    const res = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: { status: "ok", contractVersion: 1 },
      controlOrigin: "http://127.0.0.1:18082",
    });
    expect(res.status).toBe("outdated_daemon");
    expect(res.compatible).toBe(false);
  });

  test("detects api_revision_mismatch, contract_mismatch, and auth_rejected", () => {
    const revErr = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: makeHealth({ apiRevision: 10 }),
      controlOrigin: "http://127.0.0.1:18082",
    });
    expect(revErr.status).toBe("api_revision_mismatch");
    expect(revErr.compatible).toBe(false);

    const contractErr = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: makeHealth(),
      controlOrigin: "http://127.0.0.1:18082",
      contractError: "contract mismatch",
    });
    expect(contractErr.status).toBe("contract_mismatch");
    expect(contractErr.compatible).toBe(false);

    const authErr = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: makeHealth(),
      controlOrigin: "http://127.0.0.1:18082",
      authRejected: true,
    });
    expect(authErr.status).toBe("auth_rejected");
    expect(authErr.compatible).toBe(false);
  });

  test("detects build_skew vs full compatible match", () => {
    const skew = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: makeHealth({ gitSha: "def5678", buildId: "0.1.0+def5678" }),
      controlOrigin: "http://127.0.0.1:18082",
    });
    expect(skew.status).toBe("build_skew");
    expect(skew.compatible).toBe(true);

    const ok = evaluateDaemonCompatibility({
      app: BASE_APP,
      health: makeHealth(),
      controlOrigin: "http://127.0.0.1:18082",
    });
    expect(ok.status).toBe("compatible");
    expect(ok.compatible).toBe(true);
  });
});
