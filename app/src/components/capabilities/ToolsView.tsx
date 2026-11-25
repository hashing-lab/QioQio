import * as React from "react";
import { Code2, Lock, Play, Wrench, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { effectiveToolState, stageLabel, stageTone } from "@/lib/capabilities/selectors";
import type { DiscoveredToolRecord, ToolExecutionResult } from "@/lib/capabilities/types";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function ToolsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [originFilter, setOriginFilter] = React.useState<
    "all" | "native" | "plugin" | "mcp" | "external"
  >("all");
  const [statusFilter, setStatusFilter] = React.useState<"all" | "enabled" | "disabled">("all");
  const [inspectTool, setInspectTool] = React.useState<DiscoveredToolRecord | null>(null);
  const [argsJson, setArgsJson] = React.useState("{}");
  const [runAgentId, setRunAgentId] = React.useState("");
  const [runSiteDomain, setRunSiteDomain] = React.useState("");
  const [runningTool, setRunningTool] = React.useState(false);
  const [runResult, setRunResult] = React.useState<ToolExecutionResult | null>(null);
  const [runJsonError, setRunJsonError] = React.useState<string | null>(null);

  React.useEffect(() => {
    setArgsJson("{}");
    setRunResult(null);
    setRunJsonError(null);
  }, [inspectTool?.id]);

  const enriched = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return snap.tools
      .map((tool) => ({
        tool,
        eff: effectiveToolState(tool, snap.mcpServers, s.plugins, snap.governance),
      }))
      .filter(({ tool, eff }) => {
        if (originFilter !== "all" && tool.origin !== originFilter) return false;
        if (statusFilter === "enabled" && !eff.enabled) return false;
        if (statusFilter === "disabled" && eff.enabled) return false;
        if (!q) return true;
        return `${tool.name} ${tool.description} ${tool.executionSource} ${tool.sourceLabel}`
          .toLowerCase()
          .includes(q);
      });
  }, [snap, s.plugins, query, originFilter, statusFilter]);

  const runtimeLabel = (st: string) => {
    switch (st) {
      case "native_runtime":
        return "Native Runtime";
      case "plugin_executable":
        return "可执行 Plugin";
      case "mcp_connected":
        return "已连接 MCP Tool";
      case "gateway_builtin":
        return "Gateway 内置";
      case "declarative_plugin":
        return "仅声明配置（无执行器）";
      default:
        return "仅元数据声明";
    }
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索工具名称、执行来源或描述…"
          className="w-[240px]"
        />
        <Select
          ariaLabel="按工具来源类型筛选"
          value={originFilter}
          onChange={(v) => setOriginFilter(v as typeof originFilter)}
          options={[
            { value: "all", label: `全部类型 · ${snap.tools.length}` },
            { value: "native", label: "Native 工具" },
            { value: "plugin", label: "Plugin 工具" },
            { value: "mcp", label: "自有 MCP Tools" },
            { value: "external", label: "外部发现 Tools" },
          ]}
          className="w-[165px]"
        />
        <Select
          ariaLabel="按启用状态筛选"
          value={statusFilter}
          onChange={(v) => setStatusFilter(v as typeof statusFilter)}
          options={[
            { value: "all", label: "全部状态" },
            { value: "enabled", label: "生效中" },
            { value: "disabled", label: "已禁用 / 受上级禁用" },
          ]}
          className="w-[165px]"
        />
        <span className="ml-auto text-[11.5px] text-fg-3 tabular">
          默认 Tool 策略：{snap.governance.policies.global.defaultToolPolicy}
        </span>
      </div>

      <SectionCard
        title="Tools 治理清单与 Schema 检查"
        subtitle="包含 Native、Plugin、MCP 与外部发现的工具元数据；禁用所属 MCP Server / Plugin / 全局策略将级联同步禁用工具"
      >
        {enriched.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Wrench className="size-5" />}
              title="没有符合条件的 Tool"
              description="当 MCP Server 配置声明了 Tools 或插件贡献了扩展能力时，会在此集中列出。"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {enriched.map(({ tool, eff }) => (
              <div
                key={tool.id}
                className="flex flex-wrap items-start justify-between gap-3 px-4 py-3 text-[12px]"
              >
                <div className="min-w-[260px] flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="font-mono text-[13px] font-semibold text-fg">{tool.name}</span>
                    <Chip>{tool.origin}</Chip>
                    <Chip tone="info">{tool.sourceLabel}</Chip>
                    <Chip>{runtimeLabel(tool.runtimeStatus)}</Chip>
                    {tool.stage && (
                      <Chip tone={stageTone(tool.stage)}>{stageLabel(tool.stage)}</Chip>
                    )}
                    {eff.requiresApproval && <Chip tone="warn">需审批 (Ask)</Chip>}
                    {tool.hasHandler === false && <Chip tone="warn">无真实执行器</Chip>}
                    {tool.version && <Chip mono>v{tool.version}</Chip>}
                    {tool.readOnly && (
                      <Chip>
                        <Lock className="mr-1 inline size-2.5" /> 外部只读
                      </Chip>
                    )}
                  </div>
                  <p className="mt-1 text-[11.5px] text-fg-2">
                    {tool.description || "未声明描述"}
                  </p>
                  <div className="mt-1 flex flex-wrap items-center gap-2 font-mono text-[10.5px] text-fg-3">
                    <span>执行来源：{tool.executionSource}</span>
                    {(tool.blockedReason || eff.reason) && (
                      <span className="font-sans text-warn">
                        · 原因：{tool.blockedReason || eff.reason}
                      </span>
                    )}
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-2.5">
                  <StatusIndicator
                    tone={
                      !eff.enabled || tool.callable === false
                        ? "zinc"
                        : eff.requiresApproval
                          ? "amber"
                          : "emerald"
                    }
                    label={
                      !eff.enabled || tool.callable === false
                        ? "不可调用"
                        : eff.requiresApproval
                          ? "需审批 (Ask)"
                          : "可直接执行"
                    }
                    compact
                  />
                  <Button size="xs" onClick={() => setInspectTool(tool)}>
                    <Code2 className="size-3" /> Schema 与运行测试
                  </Button>
                  <Switch
                    size="sm"
                    checked={eff.enabled}
                    onChange={(v) => {
                      if (tool.parentMcpId) {
                        void s.toggleMcpToolEnabled(tool.id, v);
                      } else {
                        void s.toggleToolEnabled(tool.id, v);
                      }
                    }}
                    label={`启用工具 ${tool.name}`}
                  />
                </div>
              </div>
            ))}
          </div>
        )}
      </SectionCard>

      <Drawer
        open={Boolean(inspectTool)}
        onOpenChange={(v) => !v && setInspectTool(null)}
        label="Tool Schema 详情"
        width={520}
      >
        {inspectTool && (
          <div className="flex h-full flex-col">
            <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
              <div className="min-w-0 flex-1">
                <DialogTitle className="truncate font-mono text-[15px] font-semibold">
                  {inspectTool.name}
                </DialogTitle>
                <div className="mt-0.5 text-[11px] text-fg-3">
                  {inspectTool.sourceLabel} · {inspectTool.executionSource}
                </div>
              </div>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12px]">
              <p className="mb-3 text-fg-2">{inspectTool.description || "无描述"}</p>
              <div className="mb-3 flex flex-wrap items-center gap-1.5">
                {inspectTool.stage && (
                  <Chip tone={stageTone(inspectTool.stage)}>{stageLabel(inspectTool.stage)}</Chip>
                )}
                <Chip>{inspectTool.hasHandler ? "已注册真实执行器" : "无执行器"}</Chip>
                {inspectTool.blockedReason && (
                  <Chip tone="warn">{inspectTool.blockedReason}</Chip>
                )}
              </div>
              <div className="mb-1.5 text-[11px] font-semibold text-fg-3">参数 JSON Schema</div>
              <pre className="thin-scroll mb-4 overflow-x-auto rounded-lg border border-line bg-black/[0.025] p-3 font-mono text-[11.5px] leading-relaxed text-fg dark:bg-white/[0.03]">
                {JSON.stringify(inspectTool.schema ?? {}, null, 2)}
              </pre>

              <div className="space-y-2 rounded-lg border border-line bg-surface p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold text-fg">ToolRuntime 实时调用测试</span>
                  <Button
                    size="xs"
                    variant="primary"
                    disabled={
                      runningTool ||
                      inspectTool.hasHandler === false ||
                      inspectTool.callable === false
                    }
                    onClick={async () => {
                      let parsed: unknown;
                      try {
                        parsed = argsJson.trim() ? JSON.parse(argsJson) : {};
                        setRunJsonError(null);
                      } catch (err) {
                        setRunJsonError(`JSON 解析错误: ${String(err)}`);
                        return;
                      }
                      setRunningTool(true);
                      try {
                        const res = await s.executeToolLive({
                          toolId: inspectTool.id,
                          args: parsed,
                          agentId: runAgentId.trim() || undefined,
                          siteDomain: runSiteDomain.trim() || undefined,
                          waitForApproval: true,
                        });
                        if (res) setRunResult(res);
                      } finally {
                        setRunningTool(false);
                      }
                    }}
                  >
                    <Play className="size-3" /> {runningTool ? "执行中…" : "执行 Tool"}
                  </Button>
                </div>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <Select
                    ariaLabel="可选策略作用域 Agent"
                    value={runAgentId}
                    onChange={setRunAgentId}
                    options={[
                      { value: "", label: "不指定 Agent（按默认/站点）" },
                      ...s.agents.map((a) => ({ value: a.id, label: a.name })),
                    ]}
                    className="h-7 text-[11px]"
                  />
                  <Input
                    value={runSiteDomain}
                    onChange={(e) => setRunSiteDomain(e.target.value)}
                    placeholder="可选站点域名，如 chat.deepseek.com"
                    className="h-7 font-mono text-[11px]"
                  />
                </div>
                <textarea
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                  value={argsJson}
                  onChange={(e) => setArgsJson(e.target.value)}
                  rows={4}
                  placeholder="{}"
                  className="w-full rounded-md border border-line bg-raised px-2.5 py-1.5 font-mono text-[11.5px] text-fg focus:border-accent focus:outline-none"
                />
                {runJsonError && <div className="text-[11px] text-err">{runJsonError}</div>}
                {runResult && (
                  <div className="space-y-1.5 rounded border border-line bg-raised p-2.5 text-[11px]">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <StatusIndicator
                        tone={runResult.ok ? "emerald" : "red"}
                        label={runResult.ok ? "执行成功" : "执行失败"}
                        compact
                      />
                      <Chip mono>{runResult.durationMs} ms</Chip>
                      {runResult.truncated && <Chip tone="warn">64KiB 截断</Chip>}
                      {runResult.cancelled && <Chip tone="warn">已取消</Chip>}
                      {runResult.timedOut && <Chip tone="warn">超时</Chip>}
                    </div>
                    {runResult.error && <div className="text-err">{runResult.error}</div>}
                    <pre className="thin-scroll max-h-56 overflow-auto rounded border border-line bg-black/[0.025] p-2 font-mono text-[11px] dark:bg-white/[0.03]">
                      {JSON.stringify(runResult.output, null, 2)}
                    </pre>
                  </div>
                )}
              </div>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  );
}
