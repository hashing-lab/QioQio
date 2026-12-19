import type {
  HostDirListing,
  RemoteHostCatalog,
  RemoteProjectSummary,
  RemoteThreadSummary,
  RemoteWorkspaceEntry,
} from "@qioqio/protocol";
import { type ExternalStore, createExternalStore } from "./createStore.js";

export interface WorkspaceState {
  projects: RemoteProjectSummary[];
  allowedRoots: string[];
  threads: RemoteThreadSummary[];
  catalog: RemoteHostCatalog | null;
  dirListing: HostDirListing | null;
  dirLoading: boolean;
  dirError: string | null;
  searchEntries: RemoteWorkspaceEntry[];
  searchThreadId: string | null;
}

export const INITIAL_WORKSPACE_STATE: WorkspaceState = {
  projects: [],
  allowedRoots: [],
  threads: [],
  catalog: null,
  dirListing: null,
  dirLoading: false,
  dirError: null,
  searchEntries: [],
  searchThreadId: null,
};

export interface WorkspaceStore extends ExternalStore<WorkspaceState> {
  reset(): void;
  setProjects(projects: RemoteProjectSummary[]): void;
  setWorkspaces(recentProjects: RemoteProjectSummary[], allowedRoots: string[]): void;
  setThreads(threads: RemoteThreadSummary[]): void;
  upsertThread(thread: RemoteThreadSummary): void;
  setCatalog(catalog: RemoteHostCatalog): void;
  setDirLoading(loading: boolean): void;
  setDirListing(listing: HostDirListing): void;
  setDirError(error: string | null): void;
  setSearchEntries(threadId: string, entries: RemoteWorkspaceEntry[]): void;
}

export function createWorkspaceStore(): WorkspaceStore {
  const store = createExternalStore<WorkspaceState>(INITIAL_WORKSPACE_STATE);
  return {
    ...store,
    reset(): void {
      store.setState(INITIAL_WORKSPACE_STATE);
    },
    setProjects(projects): void {
      store.setState((prev) => ({ ...prev, projects }));
    },
    setWorkspaces(recentProjects, allowedRoots): void {
      store.setState((prev) => ({
        ...prev,
        projects: recentProjects,
        allowedRoots,
      }));
    },
    setThreads(threads): void {
      store.setState((prev) => ({ ...prev, threads }));
    },
    upsertThread(thread): void {
      store.setState((prev) => {
        const idx = prev.threads.findIndex((t) => t.id === thread.id);
        const nextThreads =
          idx >= 0
            ? prev.threads.map((t, i) => (i === idx ? thread : t))
            : [thread, ...prev.threads];
        return { ...prev, threads: nextThreads };
      });
    },
    setCatalog(catalog): void {
      store.setState((prev) => ({ ...prev, catalog }));
    },
    setDirLoading(dirLoading): void {
      store.setState((prev) => ({
        ...prev,
        dirLoading,
        dirError: dirLoading ? null : prev.dirError,
      }));
    },
    setDirListing(dirListing): void {
      store.setState((prev) => ({
        ...prev,
        dirListing,
        dirLoading: false,
        dirError: null,
      }));
    },
    setDirError(dirError): void {
      store.setState((prev) => ({
        ...prev,
        dirLoading: false,
        dirError,
      }));
    },
    setSearchEntries(searchThreadId, searchEntries): void {
      store.setState((prev) => ({
        ...prev,
        searchThreadId,
        searchEntries,
      }));
    },
  };
}
