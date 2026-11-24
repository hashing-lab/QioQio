import * as React from "react";
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Blocks,
  Bot,
  CheckCircle2,
  CopyCheck,
  Plug,
  ShieldCheck,
  Sparkles,
  Wrench,
} from "lucide-react";
import { useQio } from "@/store/useQio";
import { summarizeCapabilities } from "@/lib/capabilities/selectors";
import { ago, clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/controls";
import { SectionCard, StatPill } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function OverviewView() {
  const s = useQio();
  const snap = s.capabilities;
  const summary = React.useMemo(
    () => summarizeCapabilities(snap, s.plugins),
    [snap, s.plugins],
  );
  const recentActivity = snap.governance.activity.slice(0, 6);

  return (
    <div className="flex flex-col gap-4">
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <StatPill
          label="可调用 Skills"
          value={`${summary.callableSkills} / ${summary.totalSkills}`}
          hint={`已启用 ${summary.enabledSkills} · 外部 ${summary.externalSkills} · rev v${summary.capabilityRevision}`}
          tone={summary.callableSkills > 0 ? "ok" : "neutral"}
        />
        <StatPill
          label="可执行 Tools"
          value={`${summary.callableTools} / ${summary.totalTools}`}
          hint={`治理启用 ${summary.enabledTools} · 需注册真实执行器`}
          tone={summary.callableTools > 0 ? "ok" : "neutral"}
        />
        <StatPill
          label="MCP Servers"
          value={`${summary.enabledMcpServers} / ${summary.totalMcpServers}`}
          hint={`实时已连接 ${summary.connectedMcpServers} · ${summary.detectedExternalSources} 外部 Agent`}
          tone={summary.connectedMcpServers > 0 ? "ok" : "neutral"}
        />
        <StatPill
          label="插件 / 未处理冲突"
          value={`${summary.enabledPlugins}/${summary.totalPlugins} · ${summary.unresolvedConflictsCount}`}
          hint={`已归并 ${summary.exactDuplicatesCount} 组完全重复`}
          tone={summary.unresolvedConflictsCount > 0 ? "warn" : "neutral"}
        />
      </div>

      {summary.unresolvedConflictsCount > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warn/30 bg-warn-soft px-4 py-3 text-[12.5px]">
          <div className="flex items-start gap-2.5">
            <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warn" />
            <div>
              <div className="font-medium text-fg">
                发现 {summary.unresolvedConflictsCount} 组同名不同内容的能力冲突
              </div>
              <div className="mt-0.5 text-[11.5px] text-fg-2">
                请在「去重与冲突」中对比文本差异并选定规范版本（Canonical）或显式保留多版本。
              </div>
            </div>
          </div>
          <Button size="sm" onClick={() => s.setCapabilitiesTab("conflicts")}>
            前往处理冲突 <ArrowRight className="size-3" />
          </Button>
        </div>
      )}

      <div className="flex items-start gap-2.5 rounded-xl border border-line bg-surface px-4 py-3 text-[12px]">
        <ShieldCheck className="mt-0.5 size-4 shrink-0 text-ok" />
        <div>
          <div className="font-medium text-fg">
            Stage 12 Dynamic Capability Runtime · 外部来源严格只读
          </div>
          <div className="mt-0.5 text-fg-3">
            Skills 按需目录发现与安全边界加载（脚本默认不可执行）；Native / 可执行插件 / 已连接 MCP Tool 统一注册并在每次调用前实时校验治理策略。所有外部 Agent（Claude Code / Pi / Codex）配置文件与技能目录均为只读扫描，绝不写回原文件。
          </div>
        </div>
      </div>

      {(snap.deltas?.length ?? 0) > 0 && (
        <SectionCard
          title={`最近能力目录增量变更（${snap.deltas!.length} · rev v${summary.capabilityRevision}）`}
          subtitle="单调递增 Revision 记录，仅真实有效变更触发动态同步通知"
        >
          <div className="divide-y divide-line">
            {snap.deltas!.slice(-5).reverse().map((d) => (
              <div
                key={`${d.revision}-${d.capabilityId}-${d.kind}`}
                className="flex flex-wrap items-center gap-2 px-4 py-2 text-[11.5px]"
              >
                <Chip mono>v{d.revision}</Chip>
                <Chip tone="info">{d.kind}</Chip>
                <Chip>{d.capabilityType}</Chip>
                <span className="font-medium text-fg">{d.name}</span>
                {d.detail && <span className="text-fg-3">· {d.detail}</span>}
                <span className="ml-auto font-mono text-[10.5px] text-fg-3 tabular">
                  {clock(d.at)}
                </span>
              </div>
            ))}
          </div>
        </SectionCard>
      )}

      <div className="grid gap-4 lg:grid-cols-2">
        <SectionCard
          title="Agent 能力来源"
          subtitle={
            snap.lastScannedAt
              ? `最近扫描于 ${clock(snap.lastScannedAt)} (${ago(snap.lastScannedAt, s.now)})`
              : "等待首次扫描"
          }
          action={
            <Button size="xs" variant="ghost" onClick={() => s.setCapabilitiesTab("sources")}>
              来源详情 <ArrowRight className="size-3" />
            </Button>
          }
        >
          {snap.sources.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">
              尚未获取扫描来源，可点击右上角「重新扫描」扫描本机 Agent 目录。
            </div>
          ) : (
            <div className="divide-y divide-line">
              {snap.sources.map((src) => (
                <div
                  key={src.id}
                  className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-[12px]"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <Bot className="size-3.5 text-fg-3" />
                      <span className="font-medium text-fg">{src.label}</span>
                      <StatusIndicator
                        tone={src.detected ? "emerald" : "zinc"}
                        label={src.detected ? "已检测到" : "未检测到"}
                        compact
                      />
                      {src.readOnly && <Chip>只读</Chip>}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[11px] text-fg-3">
                      {src.binaryPath ?? src.configDir ?? "内置宿主"}
                    </div>
                  </div>
                  <div className="flex items-center gap-2">
                    <Chip>Skills {src.skillCount}</Chip>
                    <Chip>MCP {src.mcpCount}</Chip>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        s.setFocusCapabilityAgent(src.id);
                        s.setCapabilitiesTab("skills");
                      }}
                    >
                      查看
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </SectionCard>

        <SectionCard
          title="最近能力活动"
          subtitle="发现、去重、冲突裁决、开关切换与策略更新"
          action={
            <Button size="xs" variant="ghost" onClick={() => s.setCapabilitiesTab("activity")}>
              全部记录 <ArrowRight className="size-3" />
            </Button>
          }
        >
          {recentActivity.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">暂无能力治理活动记录。</div>
          ) : (
            <div className="divide-y divide-line">
              {recentActivity.map((ev) => (
                <div key={ev.id} className="flex items-start gap-2.5 px-4 py-2.5 text-[12px]">
                  <Activity className="mt-0.5 size-3.5 shrink-0 text-fg-3" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate font-medium text-fg">{ev.title}</span>
                      <Chip>{ev.kind}</Chip>
                    </div>
                    {ev.detail && <div className="truncate text-[11px] text-fg-3">{ev.detail}</div>}
                  </div>
                  <span className="shrink-0 font-mono text-[11px] text-fg-3 tabular">
                    {clock(ev.at)}
                  </span>
                </div>
              ))}
            </div>
          )}
        </SectionCard>
      </div>

      <div className="grid gap-3 md:grid-cols-4">
        <QuickJumpCard
          icon={<Sparkles className="size-4 text-accent" />}
          title="Skills 目录"
          desc={`${summary.totalSkills} 个发现 · ${summary.exactDuplicatesCount} 组已归并`}
          onClick={() => s.setCapabilitiesTab("skills")}
        />
        <QuickJumpCard
          icon={<Wrench className="size-4 text-fg-2" />}
          title="Tools 注册与 Schema"
          desc={`${summary.enabledTools} / ${summary.totalTools} 个处于启用态`}
          onClick={() => s.setCapabilitiesTab("tools")}
        />
        <QuickJumpCard
          icon={<Plug className="size-4 text-ok" />}
          title="MCP Servers"
          desc={`${summary.totalMcpServers} 个配置（自有 + 外部只读）`}
          onClick={() => s.setCapabilitiesTab("mcp")}
        />
        <QuickJumpCard
          icon={<CopyCheck className="size-4 text-warn" />}
          title="去重、冲突与策略"
          desc={`${summary.unresolvedConflictsCount} 个冲突 · 5 级治理策略`}
          onClick={() =>
            s.setCapabilitiesTab(
              summary.unresolvedConflictsCount > 0 ? "conflicts" : "policies",
            )
          }
        />
      </div>

      <div className="grid gap-3 md:grid-cols-2">
        <SectionCard
          title="声明式插件宿主与网关扩展"
          subtitle={`已启用 ${summary.enabledPlugins} / ${summary.totalPlugins} 个插件 · Plugin API v${s.pluginApiVersion}`}
          action={
            <Button size="xs" onClick={() => s.setCapabilitiesTab("plugins")}>
              <Blocks className="size-3" /> 管理插件
            </Button>
          }
        >
          <div className="flex items-center justify-between px-4 py-3 text-[12px] text-fg-2">
            <span>Middleware {s.middlewares.length} 项 · Lifecycle Hooks {s.hooks.length} 项</span>
            <CheckCircle2 className="size-4 text-ok" />
          </div>
        </SectionCard>
        <SectionCard
          title="能力使用策略摘要"
          subtitle="仅作用于全局 / 网站 / Agent Client / MCP Server / MCP Tool"
          action={
            <Button size="xs" onClick={() => s.setCapabilitiesTab("policies")}>
              配置策略 <ArrowRight className="size-3" />
            </Button>
          }
        >
          <div className="flex flex-wrap items-center gap-2 px-4 py-3 text-[12px]">
            <Chip tone={snap.governance.policies.global.skillsEnabled ? "ok" : "warn"}>
              Skills: {snap.governance.policies.global.defaultSkillPolicy}
            </Chip>
            <Chip tone={snap.governance.policies.global.toolsEnabled ? "ok" : "warn"}>
              Tools: {snap.governance.policies.global.defaultToolPolicy}
            </Chip>
            <Chip tone={snap.governance.policies.global.mcpEnabled ? "ok" : "warn"}>
              MCP: {snap.governance.policies.global.defaultMcpPolicy}
            </Chip>
            <Chip>网站 {snap.governance.policies.websites.length}</Chip>
            <Chip>Agent {snap.governance.policies.agentClients.length}</Chip>
          </div>
        </SectionCard>
      </div>
    </div>
  );
}

function QuickJumpCard({
  icon,
  title,
  desc,
  onClick,
}: {
  icon: React.ReactNode;
  title: string;
  desc: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="flex flex-col gap-1 rounded-xl border border-line bg-raised p-3.5 text-left transition-colors hover:bg-hover"
    >
      <div className="flex items-center gap-2">
        {icon}
        <span className="text-[13px] font-semibold text-fg">{title}</span>
      </div>
      <div className="text-[11.5px] text-fg-3">{desc}</div>
    </button>
  );
}
