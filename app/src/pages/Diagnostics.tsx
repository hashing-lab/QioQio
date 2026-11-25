import * as React from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Circle,
  Download,
  FileJson,
  Pencil,
  Plus,
  Power,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Stethoscope,
  Trash2,
  Upload,
  Wrench,
  XCircle,
} from "lucide-react";
import type { HostEntry, Protocol, ProxyService } from "@/data/types";
import type {
  EgressTlsConfigSnapshot,
  EgressTlsFallbackMode,
  FingerprintProfilesSnapshot,
  IngressMode,
  NetworkCompatibilitySnapshot,
  QuicInspectResponse,
  UpstreamProbeDiagnostic,
} from "@/lib/api/schema";
import { INGRESS_MODE_LABEL } from "@/lib/api/schema";
import { api } from "@/lib/api/client";
import { PROTOCOL_LABEL } from "@/lib/routing";
import { useQio } from "@/store/useQio";
import { gatewayStatus, networkStatus, proxyStatus } from "@/store/selectors";
import { refreshEvents, refreshStatus } from "@/store/serverSync";
import { ago, clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Dot, Input, Segmented, Select, Spinner, Switch, type Tone } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import {
  DisclosureSection,
  NotImplementedBanner,
  SectionCard,
} from "@/components/ui/Primitives";
import { healthStateMeta, StatusIndicator } from "@/components/ui/StatusIndicator";
import {
  CustomProtocolModal,
  type CustomProtocolModalState,
} from "@/components/network/CustomProtocolModal";
import {
  CUSTOM_OPERATION_META,
  CUSTOM_PROTOCOL_SCHEMA_ID,
  sanitizeSlug,
} from "@/core/customProtocolPresets";

export function Diagnostics() {
  const s = useQio();
  const tab = s.networkTab;

  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-5 py-3">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => s.setNetworkTab(v)}
          options={[
            { value: "overview", label: "接入总览" },
            { value: "config", label: "接入配置" },
            { value: "rules", label: "Endpoint 与 Bypass" },
            { value: "diagnostics", label: "诊断与恢复" },
          ]}
        />
        <span className="ml-auto text-[11.5px] text-fg-3">
          System Proxy 事务恢复优先 · 不覆盖用户运行期手工修改
        </span>
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <div key={tab} className="qio-anim-view mx-auto max-w-[1360px]">
          {tab === "overview" && <NetworkOverviewTab />}
          {tab === "config" && <NetworkConfigTab />}
          {tab === "rules" && <NetworkRulesTab />}
          {tab === "diagnostics" && <NetworkDiagnosticsTab />}
        </div>
      </div>
    </div>
  );
}

function NetworkOverviewTab() {
  const s = useQio();
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const rt = s.runtime;
  const servicesActive = rt?.systemProxy.services.length ?? s.proxy.current.length;

  const healthLabel = (st: "ok" | "degraded" | "down" | "disabled" | undefined) =>
    st === "ok"
      ? "正常"
      : st === "degraded"
        ? "降级"
        : st === "down"
          ? "不可达"
          : st === "disabled"
            ? "未启用"
            : "—";
  const internetTone: Tone =
    rt?.internet.state === "down" ? "err" : rt?.internet.state === "degraded" ? "warn" : rt ? "ok" : "neutral";

  return (
    <div className="flex flex-col gap-5">
      {/* 当前链路可视化 */}
      <SectionCard
        title="当前流量接管链路"
        subtitle="QioQio 数据面仅监听 127.0.0.1 loopback，按配置上游或直连出口转发"
        action={
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="xs"
              variant={s.proxy.status === "active" || s.proxy.status === "conflict" ? "default" : "primary"}
              disabled={s.connection !== "open" || s.gateway.status === "starting" || s.takeoverPending}
              onClick={() =>
                s.setTakeover(!(s.proxy.status === "active" || s.proxy.status === "conflict"))
              }
            >
              {s.takeoverPending ? <Spinner className="size-3" /> : <Power className="size-3" />}
              {s.takeoverPending
                ? "切换中…"
                : s.proxy.status === "active" || s.proxy.status === "conflict"
                  ? "停止接管"
                  : "启用接管"}
            </Button>
            {s.proxy.status !== "inactive" && (
              <Button size="xs" disabled={s.connection !== "open" || s.takeoverPending} onClick={() => s.restoreProxy()}>
                <RotateCcw className="size-3" /> 恢复原始代理
              </Button>
            )}
            <Button
              size="xs"
              disabled={s.connection !== "open" || s.checks.running}
              onClick={() => {
                s.setNetworkTab("diagnostics");
                s.runChecks();
              }}
            >
              <Stethoscope className="size-3" /> 运行网络检查
            </Button>
          </div>
        }
      >
        <div className="flex flex-wrap items-center gap-2 px-4 py-3 text-[12px]">
          <Chip tone="neutral">Agents / System Proxy</Chip>
          <span className="text-fg-3">→</span>
          <Chip tone={rt?.frontend.state === "ok" ? "ok" : "neutral"}>
            Frontend 127.0.0.1:{rt?.frontend.port ?? s.settings.ports.frontend}
          </Chip>
          <span className="text-fg-3">→</span>
          <Chip tone={rt?.mitm.state === "ok" ? "ok" : "neutral"}>
            MITM / Policy 127.0.0.1:{rt?.mitm.port ?? s.settings.ports.mitm}
          </Chip>
          <span className="text-fg-3">→</span>
          <Chip tone={rt?.upstream.state === "down" ? "err" : "info"}>
            上游: {rt?.upstream.url ?? (s.settings.ports.upstream || "auto")}
          </Chip>
        </div>
      </SectionCard>

      <div className="grid gap-4 lg:grid-cols-2">
        <SectionCard title="核心组件健康">
          <div>
            <Row
              tone={g.tone}
              title="Gateway"
              value={g.label}
              detail={
                s.gateway.status === "running"
                  ? `qioqiod${rt?.gateway.pid ? ` · PID ${rt.gateway.pid}` : ""} · 127.0.0.1:${s.settings.ports.gateway}`
                  : (g.detail ?? "后台服务未连接")
              }
            />
            <Row
              tone={p.tone}
              title="系统代理"
              value={p.label}
              detail={
                s.proxy.status === "active"
                  ? servicesActive
                    ? `${servicesActive} 个网络服务指向 QioQio`
                    : "系统代理指向 QioQio"
                  : s.proxy.status === "conflict"
                    ? "被外部程序修改，等待确认"
                    : "原始配置（或后端 /api/proxy/current 未接线）"
              }
            />
            <Row
              tone={s.proxy.backupAt ? "ok" : "warn"}
              title="原始代理快照"
              value={s.proxy.backupAt ? "完整" : "暂无备份"}
              detail={
                s.proxy.backupAt
                  ? `保存于 ${new Date(s.proxy.backupAt).toLocaleString("zh-CN", { hour12: false })}`
                  : "尚未执行接管或 Recovery Journal 为空"
              }
            />
            <Row
              tone={internetTone}
              title="Internet 探测"
              value={healthLabel(rt?.internet.state)}
              detail="恢复系统代理成功 ≠ 网络已连通；由后台独立探测"
            />
            <Row
              tone={n.tone}
              title="上游共存状态"
              value={n.label}
              detail={rt?.upstream.url ? `上游 ${rt.upstream.url}` : `配置模式 ${s.settings.ports.upstream}`}
              last
            />
          </div>
        </SectionCard>

        <SectionCard title="系统级接管能力边界">
          <div className="space-y-3 p-4 text-[12px] leading-relaxed text-fg-2">
            <div className="flex items-center justify-between">
              <span className="font-medium text-fg">HTTPS MITM 解析</span>
              <StatusIndicator
                tone={s.settings.httpsInspection ? "emerald" : "amber"}
                label={s.settings.httpsInspection ? "已开启" : "已关闭（仅透传）"}
                compact
              />
            </div>
            <div className="flex items-center justify-between">
              <span className="font-medium text-fg">SOCKS5 Frontend</span>
              <StatusIndicator
                tone={healthStateMeta(rt?.socks.state).tone}
                label={`${healthStateMeta(rt?.socks.state).label} (:${s.settings.ports.socks})`}
                compact
              />
            </div>
            <ul className="list-disc space-y-1 pl-4 text-[11.5px] text-fg-3">
              <li>证书固定（TLS Pinning）的应用不会被强行解密，一律安全透传。</li>
              <li>CA 根证书绝不静默信任，需用户显式授权。</li>
              <li>已建立的长连接不假设无损迁移到新代理路径。</li>
            </ul>
          </div>
        </SectionCard>
      </div>
    </div>
  );
}

function NetworkConfigTab() {
  const s = useQio();
  const st = s.settings;
  const modes: IngressMode[] = ["system_proxy", "cli_wrapper", "console_launch", "network_extension"];
  const offline = s.connection !== "open";
  const ingressNotImpl = s.apiCapabilities.ingress === "not_implemented";
  const stateOf = (m: IngressMode) => s.ingress.find((i) => i.mode === m);

  return (
    <div className="grid gap-5 lg:grid-cols-2">
      <SectionCard
        title="接入模式（可并存）"
        subtitle="来自 GET /api/ingress · 各模式独立开关，开启不等于运行时已激活"
      >
        {ingressNotImpl && (
          <div className="p-3 pb-0">
            <NotImplementedBanner
              title="接入模式动态开关尚未接线 (501)"
              detail="PATCH /api/ingress/{mode} 当前返回 501，开关处于只读展示模式。"
            />
          </div>
        )}
        {s.ingress.length === 0 ? (
          <p className="p-4 text-[12px] text-fg-3">
            {offline ? "后台服务未连接，暂不能读取接入状态。" : "后台尚未上报接入状态。"}
          </p>
        ) : (
          <div className="divide-y divide-line">
            {modes.map((m) => {
              const row = stateOf(m);
              const readOnly = m === "network_extension" || ingressNotImpl;
              return (
                <div key={m} className="flex items-center justify-between gap-3 px-4 py-3 text-[12.5px]">
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <span className="font-medium text-fg">{INGRESS_MODE_LABEL[m]}</span>
                      {row?.active && <Chip tone="ok">已生效</Chip>}
                      {readOnly && (
                        <Chip>{m === "network_extension" ? "只读展示" : "只读 (501)"}</Chip>
                      )}
                    </div>
                    {row?.detail && <div className="mt-0.5 text-[11px] text-fg-3">{row.detail}</div>}
                  </div>
                  <Switch
                    size="sm"
                    checked={!!row?.enabled}
                    disabled={offline || readOnly || !row}
                    onChange={(v) => s.setIngressMode(m, v)}
                    label={`启用 ${INGRESS_MODE_LABEL[m]}`}
                  />
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      <SectionCard
        title="服务端口与上游代理"
        subtitle="唯一配置来源为 config.json PortsConfig · 监听恒为 127.0.0.1"
      >
        <div className="divide-y divide-line">
          <PortRow
            label="HTTP Frontend"
            desc="系统代理与 CLI 入口"
            value={st.ports.frontend}
            onSubmit={(n) => s.setPorts({ frontend: n })}
          />
          <PortRow
            label="Gateway"
            desc="LLM Gateway 逻辑端口"
            value={st.ports.gateway}
            onSubmit={(n) => s.setPorts({ gateway: n })}
          />
          <PortRow
            label="SOCKS5 Frontend"
            desc="预留端口（socks 关闭时不监听）"
            value={st.ports.socks}
            onSubmit={(n) => s.setPorts({ socks: n })}
          />
          <div className="flex items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="text-[12.5px] font-medium">Console Launch 端口池</div>
              <div className="text-[11px] text-fg-3">动态 loopback 分配范围</div>
            </div>
            <LaunchPoolInput
              value={st.ports.launchPool}
              onSubmit={([lo, hi]) => s.setPorts({ launchPool: [lo, hi] })}
            />
          </div>
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <div>
              <div className="text-[12.5px] font-medium">上游代理 (Upstream)</div>
              <div className="text-[11px] text-fg-3">如 http://127.0.0.1:7890 (Clash)，auto 或 none</div>
            </div>
            <UpstreamInput value={st.ports.upstream} onSubmit={(v) => s.setPorts({ upstream: v })} />
          </div>
          <div className="flex items-center justify-between px-4 py-2.5 text-[12px] text-fg-3">
            <span>内部 MITM / Control API（只读）</span>
            <span className="font-mono">
              :{st.ports.mitm} / :{st.ports.control}
            </span>
          </div>
        </div>
      </SectionCard>
    </div>
  );
}

function NetworkRulesTab() {
  const s = useQio();
  const [modalState, setModalState] = React.useState<CustomProtocolModalState>({ kind: "closed" });

  const createFromTemplate = () => {
    const base = s.customProtocolTemplate ?? {
      $schema: CUSTOM_PROTOCOL_SCHEMA_ID,
      id: "custom-web-llm",
      name: "自定义 Web/LLM 协议",
      version: 1,
      enabled: true,
      hosts: ["ai.example.com"],
      ports: [443],
      protocols: ["https"],
      provider: "custom-web",
      operations: [],
    };
    setModalState({
      kind: "custom-protocol",
      isNew: true,
      initialSpec: { ...structuredClone(base), id: `custom-web-${Date.now()}` },
    });
  };

  const downloadTemplate = () => {
    if (!s.customProtocolTemplate) return;
    const blob = new Blob([JSON.stringify(s.customProtocolTemplate, null, 2) + "\n"], {
      type: "application/json;charset=utf-8",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "qioqio-custom-protocol-template.json";
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <div className="flex flex-col gap-5">
      {(s.apiCapabilities.endpoints === "not_implemented" ||
        s.apiCapabilities.bypass === "not_implemented") && (
        <NotImplementedBanner
          title="Endpoint 与 Bypass 写接口暂未接线 (501)"
          detail="当前 Rust daemon 尚未开放 /api/endpoints 与 /api/bypass CRUD（将在阶段 08 补齐）；下方如实展示当前只读快照。"
        />
      )}
      <div className="grid gap-5 lg:grid-cols-2">
        <HostListSection
          list="endpoints"
          title="LLM Endpoint 注册表"
          desc="Gateway 仅解密与解析已登记的 LLM Endpoint；其余域名 HTTPS 流量一律安全透传。"
          placeholder="例如 api.mistral.ai"
          withProtocol
        />
        <HostListSection
          list="bypass"
          title="Bypass 绕过规则"
          desc="写入系统代理例外或 pre-TLS 绕过表；证书固定或拒绝代理 CA 的域名应加入绕过。"
          placeholder="例如 *.example.com 或 10.0.0.0/8"
        />
      </div>

      <SectionCard
        title="自定义 Web / LLM 协议（JSON 规则）"
        subtitle="为非标网页版 AI 与自定义 API 路径定义 JSON 规则：支持对话、重写编辑会话、上传文件、下载文件、停止、会话管理与风控透传，保存后自动同步注册表。"
        action={
          <div className="flex flex-wrap items-center gap-2">
            {s.customProtocolTemplate && (
              <Button size="xs" onClick={downloadTemplate}>
                <Download className="size-3" /> 下载模板
              </Button>
            )}
            <Button
              size="xs"
              disabled={s.connection !== "open"}
              onClick={() => setModalState({ kind: "import-json" })}
            >
              <Upload className="size-3" /> 导入外部 JSON
            </Button>
            <Button
              size="xs"
              variant="primary"
              disabled={s.connection !== "open"}
              onClick={createFromTemplate}
            >
              <Plus className="size-3" /> 新建协议
            </Button>
          </div>
        }
      >
        <div className="p-4">
          {s.customProtocols.length === 0 ? (
            <div className="rounded-lg border border-dashed border-line px-4 py-6 text-center text-[12px] text-fg-3">
              尚未添加自定义 Web/LLM 协议。可在「请求监控」右键任意请求快速生成，或点击右上角从外部 JSON 文件导入。
            </div>
          ) : (
            <div className="divide-y divide-line rounded-lg border border-line">
              {s.customProtocols.map((spec) => (
                <div key={spec.id} className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 text-[12px]">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium text-fg">{spec.name}</span>
                      <span className="font-mono text-[11px] text-fg-3">{spec.hosts.join(", ")}</span>
                      <Chip tone={spec.enabled ? "ok" : "off"}>
                        {spec.enabled ? "已启用" : "已停用"}
                      </Chip>
                    </div>
                    <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                      {spec.operations.map((op) => (
                        <Chip key={op.id} mono>
                          {CUSTOM_OPERATION_META[op.kind]?.short ?? op.kind} · {op.methods.join("/")} {op.path}
                        </Chip>
                      ))}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Button
                      size="xs"
                      onClick={() =>
                        setModalState({ kind: "custom-protocol", initialSpec: spec, isNew: false })
                      }
                    >
                      <Pencil className="size-3" /> 编辑
                    </Button>
                    <Button
                      size="xs"
                      onClick={() => {
                        const blob = new Blob([JSON.stringify(spec, null, 2) + "\n"], {
                          type: "application/json;charset=utf-8",
                        });
                        const url = URL.createObjectURL(blob);
                        const a = document.createElement("a");
                        a.href = url;
                        a.download = `${sanitizeSlug(spec.id, "custom-protocol")}.json`;
                        a.click();
                        URL.revokeObjectURL(url);
                      }}
                    >
                      <FileJson className="size-3" /> 导出
                    </Button>
                    <button
                      type="button"
                      aria-label={`删除自定义协议 ${spec.name}`}
                      onClick={() => {
                        if (window.confirm(`确认删除自定义协议「${spec.name}」并同步移除对应 Endpoint？`)) {
                          void s.deleteCustomProtocol(spec.id, true);
                        }
                      }}
                      className="rounded p-1.5 text-fg-3 hover:bg-hover hover:text-err"
                    >
                      <Trash2 className="size-3.5" />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </SectionCard>

      <CustomProtocolModal state={modalState} onClose={() => setModalState({ kind: "closed" })} />
    </div>
  );
}

function HostListSection({
  list,
  title,
  desc,
  placeholder,
  withProtocol,
}: {
  list: "endpoints" | "bypass";
  title: string;
  desc: string;
  placeholder: string;
  withProtocol?: boolean;
}) {
  const s = useQio();
  const hosts = s[list];
  const [val, setVal] = React.useState("");
  const [proto, setProto] = React.useState<Protocol>("openai-compat");
  const readOnly = s.apiCapabilities[list] === "not_implemented" || s.connection !== "open";
  const set = (h: HostEntry[]) => s.setHosts(list, h);
  const add = () => {
    if (readOnly || !val.trim()) return;
    set([
      ...hosts,
      {
        id: "h" + Date.now(),
        host: val.trim(),
        enabled: true,
        protocol: withProtocol ? proto : undefined,
      },
    ]);
    setVal("");
  };
  return (
    <SectionCard
      title={title}
      subtitle={desc}
      action={
        s.apiCapabilities[list] === "not_implemented" ? (
          <Chip tone="warn">只读快照 (501)</Chip>
        ) : undefined
      }
    >
      <div className="p-4">
        <form
          className="mb-3 flex flex-wrap gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <Input
            value={val}
            disabled={readOnly}
            onChange={(e) => setVal(e.target.value)}
            placeholder={placeholder}
            className="h-7.5 min-w-[200px] flex-1 font-mono"
          />
          {withProtocol && (
            <Select
              value={proto}
              onChange={(v) => setProto(v as Protocol)}
              options={Object.entries(PROTOCOL_LABEL).map(([value, label]) => ({ value, label }))}
              size="md"
              className="w-[155px]"
            />
          )}
          <Button size="sm" type="submit" disabled={readOnly || !val.trim()}>
            <Plus className="size-3" /> 添加
          </Button>
        </form>
        {hosts.length === 0 ? (
          <p className="py-4 text-center text-[12px] text-fg-3">暂无条目</p>
        ) : (
          <div className="divide-y divide-line rounded-lg border border-line">
            {hosts.map((h) => (
              <div key={h.id} className="flex h-10 items-center gap-3 px-3">
                <Switch
                  size="sm"
                  checked={h.enabled}
                  disabled={readOnly}
                  onChange={(v) => set(hosts.map((x) => (x.id === h.id ? { ...x, enabled: v } : x)))}
                  label={`启用 ${h.host}`}
                />
                <span className={cn("flex-1 truncate font-mono text-[12px]", !h.enabled && "text-fg-3")}>
                  {h.host}
                </span>
                {h.protocol && <Chip>{PROTOCOL_LABEL[h.protocol]}</Chip>}
                {h.builtin ? (
                  <Chip tone="off">内置</Chip>
                ) : (
                  <button
                    aria-label={`删除 ${h.host}`}
                    disabled={readOnly}
                    onClick={() => {
                      if (window.confirm(`确认删除 ${h.host}？`)) {
                        set(hosts.filter((x) => x.id !== h.id));
                      }
                    }}
                    className="rounded p-1 text-fg-3 hover:bg-hover hover:text-err disabled:opacity-40"
                  >
                    <Trash2 className="size-3.5" />
                  </button>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </SectionCard>
  );
}

function NetworkDiagnosticsTab() {
  const s = useQio();
  const [confirm, setConfirm] = React.useState(false);
  const [advancedOpen, setAdvancedOpen] = React.useState(false);
  const [eventLevel, setEventLevel] = React.useState<"all" | "error" | "warn" | "info" | "ok">("all");
  const conflict = s.proxy.status === "conflict";
  const incidents = s.events.filter(
    (e) => e.kind === "incident" && (eventLevel === "all" || e.level === eventLevel),
  );
  const repairs = s.events.filter(
    (e) => e.kind === "repair" && (eventLevel === "all" || e.level === eventLevel),
  );

  return (
    <div className="flex flex-col gap-5">
      <div className="grid gap-4 xl:grid-cols-[1.3fr_1fr]">
        <div className="flex flex-col gap-4">
          <SectionCard
            title="系统代理：当前 vs 原始备份快照"
            subtitle="来源：/api/proxy/current · /api/proxy/backup"
          >
            <div className="p-4">
              {s.proxy.current.length === 0 || s.proxy.backup.length === 0 ? (
                <p className="text-[12px] text-fg-3">
                  {s.connection !== "open"
                    ? "后台服务未连接，暂不能读取快照。"
                    : s.proxy.backup.length === 0
                      ? "尚无原始备份快照（当前未执行接管或 Recovery Journal 为空）。"
                      : "当前系统代理快照不可用（生产后端 system_proxy_backend 未接线，返回 501）。"}
                </p>
              ) : (
                <ProxyDiff current={s.proxy.current} backup={s.proxy.backup} />
              )}
            </div>
          </SectionCard>

          <SectionCard
            title="网络健康检查"
            subtitle={s.checks.at ? `上次执行于 ${clock(s.checks.at)}` : "由后台真实执行检查"}
            action={
              <Button
                size="sm"
                onClick={() => s.runChecks()}
                disabled={s.checks.running || s.connection !== "open"}
              >
                {s.checks.running ? <Spinner /> : <Stethoscope className="size-3" />} 运行检查
              </Button>
            }
          >
            <div className="p-4">
              {s.checks.items.length === 0 ? (
                <p className="text-[12px] text-fg-3">
                  {s.connection !== "open"
                    ? "后台服务未连接，无法执行检查。"
                    : "点击「运行检查」调用 POST /api/diagnostics/checks 检测端口、配置、CA 与上游。"}
                </p>
              ) : (
                <ul className="divide-y divide-line">
                  {s.checks.items.map((it) => (
                    <li key={it.id} className="flex items-center gap-2.5 py-2 text-[12.5px]">
                      {it.state === "pending" ? (
                        <Circle className="size-4 text-fg-3" />
                      ) : it.state === "running" ? (
                        <Spinner className="size-3.5 text-accent" />
                      ) : it.state === "ok" ? (
                        <CheckCircle2 className="size-4 text-ok" />
                      ) : it.state === "warn" ? (
                        <AlertTriangle className="size-4 text-warn" />
                      ) : (
                        <XCircle className="size-4 text-err" />
                      )}
                      <span className="flex-1 font-medium">{it.label}</span>
                      <span className="max-w-[55%] truncate text-right text-[11.5px] text-fg-2">
                        {it.detail}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </SectionCard>
        </div>

        <div className="flex flex-col gap-4">
          <SectionCard
            title="系统代理恢复"
            subtitle="退出、崩溃或检测到冲突时安全恢复"
            className={conflict ? "border-warn" : undefined}
          >
            <div className="p-4">
              {conflict ? (
                <div className="flex flex-col gap-2">
                  <p className="text-[12px] leading-relaxed text-fg-2">
                    检测到运行期间系统代理被其他程序修改。QioQio 不会用旧备份覆盖你的新设置：
                  </p>
                  <Choice
                    title="保留新设置，停止接管系统代理"
                    desc="推荐。另一程序的代理继续生效；Gateway 仍服务 CLI Agent。"
                    primary
                    onClick={() => s.resolveConflict("keep_user")}
                  />
                  <Choice
                    title="基于新设置重新接管"
                    desc="把新设置作为备份，退出 QioQio 时恢复到它。"
                    onClick={() => s.resolveConflict("retake")}
                  />
                  <Choice
                    title="恢复到旧备份"
                    desc="会替换另一程序写入的代理设置。"
                    onClick={() => s.resolveConflict("restore_backup")}
                  />
                </div>
              ) : (
                <>
                  <p className="mb-3 text-[12px] leading-relaxed text-fg-2">
                    把所有网络服务的代理恢复为接管前保存的完整快照。Gateway 继续运行，CLI Agent 不受影响。
                  </p>
                  <Button
                    size="md"
                    variant={s.proxy.status === "inactive" ? "default" : "primary"}
                    onClick={() => setConfirm(true)}
                    disabled={s.proxy.status === "inactive"}
                  >
                    <RotateCcw className="size-3.5" /> 恢复原始代理配置
                  </Button>
                  {s.proxy.status === "inactive" && (
                    <p className="mt-2 text-[11.5px] text-fg-3">系统代理当前未由 QioQio 接管。</p>
                  )}
                </>
              )}
              <div className="mt-4 flex items-start gap-2 rounded-lg bg-black/[0.03] px-3 py-2 text-[11.5px] text-fg-2 dark:bg-white/[0.04]">
                <ShieldCheck className="mt-0.5 size-3.5 shrink-0 text-accent-fg" />
                <span>
                  修改前写入 Recovery Journal；发生外部变更时采用字段级 CAS 零写入让出。
                </span>
              </div>
            </div>
          </SectionCard>

          <SectionCard
            title="最近事件（修复与异常）"
            action={
              <div className="flex items-center gap-1.5">
                <Select
                  ariaLabel="事件级别筛选"
                  value={eventLevel}
                  onChange={(v) => setEventLevel(v as typeof eventLevel)}
                  options={[
                    { value: "all", label: "全部级别" },
                    { value: "error", label: "仅错误" },
                    { value: "warn", label: "仅警告" },
                    { value: "ok", label: "仅成功" },
                    { value: "info", label: "仅信息" },
                  ]}
                  className="w-[105px]"
                />
                <Button
                  size="xs"
                  disabled={s.connection !== "open"}
                  onClick={() => void Promise.all([refreshStatus(), refreshEvents()])}
                >
                  <RefreshCw className="size-3" /> 刷新
                </Button>
              </div>
            }
          >
            <div className="space-y-4 p-4">
              <div>
                <div className="mb-1.5 flex items-center gap-1.5 text-[12px] font-semibold">
                  <Wrench className="size-3.5 text-fg-2" /> 自动修复记录
                </div>
                <Timeline events={repairs} />
              </div>
              <div className="border-t border-line pt-3">
                <div className="mb-1.5 flex items-center gap-1.5 text-[12px] font-semibold">
                  <AlertTriangle className="size-3.5 text-fg-2" /> 最近异常事件
                </div>
                <Timeline events={incidents} />
              </div>
            </div>
          </SectionCard>
        </div>
      </div>

      <NetworkCompatibilityPanel connected={s.connection === "open"} onToast={s.toast} />

      <GatewaySmokeTestPanel connected={s.connection === "open"} />

      {/* 高级网络诊断（TLS / QUIC / JA4 指纹 / Egress Profile）：按需展开，避免污染日常视图 */}
      <DisclosureSection
        title="高级网络诊断：入出站 TLS 指纹、JA4 绑定与 QUIC Initial 观测"
        summary="默认折叠；用于调试 ClientHello JA3/JA4 归因、Egress TLS 模拟与 QUIC 状态"
        open={advancedOpen}
        onToggle={() => setAdvancedOpen((v) => !v)}
      >
        <FingerprintAndEgressPanel connected={s.connection === "open"} onToast={s.toast} />
      </DisclosureSection>

      <Sheet
        open={confirm}
        onOpenChange={setConfirm}
        title="恢复原始代理配置？"
        description="以下网络服务的代理将被改回接管前的备份。正在进行的请求可能中断；Gateway 不会停止。"
        className="w-[min(600px,calc(100%-32px))]"
        footer={
          <>
            <Button size="md" onClick={() => setConfirm(false)}>
              取消
            </Button>
            <Button
              size="md"
              variant="primary"
              onClick={() => {
                s.restoreProxy();
                setConfirm(false);
              }}
            >
              确认恢复
            </Button>
          </>
        }
      >
        <div className="px-5 pb-4">
          {s.proxy.backup.length === 0 ? (
            <p className="text-[12px] text-warn">
              当前未读取到快照表格，确认后将按后台 Recovery Journal 执行恢复。
            </p>
          ) : (
            <ProxyDiff current={s.proxy.current} backup={s.proxy.backup} afterLabel="恢复后" />
          )}
        </div>
      </Sheet>
    </div>
  );
}

function FingerprintAndEgressPanel({
  connected,
  onToast,
}: {
  connected: boolean;
  onToast: (t: { tone: "ok" | "err" | "info"; title: string; detail?: string }) => void;
}) {
  const [fpSnap, setFpSnap] = React.useState<FingerprintProfilesSnapshot | null>(null);
  const [egressSnap, setEgressSnap] = React.useState<EgressTlsConfigSnapshot | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [target, setTarget] = React.useState("provider:openai");
  const [preset, setPreset] = React.useState("chrome_131");
  const [fallbackMode, setFallbackMode] = React.useState<EgressTlsFallbackMode>("strict");
  const [bindInputs, setBindInputs] = React.useState<Record<string, string>>({});

  const load = React.useCallback(async () => {
    if (!connected) return;
    try {
      const [fp, eg] = await Promise.all([api.fingerprintProfiles(), api.egressTlsConfig()]);
      setFpSnap(fp);
      setEgressSnap(eg);
      if (eg.availablePresets.length > 0) {
        setPreset((prev) =>
          eg.availablePresets.includes(prev) ? prev : eg.availablePresets[0]!,
        );
      }
    } catch {
      /* ignore */
    }
  }, [connected]);

  React.useEffect(() => {
    void load();
  }, [load]);

  const bindJa4 = async (ja4: string, appName: string) => {
    const trimmed = appName.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const next = await api.upsertFingerprintBinding({ ja4, appName: trimmed });
      setFpSnap(next);
      onToast({ tone: "ok", title: "已保存手工 JA4 绑定", detail: `${ja4} -> ${trimmed}` });
    } catch (e) {
      onToast({ tone: "err", title: "保存绑定失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const revokeJa4 = async (ja4: string) => {
    setBusy(true);
    try {
      const next = await api.deleteFingerprintBinding(ja4);
      setFpSnap(next);
      onToast({ tone: "ok", title: "已撤销手工绑定", detail: ja4 });
    } catch (e) {
      onToast({ tone: "err", title: "撤销失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const saveEgressBinding = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = target.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const next = await api.patchEgressTlsConfig({
        target: trimmed,
        binding: { enabled: true, profile: preset, fallbackMode },
      });
      setEgressSnap(next);
      onToast({ tone: "ok", title: "已更新出站 TLS Profile", detail: `${trimmed} -> ${preset}` });
    } catch (err) {
      onToast({ tone: "err", title: "更新失败", detail: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const removeEgressBinding = async (tgt: string) => {
    setBusy(true);
    try {
      const next = await api.patchEgressTlsConfig({ removeTarget: tgt });
      setEgressSnap(next);
      onToast({ tone: "ok", title: "已恢复默认标准栈", detail: tgt });
    } catch (err) {
      onToast({ tone: "err", title: "移除失败", detail: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const manualByJa4 = new Map((fpSnap?.manualBindings ?? []).map((b) => [b.ja4, b]));
  const presets = egressSnap?.availablePresets ?? ["chrome_131", "firefox_133", "safari_18", "okhttp_4"];
  const egressEntries = Object.entries(egressSnap?.profiles ?? {});

  return (
    <div className="flex flex-col gap-4 text-[12px]">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line px-3 py-2">
        <div>
          <div className="font-medium text-fg">QUIC Initial 实时采集与 HTTP/3 MITM 状态</div>
          <div className="text-[11px] text-fg-3">
            {fpSnap?.quicCapability.reason ??
              "当前仅监听 TCP 代理端口；解耦版 RFC 9001/9369 QUIC Initial 与 JA4 q 解析器已就绪。"}
          </div>
          {fpSnap?.quicCapability.listenAddr && (
            <div className="mt-0.5 font-mono text-[10.5px] text-fg-3">
              UDP passthrough relay: {fpSnap.quicCapability.listenAddr}
            </div>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <Chip tone={fpSnap?.quicCapability.liveCaptureActive ? "ok" : "neutral"}>
            Fingerprint: {fpSnap?.quicCapability.fingerprintStatus ?? fpSnap?.quicCapability.status ?? "unobservable"}
          </Chip>
          <Chip tone="violet">
            MITM: {fpSnap?.quicCapability.mitmStatus ?? "passthrough_only"}
          </Chip>
        </div>
      </div>

      <div>
        <div className="mb-1.5 flex items-center justify-between">
          <span className="font-medium text-fg">入站 JA4 指纹画像（{fpSnap?.profiles.length ?? 0}）</span>
          <span className="text-[11px] text-fg-3">
            手工绑定 {fpSnap?.manualBindings.length ?? 0} 项 · 不影响 PolicyEvaluator 策略键
          </span>
        </div>
        {!fpSnap || fpSnap.profiles.length === 0 ? (
          <p className="text-fg-3">
            {connected ? "暂未采集到入站 TLS JA4 样本" : "daemon 未连接"}
          </p>
        ) : (
          <div className="flex flex-col gap-2">
            {fpSnap.profiles.slice(0, 8).map((prof) => {
              const bound = manualByJa4.get(prof.ja4);
              const draft = bindInputs[prof.ja4] ?? bound?.appName ?? prof.suggestedApp ?? "";
              return (
                <div
                  key={prof.ja4}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-line px-3 py-2"
                >
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-mono text-[11px]">{prof.ja4}</span>
                      <Chip tone={prof.ambiguous ? "warn" : "neutral"}>
                        {prof.ambiguous ? "共享碰撞" : prof.suggestedApp ?? "未确定"}
                      </Chip>
                      {bound && <Chip tone="violet">手工: {bound.appName}</Chip>}
                    </div>
                    <div className="text-[11px] text-fg-3">
                      观测 {prof.totalObservations} 次 · 已知应用：
                      {prof.observedApps.length > 0 ? prof.observedApps.join(", ") : "暂无强 PID"}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Input
                      value={draft}
                      onChange={(e) =>
                        setBindInputs((prev) => ({ ...prev, [prof.ja4]: e.target.value }))
                      }
                      placeholder="应用名"
                      className="h-7 w-[110px] text-[11px]"
                      aria-label={`绑定 ${prof.ja4}`}
                    />
                    <Button
                      size="xs"
                      disabled={!connected || busy || !draft.trim()}
                      onClick={() => void bindJa4(prof.ja4, draft)}
                    >
                      绑定
                    </Button>
                    {bound && (
                      <Button
                        size="xs"
                        disabled={!connected || busy}
                        onClick={() => void revokeJa4(prof.ja4)}
                      >
                        撤销
                      </Button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      <div>
        <div className="mb-1.5 font-medium text-fg">出站 Egress TLS Profile（仅按显式目标生效）</div>
        {egressEntries.length > 0 ? (
          <div className="mb-2 flex flex-col gap-1.5">
            {egressEntries.map(([tgt, cfg]) => (
              <div
                key={tgt}
                className="flex items-center justify-between gap-2 rounded-lg border border-line px-3 py-1.5 text-[11.5px]"
              >
                <span className="font-mono">
                  {tgt} · {cfg.profile} · {cfg.fallbackMode}
                  {cfg.enabled ? "" : "（停用）"}
                </span>
                <Button
                  size="xs"
                  disabled={!connected || busy}
                  onClick={() => void removeEgressBinding(tgt)}
                >
                  移除
                </Button>
              </div>
            ))}
          </div>
        ) : (
          <p className="mb-2 text-[11.5px] text-fg-3">当前全部目标均走标准原生 TLS 栈 (standard)</p>
        )}
        <form className="flex flex-wrap items-center gap-1.5" onSubmit={(e) => void saveEgressBinding(e)}>
          <Input
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            placeholder="provider:openai / host:..."
            className="h-7.5 w-[180px] font-mono text-[11.5px]"
            aria-label="Egress 目标"
          />
          <Select
            value={preset}
            onChange={setPreset}
            options={presets.map((p) => ({ value: p, label: p }))}
            className="w-[130px]"
          />
          <Select
            value={fallbackMode}
            onChange={(v) => setFallbackMode(v as EgressTlsFallbackMode)}
            options={[
              { value: "strict", label: "strict" },
              { value: "compatibility", label: "compatibility" },
            ]}
            className="w-[125px]"
          />
          <Button size="sm" type="submit" disabled={!connected || busy || !target.trim()}>
            添加 / 更新
          </Button>
        </form>
      </div>
    </div>
  );
}

function NetworkCompatibilityPanel({
  connected,
  onToast,
}: {
  connected: boolean;
  onToast: (t: { tone: "ok" | "err" | "info"; title: string; detail?: string }) => void;
}) {
  const [snap, setSnap] = React.useState<NetworkCompatibilitySnapshot | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [probeTarget, setProbeTarget] = React.useState("");
  const [probeResult, setProbeResult] = React.useState<UpstreamProbeDiagnostic | null>(null);
  const [probeBusy, setProbeBusy] = React.useState(false);
  const [quicHexInput, setQuicHexInput] = React.useState("");
  const [quicInspectRes, setQuicInspectRes] = React.useState<QuicInspectResponse | null>(null);
  const [quicBusy, setQuicBusy] = React.useState(false);

  const load = React.useCallback(async () => {
    if (!connected) return;
    setLoading(true);
    try {
      const next = await api.getNetworkCompatibility();
      setSnap(next);
      if (next.upstream.lastProbe) {
        setProbeResult(next.upstream.lastProbe);
      }
    } catch {
      /* ignore while reconnecting */
    } finally {
      setLoading(false);
    }
  }, [connected]);

  React.useEffect(() => {
    void load();
  }, [load]);

  const runUpstreamProbe = async (e: React.FormEvent) => {
    e.preventDefault();
    setProbeBusy(true);
    try {
      const res = await api.probeUpstream(probeTarget.trim() || undefined);
      setProbeResult(res);
      void load();
    } catch (err) {
      onToast({ tone: "err", title: "上游探测失败", detail: String(err) });
    } finally {
      setProbeBusy(false);
    }
  };

  const runQuicInspect = async (e: React.FormEvent) => {
    e.preventDefault();
    const parts = quicHexInput
      .split(/[\s,;]+/)
      .map((x) => x.trim())
      .filter(Boolean);
    if (parts.length === 0) return;
    setQuicBusy(true);
    try {
      const res = await api.inspectQuicDatagrams(parts);
      setQuicInspectRes(res);
    } catch (err) {
      onToast({ tone: "err", title: "QUIC 检视失败", detail: String(err) });
    } finally {
      setQuicBusy(false);
    }
  };

  const wd = snap?.watchdog;
  const quic = snap?.quic;
  const tls = snap?.tls;
  const up = snap?.upstream;

  return (
    <SectionCard
      title="网络兼容性、抗抖动 Watchdog 与多代理共存"
      subtitle="Watchdog 防抖 · QUIC 指纹与 HTTP/3 Passthrough · TLS Pinning 保护 · 上游 Epoch 隔离 · 分平台实测矩阵"
      action={
        <Button size="sm" onClick={() => void load()} disabled={!connected || loading}>
          {loading ? <Spinner /> : <RotateCcw className="size-3" />} 刷新兼容性快照
        </Button>
      }
    >
      {!connected || !snap ? (
        <div className="p-4 text-[12px] text-fg-3">
          {!connected ? "后台服务未连接，暂无法读取网络兼容性快照。" : "正在加载网络兼容性快照…"}
        </div>
      ) : (
        <div className="flex flex-col gap-4 p-4 text-[12px]">
          <div className="grid gap-4 lg:grid-cols-2">
            {/* 1. Anti-Flap Watchdog */}
            <div className="rounded-lg border border-line p-3">
              <div className="mb-2 flex items-center justify-between gap-2">
                <span className="font-semibold text-fg">抗抖动 Watchdog</span>
                <div className="flex items-center gap-1.5">
                  <Chip
                    tone={
                      wd!.state === "ok"
                        ? "ok"
                        : wd!.state === "degraded"
                          ? "warn"
                          : wd!.state === "down"
                            ? "err"
                            : "neutral"
                    }
                  >
                    {healthStateMeta(wd!.state).label}
                  </Chip>
                  {wd!.externalConflictDetected && (
                    <Chip tone="warn">检测到外部代理变更 · 不覆盖用户设置</Chip>
                  )}
                </div>
              </div>
              <div className="grid grid-cols-2 gap-x-4 gap-y-1 text-[11.5px] text-fg-2">
                <span>最近判定：{wd!.lastDecision}</span>
                <span>连续健康失败：{wd!.consecutiveHealthFailures} / {wd!.failureThreshold}</span>
                <span>瞬态 RPC 忽略：{wd!.transientRpcErrors} 次</span>
                <span>动作冷却窗口：{wd!.minActionIntervalSecs}s</span>
              </div>
              {wd!.lastActionReason && (
                <div className="mt-1.5 text-[11px] text-fg-3">
                  最近原因：{wd!.lastActionReason}
                  {wd!.lastActionAt ? ` · ${ago(wd!.lastActionAt * 1000, Date.now())}` : ""}
                </div>
              )}
            </div>

            {/* 2. Upstream Coexistence & Probe */}
            <div className="rounded-lg border border-line p-3">
              <div className="mb-2 flex items-center justify-between gap-2">
                <span className="font-semibold text-fg">上游共存与 Epoch 隔离</span>
                <Chip tone="info">Epoch #{up!.currentEpoch}</Chip>
              </div>
              <div className="space-y-1 text-[11.5px] text-fg-2">
                <div className="font-mono">
                  配置：{up!.configuredUpstream} → 解析：{up!.resolvedUpstream}
                </div>
                <div className="text-[11px] text-fg-3">
                  已建立连接策略：{up!.establishedConnectionMigration}（修改上游仅影响新连接/重启） · Loop Guard 端口：
                  {up!.loopGuardPorts.join(", ")}
                </div>
              </div>
              <form className="mt-2.5 flex flex-wrap gap-1.5" onSubmit={(e) => void runUpstreamProbe(e)}>
                <Input
                  value={probeTarget}
                  onChange={(e) => setProbeTarget(e.target.value)}
                  placeholder="可选目标，如 socks5://127.0.0.1:1080 或 http://127.0.0.1:7890"
                  className="h-7 min-w-[210px] flex-1 font-mono text-[11px]"
                  aria-label="上游探测目标"
                />
                <Button size="xs" type="submit" disabled={probeBusy}>
                  {probeBusy ? "探测中…" : "探测上游"}
                </Button>
              </form>
              {probeResult && (
                <div className="mt-2 flex flex-wrap items-center gap-1.5 rounded bg-black/[0.03] px-2.5 py-1.5 text-[11px] dark:bg-white/[0.04]">
                  <Chip tone={probeResult.ok ? "ok" : "err"}>
                    {probeResult.ok ? "可达" : probeResult.failureKind ?? "失败"}
                  </Chip>
                  <span className="font-mono">{probeResult.target}</span>
                  {probeResult.latencyMs != null && <span>({probeResult.latencyMs}ms)</span>}
                  <span className="text-fg-2">{probeResult.detail}</span>
                </div>
              )}
            </div>
          </div>

          <div className="grid gap-4 lg:grid-cols-2">
            {/* 3. QUIC Fingerprint vs HTTP/3 MITM */}
            <div className="rounded-lg border border-line p-3">
              <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                <span className="font-semibold text-fg">QUIC / HTTP/3 状态边界</span>
                <div className="flex flex-wrap items-center gap-1.5">
                  <Chip tone={quic!.capability.liveCaptureActive ? "ok" : "neutral"}>
                    Fingerprint: {quic!.capability.fingerprintStatus ?? quic!.capability.status}
                  </Chip>
                  <Chip tone="violet">
                    MITM: {quic!.capability.mitmStatus ?? "passthrough_only"}
                  </Chip>
                </div>
              </div>
              <p className="text-[11px] text-fg-3">{quic!.capability.reason}</p>
              <div className="mt-2 flex flex-wrap gap-3 font-mono text-[11px] text-fg-2">
                <span>转发包：{quic!.packetsForwarded}</span>
                <span>Captured：{quic!.packetsCaptured}</span>
                <span>InsufficientKey：{quic!.insufficientKeyMaterial}</span>
                <span>UnsupportedVer：{quic!.unsupportedVersions}</span>
                <span>ParseFailed：{quic!.parseFailures}</span>
              </div>
              <form className="mt-2.5 flex flex-wrap gap-1.5" onSubmit={(e) => void runQuicInspect(e)}>
                <Input
                  value={quicHexInput}
                  onChange={(e) => setQuicHexInput(e.target.value)}
                  placeholder="粘贴 QUIC UDP 数据报 hex（多个以空格/逗号分隔）"
                  className="h-7 min-w-[200px] flex-1 font-mono text-[11px]"
                  aria-label="QUIC Hex 样本"
                />
                <Button size="xs" type="submit" disabled={quicBusy || !quicHexInput.trim()}>
                  {quicBusy ? "解析中…" : "检视 QUIC"}
                </Button>
              </form>
              {quicInspectRes && (
                <div className="mt-2 space-y-1 rounded bg-black/[0.03] px-2.5 py-1.5 font-mono text-[11px] dark:bg-white/[0.04]">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Chip tone={quicInspectRes.fingerprintStatus === "captured" ? "ok" : "warn"}>
                      {quicInspectRes.fingerprintStatus}
                    </Chip>
                    <Chip tone="violet">{quicInspectRes.mitmStatus}</Chip>
                    {quicInspectRes.quicVersion && <span>{quicInspectRes.quicVersion}</span>}
                    {quicInspectRes.ingressTls.ja4 && <span>JA4={quicInspectRes.ingressTls.ja4}</span>}
                  </div>
                  {quicInspectRes.detail && <div className="text-fg-3">{quicInspectRes.detail}</div>}
                </div>
              )}
              {quic!.recentObservations.length > 0 && (
                <div className="mt-2 space-y-1 border-t border-line pt-2">
                  {quic!.recentObservations.slice(0, 4).map((obs) => (
                    <div key={obs.id} className="flex flex-wrap items-center gap-1.5 font-mono text-[10.5px] text-fg-2">
                      <span>{obs.peerAddr}</span>
                      <Chip tone={obs.fingerprintStatus === "captured" ? "ok" : "neutral"}>
                        {obs.fingerprintStatus}
                      </Chip>
                      <Chip tone="violet">{obs.mitmStatus}</Chip>
                      {obs.ja4 && <span>{obs.ja4}</span>}
                    </div>
                  ))}
                </div>
              )}
            </div>

            {/* 4. TLS Pinning Safety */}
            <div className="rounded-lg border border-line p-3">
              <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                <span className="font-semibold text-fg">TLS Pinning 安全策略与拒绝事件</span>
                <Chip tone="ok">{tls!.pinningPolicy}</Chip>
              </div>
              <div className="text-[11px] text-fg-3">
                出站模拟模式：{tls!.egressImpersonationModes.join(", ")} · 支持 Presets：
                {tls!.availableEgressPresets.join(", ")}
              </div>
              {tls!.handshakeFailures.length === 0 ? (
                <p className="mt-2 text-[11.5px] text-fg-3">
                  近期无客户端拒绝代理 CA / Certificate Pinning 失败事件（命中时自动安全透传，绝不绕过验证）。
                </p>
              ) : (
                <div className="mt-2 space-y-1.5">
                  {tls!.handshakeFailures.slice(0, 6).map((ev, idx) => (
                    <div
                      key={`${ev.host}-${ev.port}-${idx}`}
                      className="rounded border border-line px-2.5 py-1.5 text-[11px]"
                    >
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-mono font-medium">
                          {ev.host}:{ev.port}
                        </span>
                        {ev.app && <Chip tone="neutral">{ev.app}</Chip>}
                        <Chip tone="warn">{ev.classification}</Chip>
                        <Chip tone="ok">{ev.action}</Chip>
                      </div>
                      <div className="mt-0.5 text-fg-3">{ev.detail}</div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </div>

          {/* 5. Platform Capability Matrix */}
          <div className="rounded-lg border border-line p-3">
            <div className="mb-2 font-semibold text-fg">分平台网络能力与实测覆盖声明</div>
            <div className="grid gap-3 md:grid-cols-2">
              {snap.platformMatrix.map((pm) => (
                <div key={pm.platform} className="rounded-lg border border-line px-3 py-2 text-[11.5px]">
                  <div className="mb-1 flex items-center justify-between gap-2">
                    <span className="font-mono font-semibold uppercase">{pm.platform}</span>
                    <Chip tone={pm.testCoverage === "not_tested_on_macos_host" ? "warn" : "ok"}>
                      {pm.testCoverage}
                    </Chip>
                  </div>
                  <div className="space-y-0.5 text-fg-2">
                    <div>系统代理：{pm.takeoverMechanism}</div>
                    <div>进程归因：{pm.processAttribution}</div>
                    <div>QUIC：{pm.quicCaptureSupport}</div>
                    <div>CA 信任：{pm.caTrustPolicy}</div>
                  </div>
                  <div className="mt-1 text-[10.5px] text-fg-3">{pm.notes}</div>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
    </SectionCard>
  );
}

function PortRow({
  label,
  desc,
  value,
  onSubmit,
}: {
  label: string;
  desc?: string;
  value: number;
  onSubmit: (n: number) => void;
}) {
  const [v, setV] = React.useState(String(value));
  React.useEffect(() => setV(String(value)), [value]);
  const n = Number(v);
  const inRange = Number.isFinite(n) && n >= 1024 && n <= 65535;
  const valid = inRange && n !== value;
  return (
    <div className="flex items-center justify-between gap-3 px-4 py-2.5">
      <div className="min-w-0">
        <div className="text-[12.5px] font-medium">{label}</div>
        {desc && <div className="text-[11px] text-fg-3">{desc}</div>}
        {v.trim() !== "" && !inRange && (
          <div className="text-[11px] text-err">端口范围必须为 1024–65535</div>
        )}
      </div>
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) onSubmit(n);
        }}
      >
        <Input
          value={v}
          onChange={(e) => setV(e.target.value.replace(/\D/g, ""))}
          className="w-[80px] text-right font-mono tabular"
          aria-label={label}
        />
        <Button size="sm" type="submit" disabled={!valid}>
          应用
        </Button>
      </form>
    </div>
  );
}

function LaunchPoolInput({
  value,
  onSubmit,
}: {
  value: [number, number];
  onSubmit: (range: [number, number]) => void;
}) {
  const [v, setV] = React.useState(`${value[0]}-${value[1]}`);
  React.useEffect(() => setV(`${value[0]}-${value[1]}`), [value[0], value[1]]);
  const m = v.match(/^(\d+)\s*-\s*(\d+)$/);
  const lo = m ? Number(m[1]) : NaN;
  const hi = m ? Number(m[2]) : NaN;
  const inRange =
    Number.isFinite(lo) && Number.isFinite(hi) && lo >= 1024 && hi <= 65535 && lo < hi;
  const valid = inRange && (lo !== value[0] || hi !== value[1]);
  return (
    <div className="flex flex-col items-end gap-0.5">
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) onSubmit([lo, hi]);
        }}
      >
        <Input
          value={v}
          onChange={(e) => setV(e.target.value)}
          className="w-[120px] text-right font-mono tabular"
          aria-label="Launch 端口池"
        />
        <Button size="sm" type="submit" disabled={!valid}>
          应用
        </Button>
      </form>
      {!inRange && <span className="text-[10.5px] text-err">格式 start-end (1024–65535)</span>}
    </div>
  );
}

function UpstreamInput({ value, onSubmit }: { value: string; onSubmit: (v: string) => void }) {
  const [v, setV] = React.useState(value);
  React.useEffect(() => setV(value), [value]);
  const trimmed = v.trim();
  let syntaxOk = trimmed === "auto" || trimmed === "none";
  if (!syntaxOk) {
    try {
      const parsed = new URL(trimmed);
      const portNum = Number(parsed.port);
      syntaxOk =
        (parsed.protocol === "http:" ||
          parsed.protocol === "https:" ||
          parsed.protocol === "socks5:" ||
          parsed.protocol === "socks5h:") &&
        Boolean(parsed.hostname) &&
        Number.isInteger(portNum) &&
        portNum >= 1 &&
        portNum <= 65535 &&
        (parsed.pathname === "/" || parsed.pathname === "");
    } catch {
      syntaxOk = false;
    }
  }
  const valid = syntaxOk && trimmed !== value;
  return (
    <div className="flex flex-col items-end gap-0.5">
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) onSubmit(trimmed);
        }}
      >
        <Input
          value={v}
          onChange={(e) => setV(e.target.value)}
          className="w-[200px] font-mono"
          aria-label="上游"
        />
        <Button size="sm" type="submit" disabled={!valid}>
          应用
        </Button>
      </form>
      {!syntaxOk && (
        <span className="text-[10.5px] text-err">应为 auto、none 或 http/https/socks5(h)://host:port</span>
      )}
    </div>
  );
}

function Row({
  tone,
  title,
  value,
  detail,
  last,
}: {
  tone: Tone;
  title: string;
  value: string;
  detail: string;
  last?: boolean;
}) {
  return (
    <div className={cn("flex items-center gap-3 px-4 py-3", !last && "border-b border-line")}>
      <Dot tone={tone} />
      <span className="w-[96px] shrink-0 text-[12.5px] font-medium">{title}</span>
      <span
        className={cn(
          "w-[72px] shrink-0 text-[12.5px] font-medium",
          tone === "warn" ? "text-warn" : tone === "err" ? "text-err" : "text-fg",
        )}
      >
        {value}
      </span>
      <span className="min-w-0 flex-1 truncate text-[12px] text-fg-2" title={detail}>
        {detail}
      </span>
    </div>
  );
}

function ProxyDiff({
  current,
  backup,
  afterLabel = "原始备份",
}: {
  current: ProxyService[];
  backup: ProxyService[];
  afterLabel?: string;
}) {
  const fields: (keyof ProxyService)[] = ["http", "https", "socks", "bypass"];
  const label: Record<string, string> = {
    http: "HTTP",
    https: "HTTPS",
    socks: "SOCKS",
    bypass: "例外",
  };
  return (
    <div className="overflow-x-auto">
      <table className="w-full min-w-[460px] text-[12px]">
        <thead>
          <tr className="text-left text-[11px] text-fg-3">
            <th className="py-1 pr-3 font-medium">网络服务</th>
            <th className="py-1 pr-3 font-medium">项</th>
            <th className="py-1 pr-3 font-medium">当前</th>
            <th className="py-1 font-medium">{afterLabel}</th>
          </tr>
        </thead>
        <tbody>
          {current.map((c) => {
            const bRow = backup.find((x) => x.name === c.name);
            return fields.map((f, j) => {
              const b = bRow?.[f] ?? "—";
              const diff = c[f] !== b;
              return (
                <tr key={c.name + f} className={cn(j === 0 && "border-t border-line")}>
                  <td className="py-1 pr-3 font-medium">{j === 0 ? c.name : ""}</td>
                  <td className="py-1 pr-3 text-fg-3">{label[f]}</td>
                  <td
                    className={cn(
                      "max-w-[200px] truncate py-1 pr-3 font-mono text-[11.5px]",
                      diff ? "text-warn" : "text-fg-2",
                    )}
                  >
                    {c[f]}
                  </td>
                  <td
                    className={cn(
                      "max-w-[200px] truncate py-1 font-mono text-[11.5px]",
                      diff ? "text-ok" : "text-fg-3",
                    )}
                  >
                    {b}
                  </td>
                </tr>
              );
            });
          })}
        </tbody>
      </table>
    </div>
  );
}

function Choice({
  title,
  desc,
  onClick,
  primary,
}: {
  title: string;
  desc: string;
  onClick: () => void;
  primary?: boolean;
}) {
  return (
    <button
      onClick={onClick}
      className={cn(
        "cursor-pointer rounded-lg px-3 py-2 text-left transition-colors duration-150",
        primary
          ? "bg-zinc-900 text-white hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-zinc-200"
          : "border border-zinc-200/95 bg-white/90 text-zinc-800 hover:border-zinc-300 hover:bg-zinc-100/90 dark:border-white/[0.1] dark:bg-transparent dark:text-zinc-200 dark:hover:border-white/[0.16] dark:hover:bg-white/[0.06]",
      )}
    >
      <div className="text-[12.5px] font-medium">{title}</div>
      <div className={cn("text-[11.5px]", primary ? "text-white/75 dark:text-zinc-700" : "text-fg-2")}>
        {desc}
      </div>
    </button>
  );
}

function Timeline({
  events,
}: {
  events: { id: string; at: number; level: string; title: string; detail?: string }[];
}) {
  const now = useQio((s) => s.now);
  if (!events.length) return <p className="text-[12px] text-fg-3">暂无记录</p>;
  return (
    <ol className="flex flex-col gap-2">
      {events.slice(0, 6).map((e) => (
        <li key={e.id} className="flex gap-2.5">
          <span
            className={cn(
              "mt-[5px] size-[7px] shrink-0 rounded-full",
              e.level === "error"
                ? "bg-err"
                : e.level === "warn"
                  ? "bg-warn"
                  : e.level === "ok"
                    ? "bg-ok"
                    : "bg-accent",
            )}
          />
          <div className="min-w-0 flex-1">
            <div className="text-[12px] font-medium">{e.title}</div>
            {e.detail && <div className="text-[11.5px] text-fg-2">{e.detail}</div>}
            <div className="text-[11px] text-fg-3">
              {clock(e.at, false)} · {ago(e.at, now)}
            </div>
          </div>
        </li>
      ))}
    </ol>
  );
}

function GatewaySmokeTestPanel({ connected }: { connected: boolean }) {
  const s = useQio();
  const [busy, setBusy] = React.useState(false);
  const [probeLive, setProbeLive] = React.useState(false);
  const [result, setResult] = React.useState<{
    ok: boolean;
    ttftMs: number;
    marker: string;
    detail?: string;
    error?: string;
  } | null>(null);

  const daemonInfo = s.runtime?.daemon ?? s.daemonHealth?.daemon;
  const runSmoke = async () => {
    setBusy(true);
    try {
      const res = await api.gatewayTestRequest({ dryRun: !probeLive });
      setResult(res);
    } catch (e: unknown) {
      setResult({
        ok: false,
        ttftMs: 0,
        marker: "error",
        error: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <SectionCard
      title="Gateway 链路自检与版本摘要"
      subtitle={`App ${s.appBuildInfo.buildId} · Daemon ${daemonInfo?.buildId ?? "未上报"} · API rev ${daemonInfo?.apiRevision ?? "未知"}`}
      action={
        <div className="flex items-center gap-3">
          <label className="flex items-center gap-1.5 text-[11.5px] text-fg-2">
            <Switch
              size="sm"
              checked={probeLive}
              onChange={setProbeLive}
              label="同时探测真实上游 Provider"
            />
            附带真实上游探测
          </label>
          <Button size="sm" disabled={!connected || busy} onClick={() => void runSmoke()}>
            {busy ? <Spinner /> : <Stethoscope className="size-3" />} 测试 Gateway
          </Button>
        </div>
      }
    >
      <div className="flex flex-col gap-2 p-4 text-[12px]">
        <div className="flex flex-wrap items-center gap-2 text-fg-2">
          <Chip
            tone={
              s.daemonCompatibility.status === "compatible"
                ? "ok"
                : s.daemonCompatibility.status === "build_skew"
                  ? "warn"
                  : "err"
            }
          >
            {s.daemonCompatibility.headline}
          </Chip>
          <span className="font-mono text-[11px] text-fg-3">
            {s.daemonCompatibility.controlOrigin}
            {daemonInfo?.binaryPath ? ` · ${daemonInfo.binaryPath}` : ""}
          </span>
          <Button size="xs" variant="ghost" onClick={() => s.setPage("settings")}>
            前往版本详情
          </Button>
        </div>
        {result && (
          <div
            className={cn(
              "mt-1 flex flex-wrap items-center gap-2 rounded-lg px-3 py-2",
              result.ok ? "bg-ok-soft text-fg" : "bg-err-soft text-fg",
            )}
          >
            {result.ok ? (
              <CheckCircle2 className="size-4 shrink-0 text-ok" />
            ) : (
              <XCircle className="size-4 shrink-0 text-err" />
            )}
            <span className="font-medium">
              {result.ok ? `自检通过 · ${result.ttftMs}ms` : "自检失败"}
            </span>
            <Chip mono>{result.marker}</Chip>
            <span className="text-fg-2">{result.detail ?? result.error ?? "无详细信息"}</span>
          </div>
        )}
      </div>
    </SectionCard>
  );
}
