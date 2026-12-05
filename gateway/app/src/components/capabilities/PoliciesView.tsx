import * as React from "react";
import { FolderOpen, Plus, Trash2 } from "lucide-react";
import { useQio } from "@/store/useQio";
import { hasTauriRuntime, pickWorkspaceDirectoryFromHost } from "@/lib/api/bridge";
import type {
  AgentClientCapabilityPolicy,
  CapabilityPolicies,
  CapabilitySourceId,
  PolicyDecisionMode,
  WebsiteCapabilityPolicy,
} from "@/lib/capabilities/types";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { DisclosureSection, SectionCard, SegmentedControl } from "@/components/ui/Primitives";

const MODE_OPTIONS: { value: PolicyDecisionMode; label: string }[] = [
  { value: "always_allow", label: "始终允许" },
  { value: "allow", label: "允许" },
  { value: "auto", label: "自动" },
  { value: "ask", label: "询问" },
  { value: "deny", label: "拒绝" },
];

const ITEM_MODE_OPTIONS: { value: "inherit" | PolicyDecisionMode; label: string }[] = [
  { value: "inherit", label: "继承默认" },
  ...MODE_OPTIONS,
];

const EXTERNAL_SOURCE_IDS: { id: CapabilitySourceId; label: string }[] = [
  { id: "qioqio", label: "QioQio" },
  { id: "claude-code", label: "Claude Code" },
  { id: "pi", label: "Pi" },
  { id: "codex", label: "Codex" },
];

type OverrideScope = "agent" | "website" | "tool" | "mcp_server" | "mcp_tool";

export function PoliciesView() {
  const s = useQio();
  const snap = s.capabilities;
  const pol = snap.governance.policies;

  const [workspaceInput, setWorkspaceInput] = React.useState("");
  const [siteDomain, setSiteDomain] = React.useState("");
  const [siteNote, setSiteNote] = React.useState("");
  const [siteMode, setSiteMode] = React.useState<PolicyDecisionMode>("allow");

  const [selectedAgentId, setSelectedAgentId] = React.useState(s.agents[0]?.id ?? "");
  const [agentSkillPol, setAgentSkillPol] = React.useState<PolicyDecisionMode>("allow");
  const [agentToolPol, setAgentToolPol] = React.useState<PolicyDecisionMode>("ask");
  const [agentMcpPol, setAgentMcpPol] = React.useState<PolicyDecisionMode>("allow");

  const [overridesOpen, setOverridesOpen] = React.useState(false);
  const [overrideScope, setOverrideScope] = React.useState<OverrideScope>("agent");

  const workspaceRoots = pol.global.workspaceRoots ?? [];

  const addWorkspaceRoot = (rawPath: string) => {
    const clean = rawPath.trim().replace(/\/+$/, "") || (rawPath.trim() === "/" ? "/" : "");
    if (!clean) return;
    if (workspaceRoots.includes(clean)) {
      setWorkspaceInput("");
      return;
    }
    commit(
      {
        ...pol,
        global: {
          ...pol.global,
          workspaceRoots: [...workspaceRoots, clean],
        },
      },
      `添加工作区目录 ${clean}`,
    );
    setWorkspaceInput("");
  };

  const handlePickWorkspaceFolder = async () => {
    try {
      const picked = await pickWorkspaceDirectoryFromHost();
      if (picked) {
        addWorkspaceRoot(picked);
      }
    } catch (err) {
      s.toast({ tone: "err", title: "选择目录失败", detail: String(err) });
    }
  };

  React.useEffect(() => {
    if (!selectedAgentId && s.agents[0]?.id) {
      setSelectedAgentId(s.agents[0].id);
    }
  }, [selectedAgentId, s.agents]);

  React.useEffect(() => {
    if (!s.focusCapabilityAgent) return;
    if (s.agents.some((a) => a.id === s.focusCapabilityAgent)) {
      setSelectedAgentId(s.focusCapabilityAgent);
      setOverrideScope("agent");
      setOverridesOpen(true);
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
    commit(
      {
        ...pol,
        websites: [...pol.websites.filter((w) => w.domain !== domainTrimmed), item],
      },
      `添加网站策略 ${domainTrimmed}`,
    );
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
        agentClients: [...pol.agentClients.filter((x) => x.agentId !== agent.id), entry],
      },
      `保存 Agent 策略：${agent.name}`,
    );
  };

  const setMcpServerMode = (
    serverId: string,
    serverName: string,
    readOnlyConfig: boolean,
    mode: PolicyDecisionMode,
  ) => {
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

  const setMcpToolMode = (
    toolId: string,
    serverId: string,
    toolName: string,
    mode: PolicyDecisionMode,
  ) => {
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
  const builtinToolsList = snap.tools.filter((t) => !t.parentMcpId);
  const toolOverridesCount = Object.keys(snap.governance.toolPolicies ?? {}).length;
  const overrideCount =
    pol.websites.length +
    pol.agentClients.length +
    toolOverridesCount +
    pol.mcpServers.length +
    pol.mcpTools.length;

  return (
    <div className="flex flex-col gap-4">
      <SectionCard title="全局能力策略">
        <div className="divide-y divide-line text-[12.5px]">
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="font-medium text-fg">Skills 默认策略</div>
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
                className="w-[116px]"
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
              <div className="font-medium text-fg">Tools 默认策略</div>
              <div className="text-[11px] text-fg-3">「自动」模式会自动放行只读工具，修改文件与命令执行仍需人工确认</div>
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
                className="w-[116px]"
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
              <div className="font-medium text-fg">MCP 默认策略</div>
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
                className="w-[116px]"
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
              <div className="font-medium text-fg">自动发现外部能力</div>
              <div className="text-[11px] text-fg-3">只读扫描本机其他 Agent 的能力目录</div>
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
              label="自动发现外部能力"
            />
          </div>
        </div>
      </SectionCard>

      <SectionCard title="已授权目录">
        <div className="space-y-3 p-4 text-[12px]">
          <p className="text-[11.5px] text-fg-3">
            工具访问本地目录时会自动弹窗确认，允许后自动加入此处列表；可随时撤销，敏感凭证文件始终受保护。
          </p>
          <form
            className="flex flex-wrap items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              addWorkspaceRoot(workspaceInput);
            }}
          >
            <Input
              value={workspaceInput}
              onChange={(e) => setWorkspaceInput(e.target.value)}
              placeholder="手动补充允许访问的目录，如 /Volumes/data/git/my-project"
              className="h-7 min-w-[240px] flex-1 font-mono"
            />
            {hasTauriRuntime() && (
              <Button size="sm" type="button" onClick={() => void handlePickWorkspaceFolder()}>
                <FolderOpen className="size-3" /> 选择目录
              </Button>
            )}
            <Button size="sm" type="submit" disabled={!workspaceInput.trim()}>
              <Plus className="size-3" /> 添加
            </Button>
          </form>
          {workspaceRoots.length === 0 ? (
            <div className="text-fg-3">
              暂无已保存目录；首次调用读取或写入文件时直接弹窗授权即可。
            </div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line">
              {workspaceRoots.map((dir) => (
                <div key={dir} className="flex items-center justify-between gap-2 px-3 py-2">
                  <span className="truncate font-mono text-fg">{dir}</span>
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() =>
                      commit(
                        {
                          ...pol,
                          global: {
                            ...pol.global,
                            workspaceRoots: workspaceRoots.filter((x) => x !== dir),
                          },
                        },
                        `移除工作区目录 ${dir}`,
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

      <DisclosureSection
        title="覆盖策略（按对象集中管理）"
        badge={overrideCount > 0 ? <Chip>{overrideCount}</Chip> : undefined}
        summary="Agent、网站、内置工具、MCP 服务权限"
        open={overridesOpen}
        onToggle={() => setOverridesOpen((v) => !v)}
      >
        <div className="space-y-4 text-[12px]">
          <SegmentedControl<OverrideScope>
            ariaLabel="覆盖策略对象类型"
            value={overrideScope}
            onChange={setOverrideScope}
            compact
            options={[
              { value: "agent", label: "Agent", count: pol.agentClients.length },
              { value: "website", label: "网站", count: pol.websites.length },
              { value: "tool", label: "内置工具", count: builtinToolsList.length },
              { value: "mcp_server", label: "MCP Server", count: snap.mcpServers.length },
              { value: "mcp_tool", label: "MCP Tool", count: mcpToolsList.length },
            ]}
          />

          {overrideScope === "agent" && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center gap-2">
                <Select
                  ariaLabel="选择 Agent"
                  value={selectedAgentId}
                  onChange={setSelectedAgentId}
                  options={
                    s.agents.length > 0
                      ? s.agents.map((a) => ({ value: a.id, label: a.name }))
                      : [{ value: "", label: "暂无 Agent" }]
                  }
                  className="w-[180px]"
                />
                <Select
                  ariaLabel="Skill 策略"
                  value={agentSkillPol}
                  onChange={(v) => setAgentSkillPol(v as PolicyDecisionMode)}
                  options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `Skills: ${m.label}` }))}
                  className="w-[115px]"
                />
                <Select
                  ariaLabel="Tool 策略"
                  value={agentToolPol}
                  onChange={(v) => setAgentToolPol(v as PolicyDecisionMode)}
                  options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `Tools: ${m.label}` }))}
                  className="w-[110px]"
                />
                <Select
                  ariaLabel="MCP 策略"
                  value={agentMcpPol}
                  onChange={(v) => setAgentMcpPol(v as PolicyDecisionMode)}
                  options={MODE_OPTIONS.map((m) => ({ value: m.value, label: `MCP: ${m.label}` }))}
                  className="w-[110px]"
                />
                <Button size="sm" disabled={!selectedAgentId} onClick={upsertAgentPolicy}>
                  <Plus className="size-3" /> 添加 / 更新
                </Button>
              </div>
              {pol.agentClients.length === 0 ? (
                <div className="text-fg-3">暂无 Agent 覆盖策略，均继承全局默认策略。</div>
              ) : (
                <div className="divide-y divide-line rounded-lg border border-line">
                  {pol.agentClients.map((ac) => (
                    <div key={ac.agentId} className="flex flex-wrap items-center gap-2 px-3 py-2.5">
                      <div className="min-w-[160px] flex-1">
                        <div className="font-medium text-fg">{ac.agentName}</div>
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
                              label: `Skills: ${m.label}`,
                            }))}
                            className="w-[112px]"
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
                              label: `Tools: ${m.label}`,
                            }))}
                            className="w-[112px]"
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
                              label: `MCP: ${m.label}`,
                            }))}
                            className="w-[112px]"
                          />
                        </div>
                        <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                          <span className="text-[11px] text-fg-3">来源白名单：</span>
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
          )}

          {overrideScope === "website" && (
            <div className="space-y-3">
              <form className="flex flex-wrap items-center gap-2" onSubmit={addWebsitePolicy}>
                <Input
                  value={siteDomain}
                  onChange={(e) => setSiteDomain(e.target.value)}
                  placeholder="域名，如 claude.ai"
                  className="h-7 w-[200px] font-mono"
                />
                <Select
                  ariaLabel="网站策略模式"
                  value={siteMode}
                  onChange={(v) => setSiteMode(v as PolicyDecisionMode)}
                  options={MODE_OPTIONS}
                  className="w-[100px]"
                />
                <Input
                  value={siteNote}
                  onChange={(e) => setSiteNote(e.target.value)}
                  placeholder="备注（可选）"
                  className="h-7 min-w-[140px] flex-1"
                />
                <Button size="sm" type="submit" disabled={!domainValid}>
                  <Plus className="size-3" /> 添加
                </Button>
              </form>
              {pol.websites.length === 0 ? (
                <div className="text-fg-3">暂无网站覆盖策略，均继承全局默认策略。</div>
              ) : (
                <div className="divide-y divide-line rounded-lg border border-line">
                  {pol.websites.map((w) => (
                    <div key={w.id} className="flex flex-wrap items-center gap-2 px-3 py-2">
                      <span className="font-mono font-medium text-fg">{w.domain}</span>
                      {w.note && <span className="text-fg-3">{w.note}</span>}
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
                          options={MODE_OPTIONS.map((m) => ({
                            value: m.value,
                            label: `Skills: ${m.label}`,
                          }))}
                          className="w-[110px]"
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
                          options={MODE_OPTIONS.map((m) => ({
                            value: m.value,
                            label: `Tools: ${m.label}`,
                          }))}
                          className="w-[110px]"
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
                          options={MODE_OPTIONS.map((m) => ({
                            value: m.value,
                            label: `MCP: ${m.label}`,
                          }))}
                          className="w-[110px]"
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
          )}

          {overrideScope === "tool" && (
            <div className="divide-y divide-line rounded-lg border border-line">
              {builtinToolsList.length === 0 ? (
                <div className="p-3 text-fg-3">暂无内置工具。</div>
              ) : (
                builtinToolsList.map((t) => {
                  const curMode = snap.governance.toolPolicies?.[t.id] ?? "inherit";
                  return (
                    <div key={t.id} className="flex items-center justify-between gap-2 px-3 py-2">
                      <div className="min-w-0">
                        <div className="truncate font-mono font-medium text-fg">{t.name}</div>
                        <div className="truncate text-[11px] text-fg-3">{t.description}</div>
                      </div>
                      <Select
                        ariaLabel={`${t.name} 权限策略`}
                        value={curMode}
                        onChange={(v) =>
                          void s.setToolPolicyMode(t.id, v as "inherit" | PolicyDecisionMode)
                        }
                        options={ITEM_MODE_OPTIONS}
                        className="w-[120px]"
                      />
                    </div>
                  );
                })
              )}
            </div>
          )}

          {overrideScope === "mcp_server" && (
            <div className="divide-y divide-line rounded-lg border border-line">
              {snap.mcpServers.length === 0 ? (
                <div className="p-3 text-fg-3">暂无 MCP Server。</div>
              ) : (
                snap.mcpServers.map((srv) => {
                  const curMode =
                    (pol.mcpServers.find((p) => p.serverId === srv.id)?.mode as PolicyDecisionMode) ??
                    (pol.global.defaultMcpPolicy as PolicyDecisionMode);
                  return (
                    <div key={srv.id} className="flex items-center justify-between gap-2 px-3 py-2">
                      <div className="min-w-0">
                        <div className="truncate font-medium text-fg">{srv.name}</div>
                        <div className="text-[11px] text-fg-3">{srv.sourceLabel}</div>
                      </div>
                      <Select
                        ariaLabel={`${srv.name} 策略`}
                        value={curMode}
                        onChange={(v) =>
                          setMcpServerMode(srv.id, srv.name, srv.readOnly, v as PolicyDecisionMode)
                        }
                        options={MODE_OPTIONS}
                        className="w-[105px]"
                      />
                    </div>
                  );
                })
              )}
            </div>
          )}

          {overrideScope === "mcp_tool" && (
            <div className="divide-y divide-line rounded-lg border border-line">
              {mcpToolsList.length === 0 ? (
                <div className="p-3 text-fg-3">暂无已声明的 MCP Tool。</div>
              ) : (
                mcpToolsList.map((t) => {
                  const curMode =
                    (pol.mcpTools.find((p) => p.toolId === t.id)?.mode as PolicyDecisionMode) ??
                    (pol.global.defaultToolPolicy as PolicyDecisionMode);
                  return (
                    <div key={t.id} className="flex items-center justify-between gap-2 px-3 py-2">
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
                        className="w-[105px]"
                      />
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>
      </DisclosureSection>
    </div>
  );
}
