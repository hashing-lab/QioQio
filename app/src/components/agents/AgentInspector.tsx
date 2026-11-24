import * as React from "react";
import {
  Activity,
  AlertTriangle,
  ArrowUpRight,
  Blocks,
  Check,
  Copy,
  Cpu,
  Fingerprint,
  MoreHorizontal,
  Plug,
  Trash2,
  UserPlus,
  X,
} from "lucide-react";
import type { Agent, BabelTeleMode } from "@/data/types";
import { cn } from "@/lib/cn";
import { useQio } from "@/store/useQio";
import { getAgent, trafficOf } from "@/store/selectors";
import {
  ACCESS_LABEL,
  agentAccess,
  agentRuleId,
  agentStrategy,
  bypassAvailability,
  defaultRule,
  describeMatch,
  findAgentRule,
  overridingRules,
  UNKNOWN_ID,
} from "@/lib/routing";
import { ago, clock } from "@/lib/format";
import { AgentIcon } from "./AgentIcon";
import { StrategyPicker } from "./StrategyPicker";
import { buildAgentMenu } from "./agentMenu";
import { DropdownMenu } from "@/components/ui/menu";
import { Button } from "@/components/ui/button";
import { Chip, Select, Spinner, Switch, Tip } from "@/components/ui/controls";

const DISCOVERY: Record<Agent["discovery"], string> = {
  "installed-app": "已安装应用",
  "cli-found": "已发现 CLI",
  "web-site": "Web 站点",
  manual: "手动添加",
  unattributed: "无法确认来源",
};

const WEB_CAP_LABEL: Record<NonNullable<Agent["protocolCapability"]>, { label: string; tone: "ok" | "info" | "neutral" }> = {
  site_adapter_enhanced: { label: "Site Adapter 已适配", tone: "ok" },
  site_adapter_read_only: { label: "只读站点适配", tone: "info" },
  observed_traffic_only: { label: "仅流量观察", tone: "neutral" },
  registration_only: { label: "仅支持站点注册", tone: "neutral" },
};

export function AgentInspector({ onClose }: { onClose?: () => void }) {
  const s = useQio();
  const agent = getAgent(s, s.selectedAgentId) ?? s.agents[0];
  if (!agent) return null;
  const isUnknown = agent.id === UNKNOWN_ID;
  const t = trafficOf(agent.id, s.requests, s.now);
  const matchedRule = findAgentRule(agent, s.rules);
  const strategy = agentStrategy(agent, s.rules);
  const def = defaultRule(s.rules).action;
  const ruleIndex = s.rules.findIndex(
    (r) => r.id === (strategy.kind === "inherit" ? "r-default" : (matchedRule?.id ?? agentRuleId(agent.id))),
  );
  const overriding = overridingRules(agent, s.rules);
  const bypass = bypassAvailability(agent, s.settings);
  const access = agentAccess(agent, s.settings);
  const unknownProcs = s.unknown.filter((u) => !u.ignored);

  return (
    <div className="flex h-full flex-col" aria-label={`${agent.name} 策略`}>
      <header className="flex items-start gap-3 px-4 pt-4 pb-3">
        <AgentIcon agent={agent} size={44} className={isUnknown ? "text-fg-2" : ""} />
        <div className="min-w-0 flex-1">
          <h2 className="truncate text-[15px] leading-tight font-semibold">{agent.name}</h2>
          <div className="mt-1">
            <Chip>{DISCOVERY[agent.discovery]}</Chip>
          </div>
          {!isUnknown ? (
            <button
              className="group mt-0.5 flex max-w-full items-center gap-1 font-mono text-[11px] text-fg-3 hover:text-fg-2"
              onClick={() => {
                navigator.clipboard?.writeText(agent.path).catch(() => {});
                s.toast({ tone: "info", title: "已复制路径", detail: agent.path });
              }}
              aria-label="复制路径"
            >
              <span className="truncate">{agent.path}</span>
              <Copy className="size-3 shrink-0 opacity-0 group-hover:opacity-100" />
            </button>
          ) : (
            <p className="mt-0.5 text-[11.5px] text-fg-3">无法可靠关联到具体应用的 LLM 请求</p>
          )}
        </div>
        <DropdownMenu
          align="end"
          entries={buildAgentMenu(agent, s)}
          trigger={
            <button
              aria-label="更多操作"
              className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover hover:text-fg"
            >
              <MoreHorizontal className="size-4" />
            </button>
          }
        />
        {onClose && (
          <button
            aria-label="关闭"
            onClick={onClose}
            className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover hover:text-fg"
          >
            <X className="size-4" />
          </button>
        )}
      </header>

      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-4 pb-4">
        {/* Three independent status dimensions */}
        <div className="flex flex-col divide-y divide-line rounded-[10px] bg-black/[0.03] px-3 dark:bg-white/[0.03]">
          {isUnknown ? (
            <StatusRow
              icon={<Cpu />}
              k="进程"
              tone={unknownProcs.length ? "on" : "off"}
              v={
                unknownProcs.length
                  ? unknownProcs.map((u) => `${u.process} · ${u.pid}`).join("、")
                  : "没有未归因进程"
              }
            />
          ) : agent.kind === "web" ? (
            <StatusRow
              icon={<Cpu />}
              k="站点识别"
              tone="on"
              v={
                agent.siteDomains?.length
                  ? `${agent.siteDomains.slice(0, 2).join(" / ")}${agent.siteDomains.length > 2 ? ` 等 ${agent.siteDomains.length} 个域名` : ""}`
                  : (agent.siteUrl ?? agent.path)
              }
            />
          ) : (
            <StatusRow
              icon={<Cpu />}
              k="进程与安装"
              tone={
                agent.running
                  ? "on"
                  : agent.installState === "missing" || agent.installState === "config_only"
                    ? "warn"
                    : "off"
              }
              v={
                agent.running
                  ? `运行中 · PID ${agent.pids[0]}${agent.pids.length > 1 ? ` 等 ${agent.pids.length} 个` : ""}`
                  : agent.installState === "config_only"
                    ? "仅检测到配置目录 · 缺少可执行文件"
                    : agent.installState === "missing"
                      ? "可执行路径已失效 · 请重新安装或刷新发现"
                      : agent.lastUsedAt
                        ? `${agent.installState === "manual" ? "手动配置" : "已安装"} · 未运行 · 最近使用 ${ago(agent.lastUsedAt, s.now)}`
                        : `${agent.installState === "manual" ? "手动配置" : "已安装"} · 未运行 · 从未使用`
              }
            />
          )}
          <StatusRow
            icon={<Activity />}
            k="流量"
            tone={strategy.kind === "bypass" ? "off" : t.last60s ? "live" : t.lastAt ? "on" : "off"}
            v={
              strategy.kind === "bypass"
                ? "已绕过 Gateway，流量不可观测"
                : access === "none"
                  ? "未接入：当前为「仅 CLI」模式"
                  : t.lastAt
                    ? `${t.last60s ? `最近 60 秒 ${t.last60s} 次` : `1 小时内 ${t.lastHour} 次`} · 最后 ${clock(t.lastAt)}${t.streaming ? ` · ${t.streaming} 个进行中` : ""}`
                    : "暂无可观测请求"
            }
          />
          <StatusRow
            icon={<Fingerprint />}
            k="识别"
            tone={
              agent.attribution === "high" ? "on" : agent.attribution === "medium" ? "warn" : "off"
            }
            v={`${agent.attributionMethod} · 可信度${agent.attribution === "high" ? "高" : agent.attribution === "medium" ? "中" : "—"}`}
          />
          {!isUnknown && (
            <StatusRow
              icon={<Plug />}
              k="接入"
              tone={access === "none" ? "off" : "on"}
              v={ACCESS_LABEL[access]}
            />
          )}
        </div>

        {agent.accessNote && (
          <Notice tone="info" className="mt-3">
            {agent.accessNote}
          </Notice>
        )}

        {agent.kind === "web" && (
          <div className="mt-3 rounded-[10px] border border-line bg-black/[0.02] px-3 py-2.5 text-[11.5px] dark:bg-white/[0.025]">
            <div className="flex items-center justify-between gap-2">
              <span className="font-medium text-fg">Web Agent 站点与协议能力</span>
              {agent.protocolCapability && (
                <Chip tone={WEB_CAP_LABEL[agent.protocolCapability].tone}>
                  {WEB_CAP_LABEL[agent.protocolCapability].label}
                </Chip>
              )}
            </div>
            {agent.siteDomains && agent.siteDomains.length > 0 && (
              <div className="mt-1.5 flex flex-wrap gap-1">
                {agent.siteDomains.map((d) => (
                  <span
                    key={d}
                    className="rounded bg-black/[0.05] px-1.5 py-0.5 font-mono text-[10.5px] text-fg-2 dark:bg-white/[0.07]"
                  >
                    {d}
                  </span>
                ))}
              </div>
            )}
            <div className="mt-2.5 flex items-center justify-between gap-2 border-t border-line pt-2">
              <div className="min-w-0">
                <div className="text-[11.5px] font-medium text-fg">授权该站点 MITM 与内容适配</div>
                <div className="text-[10.5px] text-fg-3">
                  默认关闭：注册网站绝不自动允许全部域名 MITM 或改写
                </div>
              </div>
              <Switch
                size="sm"
                checked={Boolean(agent.mitmAuthorized)}
                onChange={(v) => s.updateAgent(agent.id, { mitmAuthorized: v })}
                label={`授权 ${agent.name} MITM`}
              />
            </div>
          </div>
        )}

        {access === "none" && (
          <Notice tone="warn" className="mt-3">
            当前为「仅 CLI 环境变量」接入模式，{agent.name} 的流量不经过
            QioQio。策略会被保存，切换回系统代理模式后生效。{" "}
            <button
              className="font-medium text-accent-fg hover:underline"
              onClick={() => {
                s.setNetworkTab("config");
                s.setInspectorOpen(false);
                s.setPage("diagnostics");
              }}
            >
              前往网络配置
            </button>
          </Notice>
        )}

        {!isUnknown && agent.instances && agent.instances.length > 0 && (
          <div className="mt-3 rounded-[10px] border border-line px-3 py-2 text-[11.5px]">
            <div className="mb-1 flex items-center justify-between text-fg-2">
              <span className="font-medium">进程实例（PID 复用校验）</span>
              <span className="text-[10.5px] text-fg-3">{agent.instances.length} 个</span>
            </div>
            <div className="flex flex-col gap-1">
              {agent.instances.slice(0, 4).map((inst) => (
                <div
                  key={`${inst.pid}-${inst.processStartTime ?? "na"}`}
                  className="flex flex-wrap items-center justify-between gap-2 text-[11px]"
                >
                  <span className="font-mono text-fg">
                    PID {inst.pid} · {inst.ingress}
                  </span>
                  <span className="text-fg-3">
                    {inst.alive ? "活跃" : "已退出"}
                    {inst.evidence.length > 0 ? ` · ${inst.evidence[0]}` : ""}
                  </span>
                </div>
              ))}
            </div>
          </div>
        )}

        <div className="mt-4 mb-2 flex items-center justify-between px-0.5">
          <h3 className="text-[13px] font-semibold">路由策略</h3>
          <span className="flex items-center gap-1 text-[10.5px] text-fg-3">
            经过 · 解析 · 改写
          </span>
        </div>
        <StrategyPicker
          value={strategy}
          onChange={(st) => s.setAgentStrategy(agent.id, st)}
          defaultAction={def}
          models={s.models}
          providers={s.providers}
          bypass={bypass}
          recentModel={
            agent.nativeModels.find((m) => s.models.some((x) => x.id === m)) ?? s.recentModels[0]
          }
          onBypassAlternative={() => {
            useQio.setState({ page: "diagnostics", networkTab: "rules", inspectorOpen: false });
          }}
        />

        {overriding.length > 0 && (
          <Notice tone="warn" className="mt-2.5">
            {overriding.map((r) => (
              <span key={r.id} className="block">
                规则「{r.name}」优先级更高，匹配{" "}
                {describeMatch(r.match, s.agents)
                  .map((m) => `${m.k}=${m.v}`)
                  .join("、")}{" "}
                的请求将按它处理。{" "}
                <button
                  className="font-medium text-accent-fg hover:underline"
                  onClick={() => s.showRule(r.id)}
                >
                  查看
                </button>
              </span>
            ))}
          </Notice>
        )}

        <CommitLine
          agentId={agent.id}
          running={isUnknown ? unknownProcs.length > 0 : agent.running && access !== "none"}
          ruleIndex={ruleIndex}
          inherit={strategy.kind === "inherit"}
        />

        {!isUnknown && (
          <div className="mt-4 rounded-[10px] bg-black/[0.025] px-3 py-2.5 shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]">
            <div className="flex items-center justify-between gap-2">
              <div className="min-w-0">
                <div className="text-[12.5px] font-medium">配置 Profile</div>
                <div className="text-[10.5px] text-fg-3">
                  仅切换模型/路由策略，不改动 Provider 凭据或系统代理
                </div>
              </div>
              <Button
                size="xs"
                variant="ghost"
                disabled={s.connection !== "open"}
                onClick={() =>
                  s.saveAgentProfile({
                    name: `${agent.name} · ${strategy.kind}`,
                    agentId: agent.id,
                    strategy,
                  })
                }
              >
                保存当前为 Profile
              </Button>
            </div>
            <div className="mt-2 flex items-center gap-2">
              <Select
                value={agent.activeProfileId ?? ""}
                onChange={(v) => s.applyAgentProfile(agent.id, v || null)}
                options={[
                  { value: "", label: "未绑定 Profile（手工配置）" },
                  ...s.agentProfiles.map((p) => ({
                    value: p.id,
                    label: `${p.name} (${p.strategy.kind})`,
                  })),
                ]}
                className="flex-1"
              />
              {agent.activeProfileId && (
                <Tip content="删除当前 Profile">
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() => {
                      if (window.confirm("确认删除该 Agent Profile？不会删除当前 Agent 规则。")) {
                        s.deleteAgentProfile(agent.activeProfileId!);
                      }
                    }}
                  >
                    <Trash2 className="size-3.5" />
                  </Button>
                </Tip>
              )}
            </div>
          </div>
        )}

        {!isUnknown && (() => {
          const lower = `${agent.id} ${agent.name} ${agent.path}`.toLowerCase();
          const matchedSourceId = lower.includes("claude")
            ? "claude-code"
            : lower.includes("codex")
              ? "codex"
              : lower.includes("pi")
                ? "pi"
                : null;
          const capSource = matchedSourceId
            ? s.capabilities.sources.find((src) => src.id === matchedSourceId)
            : undefined;
          const clientPol = s.capabilities.governance.policies.agentClients.find(
            (p) => p.agentId === agent.id,
          );
          return (
            <div className="mt-4 rounded-[10px] bg-black/[0.025] px-3 py-2.5 shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]">
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5 text-[12.5px] font-medium">
                  <Blocks className="size-3.5 text-fg-2" />
                  <span>关联能力与策略</span>
                </div>
                <div className="flex items-center gap-1.5">
                  {capSource && (
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        s.setFocusCapabilityAgent(capSource.id);
                        s.setCapabilitiesTab("skills");
                        s.setInspectorOpen(false);
                        s.setPage("capabilities");
                      }}
                    >
                      查看 Skills ({capSource.skillCount})
                    </Button>
                  )}
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => {
                      s.setFocusCapabilityAgent(agent.id);
                      s.setCapabilitiesTab("policies");
                      s.setInspectorOpen(false);
                      s.setPage("capabilities");
                    }}
                  >
                    策略配置
                  </Button>
                </div>
              </div>
              <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] text-fg-2">
                {capSource ? (
                  <Chip tone={capSource.detected ? "ok" : "neutral"}>
                    {capSource.label} · {capSource.skillCount} Skills / {capSource.mcpCount} MCP
                  </Chip>
                ) : (
                  <span className="text-fg-3">未匹配外部 CLI 能力目录</span>
                )}
                {clientPol ? (
                  <Chip tone={clientPol.enabled ? "info" : "neutral"}>
                    策略：{clientPol.skillPolicy}/{clientPol.toolPolicy}/{clientPol.mcpPolicy}
                  </Chip>
                ) : (
                  <Chip>
                    策略：
                    {agent.capabilityPolicy === "enabled"
                      ? "独立启用"
                      : agent.capabilityPolicy === "disabled"
                        ? "已禁用"
                        : "继承全局"}
                  </Chip>
                )}
                <Select
                  ariaLabel="Agent Capability Policy"
                  value={agent.capabilityPolicy ?? "inherit"}
                  onChange={(v) => s.updateAgent(agent.id, { capabilityPolicy: v })}
                  options={[
                    { value: "inherit", label: "Capability：继承全局" },
                    { value: "enabled", label: "Capability：启用注入" },
                    { value: "disabled", label: "Capability：禁用注入" },
                  ]}
                  className="ml-auto w-[160px]"
                />
              </div>
            </div>
          );
        })()}

        {!isUnknown && (
          <div className="mt-4 rounded-[10px] bg-black/[0.025] px-3 py-2.5 shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]">
            <div className="flex items-center justify-between gap-2">
              <div className="flex min-w-0 items-center gap-1.5">
                <span className="truncate text-[12.5px] font-medium">上下文优化</span>
                <Chip tone="warn">实验性</Chip>
              </div>
              {(() => {
                const map = s.settings.babelTeleAgents ?? {};
                const agentKey =
                  map[agent.id] !== undefined
                    ? agent.id
                    : agent.stableKey && map[agent.stableKey] !== undefined
                      ? agent.stableKey
                      : agent.id;
                const mode = map[agentKey] ?? "off";
                return (
                  <Select
                    value={mode}
                    onChange={(v) => s.setAgentBabelTele(agentKey, v as BabelTeleMode)}
                    options={[
                      { value: "off", label: "关闭" },
                      { value: "observe", label: "观察模式" },
                      { value: "direct", label: "A：直接交付" },
                      { value: "decoder", label: "B：Decoder 解码" },
                    ]}
                    className="w-[140px]"
                  />
                );
              })()}
            </div>
            <p className="mt-1.5 text-[11px] leading-snug text-fg-3">
              BabelTele 默认关闭；仅压缩历史自然语言，保护系统提示、代码、工具与缓存边界。修改仅影响新请求。
            </p>
          </div>
        )}

        {isUnknown && (
          <div className="mt-5">
            <h3 className="mb-2 px-0.5 text-[13px] font-semibold">未归因进程</h3>
            <div className="flex flex-col divide-y divide-line rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
              {unknownProcs.length === 0 && (
                <div className="px-3 py-3 text-[12px] text-fg-3">暂无</div>
              )}
              {unknownProcs.map((u) => (
                <div key={u.id} className="flex items-center gap-2 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <div className="text-[12.5px] font-medium">
                      {u.process} <span className="font-normal text-fg-3">· PID {u.pid}</span>
                    </div>
                    <div className="truncate text-[11px] text-fg-3">
                      {u.requests} 次请求 → {u.hosts.join(", ")} · {ago(u.lastSeenAt, s.now)}
                    </div>
                  </div>
                  <Button size="xs" variant="tinted" onClick={() => s.createAgentFromUnknown(u.id)}>
                    <UserPlus className="size-3" />
                    创建 Agent
                  </Button>
                </div>
              ))}
            </div>
            <p className="mt-2 px-0.5 text-[11.5px] leading-snug text-fg-3">
              QioQio 只在进程签名或可靠信号吻合时才归因到
              Agent；无法确认时宁可显示「未知来源」，也不猜测。
            </p>
          </div>
        )}

        <div className="mt-5 flex flex-wrap gap-x-4 gap-y-1.5 px-0.5 text-[12px]">
          <LinkBtn onClick={() => s.showTraffic(agent.id)}>查看此 Agent 的请求</LinkBtn>
          {!isUnknown && <LinkBtn onClick={() => s.setEditAgent(agent.id)}>编辑 Agent</LinkBtn>}
        </div>
      </div>
    </div>
  );
}

function CommitLine({
  agentId,
  running,
  ruleIndex,
  inherit,
}: {
  agentId: string;
  running: boolean;
  ruleIndex: number;
  inherit: boolean;
}) {
  const s = useQio();
  const c = s.commits[agentId];
  const rule = s.rules[ruleIndex];
  const ruleLink = (
    <button
      className="inline-flex items-center gap-0.5 font-medium text-accent-fg hover:underline"
      onClick={() => s.showRule(rule.id)}
    >
      {inherit ? "默认规则" : `规则 #${ruleIndex + 1}`} · 在路由规则中查看
      <ArrowUpRight className="size-3" />
    </button>
  );
  let body: React.ReactNode;
  if (!c) {
    body = (
      <>
        <span className="flex items-center gap-1.5 text-fg-2">
          <Check className="size-3.5 text-fg-3" />
          当前配置{rule?.updatedAt ? ` · 更新于 ${clock(rule.updatedAt, false)}` : ""}
          {rule?.lastHitAt && !inherit ? ` · 最近命中 ${ago(rule.lastHitAt, s.now)}` : ""}
        </span>
      </>
    );
  } else if (!c.verifiedReqId) {
    body = (
      <>
        <span className="flex items-center gap-1.5 font-medium text-ok">
          <Check className="size-3.5" strokeWidth={2.5} />
          已保存 {clock(c.at)} · 对新请求生效
        </span>
        {c.inFlight > 0 && (
          <span className="text-fg-2">{c.inFlight} 个进行中的请求按原策略完成</span>
        )}
        <span className="flex items-center gap-1.5 text-fg-3">
          {running ? (
            <>
              <Spinner className="size-2.5" /> 等待下一个请求验证…
            </>
          ) : (
            "Agent 未运行，将在下次请求时验证"
          )}
        </span>
      </>
    );
  } else if (c.expected) {
    body = (
      <span className="flex flex-wrap items-center gap-1.5 font-medium text-ok">
        <Check className="size-3.5" strokeWidth={2.5} />
        已验证：{clock(c.verifiedAt!)} 的请求已命中新策略
        <button
          className="font-medium text-accent-fg hover:underline"
          onClick={() => s.openRequest(c.verifiedReqId!)}
        >
          查看请求
        </button>
      </span>
    );
  } else {
    body = (
      <span className="flex flex-wrap items-center gap-1.5 text-warn">
        <AlertTriangle className="size-3.5" />
        {clock(c.verifiedAt!)} 的请求被「{c.verifiedRule}」命中（优先级更高）
        <button
          className="font-medium text-accent-fg hover:underline"
          onClick={() => s.openRequest(c.verifiedReqId!)}
        >
          查看
        </button>
      </span>
    );
  }
  return (
    <div
      aria-live="polite"
      className="mt-3 flex flex-col gap-1 rounded-[10px] border border-line px-3 py-2.5 text-[12px]"
    >
      {body}
      {rule && <span className="pt-0.5">{ruleLink}</span>}
    </div>
  );
}

function StatusRow({
  icon,
  k,
  v,
  tone,
}: {
  icon: React.ReactNode;
  k: string;
  v: string;
  tone: "on" | "off" | "live" | "warn";
}) {
  return (
    <div className="flex items-center gap-2.5 py-[7px] text-[12px]">
      <span
        className={cn(
          "flex size-[22px] shrink-0 items-center justify-center rounded-[6px] [&_svg]:size-3.5",
          tone === "live"
            ? "bg-accent text-white"
            : tone === "on"
              ? "bg-black/[0.06] text-fg dark:bg-white/10"
              : tone === "warn"
                ? "bg-warn-soft text-warn"
                : "text-fg-3",
        )}
      >
        {icon}
      </span>
      <span className="w-7 shrink-0 text-fg-3">{k}</span>
      <Tip content={v}>
        <span className={cn("min-w-0 flex-1 truncate", tone === "off" ? "text-fg-2" : "text-fg")}>
          {v}
        </span>
      </Tip>
    </div>
  );
}

export function Notice({
  tone,
  children,
  className,
}: {
  tone: "warn" | "info" | "err";
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <div
      className={cn(
        "flex gap-2 rounded-[9px] px-3 py-2 text-[12px] leading-snug",
        tone === "warn" ? "bg-warn-soft" : tone === "err" ? "bg-err-soft" : "bg-accent-soft",
        className,
      )}
    >
      <AlertTriangle
        className={cn(
          "mt-px size-3.5 shrink-0",
          tone === "warn" ? "text-warn" : tone === "err" ? "text-err" : "text-accent-fg",
        )}
      />
      <div className="min-w-0 flex-1 text-fg">{children}</div>
    </div>
  );
}

function LinkBtn({ children, onClick }: { children: React.ReactNode; onClick: () => void }) {
  return (
    <button
      onClick={onClick}
      className="inline-flex items-center gap-0.5 font-medium text-accent-fg hover:underline"
    >
      {children}
      <ArrowUpRight className="size-3" />
    </button>
  );
}
