import * as React from "react";
import { Plus, ShieldCheck, Trash2 } from "lucide-react";
import { useQio } from "@/store/useQio";
import type {
  AgentClientCapabilityPolicy,
  CapabilityPolicies,
  CapabilitySourceId,
  PolicyDecisionMode,
  WebsiteCapabilityPolicy,
} from "@/lib/capabilities/types";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { SectionCard } from "@/components/ui/Primitives";

const MODE_OPTIONS: { value: PolicyDecisionMode; label: string }[] = [
  { value: "allow", label: "Allow（允许）" },
  { value: "ask", label: "Ask（提示确认）" },
  { value: "deny", label: "Deny（拒绝）" },
];

const EXTERNAL_SOURCE_IDS: { id: CapabilitySourceId; label: string }[] = [
  { id: "qioqio", label: "QioQio" },
  { id: "claude-code", label: "Claude Code" },
  { id: "pi", label: "Pi" },
  { id: "codex", label: "Codex" },
];

export function PoliciesView() {
  const s = useQio();
  const snap = s.capabilities;
  const pol = snap.governance.policies;

  const [siteDomain, setSiteDomain] = React.useState("");
  const [siteNote, setSiteNote] = React.useState("");
  const [siteMode, setSiteMode] = React.useState<PolicyDecisionMode>("allow");

  const [selectedAgentId, setSelectedAgentId] = React.useState(s.agents[0]?.id ?? "");
  const [agentSkillPol, setAgentSkillPol] = React.useState<PolicyDecisionMode>("allow");
  const [agentToolPol, setAgentToolPol] = React.useState<PolicyDecisionMode>("ask");
  const [agentMcpPol, setAgentMcpPol] = React.useState<PolicyDecisionMode>("allow");

  React.useEffect(() => {
    if (!selectedAgentId && s.agents[0]?.id) {
      setSelectedAgentId(s.agents[0].id);
    }
  }, [selectedAgentId, s.agents]);

  React.useEffect(() => {
    if (!s.focusCapabilityAgent) return;
    if (s.agents.some((a) => a.id === s.focusCapabilityAgent)) {
      setSelectedAgentId(s.focusCapabilityAgent);
      s.setFocusCapabilityAgent(null);
    }
  }, [s.focusCapabilityAgent, s.agents, s]);

  const commit = (next: CapabilityPolicies, note: string) => {
    void s.updateCapabilityPolicies(next, note);
  };

  const domainTrimmed = siteDomain.trim().toLowerCase();
  const domainValid = /^[a-z0-9*.-]+\.[a-z]{2,}$/.test(domainTrimmed);

  const addWebsitePolicy = (e: React.FormEvent) => {
    e.preventDefault();
    if (!domainValid) return;
    const item: WebsiteCapabilityPolicy = {
      id: `site-${Date.now().toString(36)}`,
      domain: domainTrimmed,
      skillPolicy: siteMode,
      toolPolicy: siteMode,
      mcpPolicy: siteMode,
      enabled: true,
      note: siteNote.trim() || undefined,
    };
    const next: CapabilityPolicies = {
      ...pol,
      websites: [
        ...pol.websites.filter((w) => w.domain !== domainTrimmed),
        item,
      ],
    };
    commit(next, `添加网站策略 ${domainTrimmed}`);
    setSiteDomain("");
    setSiteNote("");
  };

  const upsertAgentPolicy = () => {
    const agent = s.agents.find((a) => a.id === selectedAgentId);
    if (!agent) return;
    const entry: AgentClientCapabilityPolicy = {
      agentId: agent.id,
      agentName: agent.name,
      skillPolicy: agentSkillPol,
      toolPolicy: agentToolPol,
      mcpPolicy: agentMcpPol,
      allowedSources: ["qioqio", "claude-code", "pi", "codex"],
      enabled: true,
    };
    commit(
      {
        ...pol,
        agentClients: [
          ...pol.agentClients.filter((x) => x.agentId !== agent.id),
          entry,
        ],
      },
      `保存 Agent Client 策略：${agent.name}`,
    );
  };

  const setMcpServerMode = (serverId: string, serverName: string, readOnlyConfig: boolean, mode: PolicyDecisionMode) => {
    commit(
      {
        ...pol,
        mcpServers: [
          ...pol.mcpServers.filter((x) => x.serverId !== serverId),
          { serverId, serverName, mode, readOnlyConfig },
        ],
      },
      `MCP Server ${serverName} → ${mode}`,
    );
  };

  const setMcpToolMode = (toolId: string, serverId: string, toolName: string, mode: PolicyDecisionMode) => {
    commit(
      {
        ...pol,
        mcpTools: [
          ...pol.mcpTools.filter((x) => x.toolId !== toolId),
          { toolId, serverId, toolName, mode },
        ],
      },
      `MCP Tool ${toolName} → ${mode}`,
    );
  };

  const mcpToolsList = snap.tools.filter((t) => Boolean(t.parentMcpId));

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-start gap-2.5 rounded-xl border border-accent/25 bg-accent/[0.06] px-4 py-3 text-[12px]">
        <ShieldCheck className="mt-0.5 size-4 shrink-0 text-accent" />
        <div>
          <div className="font-semibold text-fg">
            五层动态策略与实时授权：全局 · 网站 · Agent Client · MCP Server · MCP Tool
          </div>
          <div className="mt-0.5 text-[11.5px] text-fg-2">
            策略由 Capability Runtime 在每次 Tool / Skill / MCP 执行准入锁内权威裁决。Ask 模式在无交互审批端或离线状态下自动安全拒绝（Fail-Closed）；外部配置保持只读。
          </div>
        </div>
      </div>

      {/* 1. Global policy */}
      <SectionCard
        title="1. 全局使用策略"
        subtitle="控制 Skills、Tools、MCP Servers 与外部 Agent 自动发现的总开关及默认动作"
      >
        <div className="divide-y divide-line text-[12.5px]">
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="font-medium text-fg">全局启用 Skills</div>
              <div className="text-[11px] text-fg-3">关闭后所有 Skill 视为禁用</div>
            </div>
            <div className="flex items-center gap-3">
              <Select
                ariaLabel="默认 Skill 策略"
                value={pol.global.defaultSkillPolicy}
                onChange={(v) =>
                  commit(
                    { ...pol, global: { ...pol.global, defaultSkillPolicy: v } },
                    `默认 Skill 策略 → ${v}`,
                  )
                }
                options={MODE_OPTIONS}
                className="w-[140px]"
              />
              <Switch
                size="sm"
                checked={pol.global.skillsEnabled}
                onChange={(v) =>
                  commit({ ...pol, global: { ...pol.global, skillsEnabled: v } }, `全局 Skills → ${v}`)
                }
                label="全局启用 Skills"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="font-medium text-fg">全局启用 Tools</div>
              <div className="text-[11px] text-fg-3">关闭后 Native / Plugin / MCP 工具全部视为禁用</div>
            </div>
            <div className="flex items-center gap-3">
              <Select
                ariaLabel="默认 Tool 策略"
                value={pol.global.defaultToolPolicy}
                onChange={(v) =>
                  commit(
                    { ...pol, global: { ...pol.global, defaultToolPolicy: v } },
                    `默认 Tool 策略 → ${v}`,
                  )
                }
                options={MODE_OPTIONS}
                className="w-[140px]"
              />
              <Switch
                size="sm"
                checked={pol.global.toolsEnabled}
                onChange={(v) =>
                  commit({ ...pol, global: { ...pol.global, toolsEnabled: v } }, `全局 Tools → ${v}`)
                }
                label="全局启用 Tools"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="font-medium text-fg">全局启用 MCP Servers</div>
              <div className="text-[11px] text-fg-3">关闭后所有 MCP Server 及其派生 Tools 同步禁用</div>
            </div>
            <div className="flex items-center gap-3">
              <Select
                ariaLabel="默认 MCP 策略"
                value={pol.global.defaultMcpPolicy}
                onChange={(v) =>
                  commit(
                    { ...pol, global: { ...pol.global, defaultMcpPolicy: v } },
                    `默认 MCP 策略 → ${v}`,
                  )
                }
                options={MODE_OPTIONS}
                className="w-[140px]"
              />
              <Switch
                size="sm"
                checked={pol.global.mcpEnabled}
                onChange={(v) =>
                  commit({ ...pol, global: { ...pol.global, mcpEnabled: v } }, `全局 MCP → ${v}`)
                }
                label="全局启用 MCP"
              />
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="font-medium text-fg">允许自动发现外部 Agent 能力（只读）</div>
              <div className="text-[11px] text-fg-3">扫描 Claude Code / Pi / Codex 的本地配置目录</div>
            </div>
            <Switch
              size="sm"
              checked={pol.global.externalDiscoveryEnabled}
              onChange={(v) =>
                commit(
                  { ...pol, global: { ...pol.global, externalDiscoveryEnabled: v } },
                  `外部发现 → ${v}`,
                )
              }
              label="允许外部 Agent 只读发现"
            />
          </div>
        </div>
      </SectionCard>

      {/* 2. Website-level policy */}
      <SectionCard
        title={`2. 网站级策略（${pol.websites.length}）`}
        subtitle="针对特定外部域名或 Web Agent 入口配置 Skill / Tool / MCP 默认裁决模式"
      >
        <div className="space-y-3 p-4 text-[12px]">
          <form className="flex flex-wrap items-center gap-2" onSubmit={addWebsitePolicy}>
            <Input
              value={siteDomain}
              onChange={(e) => setSiteDomain(e.target.value)}
              placeholder="域名，如 claude.ai 或 *.openai.com"
              className="h-7 w-[220px] font-mono"
            />
            <Select
              ariaLabel="网站策略模式"
              value={siteMode}
              onChange={(v) => setSiteMode(v as PolicyDecisionMode)}
              options={MODE_OPTIONS}
              className="w-[140px]"
            />
            <Input
              value={siteNote}
              onChange={(e) => setSiteNote(e.target.value)}
              placeholder="备注（可选）"
              className="h-7 min-w-[160px] flex-1"
            />
            <Button size="sm" type="submit" disabled={!domainValid}>
              <Plus className="size-3" /> 添加网站策略
            </Button>
          </form>

          {pol.websites.length === 0 ? (
            <div className="text-fg-3">暂无网站级覆盖策略，均遵循全局策略。</div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line">
              {pol.websites.map((w) => (
                <div key={w.id} className="flex flex-wrap items-center gap-2 px-3 py-2">
                  <span className="font-mono font-medium text-fg">{w.domain}</span>
                  {w.note && <span className="text-fg-3">({w.note})</span>}
                  <div className="ml-auto flex flex-wrap items-center gap-2">
                    <Select
                      ariaLabel={`${w.domain} Skill 策略`}
                      value={w.skillPolicy}
                      onChange={(v) =>
                        commit(
                          {
                            ...pol,
                            websites: pol.websites.map((x) =>
                              x.id === w.id ? { ...x, skillPolicy: v } : x,
                            ),
                          },
                          `${w.domain} Skill → ${v}`,
                        )
                      }
                      options={MODE_OPTIONS}
                      className="w-[120px]"
                    />
                    <Select
                      ariaLabel={`${w.domain} Tool 策略`}
                      value={w.toolPolicy}
                      onChange={(v) =>
                        commit(
                          {
                            ...pol,
                            websites: pol.websites.map((x) =>
                              x.id === w.id ? { ...x, toolPolicy: v } : x,
                            ),
                          },
                          `${w.domain} Tool → ${v}`,
                        )
                      }
                      options={MODE_OPTIONS}
                      className="w-[120px]"
                    />
                    <Select
                      ariaLabel={`${w.domain} MCP 策略`}
                      value={w.mcpPolicy}
                      onChange={(v) =>
                        commit(
                          {
                            ...pol,
                            websites: pol.websites.map((x) =>
                              x.id === w.id ? { ...x, mcpPolicy: v } : x,
                            ),
                          },
                          `${w.domain} MCP → ${v}`,
                        )
                      }
                      options={MODE_OPTIONS}
                      className="w-[120px]"
                    />
                    <Switch
                      size="sm"
                      checked={w.enabled}
                      onChange={(v) =>
                        commit(
                          {
                            ...pol,
                            websites: pol.websites.map((x) =>
                              x.id === w.id ? { ...x, enabled: v } : x,
                            ),
                          },
                          `${w.domain} 启用状态 → ${v}`,
                        )
                      }
                      label={`启用 ${w.domain}`}
                    />
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() =>
                        commit(
                          { ...pol, websites: pol.websites.filter((x) => x.id !== w.id) },
                          `移除网站策略 ${w.domain}`,
                        )
                      }
                    >
                      <Trash2 className="size-3" />
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </SectionCard>

      {/* 3. Agent Client policies */}
      <SectionCard
        title={`3. Agent Client 级策略（${pol.agentClients.length}）`}
        subtitle="与「Agents」页共享实时 Agent 列表；限定单个 Agent Client 可访问的能力来源与权限模式"
      >
        <div className="space-y-3 p-4 text-[12px]">
          <div className="flex flex-wrap items-center gap-2">
            <Select
              ariaLabel="选择 Agent Client"
              value={selectedAgentId}
              onChange={setSelectedAgentId}
              options={
                s.agents.length > 0
                  ? s.agents.map((a) => ({ value: a.id, label: a.name }))
                  : [{ value: "", label: "暂无已注册 Agent" }]
              }
              className="w-[190px]"
            />
            <Select
              ariaLabel="Skill 策略"
              value={agentSkillPol}
              onChange={(v) => setAgentSkillPol(v as PolicyDecisionMode)}
              options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `Skills: ${m.value}` }))}
              className="w-[130px]"
            />
            <Select
              ariaLabel="Tool 策略"
              value={agentToolPol}
              onChange={(v) => setAgentToolPol(v as PolicyDecisionMode)}
              options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `Tools: ${m.value}` }))}
              className="w-[125px]"
            />
            <Select
              ariaLabel="MCP 策略"
              value={agentMcpPol}
              onChange={(v) => setAgentMcpPol(v as PolicyDecisionMode)}
              options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `MCP: ${m.value}` }))}
              className="w-[125px]"
            />
            <Button size="sm" disabled={!selectedAgentId} onClick={upsertAgentPolicy}>
              <Plus className="size-3" /> 添加 / 更新 Agent 策略
            </Button>
          </div>

          {pol.agentClients.length === 0 ? (
            <div className="text-fg-3">尚未添加 Agent 专属覆盖策略。</div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line">
              {pol.agentClients.map((ac) => (
                <div key={ac.agentId} className="flex flex-wrap items-center gap-2 px-3 py-2.5">
                  <div className="min-w-[160px] flex-1">
                    <div className="flex items-center gap-2 font-medium text-fg">
                      <ShieldCheck className="size-3.5 text-ok" />
                      <span>{ac.agentName}</span>
                      <Chip mono>{ac.agentId}</Chip>
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-2">
                      <Select
                        ariaLabel={`${ac.agentName} Skill 策略`}
                        value={ac.skillPolicy}
                        onChange={(v) =>
                          commit(
                            {
                              ...pol,
                              agentClients: pol.agentClients.map((x) =>
                                x.agentId === ac.agentId ? { ...x, skillPolicy: v } : x,
                              ),
                            },
                            `${ac.agentName} Skill → ${v}`,
                          )
                        }
                        options={MODE_OPTIONS.map((m) => ({
                          value: m.value,
                          label: `Skills: ${m.value}`,
                        }))}
                        className="w-[125px]"
                      />
                      <Select
                        ariaLabel={`${ac.agentName} Tool 策略`}
                        value={ac.toolPolicy}
                        onChange={(v) =>
                          commit(
                            {
                              ...pol,
                              agentClients: pol.agentClients.map((x) =>
                                x.agentId === ac.agentId ? { ...x, toolPolicy: v } : x,
                              ),
                            },
                            `${ac.agentName} Tool → ${v}`,
                          )
                        }
                        options={MODE_OPTIONS.map((m) => ({
                          value: m.value,
                          label: `Tools: ${m.value}`,
                        }))}
                        className="w-[125px]"
                      />
                      <Select
                        ariaLabel={`${ac.agentName} MCP 策略`}
                        value={ac.mcpPolicy}
                        onChange={(v) =>
                          commit(
                            {
                              ...pol,
                              agentClients: pol.agentClients.map((x) =>
                                x.agentId === ac.agentId ? { ...x, mcpPolicy: v } : x,
                              ),
                            },
                            `${ac.agentName} MCP → ${v}`,
                          )
                        }
                        options={MODE_OPTIONS.map((m) => ({
                          value: m.value,
                          label: `MCP: ${m.value}`,
                        }))}
                        className="w-[125px]"
                      />
                    </div>
                    <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                      <span className="text-[11px] text-fg-3">允许来源：</span>
                      {EXTERNAL_SOURCE_IDS.map((src) => {
                        const checked = ac.allowedSources.includes(src.id);
                        return (
                          <button
                            key={src.id}
                            type="button"
                            onClick={() => {
                              const nextSources = checked
                                ? ac.allowedSources.filter((x) => x !== src.id)
                                : [...ac.allowedSources, src.id];
                              commit(
                                {
                                  ...pol,
                                  agentClients: pol.agentClients.map((x) =>
                                    x.agentId === ac.agentId
                                      ? { ...x, allowedSources: nextSources }
                                      : x,
                                  ),
                                },
                                `${ac.agentName} 来源白名单变更`,
                              );
                            }}
                          >
                            <Chip tone={checked ? "ok" : "neutral"}>{src.label}</Chip>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                  <Switch
                    size="sm"
                    checked={ac.enabled}
                    onChange={(v) =>
                      commit(
                        {
                          ...pol,
                          agentClients: pol.agentClients.map((x) =>
                            x.agentId === ac.agentId ? { ...x, enabled: v } : x,
                          ),
                        },
                        `${ac.agentName} 策略 → ${v}`,
                      )
                    }
                    label={`启用 ${ac.agentName} 策略`}
                  />
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() =>
                      commit(
                        {
                          ...pol,
                          agentClients: pol.agentClients.filter((x) => x.agentId !== ac.agentId),
                        },
                        `移除 Agent 策略 ${ac.agentName}`,
                      )
                    }
                  >
                    <Trash2 className="size-3" />
                  </Button>
                </div>
              ))}
            </div>
          )}
        </div>
      </SectionCard>

      {/* 4 & 5: MCP Server & Individual MCP Tool policies */}
      <div className="grid gap-4 lg:grid-cols-2">
        <SectionCard
          title={`4. MCP Server 级策略（${snap.mcpServers.length}）`}
          subtitle="设为 Deny 将立即在 MCP Servers 与 Tools 页面级联禁用该服务器"
        >
          {snap.mcpServers.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">当前无已发现 MCP Server。</div>
          ) : (
            <div className="divide-y divide-line text-[12px]">
              {snap.mcpServers.map((srv) => {
                const curMode =
                  (pol.mcpServers.find((p) => p.serverId === srv.id)?.mode as PolicyDecisionMode) ??
                  (pol.global.defaultMcpPolicy as PolicyDecisionMode);
                return (
                  <div key={srv.id} className="flex items-center justify-between gap-2 px-4 py-2.5">
                    <div className="min-w-0">
                      <div className="truncate font-medium text-fg">{srv.name}</div>
                      <div className="text-[11px] text-fg-3">
                        {srv.sourceLabel} · {srv.transport}
                      </div>
                    </div>
                    <Select
                      ariaLabel={`${srv.name} 策略`}
                      value={curMode}
                      onChange={(v) =>
                        setMcpServerMode(srv.id, srv.name, srv.readOnly, v as PolicyDecisionMode)
                      }
                      options={MODE_OPTIONS}
                      className="w-[135px]"
                    />
                  </div>
                );
              })}
            </div>
          )}
        </SectionCard>

        <SectionCard
          title={`5. 单个 MCP Tool 策略（${mcpToolsList.length}）`}
          subtitle="针对单个声明式 MCP Tool 精细控制 Allow / Ask / Deny"
        >
          {mcpToolsList.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">
              当前 MCP Server 配置未静态声明具名 Tool。
            </div>
          ) : (
            <div className="divide-y divide-line text-[12px]">
              {mcpToolsList.map((t) => {
                const curMode =
                  (pol.mcpTools.find((p) => p.toolId === t.id)?.mode as PolicyDecisionMode) ??
                  (pol.global.defaultToolPolicy as PolicyDecisionMode);
                return (
                  <div key={t.id} className="flex items-center justify-between gap-2 px-4 py-2.5">
                    <div className="min-w-0">
                      <div className="truncate font-mono font-medium text-fg">{t.name}</div>
                      <div className="text-[11px] text-fg-3">{t.sourceLabel}</div>
                    </div>
                    <Select
                      ariaLabel={`${t.name} Tool 策略`}
                      value={curMode}
                      onChange={(v) =>
                        setMcpToolMode(t.id, t.parentMcpId ?? "", t.name, v as PolicyDecisionMode)
                      }
                      options={MODE_OPTIONS}
                      className="w-[135px]"
                    />
                  </div>
                );
              })}
            </div>
          )}
        </SectionCard>
      </div>
    </div>
  );
}
