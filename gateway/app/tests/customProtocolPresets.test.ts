import { describe, expect, it } from "bun:test";
import {
  appendOperationToProtocol,
  buildCustomProtocolDraftFromRequest,
  inferOperationKindFromRequest,
} from "../src/core/customProtocolPresets";

describe("customProtocolPresets", () => {
  it("infers chat_send, chat_edit, file_upload, and file_download accurately from method & path", () => {
    expect(inferOperationKindFromRequest("POST", "/api/v0/chat/completion")).toBe("chat_send");
    expect(inferOperationKindFromRequest("PUT", "/api/v1/messages/edit")).toBe("chat_edit");
    expect(inferOperationKindFromRequest("POST", "/api/v1/files/upload")).toBe("file_upload");
    expect(inferOperationKindFromRequest("GET", "/api/v1/files/f99/download")).toBe("file_download");
    expect(inferOperationKindFromRequest("POST", "/api/v1/chat/stop")).toBe("chat_stop");
    expect(inferOperationKindFromRequest("GET", "/api/v1/models")).toBe("model_list");
  });

  it("builds a complete custom protocol draft covering chat, edit, upload, and download", () => {
    const draft = buildCustomProtocolDraftFromRequest({
      endpoint: "chat.example.com",
      method: "POST",
      path: "/backend/v2/converse?stream=1",
      protocol: "sse",
    });

    expect(draft.id).toBe("custom-web-chat-example-com");
    expect(draft.hosts).toEqual(["chat.example.com"]);
    const kinds = draft.operations.map((o) => o.kind);
    expect(kinds).toContain("chat_send");
    expect(kinds).toContain("chat_edit");
    expect(kinds).toContain("file_upload");
    expect(kinds).toContain("file_download");
    expect(draft.operations[0].path).toBe("/backend/v2/converse");

    const updated = appendOperationToProtocol(draft, {
      endpoint: "chat.example.com",
      method: "POST",
      path: "/backend/v2/files/upload",
      protocol: "http",
    });
    expect(updated.operations.some((o) => o.path === "/backend/v2/files/upload" && o.kind === "file_upload")).toBe(true);
  });
});
