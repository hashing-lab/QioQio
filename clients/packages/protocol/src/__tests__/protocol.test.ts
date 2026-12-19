import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  E2eeEnvelopeSchema,
  PairPollOutcomeSchema,
  RelayHandshakeMsgSchema,
  RelayV2WireSchema,
  RemoteBrowseDirEntrySchema,
  RemoteDiffFileSchema,
  RemoteHostCatalogSchema,
  RemoteMuxClientMsgSchema,
  RemoteMuxServerMsgSchema,
  RemoteThreadSnapshotSchema,
  RemoteThreadSummarySchema,
  RemoteTimelineItemSchema,
  RemoteWorkspaceEntrySchema,
  parseClientMuxMsg,
  parseServerMuxMsg,
  validateGoldenFrame,
} from "../index.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const GOLDEN_FIXTURE_PATH = resolve(__dirname, "../../fixtures/golden_frames.ndjson");

describe("@qioqio/protocol schemas", () => {
  it("validates all RemoteMuxClientMsg variants bidirectionally", () => {
    const samples = [
      { type: "auth_verify", device_token: "tok-1" },
      { type: "pair_claim", pair_id: "pair-1", device_name: "iPhone", requested_role: "operator" },
      { type: "pair_poll", pair_id: "pair-1", poll_secret: "sec-1" },
      { type: "list_projects", req_id: "r1" },
      { type: "list_workspaces", req_id: "r2" },
      { type: "browse_host_dir", req_id: "r3", path: "/repo" },
      { type: "browse_host_dir", req_id: "r3b", path: null },
      { type: "search_workspace_entries", req_id: "r4", thread_id: "t1", query: "rs", kind: "file", limit: 40 },
      { type: "get_host_catalog", req_id: "r5" },
      { type: "list_threads", req_id: "r6" },
      { type: "subscribe_thread", req_id: "r7", thread_id: "t1", last_revision: 12 },
      { type: "unsubscribe_thread" },
      {
        type: "create_thread",
        req_id: "r8",
        project_id: "p1",
        title: "Audit",
        initial_prompt: "hi",
        scenario: "code-audit",
        work_mode: "plan",
        model_id: "claude-sonnet-4-5",
        agent_backend: "native",
        use_git_worktree: true,
        workdir_override: "/repo/sub",
      },
      { type: "send_prompt", req_id: "r9", thread_id: "t1", prompt: "hello" },
      {
        type: "set_thread_config",
        req_id: "r10",
        thread_id: "t1",
        scenario: "minimal",
        work_mode: "act",
        model_id: "gpt-5",
        agent_backend: "codex",
      },
      { type: "resolve_approval", req_id: "r11", thread_id: "t1", card_id: "c1", decision: "allow_once" },
      { type: "answer_question", req_id: "r12", thread_id: "t1", card_id: "q1", selected_ids: ["o1"], custom_note: "ok" },
      { type: "resolve_plan", req_id: "r13", thread_id: "t1", card_id: "pl1", approve: true },
      { type: "rewind_thread", req_id: "r14", thread_id: "t1", target_message_id: "m1", revert_files: false },
      { type: "cancel_turn", req_id: "r15", thread_id: "t1" },
      { type: "compact_thread", req_id: "r16", thread_id: "t1" },
      { type: "ping", ts_ms: 1700000000000 },
    ];

    for (const sample of samples) {
      const parsed = parseClientMuxMsg(sample);
      expect(parsed.ok).toBe(true);
      if (parsed.ok) {
        expect(JSON.parse(JSON.stringify(parsed.data))).toEqual(sample);
      }
    }
  });

  it("validates all RemoteMuxServerMsg variants and timeline items", () => {
    const timeline = [
      { kind: "user_message", id: "u1", text: "hi", timestamp: "12:00" },
      {
        kind: "assistant_turn",
        id: "a1",
        model_id: "claude-sonnet-4-5",
        agent_backend: "native",
        thinking_text: "hmm",
        thinking_duration_ms: 120,
        thinking_active: false,
        work_log: [
          {
            id: "w1",
            kind: "tool",
            title: "read",
            target: "src/lib.rs",
            status: "ok",
            duration_ms: 15,
            summary: "read 10 lines",
            detail_output: "fn main() {}",
            diff_stats: [3, 1],
          },
        ],
        markdown: "Done.",
        is_streaming: false,
        duration_ms: 500,
        tokens_in: 100,
        tokens_out: 42,
      },
      {
        kind: "approval_card",
        id: "c1",
        high_risk: true,
        tool_name: "bash_pty",
        target: "rm -rf /tmp/x",
        preview: "",
        reason: "destructive",
        supports_session: false,
        resolution: null,
      },
      {
        kind: "ask_user_card",
        id: "q1",
        question: "Proceed?",
        options: [{ id: "yes", label: "Yes", description: "Continue" }],
        multi_select: false,
        selected_ids: [],
        custom_note: "",
        submitted: false,
      },
      {
        kind: "proposed_plan_card",
        id: "p1",
        title: "Plan",
        markdown: "1. Edit\n2. Test",
        status: "pending",
      },
      {
        kind: "context_compaction",
        id: "cc1",
        summary: "Compacted",
        before_messages: 20,
        after_messages: 4,
        timestamp: "12:05",
      },
      {
        kind: "error_banner",
        id: "e1",
        title: "Failed",
        detail: "Timeout",
        dismissed: false,
      },
    ];

    const summary = {
      id: "t1",
      project_id: "proj-1",
      project_name: "qioqio-harness",
      title: "Session",
      status: "idle",
      model_id: "claude-sonnet-4-5",
      agent_backend: "native",
      work_mode: "act",
      updated_at: "12:00",
      last_activity_ms: 1700000000000,
      pending_approval_count: 0,
      diff_added: 1,
      diff_removed: 0,
      is_streaming: false,
      revision: 3,
      scenario: "minimal",
    };

    const diff = {
      id: "d1",
      path: "src/main.rs",
      status: "modified",
      added: 1,
      removed: 0,
      hunks: [
        {
          header: "@@ -1,1 +1,2 @@",
          lines: [
            { kind: "context", old_line: 1, new_line: 1, content: "fn main() {" },
            { kind: "add", old_line: null, new_line: 2, content: "println!(\"hi\");" },
          ],
        },
      ],
    };

    const snapshot = { thread: summary, timeline, diffs: [diff] };
    expect(RemoteThreadSummarySchema.safeParse(summary).success).toBe(true);
    expect(RemoteDiffFileSchema.safeParse(diff).success).toBe(true);
    expect(RemoteThreadSnapshotSchema.safeParse(snapshot).success).toBe(true);
    for (const item of timeline) {
      expect(RemoteTimelineItemSchema.safeParse(item).success).toBe(true);
    }

    const catalog = {
      models: [{ id: "claude-sonnet-4-5", label: "Claude Sonnet 4.5", provider: "anthropic" }],
      agents: [{ id: "native", label: "QioQio", available: true }],
      scenarios: [{ id: "minimal", label: "Minimal", description: "Default" }],
      work_modes: ["act", "plan", "auto"],
      default_scenario: "minimal",
    };
    expect(RemoteHostCatalogSchema.safeParse(catalog).success).toBe(true);

    const serverMsgs = [
      { type: "auth_ok", device_id: "dev-1", role: "admin", host_name: "Workstation" },
      { type: "pair_claimed", pair_id: "p1", poll_secret: "ps", confirm_code: "123456" },
      {
        type: "pair_poll_result",
        outcome: { status: "approved", device_id: "dev-1", device_token: "tok", role: "operator" },
      },
      { type: "projects", req_id: "r1", projects: [{ id: "p1", name: "repo", root_path: "/repo", default_branch: "main", is_remote: false }] },
      { type: "workspaces", req_id: "r2", recent_projects: [], allowed_roots: ["/repo"] },
      {
        type: "host_dir_listing",
        req_id: "r3",
        current_path: "/repo",
        parent_path: null,
        entries: [{ name: "crates", path: "/repo/crates", is_dir: true, is_git_repo: false }],
      },
      {
        type: "workspace_entries",
        req_id: "r4",
        thread_id: "t1",
        entries: [{ kind: "skill", name: "smart-contract-audit", description: "Audit", source: "workspace" }],
      },
      { type: "host_catalog", req_id: "r5", catalog },
      { type: "threads", req_id: "r6", threads: [summary] },
      { type: "thread_snapshot", req_id: "r7", snapshot },
      { type: "thread_created", req_id: "r8", thread: summary },
      { type: "ack", req_id: "r9", ok: true },
      { type: "notice", kind: "approval_needed", message: "Pending", thread_id: "t1" },
      { type: "error", req_id: "r10", code: "forbidden", message: "Denied" },
      { type: "pong", ts_ms: 1700000000000 },
    ];

    for (const msg of serverMsgs) {
      const parsed = parseServerMuxMsg(msg);
      expect(parsed.ok).toBe(true);
      if (parsed.ok) {
        expect(JSON.parse(JSON.stringify(parsed.data))).toEqual(msg);
      }
    }
  });

  it("validates relay, handshake, envelope, workspace entry, browse dir, and pair poll schemas", () => {
    expect(
      RelayV2WireSchema.safeParse({ relay: "forward", peer_id: "p-1", payload: { x: 1 } }).success
    ).toBe(true);
    expect(RelayV2WireSchema.safeParse({ relay: "host_online", host_id: "h-1" }).success).toBe(true);
    expect(
      RelayHandshakeMsgSchema.safeParse({
        e2ee_handshake: "client_hello",
        mode: "pair",
        client_pub_b64: "AAAA",
        pair_id: "pair-1",
      }).success
    ).toBe(true);
    expect(
      E2eeEnvelopeSchema.safeParse({
        version: 1,
        room_id: "h-1",
        sender: "client",
        seq: 1,
        ciphertext_b64: "AAAA",
      }).success
    ).toBe(true);
    expect(
      PairPollOutcomeSchema.safeParse({
        status: "pending",
        confirm_code: "123456",
        expires_at_ms: 1700000000000,
      }).success
    ).toBe(true);
    expect(
      RemoteWorkspaceEntrySchema.safeParse({
        kind: "file",
        name: "src/lib.rs",
        description: "src",
        source: "rs",
      }).success
    ).toBe(true);
    expect(
      RemoteBrowseDirEntrySchema.safeParse({
        name: "repo",
        path: "/repo",
        is_dir: true,
        is_git_repo: true,
      }).success
    ).toBe(true);
    expect(RemoteMuxClientMsgSchema.safeParse({ type: "unknown_msg" }).success).toBe(false);
    expect(RemoteMuxServerMsgSchema.safeParse({ type: "auth_ok", role: "superadmin" }).success).toBe(false);
  });

  it("validates Rust-exported fixtures/golden_frames.ndjson bidirectionally when present", () => {
    if (!existsSync(GOLDEN_FIXTURE_PATH)) {
      console.warn(
        `[protocol.test] fixtures/golden_frames.ndjson not yet generated at ${GOLDEN_FIXTURE_PATH}; skipping golden fixture check until M1 exports it.`
      );
      return;
    }

    const lines = readFileSync(GOLDEN_FIXTURE_PATH, "utf8")
      .split("\n")
      .map((l) => l.trim())
      .filter((l) => l.length > 0);
    expect(lines.length).toBeGreaterThan(0);

    for (const [idx, line] of lines.entries()) {
      const record = JSON.parse(line) as { schema: string; payload: unknown };
      const parsed = validateGoldenFrame(record.schema, record.payload);
      expect(
        parsed.ok,
        `Golden frame line ${idx + 1} (${record.schema}) failed validation: ${
          parsed.ok ? "" : parsed.error.message
        }`
      ).toBe(true);
      if (parsed.ok) {
        expect(JSON.parse(JSON.stringify(parsed.data))).toEqual(record.payload);
      }
    }
  });
});
