import * as React from "react";
import { Info, Plus, RefreshCw, Trash2, UserPlus } from "lucide-react";
import type { HostEntry, Protocol } from "@/data/types";
import { useQio } from "@/store/useQio";
import { trafficOf, UNKNOWN_AGENT } from "@/store/selectors";
import { ACCESS_LABEL, agentAccess, PROTOCOL_LABEL } from "@/lib/routing";
import { ago } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { strategyTag } from "@/components/agents/strategyTag";

const DISC: Record<string, string> = {
  "installed-app": "已安装应用",
  "cli-found": "已发现 CLI",
  manual: "手动添加",
  unattributed: "未知",
};

export function Agents() {
  const tab = useQio((s) => s.agentsTab);
  const unknownCount = useQio((s) => s.unknown.filter((u) => !u.ignored).length);
  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 px-5 pt-4 pb-3">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => useQio.setState({ agentsTab: v })}
          options={[
            { value: "agents", label: "Agent" },
            { value: "unknown", label: `未知来源${unknownCount ? ` · ${unknownCount}` : ""}` },
            { value: "endpoints", label: "LLM Endpoint 白名单" },
            { value: "bypass", label: "绕过列表" },
          ]}
        />
      </div>
      <div className="mx-5 mb-3 flex gap-2 rounded-[9px] bg-accent-soft px-3 py-2 text-[12px] leading-snug">
        <Info className="mt-px size-3.5 shrink-0 text-accent-fg" />
        <span>
          Agent 列表用于<b>识别和单独设置策略</b>，不是接管白名单。所有经过 Gateway
          的请求都会按路由规则处理；无法识别来源的请求显示为「未知来源」并使用默认策略。
        </span>
      </div>
      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 pb-6">
        {tab === "agents" && <AgentTable />}
        {tab === "unknown" && <UnknownList />}
        {tab === "endpoints" && (
          <HostList
            list="endpoints"
            withProtocol
            desc="Gateway 只解析这些主机上的 LLM 协议请求。其他主机的 HTTPS 流量一律安全透传（不解密、不改写）。"
            placeholder="例如 api.mistral.ai"
          />
        )}
        {tab === "bypass" && (
          <HostList
            list="bypass"
            desc="写入系统代理例外，流量完全不经过 Gateway。适用于证书固定、不遵循代理规范或协议不兼容的服务。CLI Agent 也可在其策略中单独选择「绕过 Gateway」。"
            placeholder="例如 *.example.com 或 10.0.0.0/8"
          />
        )}
      </div>
    </div>
  );
}

function AgentTable() {
  const s = useQio();
  const [scanning, setScanning] = React.useState(false);
  return (
    <>
      <div className="mb-2.5 flex items-center gap-2">
        <span className="text-[12px] text-fg-2">
          {s.agents.length} 个 Agent · 来源：/Applications、PATH、Homebrew、npm 全局包
        </span>
        <div className="ml-auto flex gap-1.5">
          <Button
            size="sm"
            disabled={scanning}
            onClick={() => {
              setScanning(true);
              window.setTimeout(() => {
                setScanning(false);
                s.toast({
                  tone: "ok",
                  title: "扫描完成",
                  detail: `检查了 214 个应用和 1,032 个可执行文件，未发现新的 Agent`,
                });
              }, 1400);
            }}
          >
            {scanning ? <Spinner /> : <RefreshCw className="size-3" />} 重新扫描
          </Button>
          <Button size="sm" variant="primary" onClick={() => s.setAddAgent(true)}>
            <Plus className="size-3" /> 添加 Agent
          </Button>
        </div>
      </div>
      <div className="overflow-x-auto rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <table className="w-full min-w-[980px] text-[12.5px]">
          <thead>
            <tr className="h-7 border-b border-line text-left text-[11px] text-fg-3">
              <th className="px-3 font-medium">Agent</th>
              <th className="px-3 font-medium">来源</th>
              <th className="px-3 font-medium">路径</th>
              <th className="px-3 font-medium">进程</th>
              <th className="px-3 font-medium">识别方式</th>
              <th className="px-3 font-medium">接入</th>
              <th className="px-3 font-medium">策略</th>
              <th className="px-3 font-medium">Dock</th>
            </tr>
          </thead>
          <tbody>
            {s.agents.map((a) => {
              const tag = strategyTag(a, s.rules, s.models, s.settings);
              const t = trafficOf(a.id, s.requests, s.now);
              return (
                <tr
                  key={a.id}
                  className="h-[40px] cursor-default border-b border-line last:border-0 hover:bg-hover"
                  onDoubleClick={() => {
                    s.setPage("home");
                    s.selectAgent(a.id, true);
                  }}
                >
                  <td className="px-3">
                    <button
                      className="flex items-center gap-2 font-medium hover:text-accent-fg"
                      onClick={() => {
                        s.setPage("home");
                        s.selectAgent(a.id, true);
                      }}
                    >
                      <AgentIcon agent={a} size={22} />
                      {a.name}
                      {a.pinned && <Chip>置顶</Chip>}
                    </button>
                  </td>
                  <td className="px-3 text-fg-2">{DISC[a.discovery]}</td>
                  <td className="max-w-[220px] truncate px-3 font-mono text-[11px] text-fg-2">
                    {a.path}
                  </td>
                  <td className="px-3">
                    {a.running ? (
                      <span className="flex items-center gap-1.5">
                        <span className="size-[5px] rounded-full bg-fg/70" />
                        运行中{t.last60s ? <Chip tone="info">{t.last60s} 次/分</Chip> : null}
                      </span>
                    ) : (
                      <span className="text-fg-3">
                        未运行 · {a.lastUsedAt ? ago(a.lastUsedAt, s.now) : "从未使用"}
                      </span>
                    )}
                  </td>
                  <td className="px-3 text-[11.5px] text-fg-2">
                    <span
                      className={cn(
                        "mr-1.5 inline-block size-1.5 rounded-full",
                        a.attribution === "high" ? "bg-ok" : "bg-warn",
                      )}
                    />
                    {a.attributionMethod}
                  </td>
                  <td className="px-3 text-[11.5px] text-fg-2">
                    {ACCESS_LABEL[agentAccess(a, s.settings)]}
                  </td>
                  <td className="px-3">
                    <Chip tone={tag.tone === "plain" ? "neutral" : tag.tone}>{tag.text}</Chip>
                  </td>
                  <td className="px-3">
                    <Switch
                      size="sm"
                      checked={!a.hiddenFromDock}
                      onChange={(v) => s.setHidden(a.id, !v)}
                      label={`在 Dock 显示 ${a.name}`}
                    />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </>
  );
}

function UnknownList() {
  const s = useQio();
  return (
    <div className="flex flex-col gap-3">
      <p className="text-[12px] leading-relaxed text-fg-2">
        这些进程向 LLM Endpoint 发送了请求，但 QioQio 无法通过签名、Bundle ID
        或可执行文件路径可靠地关联到某个 Agent。它们统一归入「未知来源」并使用其策略（当前：
        {strategyTag(UNKNOWN_AGENT, s.rules, s.models, s.settings).text}）。
      </p>
      <div className="overflow-hidden rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        {s.unknown.map((u) => (
          <div
            key={u.id}
            className={cn(
              "flex items-center gap-3 border-b border-line px-3 py-2.5 last:border-0",
              u.ignored && "opacity-55",
            )}
          >
            <AgentIcon
              agent={{ id: "unknown", name: "?", kind: "unknown" }}
              size={26}
              className="text-fg-2"
            />
            <div className="min-w-0 flex-1">
              <div className="text-[12.5px] font-medium">
                {u.process} <span className="font-normal text-fg-3">· PID {u.pid}</span>
              </div>
              <div className="truncate font-mono text-[11px] text-fg-3">{u.path}</div>
            </div>
            <div className="text-right text-[11.5px] text-fg-2">
              {u.requests} 次请求 → {u.hosts.join(", ")}
              <div className="text-fg-3">最近 {ago(u.lastSeenAt, s.now)}</div>
            </div>
            <Button
              size="sm"
              variant="tinted"
              onClick={() => s.createAgentFromUnknown(u.id)}
              disabled={u.ignored}
            >
              <UserPlus className="size-3" /> 创建 Agent
            </Button>
            <Button size="sm" variant="ghost" onClick={() => s.ignoreUnknown(u.id)}>
              {u.ignored ? "取消忽略" : "忽略"}
            </Button>
          </div>
        ))}
      </div>
    </div>
  );
}

function HostList({
  list,
  desc,
  placeholder,
  withProtocol,
}: {
  list: "endpoints" | "bypass";
  desc: string;
  placeholder: string;
  withProtocol?: boolean;
}) {
  const s = useQio();
  const hosts = s[list];
  const [val, setVal] = React.useState("");
  const [proto, setProto] = React.useState<Protocol>("openai-compat");
  const set = (h: HostEntry[]) => s.setHosts(list, h);
  const add = () => {
    if (!val.trim()) return;
    set([
      ...hosts,
      {
        id: "h" + Date.now(),
        host: val.trim(),
        enabled: true,
        protocol: withProtocol ? proto : undefined,
      },
    ]);
    s.toast({
      tone: "ok",
      title: `已添加 ${val.trim()}`,
      detail: list === "bypass" ? "已写入系统代理例外，对新连接生效" : "对新请求生效",
    });
    setVal("");
  };
  return (
    <div className="flex flex-col gap-3">
      <p className="text-[12px] leading-relaxed text-fg-2">{desc}</p>
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          add();
        }}
      >
        <Input
          value={val}
          onChange={(e) => setVal(e.target.value)}
          placeholder={placeholder}
          className="h-7 w-[300px] font-mono"
        />
        {withProtocol && (
          <Select
            value={proto}
            onChange={(v) => setProto(v as Protocol)}
            options={Object.entries(PROTOCOL_LABEL).map(([value, label]) => ({ value, label }))}
            size="md"
            className="w-[170px]"
          />
        )}
        <Button size="md" type="submit" disabled={!val.trim()}>
          <Plus className="size-3.5" /> 添加
        </Button>
      </form>
      <div className="overflow-hidden rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        {hosts.map((h) => (
          <div
            key={h.id}
            className="flex h-[40px] items-center gap-3 border-b border-line px-3 last:border-0"
          >
            <Switch
              size="sm"
              checked={h.enabled}
              onChange={(v) => set(hosts.map((x) => (x.id === h.id ? { ...x, enabled: v } : x)))}
              label={`启用 ${h.host}`}
            />
            <span
              className={cn("flex-1 truncate font-mono text-[12px]", !h.enabled && "text-fg-3")}
            >
              {h.host}
            </span>
            {h.protocol && <Chip>{PROTOCOL_LABEL[h.protocol]}</Chip>}
            {h.note && <span className="text-[11.5px] text-fg-3">{h.note}</span>}
            {h.builtin ? (
              <Chip tone="off">内置</Chip>
            ) : (
              <button
                aria-label={`删除 ${h.host}`}
                onClick={() => set(hosts.filter((x) => x.id !== h.id))}
                className="rounded-[6px] p-1 text-fg-3 hover:bg-hover hover:text-err"
              >
                <Trash2 className="size-3.5" />
              </button>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
