import * as React from "react";
import { Download, FileJson, Plus, Trash2, Upload } from "lucide-react";
import type { RequestLog } from "@/data/types";
import type {
  CustomOperationKind,
  CustomProtocolOperation,
  CustomProtocolSpec,
} from "@/lib/api/schema";
import {
  CUSTOM_OPERATION_META,
  CUSTOM_PROTOCOL_SCHEMA_ID,
  appendOperationToProtocol,
  buildCustomProtocolDraftFromRequest,
  buildEndpointFromRequest,
  inferOperationKindFromRequest,
  sanitizeSlug,
  stripQuery,
  suggestStandardProtocol,
} from "@/core/customProtocolPresets";
import { useQio } from "@/store/useQio";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";

export type CustomProtocolModalState =
  | { kind: "closed" }
  | { kind: "quick-endpoint"; request: RequestLog }
  | { kind: "custom-protocol"; initialSpec: CustomProtocolSpec; isNew?: boolean }
  | { kind: "import-json" };

const STANDARD_ADAPTER_OPTIONS = [
  { value: "custom_web", label: "自定义 Web/LLM (custom_web)" },
  { value: "openai_compat", label: "OpenAI 兼容 (openai_compat)" },
  { value: "openai_responses", label: "OpenAI Responses (openai_responses)" },
  { value: "anthropic_messages", label: "Anthropic Messages (anthropic_messages)" },
  { value: "gemini", label: "Gemini (gemini，仅识别透传)" },
];

const OPERATION_KINDS = Object.keys(CUSTOM_OPERATION_META) as CustomOperationKind[];

export function CustomProtocolModal({
  state,
  onClose,
}: {
  state: CustomProtocolModalState;
  onClose: () => void;
}) {
  if (state.kind === "closed") return null;
  if (state.kind === "quick-endpoint") {
    return <QuickEndpointSheet request={state.request} onClose={onClose} />;
  }
  if (state.kind === "import-json") {
    return <ImportProtocolJsonSheet onClose={onClose} />;
  }
  return <CustomProtocolEditorSheet initialSpec={state.initialSpec} isNew={state.isNew} onClose={onClose} />;
}

function QuickEndpointSheet({
  request,
  onClose,
}: {
  request: RequestLog;
  onClose: () => void;
}) {
  const s = useQio();
  const [adapter, setAdapter] = React.useState(() => suggestStandardProtocol(request));
  const [host, setHost] = React.useState(() => request.endpoint.trim());
  const [routePath, setRoutePath] = React.useState(() => stripQuery(request.path));
  const [method, setMethod] = React.useState(() => (request.method ?? "POST").toUpperCase());
  const [provider, setProvider] = React.useState(() => request.provider || "custom");
  const [saving, setSaving] = React.useState(false);

  const existingCustom = s.customProtocols.find((p) =>
    p.hosts.some((h) => h.toLowerCase() === host.toLowerCase()),
  );

  const submit = async () => {
    if (!host.trim()) return;
    setSaving(true);
    try {
      if (adapter === "custom_web") {
        const base =
          existingCustom ??
          buildCustomProtocolDraftFromRequest({
            ...request,
            endpoint: host.trim(),
            method,
            path: routePath,
          });
        const merged = existingCustom
          ? appendOperationToProtocol(base, { ...request, method, path: routePath })
          : base;
        if (await s.saveCustomProtocol(merged, true)) {
          onClose();
        }
      } else {
        const ep = buildEndpointFromRequest(
          { ...request, endpoint: host.trim(), method, path: routePath },
          adapter,
          `custom-${sanitizeSlug(host)}`,
          provider,
        );
        if (await s.quickRegisterEndpoint(ep)) {
          onClose();
        }
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <Sheet
      open
      onOpenChange={(v) => !v && onClose()}
      title="快速加入 LLM Endpoint 注册表"
      description="将该主机与路径登记到 Gateway 白名单；网页版自定义路径建议选择「自定义 Web/LLM」。"
      footer={
        <>
          <Button size="md" onClick={onClose}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={saving || !host.trim()} onClick={() => void submit()}>
            {adapter === "custom_web" ? "加入并生成自定义 Web 规则" : "加入注册表"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-center gap-3 px-5 py-4 text-[12px]">
        <span className="text-right text-fg-2">主机域名</span>
        <Input value={host} onChange={(e) => setHost(e.target.value)} className="font-mono" />

        <span className="text-right text-fg-2">适配器协议</span>
        <Select
          value={adapter}
          onChange={setAdapter}
          options={STANDARD_ADAPTER_OPTIONS}
          size="md"
        />

        <span className="text-right text-fg-2">请求方法</span>
        <Select
          value={method}
          onChange={setMethod}
          options={["POST", "GET", "PUT", "PATCH", "DELETE"].map((m) => ({ value: m, label: m }))}
          size="md"
          className="w-32"
        />

        <span className="text-right text-fg-2">匹配路径</span>
        <Input value={routePath} onChange={(e) => setRoutePath(e.target.value)} className="font-mono" />

        {adapter !== "custom_web" && (
          <>
            <span className="text-right text-fg-2">Provider 标识</span>
            <Input value={provider} onChange={(e) => setProvider(e.target.value)} className="font-mono" />
          </>
        )}

        {adapter === "custom_web" && (
          <div className="col-span-2 rounded-lg border border-line bg-surface px-3 py-2.5 text-[11.5px] text-fg-2">
            {existingCustom ? (
              <span>
                将自动把当前路径（推断操作类型：
                <strong className="text-fg">
                  {CUSTOM_OPERATION_META[inferOperationKindFromRequest(method, routePath, request.protocol)].label}
                </strong>
                ）追加到已有协议「{existingCustom.name}」并同步生效。
              </span>
            ) : (
              <span>
                将自动生成覆盖<strong>聊天对话 / 重写编辑会话 / 上传文件 / 下载文件</strong>的自定义 Web/LLM 规则并同步注册。
              </span>
            )}
          </div>
        )}
      </div>
    </Sheet>
  );
}

function CustomProtocolEditorSheet({
  initialSpec,
  isNew,
  onClose,
}: {
  initialSpec: CustomProtocolSpec;
  isNew?: boolean;
  onClose: () => void;
}) {
  const s = useQio();
  const [tab, setTab] = React.useState<"visual" | "json">("visual");
  const [spec, setSpec] = React.useState<CustomProtocolSpec>(() => structuredClone(initialSpec));
  const [jsonText, setJsonText] = React.useState(() => JSON.stringify(initialSpec, null, 2));
  const [jsonError, setJsonError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);

  const updateSpec = (next: CustomProtocolSpec) => {
    setSpec(next);
    setJsonText(JSON.stringify(next, null, 2));
    setJsonError(null);
  };

  const handleJsonChange = (raw: string) => {
    setJsonText(raw);
    try {
      const parsed = JSON.parse(raw) as CustomProtocolSpec;
      setSpec(parsed);
      setJsonError(null);
    } catch (e) {
      setJsonError(e instanceof Error ? e.message : "JSON 解析失败");
    }
  };

  const handleFileImport = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    const text = await file.text();
    try {
      const parsed = JSON.parse(text) as unknown;
      let first: CustomProtocolSpec | undefined;
      if (Array.isArray(parsed)) {
        first = parsed[0] as CustomProtocolSpec | undefined;
      } else if (parsed && typeof parsed === "object") {
        const obj = parsed as Record<string, unknown>;
        if (Array.isArray(obj.protocols) && obj.protocols.length > 0 && typeof obj.protocols[0] === "object") {
          first = obj.protocols[0] as CustomProtocolSpec;
        } else {
          first = obj as unknown as CustomProtocolSpec;
        }
      }
      if (first && typeof first === "object") {
        updateSpec(first);
        setTab("json");
      }
    } catch (err) {
      setJsonError(err instanceof Error ? err.message : "读取 JSON 文件失败");
    } finally {
      e.target.value = "";
    }
  };

  const exportJson = () => {
    const blob = new Blob([JSON.stringify(spec, null, 2) + "\n"], {
      type: "application/json;charset=utf-8",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${sanitizeSlug(spec.id, "custom-protocol")}.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const addOperation = (kind: CustomOperationKind) => {
    const meta = CUSTOM_OPERATION_META[kind];
    let opId = sanitizeSlug(kind, "op");
    let i = 2;
    while (spec.operations.some((o) => o.id === opId)) {
      opId = `${sanitizeSlug(kind, "op")}-${i}`;
      i += 1;
    }
    const newOp: CustomProtocolOperation = {
      id: opId,
      kind,
      label: meta.label,
      methods: [meta.defaultMethod],
      path:
        kind === "file_upload"
          ? "/api/files/upload"
          : kind === "file_download"
            ? "/api/files/*/download"
            : kind === "chat_edit"
              ? "/api/chat/edit*"
              : "/api/chat/*",
      protocols: ["https"],
      streaming: meta.defaultStreaming,
      contentType:
        kind === "file_upload"
          ? "multipart/form-data"
          : kind === "file_download"
            ? undefined
            : "application/json",
      capabilityEnhance: kind === "chat_send" || kind === "chat_edit",
      enabled: true,
    };
    updateSpec({ ...spec, operations: [...spec.operations, newOp] });
  };

  const save = async () => {
    if (jsonError) return;
    setSaving(true);
    try {
      const payload: CustomProtocolSpec = {
        ...spec,
        $schema: spec.$schema || CUSTOM_PROTOCOL_SCHEMA_ID,
      };
      if (await s.saveCustomProtocol(payload, true)) {
        onClose();
      }
    } finally {
      setSaving(false);
    }
  };

  return (
    <Sheet
      open
      onOpenChange={(v) => !v && onClose()}
      title={isNew ? "新建自定义 Web/LLM 协议" : `编辑自定义协议：${spec.name}`}
      description="支持 10 类操作（对话 / 重写编辑 / 重新生成 / 停止 / 上传 / 下载 / 会话 / 模型 / 反馈 / 风控），保存后自动同步注册表。"
      className="w-[min(780px,calc(100%-32px))]"
      footer={
        <>
          <label className="mr-auto inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-line-strong px-2.5 py-1.5 text-[12px] hover:bg-hover">
            <Upload className="size-3.5" /> 从外部 JSON 载入
            <input type="file" accept=".json,application/json" className="hidden" onChange={(e) => void handleFileImport(e)} />
          </label>
          <Button size="md" onClick={exportJson}>
            <Download className="size-3.5" /> 导出 JSON
          </Button>
          <Button size="md" onClick={onClose}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={saving || Boolean(jsonError)} onClick={() => void save()}>
            保存并生效
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <div className="flex items-center gap-2 border-b border-line pb-2">
          <Button size="xs" variant={tab === "visual" ? "primary" : "default"} onClick={() => setTab("visual")}>
            可视化编辑（{spec.operations.length} 条操作）
          </Button>
          <Button size="xs" variant={tab === "json" ? "primary" : "default"} onClick={() => setTab("json")}>
            <FileJson className="size-3" /> JSON 源码编辑
          </Button>
          {jsonError && <span className="ml-auto text-[11px] text-err">JSON 语法错误：{jsonError}</span>}
        </div>

        {tab === "visual" ? (
          <div className="space-y-3">
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <div className="mb-1 text-[11px] text-fg-2">协议 ID</div>
                <Input
                  value={spec.id}
                  onChange={(e) => updateSpec({ ...spec, id: e.target.value })}
                  className="w-full font-mono"
                />
              </div>
              <div>
                <div className="mb-1 text-[11px] text-fg-2">显示名称</div>
                <Input
                  value={spec.name}
                  onChange={(e) => updateSpec({ ...spec, name: e.target.value })}
                  className="w-full"
                />
              </div>
              <div className="col-span-2">
                <div className="mb-1 text-[11px] text-fg-2">匹配域名（逗号分隔，支持通配符如 *.example.com）</div>
                <Input
                  value={spec.hosts.join(", ")}
                  onChange={(e) =>
                    updateSpec({
                      ...spec,
                      hosts: e.target.value
                        .split(",")
                        .map((x) => x.trim())
                        .filter(Boolean),
                    })
                  }
                  className="w-full font-mono"
                />
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <span className="text-[11.5px] font-medium text-fg">操作路由列表</span>
              <div className="flex flex-wrap gap-1">
                {(["chat_send", "chat_edit", "file_upload", "file_download", "chat_stop"] as CustomOperationKind[]).map(
                  (k) => (
                    <Button key={k} size="xs" onClick={() => addOperation(k)}>
                      <Plus className="size-3" /> {CUSTOM_OPERATION_META[k].short}
                    </Button>
                  ),
                )}
              </div>
            </div>

            <div className="divide-y divide-line rounded-lg border border-line">
              {spec.operations.map((op, idx) => (
                <div key={op.id} className="space-y-2 p-2.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <Switch
                      size="sm"
                      checked={op.enabled}
                      onChange={(v) => {
                        const next = [...spec.operations];
                        next[idx] = { ...op, enabled: v };
                        updateSpec({ ...spec, operations: next });
                      }}
                      label={`启用 ${op.id}`}
                    />
                    <Select
                      value={op.kind}
                      onChange={(v) => {
                        const next = [...spec.operations];
                        const k = v as CustomOperationKind;
                        next[idx] = { ...op, kind: k, label: op.label || CUSTOM_OPERATION_META[k].label };
                        updateSpec({ ...spec, operations: next });
                      }}
                      options={OPERATION_KINDS.map((k) => ({
                        value: k,
                        label: CUSTOM_OPERATION_META[k].label,
                      }))}
                      className="min-w-[140px]"
                    />
                    <Input
                      value={op.methods.join(",")}
                      onChange={(e) => {
                        const next = [...spec.operations];
                        next[idx] = {
                          ...op,
                          methods: e.target.value
                            .split(",")
                            .map((m) => m.trim().toUpperCase())
                            .filter(Boolean),
                        };
                        updateSpec({ ...spec, operations: next });
                      }}
                      placeholder="POST"
                      className="w-28 font-mono"
                    />
                    <Input
                      value={op.path}
                      onChange={(e) => {
                        const next = [...spec.operations];
                        next[idx] = { ...op, path: e.target.value };
                        updateSpec({ ...spec, operations: next });
                      }}
                      placeholder="/api/v1/chat/*"
                      className="min-w-[180px] flex-1 font-mono"
                    />
                    <button
                      type="button"
                      aria-label={`移除操作 ${op.id}`}
                      onClick={() => {
                        const next = spec.operations.filter((_, j) => j !== idx);
                        updateSpec({ ...spec, operations: next });
                      }}
                      className="rounded p-1 text-fg-3 hover:bg-hover hover:text-err"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 pl-9 text-[11px] text-fg-2">
                    <Chip>{op.streaming.toUpperCase()}</Chip>
                    <span>{CUSTOM_OPERATION_META[op.kind]?.desc}</span>
                  </div>
                </div>
              ))}
            </div>
          </div>
        ) : (
          <textarea
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            value={jsonText}
            onChange={(e) => handleJsonChange(e.target.value)}
            rows={18}
            className="w-full rounded-lg border border-line-strong bg-surface p-3 font-mono text-[11.5px] leading-relaxed focus:border-accent focus:outline-none"
          />
        )}
      </div>
    </Sheet>
  );
}

function ImportProtocolJsonSheet({ onClose }: { onClose: () => void }) {
  const s = useQio();
  const [raw, setRaw] = React.useState(() =>
    s.customProtocolTemplate ? JSON.stringify(s.customProtocolTemplate, null, 2) : "",
  );
  const [error, setError] = React.useState<string | null>(null);
  const [importing, setImporting] = React.useState(false);

  const handleFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setRaw(await file.text());
    setError(null);
    e.target.value = "";
  };

  const submit = async () => {
    try {
      JSON.parse(raw);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : "JSON 语法错误");
      return;
    }
    setImporting(true);
    try {
      const count = await s.importCustomProtocolsJson(raw, true);
      if (count != null) {
        onClose();
      }
    } finally {
      setImporting(false);
    }
  };

  return (
    <Sheet
      open
      onOpenChange={(v) => !v && onClose()}
      title="从外部 JSON 导入自定义 Web/LLM 协议"
      description="支持单条协议对象、协议数组或 { protocols: [...] } 文档格式；导入后自动校验并同步 LLM Endpoint 注册表。"
      className="w-[min(720px,calc(100%-32px))]"
      footer={
        <>
          <Button size="md" onClick={onClose}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={importing || !raw.trim()} onClick={() => void submit()}>
            校验并导入
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <div className="flex items-center gap-2">
          <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-line-strong px-2.5 py-1.5 text-[12px] hover:bg-hover">
            <Upload className="size-3.5" /> 选择外部 .json 文件
            <input type="file" accept=".json,application/json" className="hidden" onChange={(e) => void handleFile(e)} />
          </label>
          {s.customProtocolTemplate && (
            <Button
              size="sm"
              onClick={() => {
                setRaw(JSON.stringify(s.customProtocolTemplate, null, 2));
                setError(null);
              }}
            >
              填入标准示例模板
            </Button>
          )}
        </div>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={raw}
          onChange={(e) => {
            setRaw(e.target.value);
            setError(null);
          }}
          rows={16}
          placeholder="粘贴自定义 Web/LLM 协议 JSON 内容，或点击上方从文件导入…"
          className="w-full rounded-lg border border-line-strong bg-surface p-3 font-mono text-[11.5px] leading-relaxed focus:border-accent focus:outline-none"
        />
        {error && <div className="text-[11.5px] text-err">{error}</div>}
      </div>
    </Sheet>
  );
}
