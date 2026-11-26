import * as React from "react";
import { Play, Wrench, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { effectiveToolState, policyModeLabel, stageLabel, stageTone } from "@/lib/capabilities/selectors";
import type { DiscoveredToolRecord, PolicyDecisionMode, ToolExecutionResult } from "@/lib/capabilities/types";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer } from "@/components/ui/dialog";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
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
  const [techOpen, setTechOpen] = React.useState(false);
  const bodyScrollRef = React.useRef<HTMLDivElement>(null);

  React.useEffect(() => {
    setArgsJson("{}");
    setRunResult(null);
    setRunJsonError(null);
    setTechOpen(false);
    if (bodyScrollRef.current) bodyScrollRef.current.scrollTop = 0;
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

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索 Tool"
          className="min-w-[140px] max-w-[220px] flex-1"
        />
        <Select
          ariaLabel="按来源类型筛选"
          value={originFilter}
          onChange={(v) => setOriginFilter(v as typeof originFilter)}
          options={[
            { value: "all", label: "全部来源" },
            { value: "native", label: "内置" },
            { value: "plugin", label: "插件" },
            { value: "mcp", label: "MCP" },
            { value: "external", label: "外部发现" },
          ]}
          className="w-[130px]"
        />
        <Select
          ariaLabel="按状态筛选"
          value={statusFilter}
          onChange={(v) => setStatusFilter(v as typeof statusFilter)}
          options={[
            { value: "all", label: "全部状态" },
            { value: "enabled", label: "已启用" },
            { value: "disabled", label: "已禁用" },
          ]}
          className="w-[120px]"
        />
      </div>

      <SectionCard>
        {enriched.length === 0 ? (
          <div className="p-4">
            <EmptyState
              compact
              icon={<Wrench className="size-4" />}
              title="暂无 Tool"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {enriched.map(({ tool, eff }) => {
              const unavailableReason =
                tool.blockedReason ||
                eff.reason ||
                (tool.hasHandler === false ? "仅元数据（无执行器）" : undefined);
              const callable = eff.enabled && tool.callable !== false && tool.hasHandler !== false;
              return (
                <div
                  key={tool.id}
                  onClick={() => setInspectTool(tool)}
                  className="flex cursor-default items-center justify-between gap-3 px-3.5 py-2 text-[12px] hover:bg-hover"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate font-mono text-[13px] font-medium text-fg">{tool.name}</span>
                      <span className="shrink-0 text-[11.5px] text-fg-3">{tool.sourceLabel}</span>
                      {eff.requiresApproval && <Chip tone="warn">需审批</Chip>}
                    </div>
                    {tool.description && (
                      <p className="mt-0.5 line-clamp-1 text-[11.5px] text-fg-2">
                        {tool.description}
                      </p>
                    )}
                    {!callable && unavailableReason && (
                      <div className="mt-0.5 text-[11px] text-warn">{unavailableReason}</div>
                    )}
                  </div>
                  <div
                    className="flex shrink-0 items-center gap-3"
                    onClick={(e) => e.stopPropagation()}
                  >
                    <StatusIndicator
                      tone={!callable ? "zinc" : eff.requiresApproval ? "amber" : "emerald"}
                      label={
                        !callable
                          ? "不可执行"
                          : eff.requiresApproval
                            ? "询问"
                            : eff.policyMode === "always_allow"
                              ? "始终允许"
                              : eff.policyMode === "auto"
                                ? "自动放行"
                                : "可执行"
                      }
                      compact
                    />
                    <Button size="xs" variant="ghost" onClick={() => setInspectTool(tool)}>
                      详情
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
              );
            })}
          </div>
        )}
      </SectionCard>

      <Drawer
        open={Boolean(inspectTool)}
        onOpenChange={(v) => !v && setInspectTool(null)}
        label="Tool 详情"
        width={450}
      >
        {inspectTool && (
          <div className="flex h-full min-h-0 flex-col">
            <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2.5">
              <div className="min-w-0 flex-1">
                <DialogTitle className="truncate font-mono text-[14px] font-semibold">
                  {inspectTool.name}
                </DialogTitle>
                <div className="mt-0.5 text-[11px] text-fg-3">
                  {inspectTool.sourceLabel}
                  {inspectTool.version ? ` · v${inspectTool.version}` : ""}
                </div>
              </div>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div
              ref={bodyScrollRef}
              className="thin-scroll min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-3 text-[11.5px]"
            >
              {inspectTool.description && (
                <p className="text-[12.5px] text-fg-2">{inspectTool.description}</p>
              )}
              {inspectTool.blockedReason && (
                <div className="rounded-lg bg-warn-soft px-3 py-2 text-[12px] text-warn">
                  {inspectTool.blockedReason}
                </div>
              )}

              <div className="flex items-center justify-between gap-3 rounded-lg border border-line bg-surface px-3 py-2">
                <div>
                  <div className="font-medium text-fg">执行权限策略</div>
                  <div className="text-[11px] text-fg-3">
                    当前生效：
                    {(() => {
                      const cur = snap.governance.toolPolicies?.[inspectTool.id];
                      return cur ? policyModeLabel(cur) : `继承（${policyModeLabel(effectiveToolState(inspectTool, snap.mcpServers, s.plugins, snap.governance).policyMode)}）`;
                    })()}
                  </div>
                </div>
                <Select
                  ariaLabel="工具权限策略"
                  value={snap.governance.toolPolicies?.[inspectTool.id] ?? "inherit"}
                  onChange={(v) =>
                    void s.setToolPolicyMode(
                      inspectTool.id,
                      v as "inherit" | PolicyDecisionMode,
                    )
                  }
                  options={[
                    { value: "inherit", label: "继承默认" },
                    { value: "always_allow", label: "始终允许" },
                    { value: "allow", label: "允许" },
                    { value: "auto", label: "自动" },
                    { value: "ask", label: "询问" },
                    { value: "deny", label: "拒绝" },
                  ]}
                  className="w-[120px]"
                />
              </div>

              <div>
                <div className="mb-1.5 text-[11px] font-semibold text-fg-3">参数 Schema</div>
                <pre className="thin-scroll overflow-x-auto rounded-lg border border-line bg-black/[0.025] p-3 font-mono text-[11.5px] leading-relaxed text-fg dark:bg-white/[0.03]">
                  {JSON.stringify(inspectTool.schema ?? {}, null, 2)}
                </pre>
              </div>

              <div className="space-y-2 rounded-lg border border-line bg-surface p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-semibold text-fg">执行测试</span>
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
                        setRunJsonError(`JSON 格式错误: ${String(err)}`);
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
                    <Play className="size-3" /> {runningTool ? "执行中…" : "运行测试"}
                  </Button>
                </div>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <Select
                    ariaLabel="作用域 Agent"
                    value={runAgentId}
                    onChange={setRunAgentId}
                    options={[
                      { value: "", label: "不指定 Agent" },
                      ...s.agents.map((a) => ({ value: a.id, label: a.name })),
                    ]}
                    className="h-7 text-[11px]"
                  />
                  <Input
                    value={runSiteDomain}
                    onChange={(e) => setRunSiteDomain(e.target.value)}
                    placeholder="站点域名（可选）"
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
                    <div className="flex flex-wrap items-center gap-2">
                      <StatusIndicator
                        tone={runResult.ok ? "emerald" : "red"}
                        label={runResult.ok ? "成功" : "失败"}
                        compact
                      />
                      <span className="font-mono text-fg-3">{runResult.durationMs} ms</span>
                      {runResult.truncated && <Chip tone="warn">内容已截断</Chip>}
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

              <DisclosureSection
                variant="plain"
                title="技术详情"
                open={techOpen}
                onToggle={() => setTechOpen((v) => !v)}
              >
                <div className="space-y-1.5 pt-1 text-[11.5px] text-fg-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span>生命周期阶段：</span>
                    {inspectTool.stage && (
                      <Chip tone={stageTone(inspectTool.stage)}>
                        {stageLabel(inspectTool.stage)}
                      </Chip>
                    )}
                    <span>{inspectTool.hasHandler ? "已注册执行器" : "无执行器"}</span>
                  </div>
                  <div className="font-mono text-[11px] text-fg-3">
                    执行来源：{inspectTool.executionSource}
                  </div>
                </div>
              </DisclosureSection>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  );
}
