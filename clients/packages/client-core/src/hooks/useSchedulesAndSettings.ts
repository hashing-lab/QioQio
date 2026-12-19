import type {
  DeviceRole,
  RemoteDeviceAdminAction,
  RemoteScheduleAction,
  RemoteUpsertScheduleRequest,
} from "@qioqio/protocol";
import { useCallback, useSyncExternalStore } from "react";
import type { QioClient } from "../client/QioClient.js";
import type { SettingsAndSchedulesState } from "../stores/settingsStore.js";

export interface UseSchedulesAndSettingsResult extends SettingsAndSchedulesState {
  refreshSchedules: () => Promise<boolean>;
  upsertSchedule: (schedule: RemoteUpsertScheduleRequest) => Promise<boolean>;
  scheduleAction: (scheduleId: string, action: RemoteScheduleAction) => Promise<boolean>;
  refreshSettings: () => Promise<boolean>;
  toggleModule: (
    moduleId: string,
    opts?: { scope?: string | null; projectId?: string | null; threadId?: string | null }
  ) => Promise<boolean>;
  managePairedDevice: (
    action: RemoteDeviceAdminAction,
    targetId: string,
    role?: DeviceRole | null
  ) => Promise<boolean>;
}

export function useSchedulesAndSettings(client: QioClient): UseSchedulesAndSettingsResult {
  const state = useSyncExternalStore(
    client.settings.subscribe,
    client.settings.getState,
    client.settings.getState
  );

  const refreshSchedules = useCallback(() => client.listSchedules(), [client]);
  const upsertSchedule = useCallback(
    (schedule: RemoteUpsertScheduleRequest) => client.upsertSchedule(schedule),
    [client]
  );
  const scheduleAction = useCallback(
    (scheduleId: string, action: RemoteScheduleAction) =>
      client.scheduleAction(scheduleId, action),
    [client]
  );
  const refreshSettings = useCallback(() => client.getSettingsOverview(), [client]);
  const toggleModule = useCallback(
    (
      moduleId: string,
      opts?: { scope?: string | null; projectId?: string | null; threadId?: string | null }
    ) => client.toggleModule(moduleId, opts),
    [client]
  );
  const managePairedDevice = useCallback(
    (action: RemoteDeviceAdminAction, targetId: string, role?: DeviceRole | null) =>
      client.managePairedDevice(action, targetId, role),
    [client]
  );

  return {
    ...state,
    refreshSchedules,
    upsertSchedule,
    scheduleAction,
    refreshSettings,
    toggleModule,
    managePairedDevice,
  };
}
