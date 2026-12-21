import type { RemoteMuxServerMsg } from "@qioqio/protocol";
import type { NotificationAdapter } from "../adapters/types.js";
import type { ConnectionStore } from "../stores/connectionStore.js";
import type { DockStore } from "../stores/dockStore.js";
import type { SettingsStore } from "../stores/settingsStore.js";
import type { TerminalStore } from "../stores/terminalStore.js";
import type { ThreadStore } from "../stores/threadStore.js";
import type { WorkspaceStore } from "../stores/workspaceStore.js";
import type { SavedSession } from "../transport/types.js";

export interface ServerMsgHandlerDeps {
  connection: ConnectionStore;
  workspace: WorkspaceStore;
  thread: ThreadStore;
  dock: DockStore;
  settings: SettingsStore;
  terminal: TerminalStore;
  notifications: NotificationAdapter;
  pendingSubReqs: Map<string, string>;
  pendingBrowseReqs: Set<string>;
  pendingTerminalOpenReqs: Map<string, string>;
  getActiveSession: () => SavedSession | null;
  saveSession: (session: SavedSession | null) => Promise<void>;
  refreshWorkspace: () => Promise<void>;
  refreshPendingApprovals: () => Promise<boolean>;
  logout: (reason?: string) => Promise<void>;
}

export function handleServerMuxMessage(
  deps: ServerMsgHandlerDeps,
  msg: RemoteMuxServerMsg
): void {
  switch (msg.type) {
    case "auth_ok": {
      deps.connection.setState((prev) => ({
        ...prev,
        status: "connected",
        authenticated: true,
        hostOnline: true,
        reconnectAttempt: 0,
        reconnectDelayMs: null,
        hostName: msg.host_name || prev.hostName,
        deviceId: msg.device_id,
        role: msg.role,
        banner: null,
      }));
      const session = deps.getActiveSession();
      if (session) {
        void deps.saveSession({
          ...session,
          deviceId: msg.device_id,
          role: msg.role,
          hostName: msg.host_name,
        });
      }
      void deps.refreshWorkspace();
      break;
    }
    case "projects":
      deps.workspace.setProjects(msg.projects);
      break;
    case "workspaces":
      deps.workspace.setWorkspaces(msg.recent_projects, msg.allowed_roots);
      break;
    case "host_dir_listing":
      if (msg.req_id) deps.pendingBrowseReqs.delete(msg.req_id);
      deps.workspace.setDirListing({
        current_path: msg.current_path,
        parent_path: msg.parent_path,
        entries: msg.entries,
      });
      break;
    case "workspace_entries":
      deps.workspace.setSearchEntries(msg.thread_id, msg.entries);
      break;
    case "host_catalog":
      deps.workspace.setCatalog(msg.catalog);
      break;
    case "threads":
      deps.workspace.setThreads(msg.threads);
      if (msg.threads.some((t) => t.pending_approval_count > 0) || deps.workspace.getState().pendingApprovals.length > 0) {
        void deps.refreshPendingApprovals();
      }
      break;
    case "pending_approvals":
      deps.workspace.setPendingApprovals(msg.approvals);
      break;
    case "thread_files":
      deps.dock.setFiles(msg.thread_id, msg.current_dir, msg.entries);
      break;
    case "thread_file_content":
      deps.dock.setOpenFile(msg.thread_id, msg.file);
      break;
    case "thread_git_status":
      deps.dock.setGitStatus(msg.thread_id, msg.status);
      break;
    case "thread_blackboard":
      deps.dock.setBlackboard(msg.thread_id, msg.entries);
      break;
    case "thread_tasks":
      deps.dock.setTasks(msg.thread_id, msg.tasks, msg.milestones);
      break;
    case "thread_session_tree":
      deps.dock.setSessionEvents(msg.thread_id, msg.events);
      break;
    case "schedules_snapshot":
      deps.settings.setSchedules(msg.schedules, msg.recent_runs);
      break;
    case "settings_overview":
      deps.settings.setOverview(msg.overview);
      break;
    case "terminal_opened":
      if (msg.req_id) deps.pendingTerminalOpenReqs.delete(msg.req_id);
      deps.terminal.setOpened(msg.thread_id, msg.terminal_id, msg.cwd, msg.shell);
      break;
    case "terminal_output":
      deps.terminal.appendOutput(msg.terminal_id, msg.data);
      break;
    case "terminal_exited":
      deps.terminal.markExited(msg.terminal_id, msg.exit_code ?? null, msg.reason ?? null);
      break;
    case "thread_created":
      deps.workspace.upsertThread(msg.thread);
      deps.thread.setActiveThread(msg.thread.id);
      break;
    case "thread_snapshot":
      if (msg.req_id) deps.pendingSubReqs.delete(msg.req_id);
      deps.thread.applySnapshot(msg.snapshot);
      deps.workspace.upsertThread(msg.snapshot.thread);
      break;
    case "ack":
      if (msg.req_id) {
        const subTid = deps.pendingSubReqs.get(msg.req_id);
        if (subTid) {
          deps.pendingSubReqs.delete(msg.req_id);
          deps.thread.applyAckForSubscription(subTid);
        }
      }
      break;
    case "notice":
      if (msg.kind === "approval_needed") {
        void deps.refreshPendingApprovals();
        deps.connection.setBanner({
          kind: "warn",
          message: msg.message || "Pending approval on host thread",
        });
        void deps.notifications.notify("QioQio Approval Required", msg.message, {
          threadId: msg.thread_id ?? undefined,
          kind: msg.kind,
        });
      } else {
        deps.connection.setBanner({ kind: "info", message: msg.message });
      }
      break;
    case "error":
      if (msg.req_id && deps.pendingBrowseReqs.has(msg.req_id)) {
        deps.pendingBrowseReqs.delete(msg.req_id);
        deps.workspace.setDirError(msg.message);
      }
      if (msg.req_id && deps.pendingTerminalOpenReqs.has(msg.req_id)) {
        const termTid = deps.pendingTerminalOpenReqs.get(msg.req_id);
        deps.pendingTerminalOpenReqs.delete(msg.req_id);
        if (termTid) {
          deps.terminal.setError(termTid, msg.message, msg.code);
          if (msg.code === "terminal_open_failed") break;
        }
      }
      if (msg.code === "unauthorized") {
        void deps.logout("Device authorization invalid or revoked");
      } else {
        deps.connection.setBanner({
          kind: "danger",
          message: `[${msg.code}] ${msg.message}`,
        });
      }
      break;
    default:
      break;
  }
}
