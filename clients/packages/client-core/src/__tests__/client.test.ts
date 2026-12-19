import type { RemoteMuxClientMsg, RemoteMuxServerMsg } from "@qioqio/protocol";
import { describe, expect, it, vi } from "vitest";
import { MemoryStorageAdapter } from "../adapters/types.js";
import { QioClient } from "../client/QioClient.js";
import { E2eeChannel, deriveChannel, generateKeypair } from "../crypto/e2ee.js";
import { bytesToHex, hexToBytes, utf8Encode } from "../crypto/encoding.js";
import {
  FakeTransportAdapter,
  RecordingNotificationAdapter,
  createRuntimeCryptoAdapter,
  jsonResponse,
} from "./testHelpers.js";

describe("QioClient end-to-end flows", () => {
  it("completes E2EE Relay pairing, persists session, resumes with last_revision on reconnect, and notifies approvals", async () => {
    const crypto = createRuntimeCryptoAdapter();
    const transport = new FakeTransportAdapter();
    const storage = new MemoryStorageAdapter();
    const notifications = new RecordingNotificationAdapter();
    const client = new QioClient({
      transport,
      crypto,
      storage,
      notifications,
      random: () => 0.5,
    });

    const bsBytes = crypto.getRandomValues(new Uint8Array(32));
    const bsHex = bytesToHex(bsBytes);
    const deviceToken = "dev-tok-secret-001";
    const deviceTokenPsk = await crypto.sha256(utf8Encode(deviceToken));

    let hostChannel: E2eeChannel | null = null;
    const receivedClientMsgs: RemoteMuxClientMsg[] = [];

    const sendFromHost = async (
      sock: (typeof transport.sockets)[number],
      msg: RemoteMuxServerMsg
    ) => {
      const env = await hostChannel!.encryptJson(msg);
      sock.emitServerMessage({ relay: "forward", peer_id: "p-1", payload: env });
    };

    transport.onSocketSend = (raw, sock) => {
      void (async () => {
        const wire = JSON.parse(raw) as { relay: string; payload: Record<string, unknown> };
        if (wire.relay !== "forward") return;

        if (wire.payload.e2ee_handshake === "client_hello") {
          const hs = wire.payload as { mode: string; client_pub_b64: string };
          const hostKp = generateKeypair(crypto);
          const psk = hs.mode === "pair" ? hexToBytes(bsHex) : deviceTokenPsk;
          hostChannel = await deriveChannel(
            crypto,
            hostKp,
            hs.client_pub_b64,
            "host-1",
            "host",
            psk
          );
          sock.emitServerMessage({
            relay: "forward",
            peer_id: "p-1",
            payload: {
              e2ee_handshake: "host_hello",
              host_pub_b64: hostKp.publicB64,
              mode: hs.mode,
            },
          });
          return;
        }

        if (!hostChannel) return;
        const clientMsg = (await hostChannel.decryptJson(wire.payload)) as RemoteMuxClientMsg;
        receivedClientMsgs.push(clientMsg);

        if (clientMsg.type === "pair_claim") {
          await sendFromHost(sock, {
            type: "pair_claimed",
            pair_id: clientMsg.pair_id,
            poll_secret: "ps-1",
            confirm_code: "654321",
          });
          // Simulate host approving right away for next poll
          setTimeout(() => {
            void sendFromHost(sock, {
              type: "pair_poll_result",
              outcome: {
                status: "approved",
                device_id: "dev-1",
                device_token: deviceToken,
                role: "admin",
              },
            });
          }, 15);
        } else if (clientMsg.type === "auth_verify") {
          await sendFromHost(sock, {
            type: "auth_ok",
            device_id: "dev-1",
            role: "admin",
            host_name: "Hunter Workstation",
          });
        } else if (clientMsg.type === "list_projects") {
          await sendFromHost(sock, {
            type: "projects",
            req_id: clientMsg.req_id,
            projects: [
              {
                id: "proj-1",
                name: "qioqio-harness",
                root_path: "/repo",
                default_branch: "main",
                is_remote: false,
              },
            ],
          });
        } else if (clientMsg.type === "list_workspaces") {
          await sendFromHost(sock, {
            type: "workspaces",
            req_id: clientMsg.req_id,
            recent_projects: [],
            allowed_roots: ["/repo"],
          });
        } else if (clientMsg.type === "list_threads") {
          await sendFromHost(sock, {
            type: "threads",
            req_id: clientMsg.req_id,
            threads: [],
          });
        } else if (clientMsg.type === "get_host_catalog") {
          await sendFromHost(sock, {
            type: "host_catalog",
            req_id: clientMsg.req_id,
            catalog: {
              models: [{ id: "claude-sonnet-4-5", label: "Claude Sonnet 4.5" }],
              agents: [{ id: "native", label: "QioQio", available: true }],
              scenarios: [{ id: "minimal", label: "Minimal" }],
              work_modes: ["act", "plan", "auto"],
              default_scenario: "minimal",
            },
          });
        } else if (clientMsg.type === "subscribe_thread") {
          if (clientMsg.last_revision === 5) {
            await sendFromHost(sock, { type: "ack", req_id: clientMsg.req_id, ok: true });
          } else {
            await sendFromHost(sock, {
              type: "thread_snapshot",
              req_id: clientMsg.req_id,
              snapshot: {
                thread: {
                  id: clientMsg.thread_id,
                  project_id: "proj-1",
                  project_name: "qioqio-harness",
                  title: "Audit",
                  status: "idle",
                  model_id: "claude-sonnet-4-5",
                  agent_backend: "native",
                  work_mode: "act",
                  updated_at: "12:00",
                  last_activity_ms: 1700000000000,
                  pending_approval_count: 0,
                  diff_added: 0,
                  diff_removed: 0,
                  is_streaming: false,
                  revision: 5,
                  scenario: "minimal",
                },
                timeline: [],
                diffs: [],
              },
            });
          }
        }
      })();
    };

    client.pairWithRelay({
      baseUrl: "https://relay.example.com",
      hostId: "host-1",
      pairId: "pair-1",
      bootstrapSecretHex: bsHex,
      deviceName: "iPhone",
      requestedRole: "admin",
    });

    // Socket 0 = pairing socket
    const pairSock = transport.sockets[0]!;
    pairSock.emitServerMessage({ relay: "host_online", host_id: "host-1" });

    // Wait for pairing approval & automatic authenticated reconnect
    await vi.waitFor(() => {
      expect(transport.sockets.length).toBeGreaterThanOrEqual(2);
    });
    const sessionSock = transport.sockets[1]!;
    sessionSock.emitServerMessage({ relay: "host_online", host_id: "host-1" });

    await vi.waitFor(() => {
      expect(client.connection.getState().authenticated).toBe(true);
    });

    expect(client.connection.getState().hostName).toBe("Hunter Workstation");
    expect(client.connection.getState().sasCode).toMatch(/^\d{6}$/);
    expect(client.workspace.getState().allowedRoots).toEqual(["/repo"]);
    expect(client.workspace.getState().catalog?.default_scenario).toBe("minimal");
    expect(storage.getItem("qioqio_companion_session_v2")).toContain(deviceToken);

    // Subscribe to thread-1 -> gets revision 5
    await client.selectThread("thread-1");
    await vi.waitFor(() => {
      expect(client.thread.getLastRevision("thread-1")).toBe(5);
    });

    // Approval notice triggers notification adapter
    await sendFromHost(sessionSock, {
      type: "notice",
      kind: "approval_needed",
      message: "Approve bash_pty",
      thread_id: "thread-1",
    });
    await vi.waitFor(() => {
      expect(notifications.events).toHaveLength(1);
    });
    expect(notifications.events[0]?.meta?.threadId).toBe("thread-1");

    // Drop socket & trigger immediate visibility restore -> reconnect sends last_revision: 5
    sessionSock.close(1006, "network_drop");
    client.visibilityRestore();
    await vi.waitFor(() => {
      expect(transport.sockets.length).toBeGreaterThanOrEqual(3);
    });
    const reconnectSock = transport.sockets[2]!;
    reconnectSock.emitServerMessage({ relay: "host_online", host_id: "host-1" });

    await vi.waitFor(() => {
      const subMsgs = receivedClientMsgs.filter((m) => m.type === "subscribe_thread");
      expect(subMsgs.length).toBeGreaterThanOrEqual(2);
      expect(subMsgs[subMsgs.length - 1]).toMatchObject({
        type: "subscribe_thread",
        thread_id: "thread-1",
        last_revision: 5,
      });
    });

    // Exercise lifecycle RPCs & Paste Pill submitComposer over E2EE
    await client.setThreadConfig("thread-1", {
      scenario: "code-audit",
      work_mode: "plan",
      model_id: "claude-sonnet-4-5",
      agent_backend: "native",
    });
    await client.resolvePlan("thread-1", "plan-1", true);
    await client.rewindThread("thread-1", "u-1", true);
    await client.searchWorkspaceEntries("thread-1", "e2ee", "file", 20);
    client.composer.handlePaste("thread-1", ["l1", "l2", "l3", "l4", "l5"].join("\n"));
    client.composer.setText("thread-1", "Review");
    await client.submitComposer("thread-1");

    await vi.waitFor(() => {
      expect(receivedClientMsgs.some((m) => m.type === "set_thread_config")).toBe(true);
      expect(receivedClientMsgs.some((m) => m.type === "resolve_plan")).toBe(true);
      expect(receivedClientMsgs.some((m) => m.type === "rewind_thread")).toBe(true);
      expect(receivedClientMsgs.some((m) => m.type === "search_workspace_entries")).toBe(true);
      const promptMsg = receivedClientMsgs.find((m) => m.type === "send_prompt");
      expect(promptMsg).toMatchObject({
        type: "send_prompt",
        thread_id: "thread-1",
        prompt: "l1\nl2\nl3\nl4\nl5\n\nReview",
      });
    });

    client.dispose();
  });

  it("supports DirectWsTicketTransport pairing, ws-ticket exchange, and revokes cleanly on 401", async () => {
    const crypto = createRuntimeCryptoAdapter();
    const transport = new FakeTransportAdapter();
    const storage = new MemoryStorageAdapter();
    const client = new QioClient({ transport, crypto, storage });

    let ticketCalls = 0;
    transport.httpHandler = async (url) => {
      if (url.endsWith("/api/remote/pair/claim")) {
        return jsonResponse(200, {
          pair_id: "pair-dir-1",
          poll_secret: "ps-dir",
          confirm_code: "112233",
        });
      }
      if (url.includes("/api/remote/pair/poll")) {
        return jsonResponse(200, {
          status: "approved",
          device_id: "dev-dir-1",
          device_token: "tok-dir-1",
          role: "operator",
        });
      }
      if (url.endsWith("/api/remote/ws-ticket")) {
        ticketCalls += 1;
        return jsonResponse(200, { ticket: "tic-abc", role: "operator" });
      }
      return jsonResponse(404, { error: "not_found" });
    };

    transport.onSocketSend = (raw, sock) => {
      const msg = JSON.parse(raw) as RemoteMuxClientMsg;
      if (msg.type === "browse_host_dir") {
        sock.emitServerMessage({
          type: "host_dir_listing",
          req_id: msg.req_id,
          current_path: "/repo",
          parent_path: null,
          entries: [{ name: "crates", path: "/repo/crates", is_dir: true, is_git_repo: false }],
        });
      }
    };

    await client.pairWithDirect({
      baseUrl: "http://127.0.0.1:8787",
      pairId: "pair-dir-1",
      deviceName: "Desktop Web",
      requestedRole: "operator",
    });

    await vi.waitFor(() => {
      expect(transport.sockets.length).toBe(1);
    }, { timeout: 3000 });

    expect(ticketCalls).toBe(1);
    expect(transport.sockets[0]?.url).toBe("ws://127.0.0.1:8787/api/remote/v2/ws?ticket=tic-abc");
    transport.sockets[0]!.emitOpen();
    transport.sockets[0]!.emitServerMessage({
      type: "auth_ok",
      device_id: "dev-dir-1",
      role: "operator",
      host_name: "Local Hub",
    });

    await vi.waitFor(() => {
      expect(client.connection.getState().authenticated).toBe(true);
    });

    await client.browseHostDir("/repo");
    await vi.waitFor(() => {
      expect(client.workspace.getState().dirListing?.current_path).toBe("/repo");
    });

    // Simulate 401 revocation on reconnect
    transport.httpHandler = async () => jsonResponse(401, { error: "unauthorized" });
    transport.sockets[0]!.close(1006, "drop");
    client.visibilityRestore();

    await vi.waitFor(() => {
      expect(client.connection.getState().authenticated).toBe(false);
      expect(storage.getItem("qioqio_companion_session_v2")).toBeNull();
    });

    client.dispose();
  });
});
