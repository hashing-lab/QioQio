import { api } from "@/lib/api/client";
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
  const snapshot = await api.capabilitiesSnapshot(signal);
  return { snapshot, dataSource: "daemon" };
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
  const snapshot = await api.scanCapabilities();
  return { snapshot, dataSource: "daemon" };
}

export async function persistCapabilityGovernance(
  governance: CapabilityGovernanceState,
  event?: CapabilityActivityEvent,
  expectedRevision?: number,
): Promise<{
  governance: CapabilityGovernanceState;
  dataSource: CapabilityDataSource;
  capabilityRevision?: number;
  snapshot?: CapabilitySnapshot;
}> {
  if (DEMO_MODE) {
    return {
      governance: updateMockGovernance(governance, event),
      dataSource: "demo",
    };
  }
  const res = await api.putCapabilitiesGovernance(
    governance,
    event,
    expectedRevision ?? governance.revision,
  );
  return {
    governance: res.governance,
    dataSource: "daemon",
    capabilityRevision: res.capabilityRevision,
    snapshot: res.snapshot,
  };
}
