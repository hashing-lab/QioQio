import type {
  RemoteScheduleItem,
  RemoteScheduleRunItem,
  RemoteSettingsOverview,
} from "@qioqio/protocol";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export interface SettingsAndSchedulesState {
  schedules: RemoteScheduleItem[];
  recentRuns: RemoteScheduleRunItem[];
  overview: RemoteSettingsOverview | null;
}

export const INITIAL_SETTINGS_STATE: SettingsAndSchedulesState = {
  schedules: [],
  recentRuns: [],
  overview: null,
};

export interface SettingsStore extends ExternalStore<SettingsAndSchedulesState> {
  reset(): void;
  setSchedules(schedules: RemoteScheduleItem[], recentRuns: RemoteScheduleRunItem[]): void;
  setOverview(overview: RemoteSettingsOverview): void;
}

export function createSettingsStore(): SettingsStore {
  const store = createExternalStore<SettingsAndSchedulesState>(INITIAL_SETTINGS_STATE);
  return {
    ...store,
    reset(): void {
      store.setState(INITIAL_SETTINGS_STATE);
    },
    setSchedules(schedules, recentRuns): void {
      store.setState((prev) => ({ ...prev, schedules, recentRuns }));
    },
    setOverview(overview): void {
      store.setState((prev) => ({ ...prev, overview }));
    },
  };
}
