import type { RequestLog } from "@/data/types";
import type {
  CustomOperationKind,
  CustomProtocolOperation,
  CustomProtocolSpec,
  Endpoint,
} from "@/lib/api/schema";

export const CUSTOM_PROTOCOL_SCHEMA_ID = "qioqio.custom-llm-protocol/v1";

export const CUSTOM_OPERATION_META: Record<
  CustomOperationKind,
  { label: string; desc: string; short: string; defaultMethod: string; defaultStreaming: CustomProtocolOperation["streaming"] }
> = {
  chat_send: {
    label: "聊天对话",
    short: "对话",
    desc: "发送新消息或流式补全响应（支持能力增强与多轮 SSE 提取）",
    defaultMethod: "POST",
    defaultStreaming: "sse",
  },
  chat_edit: {
    label: "重写 / 编辑会话",
    short: "编辑会话",
    desc: "编辑用户历史消息并重发分支回复，继承 parent_message_id 与会话上下文",
    defaultMethod: "PUT",
    defaultStreaming: "sse",
  },
  chat_regenerate: {
    label: "重新生成 / 续写",
    short: "重新生成",
    desc: "基于已有节点重新生成或继续输出未完回复",
    defaultMethod: "POST",
    defaultStreaming: "sse",
  },
  chat_stop: {
    label: "停止生成",
    short: "停止",
    desc: "中止正在进行中的流式响应任务",
    defaultMethod: "POST",
    defaultStreaming: "json",
  },
  file_upload: {
    label: "上传文件",
    short: "上传文件",
    desc: "图片、文档、代码等多模态附件上传（默认二进制流式透传，不改写大文件）",
    defaultMethod: "POST",
    defaultStreaming: "json",
  },
  file_download: {
    label: "下载文件",
    short: "下载文件",
    desc: "下载生成产物、导出会话或附件内容（二进制流式直通）",
    defaultMethod: "GET",
    defaultStreaming: "binary",
  },
  session_manage: {
    label: "会话管理",
    short: "会话管理",
    desc: "创建、列举、重命名、分支切换或删除会话记录",
    defaultMethod: "GET",
    defaultStreaming: "json",
  },
  model_list: {
    label: "模型探测",
    short: "模型列表",
    desc: "查询站点或网关当前可用模型清单与配额信息",
    defaultMethod: "GET",
    defaultStreaming: "json",
  },
  feedback: {
    label: "反馈 / 评分",
    short: "反馈",
    desc: "点赞/点踩或上报回复质量反馈",
    defaultMethod: "POST",
    defaultStreaming: "json",
  },
  auth_challenge: {
    label: "鉴权 / 风控退避",
    short: "风控退避",
    desc: "登录校验、PoW/验证码/限流接口，强制只读安全透传绝不干预",
    defaultMethod: "POST",
    defaultStreaming: "json",
  },
};

export function inferOperationKindFromRequest(
  method?: string,
  path?: string,
  protocol?: string,
): CustomOperationKind {
  const m = (method ?? "POST").toUpperCase();
  const p = (path ?? "/").split("?")[0].toLowerCase();

  if (
    p.includes("upload") ||
    p.includes("attachment") ||
    p.includes("multipart") ||
    (m === "POST" && p.includes("/file")) ||
    (m === "PUT" && p.includes("/file"))
  ) {
    return "file_upload";
  }
  if (
    p.includes("download") ||
    p.includes("export") ||
    (m === "GET" && (p.includes("/file") || p.includes("/blob") || p.includes("/asset")))
  ) {
    return "file_download";
  }
  if (p.includes("edit") || m === "PUT" || m === "PATCH") {
    return "chat_edit";
  }
  if (p.includes("regenerate") || p.includes("retry") || p.includes("continue")) {
    return "chat_regenerate";
  }
  if (p.includes("stop") || p.includes("cancel") || p.includes("abort")) {
    return "chat_stop";
  }
  if (
    p.includes("pow") ||
    p.includes("challenge") ||
    p.includes("captcha") ||
    p.includes("auth") ||
    p.includes("login")
  ) {
    return "auth_challenge";
  }
  if (p.includes("model")) {
    return "model_list";
  }
  if (
    p.includes("session") ||
    p.includes("conversation") ||
    p.includes("thread") ||
    p.includes("history") ||
    m === "DELETE"
  ) {
    return "session_manage";
  }
  if (p.includes("feedback") || p.includes("rating") || p.includes("vote")) {
    return "feedback";
  }
  if (protocol === "ws" || m === "POST") {
    return "chat_send";
  }
  return m === "GET" ? "session_manage" : "chat_send";
}

export function sanitizeSlug(raw: string, fallback = "custom-endpoint"): string {
  const slug = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return slug || fallback;
}

export function stripQuery(path?: string): string {
  const clean = (path ?? "/").split("?")[0].trim();
  return clean || "/";
}

export function suggestStandardProtocol(req: Pick<RequestLog, "path" | "protocol">): string {
  const p = stripQuery(req.path).toLowerCase();
  if (p.includes("/messages")) return "anthropic_messages";
  if (p.includes("/responses") || req.protocol === "ws") return "openai_responses";
  if (p.includes("generatecontent")) return "gemini";
  if (p.includes("/v1/chat/completions")) return "openai_compat";
  return "custom_web";
}

export function buildEndpointFromRequest(
  req: Pick<RequestLog, "endpoint" | "method" | "path" | "protocol">,
  adapter: string,
  customId?: string,
  provider?: string,
): Endpoint {
  const host = req.endpoint.trim().toLowerCase();
  const cleanPath = stripQuery(req.path);
  const method = (req.method ?? "POST").toUpperCase();
  const isWs = req.protocol === "ws" || cleanPath.includes("/ws") || cleanPath.includes("realtime");
  return {
    id: customId?.trim() || `custom-${sanitizeSlug(host)}`,
    provider: provider?.trim() || "custom",
    hosts: host ? [host] : [],
    ports: [443],
    protocols: isWs ? ["https", "websocket"] : ["https"],
    adapter,
    routes: [
      {
        path: cleanPath,
        methods: [method],
        protocols: isWs ? ["websocket"] : ["https"],
      },
    ],
    enabled: true,
    custom: true,
  };
}

export function buildOperationFromRequest(
  req: Pick<RequestLog, "method" | "path" | "protocol">,
  kindOverride?: CustomOperationKind,
): CustomProtocolOperation {
  const cleanPath = stripQuery(req.path);
  const method = (req.method ?? "POST").toUpperCase();
  const kind = kindOverride ?? inferOperationKindFromRequest(method, cleanPath, req.protocol);
  const meta = CUSTOM_OPERATION_META[kind];
  const isWs = req.protocol === "ws";
  const isFile = kind === "file_upload" || kind === "file_download";

  return {
    id: sanitizeSlug(`${kind}-${cleanPath}`, kind),
    kind,
    label: meta.label,
    methods: [method],
    path: cleanPath,
    protocols: isWs ? ["websocket"] : ["https"],
    streaming: isWs ? "websocket" : meta.defaultStreaming,
    contentType:
      kind === "file_upload"
        ? "multipart/form-data"
        : kind === "file_download"
          ? undefined
          : "application/json",
    requestMapping:
      kind === "chat_send" || kind === "chat_edit" || kind === "chat_regenerate"
        ? {
            promptPath: "/prompt",
            messagesPath: "/messages",
            modelPath: "/model",
            sessionIdPath: "/conversation_id",
            parentMessageIdPath: "/parent_message_id",
            attachmentsPath: "/attachments",
            preambleMode: "prepend_system_message",
          }
        : undefined,
    responseMapping:
      kind === "chat_send" || kind === "chat_edit" || kind === "chat_regenerate"
        ? {
            sseEventField: "event",
            contentPointers: ["/choices/0/delta/content", "/delta/text", "/content"],
            thinkingPointers: ["/choices/0/delta/reasoning_content", "/delta/thinking"],
            messageIdPointers: ["/message_id", "/response_message_id"],
            doneMarkers: ["[DONE]"],
            doneEvents: ["close", "finish"],
            jsonTextPointers: ["/choices/0/message/content", "/text"],
          }
        : undefined,
    filePolicy: isFile
      ? {
          passthroughStream: true,
          maxSizeMb: kind === "file_upload" ? 100 : 256,
          fileIdResponsePointer: kind === "file_upload" ? "/data/file_id" : undefined,
          redactFilename: false,
          auditOnly: false,
        }
      : undefined,
    capabilityEnhance: kind === "chat_send" || kind === "chat_edit",
    enabled: true,
  };
}

export function buildCustomProtocolDraftFromRequest(
  req: Pick<RequestLog, "endpoint" | "method" | "path" | "protocol">,
): CustomProtocolSpec {
  const host = req.endpoint.trim().toLowerCase();
  const capturedOp = buildOperationFromRequest(req);
  const ops: CustomProtocolOperation[] = [capturedOp];

  const hasKind = (k: CustomOperationKind) => ops.some((o) => o.kind === k);
  if (!hasKind("chat_send")) {
    ops.push({
      id: "chat-send",
      kind: "chat_send",
      label: CUSTOM_OPERATION_META.chat_send.label,
      methods: ["POST"],
      path: "/api/chat/completions",
      protocols: ["https"],
      streaming: "sse",
      contentType: "application/json",
      requestMapping: {
        promptPath: "/prompt",
        messagesPath: "/messages",
        modelPath: "/model",
        sessionIdPath: "/conversation_id",
        parentMessageIdPath: "/parent_message_id",
        preambleMode: "prepend_system_message",
      },
      responseMapping: {
        contentPointers: ["/choices/0/delta/content", "/delta/text"],
        thinkingPointers: ["/choices/0/delta/reasoning_content"],
        messageIdPointers: ["/message_id"],
        doneMarkers: ["[DONE]"],
        jsonTextPointers: ["/choices/0/message/content"],
      },
      capabilityEnhance: true,
      enabled: true,
    });
  }
  if (!hasKind("chat_edit")) {
    ops.push({
      id: "chat-edit",
      kind: "chat_edit",
      label: CUSTOM_OPERATION_META.chat_edit.label,
      methods: ["PUT", "PATCH", "POST"],
      path: "/api/chat/edit*",
      protocols: ["https"],
      streaming: "sse",
      contentType: "application/json",
      requestMapping: {
        promptPath: "/prompt",
        sessionIdPath: "/conversation_id",
        parentMessageIdPath: "/parent_message_id",
        preambleMode: "prepend_prompt",
      },
      responseMapping: {
        contentPointers: ["/choices/0/delta/content", "/delta/text"],
        doneMarkers: ["[DONE]"],
      },
      capabilityEnhance: true,
      enabled: true,
    });
  }
  if (!hasKind("file_upload")) {
    ops.push({
      id: "file-upload",
      kind: "file_upload",
      label: CUSTOM_OPERATION_META.file_upload.label,
      methods: ["POST", "PUT"],
      path: "/api/files*",
      protocols: ["https"],
      streaming: "json",
      contentType: "multipart/form-data",
      filePolicy: {
        passthroughStream: true,
        maxSizeMb: 100,
        fileIdResponsePointer: "/data/file_id",
        redactFilename: false,
        auditOnly: false,
      },
      capabilityEnhance: false,
      enabled: true,
    });
  }
  if (!hasKind("file_download")) {
    ops.push({
      id: "file-download",
      kind: "file_download",
      label: CUSTOM_OPERATION_META.file_download.label,
      methods: ["GET"],
      path: "/api/files/*/download",
      protocols: ["https"],
      streaming: "binary",
      filePolicy: {
        passthroughStream: true,
        maxSizeMb: 256,
        redactFilename: false,
        auditOnly: false,
      },
      capabilityEnhance: false,
      enabled: true,
    });
  }

  return {
    $schema: CUSTOM_PROTOCOL_SCHEMA_ID,
    id: `custom-web-${sanitizeSlug(host)}`,
    name: `${host || "自定义站点"} Web/LLM 协议`,
    description: "从请求监控捕获生成，可继续编辑路径/JSON Pointer 或从外部 JSON 文件导入。",
    version: 1,
    enabled: true,
    hosts: host ? [host] : [],
    ports: [443],
    protocols: ["https"],
    provider: "custom-web",
    operations: ops,
    safety: {
      passthroughChallengeHeaders: ["x-ds-pow-response", "cf-mitigated"],
      passthroughChallengeStatuses: [401, 403, 429],
      redactHeaders: ["authorization", "cookie", "x-api-key"],
      preserveUnknownFields: true,
    },
    notes: [],
  };
}

export function appendOperationToProtocol(
  spec: CustomProtocolSpec,
  req: Pick<RequestLog, "method" | "path" | "protocol">,
): CustomProtocolSpec {
  const newOp = buildOperationFromRequest(req);
  const existingIdx = spec.operations.findIndex(
    (o) =>
      o.path === newOp.path &&
      o.methods.some((m) => newOp.methods.includes(m.toUpperCase())),
  );
  if (existingIdx >= 0) {
    return spec;
  }
  let opId = newOp.id;
  let counter = 2;
  while (spec.operations.some((o) => o.id === opId)) {
    opId = `${newOp.id}-${counter}`;
    counter += 1;
  }
  return {
    ...spec,
    operations: [...spec.operations, { ...newOp, id: opId }],
  };
}
