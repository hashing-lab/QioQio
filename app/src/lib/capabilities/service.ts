import { ApiError, api } from "@/lib/api/client";
import type { ExternalMcpServerConfig, PluginRecord } from "@/lib/api/schema";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { buildMockCapabilitySnapshot, updateMockGovernance } from "./mockService";
import type {
  CapabilityActivityEvent,
  CapabilityDataSource,
  CapabilityGovernanceState,
  CapabilitySnapshot,
} from "./types";

export type CapabilityLoadResult = {
  snapshot: CapabilitySnapshot;
  dataSource: CapabilityDataSource;
};

export async function fetchCapabilitySnapshot(
  plugins: PluginRecord[],
  ownMcp: ExternalMcpServerConfig[],
  signal?: AbortSignal,
): Promise<CapabilityLoadResult> {
  if (DEMO_MODE) {
    return {
      snapshot: buildMockCapabilitySnapshot(plugins, ownMcp),
      dataSource: "demo",
    };
  }
  try {
    const snapshot = await api.capabilitiesSnapshot(signal);
    return { snapshot, dataSource: "daemon" };
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501)) {
      return {
        snapshot: buildMockCapabilitySnapshot(plugins, ownMcp),
        dataSource: "mock_fallback",
      };
    }
    throw e;
  }
}

export async function triggerCapabilityScan(
  plugins: PluginRecord[],
  ownMcp: ExternalMcpServerConfig[],
): Promise<CapabilityLoadResult> {
  if (DEMO_MODE) {
    return {
      snapshot: buildMockCapabilitySnapshot(plugins, ownMcp),
      dataSource: "demo",
    };
  }
  try {
    const snapshot = await api.scanCapabilities();
    return { snapshot, dataSource: "daemon" };
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501)) {
      return {
        snapshot: buildMockCapabilitySnapshot(plugins, ownMcp),
        dataSource: "mock_fallback",
      };
    }
    throw e;
  }
}

export async function persistCapabilityGovernance(
  governance: CapabilityGovernanceState,
  event?: CapabilityActivityEvent,
): Promise<{ governance: CapabilityGovernanceState; dataSource: CapabilityDataSource }> {
  if (DEMO_MODE) {
    return {
      governance: updateMockGovernance(governance, event),
      dataSource: "demo",
    };
  }
  try {
    const res = await api.putCapabilitiesGovernance(governance, event);
    return { governance: res.governance, dataSource: "daemon" };
  } catch (e) {
    if (e instanceof ApiError && (e.status === 404 || e.status === 501)) {
      return {
        governance: updateMockGovernance(governance, event),
        dataSource: "mock_fallback",
      };
    }
    throw e;
  }
}
