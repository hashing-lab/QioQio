import * as React from "react";
import {
  AlertTriangle,
  ArrowUpRight,
  Check,
  Copy,
  MoreHorizontal,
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
import { Select, Spinner } from "@/components/ui/controls";
import { DisclosureSection } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

const KIND_LABEL: Record<Agent["kind"], string> = {
  cli: "CLI 工具",
  app: "桌面应用",
  web: "Web 站点",
  custom: "自定义",
  unknown: "未知来源",
};

export function AgentInspector({ onClose }: { onClose?: () => void }) {
  const s = useQio();
  const [techOpen, setTechOpen] = React.useState(false);
  const bodyScrollRef = React.useRef<HTMLDivElement>(null);
  const agent = getAgent(s, s.selectedAgentId) ?? s.agents[0];
  React.useEffect(() => {
    if (bodyScrollRef.current) bodyScrollRef.current.scrollTop = 0;
  }, [agent?.id]);
  if (!agent) return null;
  const isUnknown = agent.id === UNKNOWN_ID;
  const isWeb = agent.kind === "web";
  let webSiteHost = "";
  if (isWeb && agent.siteUrl) {
    try {
      webSiteHost = new URL(agent.siteUrl).host;
    } catch {
      webSiteHost = agent.siteUrl;
    }
  }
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
  const commit = s.commits[agent.id];
  const rule = s.rules[ruleIndex];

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

  const statusTone = isUnknown
    ? "zinc"
    : agent.running
      ? "emerald"
      : agent.installState === "missing"
        ? "red"
        : agent.installState === "config_only"
          ? "amber"
          : "zinc";
  const statusLabel = isUnknown
    ? `${unknownProcs.length} 个未归因进程`
    : agent.running
      ? "运行中"
      : agent.kind === "web"
        ? "已注册"
        : agent.installState === "missing"
          ? "路径失效"
          : agent.installState === "config_only"
            ? "仅配置目录"
            : "空闲";

  return (
    <div className="flex h-full min-h-0 flex-col" aria-label={`${agent.name} 详情`}>
      <header className="flex shrink-0 items-center gap-2.5 border-b border-line px-3.5 py-2.5">
        <AgentIcon agent={agent} size={28} className={isUnknown ? "text-fg-2" : ""} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h2 className="truncate text-[14px] font-semibold">{agent.name}</h2>
            {!isWeb && <StatusIndicator tone={statusTone} label={statusLabel} compact />}
          </div>
          <div className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[11px] text-fg-3">
            <span className="whitespace-nowrap">{KIND_LABEL[agent.kind]}</span>
            {isWeb && webSiteHost && (
              <>
                <span aria-hidden="true">·</span>
                <span className="truncate font-mono">{webSiteHost}</span>
              </>
            )}
            {!isUnknown && !isWeb && (
              <>
                <span aria-hidden="true">·</span>
                <span className="whitespace-nowrap">{ACCESS_LABEL[access]}</span>
              </>
            )}
            {!isWeb && t.lastAt && (
              <>
                <span aria-hidden="true">·</span>
                <span className="whitespace-nowrap">最近 {ago(t.lastAt, s.now)}</span>
              </>
            )}
          </div>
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

      <div ref={bodyScrollRef} className="thin-scroll min-h-0 flex-1 space-y-3 overflow-y-auto px-3.5 py-3">

        {access === "none" && !isUnknown && !isWeb && (
          <Notice tone="warn">
            当前接入模式未覆盖此应用，策略将在启用系统代理后生效。{" "}
            <button
              className="font-medium text-accent-fg hover:underline"
              onClick={() => {
                s.setNetworkTab("access");
                s.setInspectorOpen(false);
                s.setPage("diagnostics");
              }}
            >
              接入配置
            </button>
          </Notice>
        )}

        {isWeb ? (
          <section className="space-y-1 rounded-lg border border-line/80 bg-subtle/40 px-3 py-2.5">
            <div className="flex items-center justify-between gap-2 text-[12.5px]">
              <span className="font-medium text-fg">模型</span>
              <span className="text-fg-2">原站模型</span>
            </div>
            <p className="text-[11px] leading-snug text-fg-3">
              网页版站点使用原站模型，通过浏览器扩展协作使用本地能力，不支持切换模型。
            </p>
          </section>
        ) : (
          <section>
            <div className="mb-2 flex items-center justify-between px-0.5">
              <h3 className="text-[13px] font-semibold">路由策略</h3>
              {rule && (
                <button
                  className="inline-flex items-center gap-0.5 text-[11.5px] font-medium text-accent-fg hover:underline"
                  onClick={() => s.showRule(rule.id)}
                >
                  {strategy.kind === "inherit" ? "查看默认规则" : `规则 #${ruleIndex + 1}`}
                  <ArrowUpRight className="size-3" />
                </button>
              )}
            </div>
            <StrategyPicker
              value={strategy}
              onChange={(st) => s.setAgentStrategy(agent.id, st)}
              defaultAction={def}
              models={s.models}
              providers={s.providers}
              bypass={bypass}
              agent={agent}
              requests={s.requests}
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
                    优先级更高的规则「{r.name}」（
                    {describeMatch(r.match, s.agents)
                      .map((m) => `${m.k}=${m.v}`)
                      .join("、")}
                    ）会优先命中。{" "}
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

            {commit && <CommitNotice commit={commit} running={!isUnknown && agent.running && access !== "none"} onOpenReq={(id) => s.openRequest(id)} />}
          </section>
        )}

        {!isUnknown && (
          <section className="flex items-center justify-between gap-3 border-t border-line pt-3.5">
            <div className="min-w-0">
              <div className="text-[12.5px] font-medium text-fg">能力使用策略</div>
              <button
                type="button"
                className="text-[11px] text-accent-fg hover:underline"
                onClick={() => {
                  s.setFocusCapabilityAgent(agent.id);
                  s.setCapabilitiesTab("policies");
                  s.setInspectorOpen(false);
                  s.setPage("capabilities");
                }}
              >
                详细权限设置
              </button>
            </div>
            <Select
              ariaLabel="能力使用策略"
              value={agent.capabilityPolicy ?? "inherit"}
              onChange={(v) => s.updateAgent(agent.id, { capabilityPolicy: v })}
              options={[
                { value: "inherit", label: "继承全局" },
                { value: "enabled", label: "允许" },
                { value: "disabled", label: "禁用" },
              ]}
              className="w-[125px]"
            />
          </section>
        )}

        {isUnknown && unknownProcs.length > 0 && (
          <section className="border-t border-line pt-3.5">
            <h3 className="mb-2 text-[13px] font-semibold">未归因进程</h3>
            <div className="divide-y divide-line rounded-lg border border-line">
              {unknownProcs.map((u) => (
                <div key={u.id} className="flex items-center gap-2 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <div className="text-[12.5px] font-medium">
                      {u.process} <span className="font-normal text-fg-3">· PID {u.pid}</span>
                    </div>
                    <div className="truncate text-[11px] text-fg-3">
                      {u.requests} 次请求 · {u.hosts.join(", ")}
                    </div>
                  </div>
                  <Button size="xs" variant="tinted" onClick={() => s.createAgentFromUnknown(u.id)}>
                    <UserPlus className="size-3" /> 添加
                  </Button>
                </div>
              ))}
            </div>
          </section>
        )}

        {!isUnknown && (
          <DisclosureSection
            variant="plain"
            title="高级与技术详情"
            open={techOpen}
            onToggle={() => setTechOpen((v) => !v)}
          >
            <div className="space-y-3 pt-1 text-[11.5px]">
              {agent.accessNote && <Notice tone="info">{agent.accessNote}</Notice>}
              <dl className="grid grid-cols-[72px_1fr] gap-x-2 gap-y-1.5">
                <dt className="text-fg-3">{agent.kind === "web" ? "站点" : "路径"}</dt>
                <dd className="min-w-0">
                  <button
                    type="button"
                    className="group flex max-w-full items-center gap-1 font-mono text-[11px] text-fg-2 hover:text-fg"
                    onClick={() => {
                      navigator.clipboard?.writeText(agent.siteUrl ?? agent.path).catch(() => {});
                      s.toast({ tone: "info", title: "已复制" });
                    }}
                  >
                    <span className="truncate">{agent.siteUrl ?? agent.path}</span>
                    <Copy className="size-3 shrink-0 opacity-0 group-hover:opacity-100" />
                  </button>
                </dd>
                {agent.bundleId && (
                  <>
                    <dt className="text-fg-3">Bundle ID</dt>
                    <dd className="truncate font-mono text-[11px] text-fg-2">{agent.bundleId}</dd>
                  </>
                )}
                {!isWeb && (
                  <>
                    <dt className="text-fg-3">识别方式</dt>
                    <dd className="text-fg-2">
                      {agent.attributionMethod}（
                      {agent.attribution === "high"
                        ? "高可信"
                        : agent.attribution === "medium"
                          ? "启发式"
                          : "未知"}
                      ）
                    </dd>
                  </>
                )}
                {!isWeb && agent.pids.length > 0 && (
                  <>
                    <dt className="text-fg-3">PID</dt>
                    <dd className="font-mono text-[11px] text-fg-2">{agent.pids.join(", ")}</dd>
                  </>
                )}
                {isWeb && agent.siteDomains && agent.siteDomains.length > 0 && (
                  <>
                    <dt className="text-fg-3">关联域名</dt>
                    <dd className="font-mono text-[11px] text-fg-2">{agent.siteDomains.join("、")}</dd>
                  </>
                )}
                {!isWeb && (
                  <>
                    <dt className="text-fg-3">最近流量</dt>
                    <dd className="text-fg-2">
                      {t.lastAt
                        ? `1 小时 ${t.lastHour} 次 · 最后 ${clock(t.lastAt)}`
                        : "暂无记录"}
                    </dd>
                  </>
                )}
              </dl>

              {!isWeb && agent.instances && agent.instances.length > 0 && (
                <div>
                  <div className="mb-1 text-[11.5px] font-medium text-fg-2">进程实例</div>
                  <div className="space-y-1 text-[11px] text-fg-3">
                    {agent.instances.slice(0, 4).map((inst) => (
                      <div key={`${inst.pid}-${inst.processStartTime ?? "na"}`} className="flex justify-between gap-2">
                        <span className="font-mono">
                          PID {inst.pid} · {inst.ingress}
                        </span>
                        <span>{inst.alive ? "活跃" : "已退出"}</span>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {!isWeb && (
                <div>
                  <div className="mb-1.5 flex items-center justify-between">
                    <span className="text-[11.5px] font-medium text-fg-2">配置 Profile</span>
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
                      保存当前
                    </Button>
                  </div>
                  <div className="flex items-center gap-2">
                    <Select
                      value={agent.activeProfileId ?? ""}
                      onChange={(v) => s.applyAgentProfile(agent.id, v || null)}
                      options={[
                        { value: "", label: "未使用 Profile" },
                        ...s.agentProfiles.map((p) => ({
                          value: p.id,
                          label: p.name,
                        })),
                      ]}
                      className="flex-1"
                    />
                    {agent.activeProfileId && (
                      <Button
                        size="xs"
                        variant="ghost"
                        className="text-err"
                        aria-label="删除 Profile"
                        onClick={() => {
                          if (window.confirm("确认删除该 Profile？")) {
                            s.deleteAgentProfile(agent.activeProfileId!);
                          }
                        }}
                      >
                        <Trash2 className="size-3.5" />
                      </Button>
                    )}
                  </div>
                </div>
              )}

              {capSource && (
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[11.5px] text-fg-2">
                    能力目录：{capSource.skillCount} Skills / {capSource.mcpCount} MCP
                  </span>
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
                    查看 Skills
                  </Button>
                </div>
              )}

              {!isWeb && (
                <div className="flex items-center justify-between gap-2">
                  <div>
                    <div className="text-[11.5px] font-medium text-fg-2">上下文压缩（实验性）</div>
                    <div className="text-[11px] text-fg-3">BabelTele</div>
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
                          { value: "observe", label: "仅观察" },
                          { value: "direct", label: "直接压缩" },
                          { value: "decoder", label: "Decoder 解码" },
                        ]}
                        className="w-[130px]"
                      />
                    );
                  })()}
                </div>
              )}
            </div>
          </DisclosureSection>
        )}

        <div className="flex flex-wrap gap-x-4 gap-y-1.5 border-t border-line pt-3 text-[12px]">
          {!isWeb && <LinkBtn onClick={() => s.showTraffic(agent.id)}>查看请求</LinkBtn>}
          {!isUnknown && <LinkBtn onClick={() => s.setEditAgent(agent.id)}>编辑 Agent</LinkBtn>}
        </div>
      </div>
    </div>
  );
}

function CommitNotice({
  commit,
  running,
  onOpenReq,
}: {
  commit: NonNullable<ReturnType<typeof useQio.getState>["commits"][string]>;
  running: boolean;
  onOpenReq: (id: string) => void;
}) {
  if (!commit.verifiedReqId) {
    return (
      <div className="mt-2.5 flex items-center gap-2 rounded-lg bg-black/[0.03] px-3 py-2 text-[11.5px] text-fg-2 dark:bg-white/[0.04]">
        {running ? <Spinner className="size-3" /> : <Check className="size-3 text-ok" />}
        <span>已保存 · 等待下一个请求验证</span>
      </div>
    );
  }
  if (commit.expected) {
    return (
      <div className="mt-2.5 flex items-center justify-between gap-2 rounded-lg bg-ok-soft px-3 py-2 text-[11.5px] text-ok">
        <span>已生效：{clock(commit.verifiedAt!)} 的请求已命中新策略</span>
        <button className="font-medium underline" onClick={() => onOpenReq(commit.verifiedReqId!)}>
          查看
        </button>
      </div>
    );
  }
  return (
    <div className="mt-2.5 flex items-center justify-between gap-2 rounded-lg bg-warn-soft px-3 py-2 text-[11.5px] text-warn">
      <span>{clock(commit.verifiedAt!)} 的请求被更高优先级规则「{commit.verifiedRule}」命中</span>
      <button className="font-medium underline" onClick={() => onOpenReq(commit.verifiedReqId!)}>
        查看
      </button>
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
