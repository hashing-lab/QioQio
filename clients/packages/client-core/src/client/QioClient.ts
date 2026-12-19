import type {
  DeviceRole,
  RemoteApprovalDecision,
  RemoteContextChip,
  RemoteCreateThreadRequest,
  RemoteDeviceAdminAction,
  RemoteGitAction,
  RemoteQueueAction,
  RemoteScheduleAction,
  RemoteSearchKind,
  RemoteTaskAction,
  RemoteUpsertScheduleRequest,
} from "@qioqio/protocol";
import { QioClientBase } from "./QioClientBase.js";

export type { DirectPairRequest, QioClientOptions, RelayPairRequest } from "./QioClientBase.js";

export class QioClient extends QioClientBase {
  async refreshWorkspace(): Promise<void> {
    await Promise.all([
      this.sendMux({ type: "list_projects", req_id: this.nextReqId() }),
      this.sendMux({ type: "list_workspaces", req_id: this.nextReqId() }),
      this.sendMux({ type: "list_threads", req_id: this.nextReqId() }),
      this.sendMux({ type: "get_host_catalog", req_id: this.nextReqId() }),
      this.sendMux({ type: "list_pending_approvals", req_id: this.nextReqId() }),
    ]);
    const activeId = this.thread.getState().activeThreadId;
    if (activeId) {
      await this.subscribeThread(activeId);
    }
  }

  async refreshPendingApprovals(): Promise<boolean> {
    return this.sendMux({ type: "list_pending_approvals", req_id: this.nextReqId() });
  }

  async browseHostDir(path?: string | null): Promise<boolean> {
    const reqId = this.nextReqId();
    this.pendingBrowseReqs.add(reqId);
    this.workspace.setDirLoading(true);
    return this.sendMux({ type: "browse_host_dir", req_id: reqId, path: path ?? null });
  }

  async searchWorkspaceEntries(
    threadId: string,
    query: string,
    kind: RemoteSearchKind = "all",
    limit = 40
  ): Promise<boolean> {
    return this.sendMux({
      type: "search_workspace_entries",
      req_id: this.nextReqId(),
      thread_id: threadId,
      query,
      kind,
      limit,
    });
  }

  async selectThread(threadId: string | null): Promise<void> {
    this.thread.setActiveThread(threadId);
    if (!threadId) {
      await this.sendMux({ type: "unsubscribe_thread" });
      return;
    }
    await this.subscribeThread(threadId);
  }

  async subscribeThread(threadId: string): Promise<boolean> {
    const reqId = this.nextReqId();
    const lastRevision = this.thread.getLastRevision(threadId);
    this.pendingSubReqs.set(reqId, threadId);
    return this.sendMux({
      type: "subscribe_thread",
      req_id: reqId,
      thread_id: threadId,
      last_revision: lastRevision,
    });
  }

  async createThread(req: RemoteCreateThreadRequest): Promise<boolean> {
    return this.sendMux({ type: "create_thread", req_id: this.nextReqId(), ...req });
  }

  async sendPrompt(
    threadId: string,
    prompt: string,
    chips?: RemoteContextChip[]
  ): Promise<boolean> {
    return this.sendMux({
      type: "send_prompt",
      req_id: this.nextReqId(),
      thread_id: threadId,
      prompt,
      ...(chips && chips.length > 0 ? { chips } : {}),
    });
  }

  async submitComposer(threadId: string): Promise<boolean> {
    const payload = this.composer.submitDraftWithChips(threadId);
    if (!payload) return false;
    return payload.chips.length > 0
      ? this.sendPrompt(threadId, payload.text, payload.chips)
      : this.sendPrompt(threadId, payload.text);
  }

  async setThreadConfig(
    threadId: string,
    config: {
      scenario?: string | null;
      work_mode?: string | null;
      model_id?: string | null;
      agent_backend?: string | null;
      reasoning_effort?: string | null;
    }
  ): Promise<boolean> {
    return this.sendMux({
      type: "set_thread_config",
      req_id: this.nextReqId(),
      thread_id: threadId,
      ...config,
    });
  }

  async updateThreadMeta(
    threadId: string,
    update: { title?: string | null; pinned?: boolean | null; archived?: boolean | null }
  ): Promise<boolean> {
    return this.sendMux({
      type: "update_thread_meta",
      req_id: this.nextReqId(),
      thread_id: threadId,
      ...update,
    });
  }

  async deleteThread(threadId: string): Promise<boolean> {
    const sent = await this.sendMux({
      type: "delete_thread",
      req_id: this.nextReqId(),
      thread_id: threadId,
    });
    if (sent) {
      this.workspace.removeThread(threadId);
      if (this.thread.getState().activeThreadId === threadId) {
        this.thread.setActiveThread(null);
      }
    }
    return sent;
  }

  async manageQueue(
    threadId: string,
    action: RemoteQueueAction,
    msgId?: string | null
  ): Promise<boolean> {
    return this.sendMux({
      type: "manage_queue",
      req_id: this.nextReqId(),
      thread_id: threadId,
      action,
      msg_id: msgId ?? null,
    });
  }

  async dismissErrorBanner(threadId: string, bannerId: string): Promise<boolean> {
    return this.sendMux({
      type: "dismiss_error_banner",
      req_id: this.nextReqId(),
      thread_id: threadId,
      banner_id: bannerId,
    });
  }

  async resolveApproval(
    threadId: string,
    cardId: string,
    decision: RemoteApprovalDecision
  ): Promise<boolean> {
    return this.sendMux({
      type: "resolve_approval",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      decision,
    });
  }

  async answerQuestion(
    threadId: string,
    cardId: string,
    selectedIds: string[],
    customNote = ""
  ): Promise<boolean> {
    return this.sendMux({
      type: "answer_question",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      selected_ids: selectedIds,
      custom_note: customNote,
    });
  }

  async resolvePlan(threadId: string, cardId: string, approve: boolean): Promise<boolean> {
    return this.sendMux({
      type: "resolve_plan",
      req_id: this.nextReqId(),
      thread_id: threadId,
      card_id: cardId,
      approve,
    });
  }

  async rewindThread(
    threadId: string,
    targetMessageId: string,
    revertFiles = false
  ): Promise<boolean> {
    return this.sendMux({
      type: "rewind_thread",
      req_id: this.nextReqId(),
      thread_id: threadId,
      target_message_id: targetMessageId,
      revert_files: revertFiles,
    });
  }

  async cancelTurn(threadId: string): Promise<boolean> {
    return this.sendMux({ type: "cancel_turn", req_id: this.nextReqId(), thread_id: threadId });
  }

  async compactThread(threadId: string): Promise<boolean> {
    return this.sendMux({ type: "compact_thread", req_id: this.nextReqId(), thread_id: threadId });
  }

  async listThreadFiles(threadId: string, relDir?: string | null): Promise<boolean> {
    return this.sendMux({
      type: "list_thread_files",
      req_id: this.nextReqId(),
      thread_id: threadId,
      rel_dir: relDir ?? null,
    });
  }

  async readThreadFile(threadId: string, relPath: string): Promise<boolean> {
    return this.sendMux({
      type: "read_thread_file",
      req_id: this.nextReqId(),
      thread_id: threadId,
      rel_path: relPath,
    });
  }

  async getThreadGitStatus(threadId: string): Promise<boolean> {
    return this.sendMux({
      type: "get_thread_git_status",
      req_id: this.nextReqId(),
      thread_id: threadId,
    });
  }

  async gitThreadAction(
    threadId: string,
    action: RemoteGitAction,
    opts?: {
      path?: string | null;
      message?: string | null;
      branch?: string | null;
      stageAllIfNone?: boolean;
    }
  ): Promise<boolean> {
    return this.sendMux({
      type: "git_thread_action",
      req_id: this.nextReqId(),
      thread_id: threadId,
      action,
      path: opts?.path ?? null,
      message: opts?.message ?? null,
      branch: opts?.branch ?? null,
      stage_all_if_none: opts?.stageAllIfNone ?? false,
    });
  }

  async getThreadBlackboard(threadId: string): Promise<boolean> {
    return this.sendMux({
      type: "get_thread_blackboard",
      req_id: this.nextReqId(),
      thread_id: threadId,
    });
  }

  async getThreadTasks(threadId: string): Promise<boolean> {
    return this.sendMux({
      type: "get_thread_tasks",
      req_id: this.nextReqId(),
      thread_id: threadId,
    });
  }

  async mutateThreadTask(
    threadId: string,
    action: RemoteTaskAction,
    opts?: { itemId?: string | null; title?: string | null }
  ): Promise<boolean> {
    return this.sendMux({
      type: "mutate_thread_task",
      req_id: this.nextReqId(),
      thread_id: threadId,
      action,
      item_id: opts?.itemId ?? null,
      title: opts?.title ?? null,
    });
  }

  async getThreadSessionTree(threadId: string): Promise<boolean> {
    return this.sendMux({
      type: "get_thread_session_tree",
      req_id: this.nextReqId(),
      thread_id: threadId,
    });
  }

  async rewindSessionEvent(threadId: string, eventId: string): Promise<boolean> {
    return this.sendMux({
      type: "rewind_session_event",
      req_id: this.nextReqId(),
      thread_id: threadId,
      event_id: eventId,
    });
  }

  async listSchedules(): Promise<boolean> {
    return this.sendMux({ type: "list_schedules", req_id: this.nextReqId() });
  }

  async upsertSchedule(schedule: RemoteUpsertScheduleRequest): Promise<boolean> {
    return this.sendMux({ type: "upsert_schedule", req_id: this.nextReqId(), schedule });
  }

  async scheduleAction(scheduleId: string, action: RemoteScheduleAction): Promise<boolean> {
    return this.sendMux({
      type: "schedule_action",
      req_id: this.nextReqId(),
      schedule_id: scheduleId,
      action,
    });
  }

  async getSettingsOverview(): Promise<boolean> {
    return this.sendMux({ type: "get_settings_overview", req_id: this.nextReqId() });
  }

  async toggleModule(
    moduleId: string,
    opts?: { scope?: string | null; projectId?: string | null; threadId?: string | null }
  ): Promise<boolean> {
    return this.sendMux({
      type: "toggle_module",
      req_id: this.nextReqId(),
      module_id: moduleId,
      scope: opts?.scope ?? null,
      project_id: opts?.projectId ?? null,
      thread_id: opts?.threadId ?? null,
    });
  }

  async managePairedDevice(
    action: RemoteDeviceAdminAction,
    targetId: string,
    role?: DeviceRole | null
  ): Promise<boolean> {
    return this.sendMux({
      type: "manage_paired_device",
      req_id: this.nextReqId(),
      action,
      target_id: targetId,
      role: role ?? null,
    });
  }

  async terminalOpen(threadId: string, cols = 100, rows = 28): Promise<boolean> {
    const reqId = this.nextReqId();
    this.pendingTerminalOpenReqs.set(reqId, threadId);
    this.terminal.markOpening(threadId);
    const ok = await this.sendMux({
      type: "terminal_open",
      req_id: reqId,
      thread_id: threadId,
      cols,
      rows,
    });
    if (!ok) {
      this.pendingTerminalOpenReqs.delete(reqId);
      this.terminal.setError(threadId, "Transport disconnected");
    }
    return ok;
  }

  async terminalInput(terminalId: string, data: string): Promise<boolean> {
    return this.sendMux({
      type: "terminal_input",
      req_id: this.nextReqId(),
      terminal_id: terminalId,
      data,
    });
  }

  async terminalResize(terminalId: string, cols: number, rows: number): Promise<boolean> {
    return this.sendMux({
      type: "terminal_resize",
      req_id: this.nextReqId(),
      terminal_id: terminalId,
      cols,
      rows,
    });
  }

  async terminalClose(terminalId: string): Promise<boolean> {
    return this.sendMux({
      type: "terminal_close",
      req_id: this.nextReqId(),
      terminal_id: terminalId,
    });
  }
}
