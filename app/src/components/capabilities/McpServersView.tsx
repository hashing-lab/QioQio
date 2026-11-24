import * as React from "react";
import {
  ChevronDown,
  ChevronRight,
  Copy,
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
import { effectiveMcpState, effectiveToolState, stageLabel, stageTone } from "@/lib/capabilities/selectors";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { EmptyState, NotImplementedBanner, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function McpServersView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [sourceFilter, setSourceFilter] = React.useState("all");
  const [transportFilter, setTransportFilter] = React.useState("all");
  const [expanded, setExpanded] = React.useState<Record<string, boolean>>({});
  const [sheetOpen, setSheetOpen] = React.useState(false);
  const [editingOwn, setEditingOwn] = React.useState<ExternalMcpServerConfig | null>(null);
  const [busyServerId, setBusyServerId] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!DEMO_MODE && !s.mcpClientSnippets) {
      void s.fetchMcpClientSnippets();
    }
  }, [s.mcpClientSnippets]);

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
      <NotImplementedBanner
        title="外部 Agent MCP 配置严格只读 · 仅保存环境变量键名"
        detail="Claude Code (~/.claude.json)、Pi (~/.pi/agent/mcp.json) 与 Codex (~/.codex/config.toml) 中的 MCP 配置仅以只读方式扫描，绝不写回原文件或读取密钥值；QioQio 自有 MCP 配置也禁止填入明文 Secret。"
      />

      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索 MCP Server 名称、命令、URL 或环境变量键…"
          className="w-[240px]"
        />
        <Select
          ariaLabel="按来源筛选 MCP"
          value={sourceFilter}
          onChange={setSourceFilter}
          options={[
            { value: "all", label: `全部来源 · ${snap.mcpServers.length}` },
            ...snap.sources.map((src) => ({
              value: src.id,
              label: `${src.label} (${src.mcpCount})`,
            })),
          ]}
          className="w-[165px]"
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
          className="w-[145px]"
        />
        <div className="ml-auto flex items-center gap-2">
          <Button
            size="sm"
            disabled={s.capabilitiesScanning}
            onClick={() => void s.scanCapabilities()}
          >
            <RefreshCw className={`size-3 ${s.capabilitiesScanning ? "animate-spin" : ""}`} />{" "}
            重新扫描
          </Button>
          <Button
            size="sm"
            variant="primary"
            onClick={() => {
              setEditingOwn(null);
              setSheetOpen(true);
            }}
          >
            <Plus className="size-3" /> 添加 QioQio MCP 配置
          </Button>
        </div>
      </div>

      <SectionCard
        title={`MCP Servers（${filtered.length}）`}
        subtitle="支持 Server 级启停与展开查看声明的 Tools / Resources / Prompts"
      >
        {filtered.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Plug className="size-5" />}
              title="暂无匹配的 MCP Server"
              description="可点击右上角添加 QioQio 托管的 MCP 配置，或点击「重新扫描」检查 ~/.claude.json 与 ~/.codex/config.toml。"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {filtered.map((srv) => {
              const srvEff = effectiveMcpState(srv, snap.governance);
              const isOpen = Boolean(expanded[srv.id]);
              const matchedTools = snap.tools.filter((t) => t.parentMcpId === srv.id);
              const canEditOwn = srv.source === "qioqio" && !srv.readOnly;
              return (
                <div key={srv.id} className="px-4 py-3 text-[12px]">
                  <div className="flex flex-wrap items-start justify-between gap-3">
                    <div className="min-w-[260px] flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <button
                          type="button"
                          onClick={() =>
                            setExpanded((prev) => ({ ...prev, [srv.id]: !prev[srv.id] }))
                          }
                          className="inline-flex items-center gap-1 text-[13px] font-semibold text-fg hover:text-accent"
                        >
                          {isOpen ? (
                            <ChevronDown className="size-3.5" />
                          ) : (
                            <ChevronRight className="size-3.5" />
                          )}
                          {srv.name}
                        </button>
                        <Chip tone="info">{srv.sourceLabel}</Chip>
                        <Chip>{srv.transport}</Chip>
                        <Chip>{srv.scope}</Chip>
                        {srv.readOnly ? (
                          <Chip>
                            <Lock className="mr-1 inline size-2.5" /> 外部配置只读
                          </Chip>
                        ) : (
                          <Chip tone="ok">QioQio 自有</Chip>
                        )}
                        {srv.stage && (
                          <Chip tone={stageTone(srv.stage)}>{stageLabel(srv.stage)}</Chip>
                        )}
                        <Chip
                          tone={
                            srv.connectionStatus === "connected"
                              ? "ok"
                              : srv.connectionStatus === "error"
                                ? "warn"
                                : "neutral"
                          }
                        >
                          {srv.connectionStatus === "connected"
                            ? "实时已连接"
                            : srv.connectionStatus === "connecting"
                              ? "连接中"
                              : srv.connectionStatus === "error"
                                ? "连接错误"
                                : srv.connectionStatus === "config_only"
                                  ? "纯配置元数据"
                                  : "外部只读配置"}
                        </Chip>
                      </div>
                      <div className="mt-1 font-mono text-[11px] text-fg-2 break-all">
                        {srv.commandOrUrl}
                        {srv.args.length > 0 ? ` ${srv.args.join(" ")}` : ""}
                      </div>
                      <div className="mt-1 flex flex-wrap items-center gap-2 text-[10.5px] text-fg-3">
                        <span className="font-mono">{srv.configPath}</span>
                        {srv.projectPath && <span>· 项目 {srv.projectPath}</span>}
                        {srv.envKeys.length > 0 && (
                          <Chip mono>ENV KEYS: {srv.envKeys.join(", ")}</Chip>
                        )}
                        {srvEff.reason && (
                          <span className="text-warn">· {srvEff.reason}</span>
                        )}
                      </div>
                      {srv.lastError && (
                        <div className="mt-1 text-[11px] text-err">错误：{srv.lastError}</div>
                      )}
                    </div>

                    <div className="flex shrink-0 flex-wrap items-center gap-2">
                      <StatusIndicator
                        tone={srvEff.enabled ? "emerald" : "zinc"}
                        label={srvEff.enabled ? "已启用" : "已禁用"}
                        compact
                      />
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
                            <RefreshCw className="size-3" /> 刷新工具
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
                          variant="primary"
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
                          {busyServerId === srv.id ? "连接中…" : "连接并拉取工具"}
                        </Button>
                      )}
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() =>
                          setExpanded((prev) => ({ ...prev, [srv.id]: !prev[srv.id] }))
                        }
                      >
                        Tools {srv.declaredTools.length} · Res {srv.declaredResources.length} · Prompts{" "}
                        {srv.declaredPrompts.length}
                      </Button>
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
                              if (window.confirm(`确认删除自有 MCP 配置「${srv.name}」？`)) {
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
                    <div className="mt-3 space-y-2 rounded-lg border border-line bg-surface p-3 text-[11.5px]">
                      <div>
                        <div className="mb-1 font-medium text-fg-2">
                          声明的 Tools（{srv.declaredTools.length}）
                        </div>
                        {srv.declaredTools.length === 0 ? (
                          <div className="text-fg-3">
                            仅配置文件元数据时，外部未静态列出 Tool Schema（需外部客户端连接后协商）。
                          </div>
                        ) : (
                          <div className="divide-y divide-line rounded border border-line">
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

      <SectionCard
        title="本地 Agent 统一能力接入片段（QioQio MCP Server）"
        subtitle="为 Claude Code / Codex / Pi 等本地 Agent 提供只读接入配置片段，绝不自动写入任何外部配置文件"
        action={
          !DEMO_MODE ? (
            <Button size="xs" variant="ghost" onClick={() => void s.fetchMcpClientSnippets()}>
              <RefreshCw className="size-3" /> 刷新配置片段
            </Button>
          ) : undefined
        }
      >
        {!s.mcpClientSnippets ? (
          <div className="p-4 text-[12px] text-fg-3">
            {DEMO_MODE
              ? "Demo 模式下不启动本地 MCP Server。"
              : "连接 Daemon 后可获取只读 stdio / Streamable HTTP 接入配置片段。"}
          </div>
        ) : (
          <div className="space-y-3 p-4 text-[12px]">
            <div className="text-[11.5px] text-fg-2">{s.mcpClientSnippets.note}</div>
            <div className="grid gap-3 lg:grid-cols-2">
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
            </div>
            {s.mcpClientSnippets.snippets.streamableHttp && (
              <SnippetCard
                title={`Streamable HTTP (${s.mcpClientSnippets.mcpEndpoint})`}
                code={JSON.stringify(s.mcpClientSnippets.snippets.streamableHttp, null, 2)}
              />
            )}
          </div>
        )}
      </SectionCard>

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
      title={isEdit ? `编辑 QioQio MCP 配置 · ${initial?.name}` : "添加 QioQio 自有 MCP 配置"}
      description="仅托管非密元数据与环境变量键名，禁止写入 = / sk- / Bearer 等明文凭据。"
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
            {isEdit ? "保存修改" : "添加配置"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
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
        <label className="text-right text-fg-2">命令或 URL</label>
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
            placeholder="仅填键名，如 GITHUB_TOKEN"
            className="h-7 w-full font-mono"
          />
          {secretLeakRisk && (
            <p className="mt-1 text-[11px] text-err">
              检测到疑似明文密钥或赋值语句（=/sk-/Bearer），请只填写环境变量键名。
            </p>
          )}
        </div>
        <label className="text-right text-fg-2">备注</label>
        <Input
          value={note}
          onChange={(e) => setNote(e.target.value)}
          placeholder="可选说明"
          className="h-7"
        />
      </div>
    </Sheet>
  );
}
