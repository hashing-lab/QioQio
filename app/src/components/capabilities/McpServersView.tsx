import * as React from "react";
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Link2,
  Lock,
  Pencil,
  Plug,
  PlugZap,
  Plus,
  RefreshCw,
  Trash2,
  Unplug,
} from "lucide-react";
import type { ExternalMcpServerConfig } from "@/lib/api/schema";
import { useQio } from "@/store/useQio";
import { effectiveMcpState, effectiveToolState } from "@/lib/capabilities/selectors";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function McpServersView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [sourceFilter, setSourceFilter] = React.useState("all");
  const [transportFilter, setTransportFilter] = React.useState("all");
  const [expanded, setExpanded] = React.useState<Record<string, boolean>>({});
  const [sheetOpen, setSheetOpen] = React.useState(false);
  const [snippetsOpen, setSnippetsOpen] = React.useState(false);
  const [editingOwn, setEditingOwn] = React.useState<ExternalMcpServerConfig | null>(null);
  const [busyServerId, setBusyServerId] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (snippetsOpen && !DEMO_MODE && !s.mcpClientSnippets) {
      void s.fetchMcpClientSnippets();
    }
  }, [snippetsOpen, s.mcpClientSnippets]);

  const filtered = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return snap.mcpServers.filter((srv) => {
      if (sourceFilter !== "all" && srv.source !== sourceFilter) return false;
      if (transportFilter !== "all" && srv.transport !== transportFilter) return false;
      if (!q) return true;
      return `${srv.name} ${srv.commandOrUrl} ${srv.sourceLabel} ${srv.configPath} ${srv.envKeys.join(" ")}`
        .toLowerCase()
        .includes(q);
    });
  }, [snap.mcpServers, query, sourceFilter, transportFilter]);

  const openEditOwn = (id: string) => {
    const own = s.externalMcpServers.find((x) => x.id === id) ?? null;
    setEditingOwn(own);
    setSheetOpen(true);
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-start justify-between gap-2.5">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <SearchInput
            value={query}
            onChange={setQuery}
            placeholder="搜索 MCP Server"
            className="min-w-[140px] max-w-[210px] flex-1"
          />
          <Select
            ariaLabel="按来源筛选 MCP"
            value={sourceFilter}
            onChange={setSourceFilter}
            options={[
              { value: "all", label: "全部来源" },
              ...snap.sources.map((src) => ({
                value: src.id,
                label: src.label,
              })),
            ]}
            className="w-[130px]"
          />
          <Select
            ariaLabel="按传输筛选 MCP"
            value={transportFilter}
            onChange={setTransportFilter}
            options={[
              { value: "all", label: "全部传输" },
              { value: "stdio", label: "stdio" },
              { value: "sse", label: "sse" },
              { value: "streamable_http", label: "streamable_http" },
            ]}
            className="w-[130px]"
          />
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button size="sm" onClick={() => setSnippetsOpen(true)}>
            <Link2 className="size-3" /> 连接外部 Agent
          </Button>
          <Button
            size="sm"
            variant="primary"
            onClick={() => {
              setEditingOwn(null);
              setSheetOpen(true);
            }}
          >
            <Plus className="size-3" /> 添加 MCP Server
          </Button>
        </div>
      </div>

      <SectionCard>
        {filtered.length === 0 ? (
          <div className="p-4">
            <EmptyState
              compact
              icon={<Plug className="size-4" />}
              title="暂无 MCP Server"
              action={
                <Button
                  size="sm"
                  onClick={() => {
                    setEditingOwn(null);
                    setSheetOpen(true);
                  }}
                >
                  添加 MCP Server
                </Button>
              }
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {filtered.map((srv) => {
              const srvEff = effectiveMcpState(srv, snap.governance);
              const isOpen = Boolean(expanded[srv.id]);
              const matchedTools = snap.tools.filter((t) => t.parentMcpId === srv.id);
              const canEditOwn = srv.source === "qioqio" && !srv.readOnly;
              const connTone =
                srv.connectionStatus === "connected"
                  ? "emerald"
                  : srv.connectionStatus === "connecting"
                    ? "blue"
                    : srv.connectionStatus === "error"
                      ? "red"
                      : "zinc";
              const connLabel =
                srv.connectionStatus === "connected"
                  ? "已连接"
                  : srv.connectionStatus === "connecting"
                    ? "连接中"
                    : srv.connectionStatus === "error"
                      ? "连接失败"
                      : "未连接";
              return (
                <div key={srv.id} className="px-3.5 py-2 text-[12px]">
                  <div className="flex items-center justify-between gap-3">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={() =>
                            setExpanded((prev) => ({ ...prev, [srv.id]: !prev[srv.id] }))
                          }
                          className="inline-flex min-w-0 items-center gap-1 text-[13px] font-medium text-fg hover:text-accent"
                        >
                          {isOpen ? (
                            <ChevronDown className="size-3.5 shrink-0 text-fg-3" />
                          ) : (
                            <ChevronRight className="size-3.5 shrink-0 text-fg-3" />
                          )}
                          <span className="truncate">{srv.name}</span>
                        </button>
                        <span className="shrink-0 text-[11.5px] text-fg-3">
                          {srv.sourceLabel} · {srv.transport}
                        </span>
                        {srv.readOnly && (
                          <span className="inline-flex shrink-0 items-center gap-0.5 text-[11px] text-fg-3">
                            <Lock className="size-2.5" /> 只读
                          </span>
                        )}
                        <StatusIndicator tone={connTone} label={connLabel} compact />
                      </div>
                      {srvEff.reason && (
                        <div className="mt-0.5 text-[11px] text-warn">{srvEff.reason}</div>
                      )}
                      {srv.lastError && (
                        <div className="mt-0.5 text-[11px] text-err">{srv.lastError}</div>
                      )}
                    </div>

                    <div className="flex shrink-0 items-center gap-2">
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() =>
                          setExpanded((prev) => ({ ...prev, [srv.id]: !prev[srv.id] }))
                        }
                      >
                        Tools ({srv.declaredTools.length})
                      </Button>
                      <div className="flex items-center gap-1 text-[11px] text-fg-2">
                        <span>授权</span>
                        <Switch
                          size="sm"
                          checked={Boolean(srv.authorized)}
                          onChange={(v) => void s.authorizeMcpServer(srv.id, v)}
                          label={`授权连接 ${srv.name}`}
                        />
                      </div>
                      {srv.connectionStatus === "connected" ? (
                        <>
                          <Button
                            size="xs"
                            disabled={busyServerId === srv.id}
                            onClick={async () => {
                              setBusyServerId(srv.id);
                              try {
                                await s.refreshMcpServer(srv.id);
                              } finally {
                                setBusyServerId(null);
                              }
                            }}
                          >
                            <RefreshCw className="size-3" /> 刷新
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            disabled={busyServerId === srv.id}
                            onClick={async () => {
                              setBusyServerId(srv.id);
                              try {
                                await s.disconnectMcpServer(srv.id);
                              } finally {
                                setBusyServerId(null);
                              }
                            }}
                          >
                            <Unplug className="size-3" /> 断开
                          </Button>
                        </>
                      ) : (
                        <Button
                          size="xs"
                          variant="tinted"
                          disabled={
                            busyServerId === srv.id || !srv.authorized || !srvEff.enabled
                          }
                          onClick={async () => {
                            setBusyServerId(srv.id);
                            try {
                              await s.connectMcpServer(srv.id);
                            } finally {
                              setBusyServerId(null);
                            }
                          }}
                        >
                          <PlugZap className="size-3" />{" "}
                          {busyServerId === srv.id ? "连接中…" : "连接"}
                        </Button>
                      )}
                      <Switch
                        size="sm"
                        checked={srvEff.enabled}
                        onChange={(v) => void s.toggleMcpServerEnabled(srv.id, v)}
                        label={`启用 MCP Server ${srv.name}`}
                      />
                      {canEditOwn && (
                        <>
                          <Button
                            size="xs"
                            variant="ghost"
                            onClick={() => openEditOwn(srv.id)}
                            aria-label={`编辑 ${srv.name}`}
                          >
                            <Pencil className="size-3" />
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            className="text-err"
                            onClick={() => {
                              if (window.confirm(`确认删除 MCP Server「${srv.name}」？`)) {
                                s.deleteExternalMcp(srv.id);
                              }
                            }}
                            aria-label={`删除 ${srv.name}`}
                          >
                            <Trash2 className="size-3" />
                          </Button>
                        </>
                      )}
                    </div>
                  </div>

                  {isOpen && (
                    <div className="mt-3 space-y-2.5 border-t border-line pt-3 text-[11.5px]">
                      <div className="space-y-1 font-mono text-[11px] text-fg-2">
                        <div className="break-all">
                          命令 / URL：{srv.commandOrUrl}
                          {srv.args.length > 0 ? ` ${srv.args.join(" ")}` : ""}
                        </div>
                        <div className="text-fg-3">配置文件：{srv.configPath}</div>
                        {srv.envKeys.length > 0 && (
                          <div className="text-fg-3">环境变量键：{srv.envKeys.join(", ")}</div>
                        )}
                      </div>

                      <div>
                        <div className="mb-1 font-medium text-fg-2">
                          Tools（{srv.declaredTools.length}）
                        </div>
                        {srv.declaredTools.length === 0 ? (
                          <div className="text-fg-3">尚未获取工具列表，授权并连接后可刷新拉取。</div>
                        ) : (
                          <div className="divide-y divide-line rounded-lg border border-line">
                            {srv.declaredTools.map((dt) => {
                              const toolRec = matchedTools.find((t) => t.name === dt.name);
                              const toolEff = toolRec
                                ? effectiveToolState(toolRec, snap.mcpServers, s.plugins, snap.governance)
                                : { enabled: srvEff.enabled };
                              return (
                                <div
                                  key={dt.name}
                                  className="flex items-center justify-between gap-3 px-2.5 py-1.5"
                                >
                                  <div className="min-w-0">
                                    <span className="font-mono font-medium text-fg">{dt.name}</span>
                                    {dt.description && (
                                      <span className="ml-2 text-fg-3">{dt.description}</span>
                                    )}
                                  </div>
                                  {toolRec && (
                                    <Switch
                                      size="sm"
                                      disabled={!srvEff.enabled}
                                      checked={toolEff.enabled}
                                      onChange={(v) => void s.toggleMcpToolEnabled(toolRec.id, v)}
                                      label={`启用 MCP Tool ${dt.name}`}
                                    />
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>

                      {srv.declaredResources.length > 0 && (
                        <div>
                          <div className="mb-1 font-medium text-fg-2">
                            Resources（{srv.declaredResources.length}）
                          </div>
                          <div className="flex flex-wrap gap-1.5">
                            {srv.declaredResources.map((r) => (
                              <Chip key={r.name} mono>
                                {r.name}
                              </Chip>
                            ))}
                          </div>
                        </div>
                      )}

                      {srv.declaredPrompts.length > 0 && (
                        <div>
                          <div className="mb-1 font-medium text-fg-2">
                            Prompts（{srv.declaredPrompts.length}）
                          </div>
                          <div className="flex flex-wrap gap-1.5">
                            {srv.declaredPrompts.map((p) => (
                              <Chip key={p.name} mono>
                                {p.name}
                              </Chip>
                            ))}
                          </div>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      <Sheet
        open={snippetsOpen}
        onOpenChange={setSnippetsOpen}
        title="连接外部 Agent"
        description="复制片段以接入 QioQio MCP"
        className="w-[min(680px,calc(100%-32px))]"
        footer={
          <>
            {!DEMO_MODE && (
              <Button size="md" onClick={() => void s.fetchMcpClientSnippets()}>
                <RefreshCw className="size-3.5" /> 刷新片段
              </Button>
            )}
            <Button size="md" variant="primary" onClick={() => setSnippetsOpen(false)}>
              完成
            </Button>
          </>
        }
      >
        <div className="px-5 py-3 text-[12px]">
          {!s.mcpClientSnippets ? (
            <div className="py-6 text-center text-fg-3">
              {DEMO_MODE ? "演示模式下暂不生成本地连接配置。" : "连接后台服务后可获取接入配置片段。"}
            </div>
          ) : (
            <div className="space-y-3">
              {s.mcpClientSnippets.note && (
                <div className="text-[11.5px] text-fg-2">{s.mcpClientSnippets.note}</div>
              )}
              {s.mcpClientSnippets.snippets.claudeCode && (
                <SnippetCard
                  title={`Claude Code (${s.mcpClientSnippets.snippets.claudeCode.targetFile})`}
                  code={JSON.stringify(s.mcpClientSnippets.snippets.claudeCode.config, null, 2)}
                />
              )}
              {s.mcpClientSnippets.snippets.codex && (
                <SnippetCard
                  title={`Codex (${s.mcpClientSnippets.snippets.codex.targetFile})`}
                  code={s.mcpClientSnippets.snippets.codex.toml}
                />
              )}
              {s.mcpClientSnippets.snippets.streamableHttp && (
                <SnippetCard
                  title={`Streamable HTTP (${s.mcpClientSnippets.mcpEndpoint})`}
                  code={JSON.stringify(s.mcpClientSnippets.snippets.streamableHttp, null, 2)}
                />
              )}
            </div>
          )}
        </div>
      </Sheet>

      <OwnMcpSheet
        open={sheetOpen}
        initial={editingOwn}
        onOpenChange={(v) => {
          setSheetOpen(v);
          if (!v) setEditingOwn(null);
        }}
      />
    </div>
  );
}

function SnippetCard({ title, code }: { title: string; code: string }) {
  return (
    <div className="rounded-lg border border-line bg-surface p-3">
      <div className="mb-1.5 flex items-center justify-between gap-2">
        <span className="font-mono text-[11.5px] font-semibold text-fg">{title}</span>
        <Button
          size="xs"
          variant="ghost"
          onClick={() => void navigator.clipboard?.writeText(code)}
        >
          <Copy className="size-3" /> 复制
        </Button>
      </div>
      <pre className="thin-scroll overflow-x-auto rounded border border-line bg-black/[0.025] p-2 font-mono text-[11px] dark:bg-white/[0.03]">
        {code}
      </pre>
    </div>
  );
}

function OwnMcpSheet({
  open,
  initial,
  onOpenChange,
}: {
  open: boolean;
  initial: ExternalMcpServerConfig | null;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const isEdit = Boolean(initial);
  const [name, setName] = React.useState("");
  const [transport, setTransport] = React.useState<"stdio" | "sse" | "streamable_http">("stdio");
  const [cmdLine, setCmdLine] = React.useState("");
  const [envKeysStr, setEnvKeysStr] = React.useState("");
  const [note, setNote] = React.useState("");

  React.useEffect(() => {
    if (!open) return;
    if (initial) {
      setName(initial.name);
      setTransport(initial.transport);
      setCmdLine([initial.commandOrUrl, ...initial.args].join(" "));
      setEnvKeysStr(initial.envKeys.join(", "));
      setNote(initial.note ?? "");
    } else {
      setName("");
      setTransport("stdio");
      setCmdLine("");
      setEnvKeysStr("");
      setNote("");
    }
  }, [open, initial]);

  const keys = envKeysStr
    .split(",")
    .map((k) => k.trim())
    .filter(Boolean);
  const secretLeakRisk =
    keys.some((k) => k.includes("=") || k.startsWith("sk-") || k.includes("Bearer")) ||
    cmdLine.includes("sk-");

  const submit = async () => {
    if (!name.trim() || !cmdLine.trim() || secretLeakRisk) return;
    const parts = cmdLine.trim().split(/\s+/);
    const server: ExternalMcpServerConfig = {
      id: initial?.id ?? "mcp-" + Date.now().toString(36).slice(-5),
      name: name.trim(),
      transport,
      commandOrUrl: parts[0]!,
      args: parts.slice(1),
      envKeys: keys,
      targetAgents: initial?.targetAgents ?? [],
      enabled: initial?.enabled ?? true,
      note: note.trim() || undefined,
    };
    if (await s.upsertExternalMcp(server)) {
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title={isEdit ? `编辑 MCP Server · ${initial?.name}` : "添加 MCP Server"}
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={!name.trim() || !cmdLine.trim() || secretLeakRisk}
            onClick={() => void submit()}
          >
            {isEdit ? "保存" : "添加"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[96px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">名称</label>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="如 github-mcp"
          className="h-7"
        />
        <label className="text-right text-fg-2">传输协议</label>
        <Select
          value={transport}
          onChange={(v) => setTransport(v as typeof transport)}
          options={[
            { value: "stdio", label: "stdio" },
            { value: "sse", label: "sse" },
            { value: "streamable_http", label: "streamable_http" },
          ]}
          className="w-[190px]"
        />
        <label className="text-right text-fg-2">命令 / URL</label>
        <Input
          value={cmdLine}
          onChange={(e) => setCmdLine(e.target.value)}
          placeholder="npx -y @modelcontextprotocol/server-github"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">环境变量键</label>
        <div>
          <Input
            value={envKeysStr}
            onChange={(e) => setEnvKeysStr(e.target.value)}
            placeholder="仅填变量名，如 GITHUB_TOKEN"
            className="h-7 w-full font-mono"
          />
          {secretLeakRisk && (
            <p className="mt-1 text-[11px] text-err">请勿直接写入明文密钥，只填写环境变量键名。</p>
          )}
        </div>
        <label className="text-right text-fg-2">备注</label>
        <Input
          value={note}
          onChange={(e) => setNote(e.target.value)}
          placeholder="可选"
          className="h-7"
        />
      </div>
    </Sheet>
  );
}
