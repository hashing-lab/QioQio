import * as React from "react";
import {
  CheckCircle2,
  Cpu,
  ExternalLink,
  KeyRound,
  Plus,
  RefreshCw,
  Server,
  ShieldCheck,
  Trash2,
  Upload,
  UserCheck,
  XCircle,
  Zap,
} from "lucide-react";
import type {
  DeviceAuthStartResponse,
  Model,
  Protocol,
  Provider,
  SubscriptionAccount,
  SubscriptionAuthMethod,
} from "@/data/types";
import { useQio } from "@/store/useQio";
import { PROTOCOL_LABEL } from "@/lib/routing";
import { ago, ms } from "@/lib/format";
import {
  filterModels,
  formatContextLabel,
  formatProviderPrice,
  paginateItems,
} from "@/core/catalogFilters";
import {
  parseProviderImportText,
  candidateToProviderPayload,
  PROVIDER_IMPORT_FORMATS,
  type ImportFormatId,
  type ParsedProviderCandidate,
} from "@/core/providerImporters";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

const healthTone = (p: Provider) =>
  p.health === "ok"
    ? "emerald"
    : p.health === "down"
      ? "red"
      : p.health === "degraded"
        ? "amber"
        : "zinc";

const healthLabel = (p: Provider) =>
  p.health === "ok"
    ? "健康"
    : p.health === "down"
      ? "超时 / 离线"
      : p.health === "degraded"
        ? "降级"
        : "未测试";

const protocolOptions = Object.entries(PROTOCOL_LABEL).map(([value, label]) => ({ value, label }));

export function Providers() {
  const s = useQio();
  const tab = s.providersTab;

  return (
    <div className="flex h-full flex-col">
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-5 py-3">
        <Segmented
          size="md"
          value={tab}
          onChange={(v) => s.setProvidersTab(v)}
          options={[
            { value: "providers", label: `Providers · ${s.providers.length}` },
            { value: "models", label: `Models · ${s.models.length}` },
            { value: "subscriptions", label: `Subscriptions · ${s.subscriptions.length}` },
          ]}
        />
        <span className="ml-auto text-[11.5px] text-fg-3">
          Provider 与 Model 分离管理 · 密钥仅存于 macOS 钥匙串
        </span>
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <div className="mx-auto max-w-[1360px]">
          {tab === "providers" && <ProvidersTab />}
          {tab === "models" && <ModelsTab />}
          {tab === "subscriptions" && <SubscriptionsTab />}
        </div>
      </div>
    </div>
  );
}

function ProvidersTab() {
  const s = useQio();
  const [selectedId, setSelectedId] = React.useState<string | undefined>(s.providers[0]?.id);
  const [adding, setAdding] = React.useState(false);
  const [importing, setImporting] = React.useState(false);
  const selected = s.providers.find((x) => x.id === selectedId) ?? s.providers[0];
  const offline = s.connection !== "open";

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-[12px] text-fg-2">
          已配置 {s.providers.length} 个 Provider（包含只读注册表返回项）
        </span>
        <div className="flex items-center gap-2">
          <Button size="sm" onClick={() => setImporting(true)}>
            <Upload className="size-3" /> 导入 JSON
          </Button>
          <Button size="sm" variant="primary" onClick={() => setAdding(true)}>
            <Plus className="size-3" /> 添加 Provider
          </Button>
        </div>
      </div>

      {offline && s.providers.length === 0 ? (
        <EmptyState
          icon={<Server className="size-5" />}
          title="后台服务未连接"
          description="连接 qioqio-daemon 后可查看并管理 Provider、测试连接与配置 Keychain 密钥。"
        />
      ) : s.providers.length === 0 ? (
        <EmptyState
          icon={<Server className="size-5" />}
          title="暂无已配置 Provider"
          description="点击「添加 Provider」手动新增，或通过「导入 JSON」解析 CPA / sub2api / Codex auth.json 配置。"
        />
      ) : (
        <div className="grid gap-4 lg:grid-cols-[320px_1fr]">
          <SectionCard>
            <div className="divide-y divide-line">
              {s.providers.map((x) => (
                <button
                  key={x.id}
                  type="button"
                  onClick={() => setSelectedId(x.id)}
                  className={cn(
                    "flex w-full items-center gap-3 px-4 py-3 text-left transition-colors hover:bg-hover",
                    selected?.id === x.id && "bg-accent-soft",
                  )}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-[13px] font-medium text-fg">{x.name}</span>
                      {x.local && <Chip>本机</Chip>}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[11px] text-fg-3">
                      {PROTOCOL_LABEL[x.protocol]} · {x.baseUrl}
                    </div>
                  </div>
                  <div className="text-right">
                    <StatusIndicator tone={healthTone(x)} label={healthLabel(x)} compact />
                    <div className="mt-0.5 font-mono text-[10.5px] text-fg-3 tabular">
                      {x.p50 > 0 ? `${x.p50} ms` : "—"}
                    </div>
                  </div>
                </button>
              ))}
            </div>
          </SectionCard>

          {selected && <ProviderDetail key={selected.id} p={selected} />}
        </div>
      )}

      <AddProvider open={adding} onOpenChange={setAdding} onAdded={setSelectedId} />
      <BatchImportSheet open={importing} onOpenChange={setImporting} />
    </div>
  );
}

function ProviderDetail({ p }: { p: Provider }) {
  const s = useQio();
  const [testing, setTesting] = React.useState(false);
  const [result, setResult] = React.useState<{
    ok: boolean;
    latency: number;
    detail: string;
  } | null>(null);
  const [keyEdit, setKeyEdit] = React.useState(false);
  const [key, setKey] = React.useState("");
  const [keySaving, setKeySaving] = React.useState(false);
  const models = s.models.filter((m) => m.providers.includes(p.id));
  const usedBy = s.rules.filter(
    (r) =>
      r.action.kind === "route" &&
      (r.action.provider === p.id || r.action.fallbackProvider === p.id),
  );

  return (
    <SectionCard
      title={p.name}
      subtitle={`${p.baseUrl} · ${PROTOCOL_LABEL[p.protocol]}`}
      action={
        <div className="flex flex-wrap items-center gap-2">
          <Switch
            size="sm"
            checked={p.enabled}
            onChange={(v) => s.updateProvider(p.id, { enabled: v })}
            label={`启用 ${p.name}`}
          />
          <Button
            size="sm"
            disabled={testing}
            onClick={async () => {
              setTesting(true);
              setResult(null);
              const r = await s.testProvider(p.id);
              setResult(r);
              setTesting(false);
            }}
          >
            {testing ? <Spinner /> : <Zap className="size-3" />} 探测与发现模型
          </Button>
          <Button
            size="sm"
            variant="ghost"
            className="text-err"
            onClick={() => {
              if (usedBy.length > 0) {
                if (
                  window.confirm(
                    `Provider「${p.name}」正被 ${usedBy.length} 条路由规则引用。\n点击确定将强制删除并自动迁移/降级这些规则（避免悬空引用）。`,
                  )
                ) {
                  s.removeProvider(p.id, true);
                }
              } else if (window.confirm(`删除 Provider「${p.name}」？`)) {
                s.removeProvider(p.id);
              }
            }}
          >
            <XCircle className="size-3" /> 删除
          </Button>
        </div>
      }
    >
      <div className="flex flex-col gap-4 p-4">
        {result && (
          <div
            className={cn(
              "flex items-center gap-2 rounded-lg px-3 py-2 text-[12px]",
              result.ok ? "bg-ok-soft" : "bg-err-soft",
            )}
          >
            {result.ok ? (
              <CheckCircle2 className="size-4 text-ok" />
            ) : (
              <XCircle className="size-4 text-err" />
            )}
            <span className="font-medium">
              {result.ok ? `连接成功 · ${ms(result.latency)}` : "连接失败"}
            </span>
            <span className="text-fg-2">{result.detail}</span>
          </div>
        )}

        <div className="grid grid-cols-[90px_1fr] items-center gap-x-3 gap-y-3 text-[12.5px]">
          <label className="text-fg-2">Endpoint URL</label>
          <Input
            defaultValue={p.baseUrl}
            onBlur={(e) => s.updateProvider(p.id, { baseUrl: e.target.value })}
            className="h-7.5 font-mono"
          />
          <label className="text-fg-2">协议族</label>
          <Select
            value={p.protocol}
            onChange={(v) => s.updateProvider(p.id, { protocol: v as Protocol })}
            options={protocolOptions}
            size="md"
            className="w-[220px]"
          />
          <label className="self-start pt-1 text-fg-2">API Key</label>
          <div>
            {p.local ? (
              <span className="text-fg-2">本机服务，无需密钥</span>
            ) : keyEdit ? (
              <div className="flex flex-wrap gap-2">
                <Input
                  autoFocus
                  type="password"
                  value={key}
                  onChange={(e) => setKey(e.target.value)}
                  placeholder="粘贴新的 API Key（提交后前端不留存）"
                  className="h-7.5 min-w-[200px] flex-1 font-mono"
                />
                <Button
                  size="sm"
                  variant="primary"
                  disabled={!key || keySaving}
                  onClick={async () => {
                    setKeySaving(true);
                    const ok = await s.setProviderKey(p.id, key);
                    setKeySaving(false);
                    if (ok) {
                      setKeyEdit(false);
                      setKey("");
                    }
                  }}
                >
                  {keySaving ? <Spinner /> : null} 存入钥匙串
                </Button>
                <Button size="sm" onClick={() => setKeyEdit(false)}>
                  取消
                </Button>
              </div>
            ) : (
              <div className="flex flex-wrap items-center gap-2">
                <KeyRound className={cn("size-3.5", p.keyStored ? "text-ok" : "text-fg-3")} />
                <span>
                  {p.keyStored
                    ? `已存 Keychain · 更新于 ${ago(p.keyUpdatedAt, s.now)}`
                    : "未设置密钥"}
                </span>
                <Button size="xs" onClick={() => setKeyEdit(true)}>
                  {p.keyStored ? "替换" : "设置"}
                </Button>
                {p.keyStored && (
                  <Button
                    size="xs"
                    variant="ghost"
                    className="text-err"
                    onClick={() => s.removeProviderKey(p.id)}
                  >
                    移除
                  </Button>
                )}
              </div>
            )}
          </div>
          <span className="text-fg-2">健康与探测</span>
          <div className="flex flex-wrap items-center gap-3 text-[12px]">
            <StatusIndicator tone={healthTone(p)} label={healthLabel(p)} />
            <span className="text-fg-3">
              最近检查：{p.lastCheckAt ? ago(p.lastCheckAt, s.now) : "未探测"}
            </span>
            <span className="text-fg-3">引用规则：{usedBy.length} 条</span>
            <span className="text-fg-3">关联模型：{models.length} 个</span>
            {p.authType && <Chip>认证：{p.authType}</Chip>}
            {p.configSource && <Chip>来源：{p.configSource}</Chip>}
          </div>
          {p.lastError && (
            <>
              <span className="text-fg-2">最近错误</span>
              <span className="rounded bg-err-soft px-2 py-1 font-mono text-[11.5px] text-err">
                {p.lastError}
              </span>
            </>
          )}
          {p.discoveredModels && p.discoveredModels.length > 0 && (
            <>
              <span className="self-start pt-1 text-fg-2">已发现模型</span>
              <div className="flex flex-wrap gap-1.5">
                {p.discoveredModels.slice(0, 12).map((mid) => (
                  <Chip key={mid}>{mid}</Chip>
                ))}
                {p.discoveredModels.length > 12 && (
                  <Chip>+{p.discoveredModels.length - 12} 更多</Chip>
                )}
              </div>
            </>
          )}
        </div>
      </div>
    </SectionCard>
  );
}

function ModelsTab() {
  const s = useQio();
  const [search, setSearch] = React.useState("");
  const [providerFilter, setProviderFilter] = React.useState("all");
  const [onlyEnabled, setOnlyEnabled] = React.useState(false);
  const [page, setPage] = React.useState(1);
  const [addingModel, setAddingModel] = React.useState(false);

  const filtered = React.useMemo(
    () => filterModels(s.models, s.providers, { search, providerId: providerFilter, onlyEnabled }),
    [s.models, s.providers, search, providerFilter, onlyEnabled],
  );
  const sliced = React.useMemo(() => paginateItems(filtered, page, 25), [filtered, page]);

  React.useEffect(() => {
    setPage(1);
  }, [search, providerFilter, onlyEnabled]);

  const formatEntryPrice = (
    entry: import("@/data/types").ProviderModelEntry | undefined,
    providerFallback?: Provider,
  ) => {
    if (entry && entry.priceInPer1m != null && entry.priceOutPer1m != null) {
      const cache =
        entry.priceCacheReadPer1m != null ? ` · cache $${entry.priceCacheReadPer1m}` : "";
      const src = entry.priceSource ? ` (${entry.priceSource})` : "";
      return `$${entry.priceInPer1m} / $${entry.priceOutPer1m} per 1M${cache}${src}`;
    }
    return formatProviderPrice(providerFallback?.price);
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2.5">
        <SearchInput
          value={search}
          onChange={setSearch}
          placeholder="搜索模型 ID、名称、别名或 Provider"
          className="w-[240px]"
        />
        <Select
          ariaLabel="筛选 Provider"
          value={providerFilter}
          onChange={setProviderFilter}
          options={[
            { value: "all", label: "全部 Provider" },
            ...s.providers.map((p) => ({ value: p.id, label: p.name })),
          ]}
          className="w-[160px]"
        />
        <label className="flex items-center gap-1.5 text-[12px] text-fg-2">
          <Switch size="sm" checked={onlyEnabled} onChange={setOnlyEnabled} label="仅显示已启用" />
          仅已启用
        </label>
        <span className="ml-auto text-[11.5px] text-fg-3 tabular">
          共 {filtered.length} 个模型 · 支持同 ID 多 Provider 独立维度
        </span>
        <Button size="sm" variant="primary" onClick={() => setAddingModel(true)}>
          <Plus className="size-3" /> 添加 / 绑定模型
        </Button>
      </div>

      {sliced.items.length === 0 ? (
        <EmptyState
          icon={<Cpu className="size-5" />}
          title="暂无可展示的模型目录"
          description="请先为 Provider 运行「探测与发现模型」，或点击「添加 / 绑定模型」手工登记。"
        />
      ) : (
        <SectionCard>
          <div className="overflow-x-auto">
            <table className="w-full min-w-[840px] text-[12.5px]">
              <thead>
                <tr className="h-8 border-b border-line text-left text-[11px] text-fg-3">
                  <th className="px-4 font-medium">逻辑模型 ID</th>
                  <th className="px-3 font-medium">名称 / 协议族</th>
                  <th className="px-3 font-medium">Provider 绑定（多维度）</th>
                  <th className="px-3 font-medium">上下文</th>
                  <th className="px-3 font-medium">价格（未知显示 Unknown）</th>
                  <th className="px-3 font-medium">已验证能力</th>
                  <th className="px-4 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line">
                {sliced.items.map((m) => {
                  const entries = m.providerEntries ?? [];
                  const primaryEntry = entries[0];
                  const firstProv = s.providers.find((p) => m.providers.includes(p.id));
                  const caps = primaryEntry?.capabilities;
                  const verifiedCaps = caps?.verified
                    ? ([
                        caps.streaming && "streaming",
                        caps.toolCalling && "tools",
                        caps.reasoning && "reasoning",
                        caps.vision && "vision",
                      ].filter(Boolean) as string[])
                    : [];

                  return (
                    <tr key={m.id} className="hover:bg-hover">
                      <td className="px-4 py-2.5 align-top font-mono text-[11.5px]">{m.id}</td>
                      <td className="px-3 py-2.5 align-top">
                        <div className="font-medium text-fg">{m.label}</div>
                        <div className="mt-0.5 flex flex-wrap gap-1 font-mono text-[10.5px] text-fg-3">
                          {m.alias && <span>@{m.alias}</span>}
                          {m.apiFamily && <Chip>{m.apiFamily}</Chip>}
                        </div>
                      </td>
                      <td className="px-3 py-2.5 align-top text-[12px] text-fg-2">
                        {entries.length > 0 ? (
                          <div className="flex flex-col gap-1">
                            {entries.map((e) => (
                              <div
                                key={`${e.providerId}:${e.providerModelId}`}
                                className="flex flex-wrap items-center gap-1.5"
                              >
                                <Chip>
                                  {s.providers.find((p) => p.id === e.providerId)?.name ??
                                    e.providerId}
                                </Chip>
                                {e.providerModelId !== m.id && (
                                  <span className="font-mono text-[11px] text-fg-3">
                                    → {e.providerModelId}
                                  </span>
                                )}
                              </div>
                            ))}
                          </div>
                        ) : (
                          m.providers
                            .map((pid) => s.providers.find((p) => p.id === pid)?.name ?? pid)
                            .join("、") || "—"
                        )}
                      </td>
                      <td className="px-3 py-2.5 align-top text-fg-2 tabular">
                        {primaryEntry?.contextWindow
                          ? `${Math.round(primaryEntry.contextWindow / 1000)}K`
                          : formatContextLabel(m.context)}
                      </td>
                      <td className="px-3 py-2.5 align-top text-[11.5px] text-fg-3 tabular">
                        {entries.length > 0 ? (
                          <div className="flex flex-col gap-1">
                            {entries.map((e) => (
                              <div key={`${e.providerId}-price`}>
                                {formatEntryPrice(
                                  e,
                                  s.providers.find((p) => p.id === e.providerId),
                                )}
                              </div>
                            ))}
                          </div>
                        ) : (
                          formatProviderPrice(firstProv?.price)
                        )}
                      </td>
                      <td className="px-3 py-2.5 align-top">
                        {verifiedCaps.length > 0 ? (
                          <div className="flex flex-wrap gap-1">
                            {verifiedCaps.map((c) => (
                              <Chip key={c}>{c}</Chip>
                            ))}
                          </div>
                        ) : (
                          <span className="text-[11px] text-fg-3">Unknown</span>
                        )}
                      </td>
                      <td className="px-4 py-2.5 align-top text-right">
                        <div className="inline-flex items-center gap-2">
                          <Switch
                            size="sm"
                            checked={m.enabled}
                            onChange={(v) => s.updateModel(m.id, { enabled: v })}
                            label={`启用 ${m.id}`}
                          />
                          <Button
                            size="xs"
                            variant="ghost"
                            className="text-err"
                            onClick={() => s.removeModel(m.id)}
                          >
                            <Trash2 className="size-3" />
                          </Button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          {sliced.totalPages > 1 && (
            <div className="flex items-center justify-between border-t border-line px-4 py-2 text-[11.5px] text-fg-3">
              <span>
                第 {sliced.startIndex}–{sliced.endIndex} 条 / 共 {sliced.totalItems} 条
              </span>
              <div className="flex gap-1.5">
                <Button size="xs" disabled={sliced.page <= 1} onClick={() => setPage((p) => p - 1)}>
                  上一页
                </Button>
                <Button
                  size="xs"
                  disabled={sliced.page >= sliced.totalPages}
                  onClick={() => setPage((p) => p + 1)}
                >
                  下一页
                </Button>
              </div>
            </div>
          )}
        </SectionCard>
      )}

      <AddModelSheet open={addingModel} onOpenChange={setAddingModel} />
    </div>
  );
}

function AddModelSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [modelId, setModelId] = React.useState("");
  const [label, setLabel] = React.useState("");
  const [providerId, setProviderId] = React.useState(s.providers[0]?.id ?? "");
  const [providerModelId, setProviderModelId] = React.useState("");
  const [contextWindow, setContextWindow] = React.useState("");
  const [priceIn, setPriceIn] = React.useState("");
  const [priceOut, setPriceOut] = React.useState("");
  const [verifiedCaps, setVerifiedCaps] = React.useState(false);

  React.useEffect(() => {
    if (!providerId && s.providers[0]?.id) {
      setProviderId(s.providers[0].id);
    }
  }, [providerId, s.providers]);

  const submit = async () => {
    const id = modelId.trim();
    if (!id || !providerId) return;
    const ctxNum = Number(contextWindow);
    const inNum = Number(priceIn);
    const outNum = Number(priceOut);
    const hasPrice = priceIn.trim() !== "" && priceOut.trim() !== "" && Number.isFinite(inNum) && Number.isFinite(outNum);
    const model: Model = {
      id,
      label: label.trim() || id,
      context: Number.isFinite(ctxNum) && ctxNum > 0 ? `${Math.round(ctxNum / 1000)}K` : "Unknown",
      providers: [providerId],
      enabled: true,
      providerEntries: [
        {
          providerId,
          providerModelId: providerModelId.trim() || id,
          contextWindow: Number.isFinite(ctxNum) && ctxNum > 0 ? ctxNum : undefined,
          priceInPer1m: hasPrice ? inNum : undefined,
          priceOutPer1m: hasPrice ? outNum : undefined,
          priceSource: hasPrice ? "manual" : undefined,
          priceVerified: hasPrice ? true : undefined,
          capabilities: verifiedCaps
            ? { streaming: true, toolCalling: true, verified: true, source: "manual" }
            : undefined,
          enabled: true,
        },
      ],
    };
    const ok = await s.upsertModel(model);
    if (ok) {
      setModelId("");
      setLabel("");
      setProviderModelId("");
      setContextWindow("");
      setPriceIn("");
      setPriceOut("");
      setVerifiedCaps(false);
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="添加 / 绑定模型"
      description="支持将同一逻辑模型 ID 绑定到多个 Provider；未填写的价格与能力保持 Unknown，绝不伪造。"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={!modelId.trim() || !providerId}
            onClick={() => void submit()}
          >
            保存绑定
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[110px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">逻辑模型 ID</label>
        <Input
          value={modelId}
          onChange={(e) => setModelId(e.target.value)}
          placeholder="gpt-4o / claude-sonnet-4"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">展示名称</label>
        <Input
          value={label}
          onChange={(e) => setLabel(e.target.value)}
          placeholder="可选，默认同 ID"
          className="h-7"
        />
        <label className="text-right text-fg-2">所属 Provider</label>
        <Select
          value={providerId}
          onChange={setProviderId}
          options={s.providers.map((p) => ({ value: p.id, label: p.name }))}
          className="w-[240px]"
        />
        <label className="text-right text-fg-2">上游模型 ID</label>
        <Input
          value={providerModelId}
          onChange={(e) => setProviderModelId(e.target.value)}
          placeholder="可选，默认同逻辑 ID"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">上下文窗口</label>
        <Input
          value={contextWindow}
          onChange={(e) => setContextWindow(e.target.value)}
          placeholder="如 128000（留空则 Unknown）"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">输入价格 $/1M</label>
        <Input
          value={priceIn}
          onChange={(e) => setPriceIn(e.target.value)}
          placeholder="留空则 Unknown"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">输出价格 $/1M</label>
        <Input
          value={priceOut}
          onChange={(e) => setPriceOut(e.target.value)}
          placeholder="留空则 Unknown"
          className="h-7 font-mono"
        />
        <span className="text-right text-fg-2">能力确认</span>
        <label className="flex items-center gap-2 text-[12px] text-fg-2">
          <Switch
            size="sm"
            checked={verifiedCaps}
            onChange={setVerifiedCaps}
            label="人工确认支持 streaming 与 toolCall"
          />
          确认支持 streaming + tools
        </label>
      </div>
    </Sheet>
  );
}

const subStatusLabel: Record<SubscriptionAccount["authStatus"], string> = {
  pending: "待授权",
  active: "已授权",
  expiring: "即将过期",
  expired: "已过期",
  reauth_required: "需重新授权",
  error: "异常",
};

const subStatusTone = (
  st: SubscriptionAccount["authStatus"],
): "emerald" | "amber" | "red" | "zinc" => {
  if (st === "active") return "emerald";
  if (st === "expiring" || st === "pending") return "amber";
  if (st === "expired" || st === "reauth_required" || st === "error") return "red";
  return "zinc";
};

function SubscriptionsTab() {
  const s = useQio();
  const [adding, setAdding] = React.useState(false);
  const [authChallenge, setAuthChallenge] = React.useState<DeviceAuthStartResponse | null>(null);
  const [authCode, setAuthCode] = React.useState("");
  const [busyId, setBusyId] = React.useState<string | null>(null);

  const startAuth = async (acc: SubscriptionAccount) => {
    setBusyId(acc.id);
    const resp = await s.startSubscriptionAuth(acc.id);
    setBusyId(null);
    if (resp) {
      setAuthChallenge(resp);
      setAuthCode("");
    }
  };

  const completeAuth = async () => {
    if (!authChallenge) return;
    setBusyId(authChallenge.accountId);
    const ok = await s.completeSubscriptionAuth(authChallenge.accountId, {
      state: authChallenge.state,
      code: authChallenge.authMethod === "oauth_pkce" ? authCode.trim() : undefined,
    });
    setBusyId(null);
    if (ok) {
      setAuthChallenge(null);
      setAuthCode("");
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line bg-surface px-4 py-3 text-[12px]">
        <div className="flex items-start gap-2.5">
          <ShieldCheck className="mt-0.5 size-4 shrink-0 text-ok" />
          <div>
            <div className="font-medium text-fg">
              仅支持官方 OAuth 2.0 PKCE / RFC 8628 Device Auth 接入
            </div>
            <div className="text-fg-3">
              Token 仅加密存储于 Keychain 独立命名空间 QioQio.SubscriptionTokens；官方接口不返回额度时一律诚实显示 Unknown。
            </div>
          </div>
        </div>
        <Button size="sm" variant="primary" onClick={() => setAdding(true)}>
          <Plus className="size-3" /> 添加订阅账号
        </Button>
      </div>

      {authChallenge && (
        <SectionCard
          title={`完成官方授权 · ${authChallenge.accountId}`}
          subtitle={
            authChallenge.authMethod === "oauth_pkce"
              ? "OAuth 2.0 PKCE 流程（请完成浏览器登录并回填授权码）"
              : "RFC 8628 Device Authorization 流程"
          }
          action={
            <Button size="xs" onClick={() => setAuthChallenge(null)}>
              关闭
            </Button>
          }
        >
          <div className="flex flex-col gap-3 p-4 text-[12.5px]">
            {authChallenge.authorizeUrl && (
              <div className="flex flex-wrap items-center gap-2">
                <a
                  href={authChallenge.authorizeUrl}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex items-center gap-1 rounded-lg bg-accent-soft px-3 py-1.5 font-medium text-fg hover:underline"
                >
                  打开官方授权页 <ExternalLink className="size-3.5" />
                </a>
                <span className="font-mono text-[11px] text-fg-3">state: {authChallenge.state}</span>
              </div>
            )}
            {authChallenge.verificationUri && (
              <div className="flex flex-wrap items-center gap-3 rounded-lg border border-line p-3">
                <div>
                  <div className="text-[11px] text-fg-3">验证地址</div>
                  <a
                    href={authChallenge.verificationUri}
                    target="_blank"
                    rel="noreferrer"
                    className="font-mono text-[12px] text-fg underline"
                  >
                    {authChallenge.verificationUri}
                  </a>
                </div>
                {authChallenge.userCode && (
                  <div className="ml-auto rounded bg-hover px-3 py-1 font-mono text-[15px] font-semibold tracking-wider">
                    {authChallenge.userCode}
                  </div>
                )}
              </div>
            )}
            <div className="flex flex-wrap items-center gap-2">
              {authChallenge.authMethod === "oauth_pkce" && (
                <Input
                  value={authCode}
                  onChange={(e) => setAuthCode(e.target.value)}
                  placeholder="粘贴回调授权码 (code)"
                  className="h-7.5 min-w-[240px] flex-1 font-mono"
                />
              )}
              <Button
                size="sm"
                variant="primary"
                disabled={
                  busyId === authChallenge.accountId ||
                  (authChallenge.authMethod === "oauth_pkce" && !authCode.trim())
                }
                onClick={() => void completeAuth()}
              >
                {busyId === authChallenge.accountId ? <Spinner /> : null} 提交兑换 Token
              </Button>
            </div>
          </div>
        </SectionCard>
      )}

      {s.subscriptions.length === 0 ? (
        <EmptyState
          icon={<UserCheck className="size-5" />}
          title="暂无官方订阅账号"
          description="点击「添加订阅账号」配置官方 OAuth PKCE 或 Device Auth 参数，并在浏览器完成授权绑定。"
        />
      ) : (
        <div className="grid gap-3 md:grid-cols-2">
          {s.subscriptions.map((acc) => {
            const quotaLabel =
              acc.quota?.known && acc.quota.remaining != null && acc.quota.limit != null
                ? `${acc.quota.remaining} / ${acc.quota.limit} ${acc.quota.unit ?? ""}`
                : "Unknown";
            return (
              <SectionCard
                key={acc.id}
                title={acc.label}
                subtitle={`${acc.providerId} · ${acc.authMethod}${acc.planType ? ` · ${acc.planType}` : ""}`}
                action={
                  <StatusIndicator
                    tone={subStatusTone(acc.authStatus)}
                    label={subStatusLabel[acc.authStatus]}
                  />
                }
              >
                <div className="flex flex-col gap-2.5 p-4 text-[12px]">
                  <div className="flex flex-wrap items-center gap-2">
                    <Chip>{acc.tokenStored ? "Keychain 已存 Token" : "未存 Token"}</Chip>
                    <Chip>额度：{quotaLabel}</Chip>
                    {acc.quota?.source && <Chip>额度来源：{acc.quota.source}</Chip>}
                    {acc.accountIdentity && <Chip>{acc.accountIdentity}</Chip>}
                  </div>
                  {acc.expiresAt != null && (
                    <div className="text-fg-3">
                      过期时间：{new Date(acc.expiresAt * 1000).toLocaleString()}
                    </div>
                  )}
                  {acc.lastError && (
                    <div className="rounded bg-err-soft px-2 py-1 font-mono text-[11px] text-err">
                      {acc.lastError}
                    </div>
                  )}
                  <div className="mt-1 flex flex-wrap items-center gap-2">
                    <Button
                      size="xs"
                      variant="primary"
                      disabled={busyId === acc.id}
                      onClick={() => void startAuth(acc)}
                    >
                      {acc.authStatus === "reauth_required" || acc.authStatus === "expired"
                        ? "重新官方授权"
                        : "发起官方授权"}
                    </Button>
                    <Button
                      size="xs"
                      disabled={busyId === acc.id || !acc.oauthTokenUrl}
                      onClick={async () => {
                        setBusyId(acc.id);
                        await s.refreshSubscription(acc.id);
                        setBusyId(null);
                      }}
                    >
                      <RefreshCw className="size-3" /> 刷新 Token
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      className="ml-auto text-err"
                      onClick={() => s.removeSubscription(acc.id)}
                    >
                      <Trash2 className="size-3" /> 删除
                    </Button>
                  </div>
                </div>
              </SectionCard>
            );
          })}
        </div>
      )}

      <AddSubscriptionSheet open={adding} onOpenChange={setAdding} />
    </div>
  );
}

function AddSubscriptionSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [providerId, setProviderId] = React.useState(s.providers[0]?.id ?? "openai");
  const [label, setLabel] = React.useState("");
  const [authMethod, setAuthMethod] = React.useState<SubscriptionAuthMethod>("oauth_pkce");
  const [authorizeUrl, setAuthorizeUrl] = React.useState("");
  const [deviceAuthUrl, setDeviceAuthUrl] = React.useState("");
  const [tokenUrl, setTokenUrl] = React.useState("");
  const [clientId, setClientId] = React.useState("");

  const submit = async () => {
    const created = await s.addSubscription({
      providerId: providerId.trim() || "openai",
      label: label.trim(),
      authMethod,
      oauthAuthorizeUrl: authMethod === "oauth_pkce" ? authorizeUrl.trim() || undefined : undefined,
      deviceAuthUrl: authMethod === "device_auth" ? deviceAuthUrl.trim() || undefined : undefined,
      oauthTokenUrl: tokenUrl.trim() || undefined,
      clientId: clientId.trim() || undefined,
    });
    if (created) {
      setLabel("");
      setAuthorizeUrl("");
      setDeviceAuthUrl("");
      setTokenUrl("");
      setClientId("");
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="新增官方订阅账号"
      description="仅配置官方公开或服务条款允许的 OAuth 2.0 PKCE 或 RFC 8628 Device Auth 端点。"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!label.trim()} onClick={() => void submit()}>
            创建账号
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[118px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">账号标签</label>
        <Input
          value={label}
          onChange={(e) => setLabel(e.target.value)}
          placeholder="如 Codex Work / Claude Team"
          className="h-7"
        />
        <label className="text-right text-fg-2">关联 Provider ID</label>
        <Input
          value={providerId}
          onChange={(e) => setProviderId(e.target.value)}
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">官方认证模式</label>
        <Select
          value={authMethod}
          onChange={(v) => setAuthMethod(v as SubscriptionAuthMethod)}
          options={[
            { value: "oauth_pkce", label: "OAuth 2.0 PKCE" },
            { value: "device_auth", label: "RFC 8628 Device Auth" },
          ]}
          className="w-[220px]"
        />
        {authMethod === "oauth_pkce" ? (
          <>
            <label className="text-right text-fg-2">Authorize URL</label>
            <Input
              value={authorizeUrl}
              onChange={(e) => setAuthorizeUrl(e.target.value)}
              placeholder="https://.../oauth/authorize"
              className="h-7 font-mono"
            />
          </>
        ) : (
          <>
            <label className="text-right text-fg-2">Device Auth URL</label>
            <Input
              value={deviceAuthUrl}
              onChange={(e) => setDeviceAuthUrl(e.target.value)}
              placeholder="https://.../oauth/device/code"
              className="h-7 font-mono"
            />
          </>
        )}
        <label className="text-right text-fg-2">Token URL</label>
        <Input
          value={tokenUrl}
          onChange={(e) => setTokenUrl(e.target.value)}
          placeholder="https://.../oauth/token"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">Client ID</label>
        <Input
          value={clientId}
          onChange={(e) => setClientId(e.target.value)}
          placeholder="官方应用 Client ID"
          className="h-7 font-mono"
        />
      </div>
    </Sheet>
  );
}

function BatchImportSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [format, setFormat] = React.useState<ImportFormatId>("auto");
  const [raw, setRaw] = React.useState("");
  const [fileName, setFileName] = React.useState("pasted-config.json");
  const [busy, setBusy] = React.useState(false);

  const parsed = React.useMemo(
    () => (raw.trim() ? parseProviderImportText(raw, format, fileName) : null),
    [raw, format, fileName],
  );

  const onFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setFileName(file.name);
    setRaw(await file.text());
  };

  const commitImport = async (items: ParsedProviderCandidate[]) => {
    setBusy(true);
    let okCount = 0;
    for (const item of items) {
      const payload = candidateToProviderPayload(item);
      const created = await s.addProvider(payload);
      if (created) {
        okCount += 1;
        if (item.apiKey) await s.setProviderKey(payload.id, item.apiKey);
      }
    }
    setBusy(false);
    if (okCount > 0) {
      setRaw("");
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="批量导入 Provider JSON"
      description="仅在本地解析你显式上传或粘贴的配置文件；不会自动扫描第三方应用私密目录，API Key 仅提交至 Keychain。"
      className="w-[min(620px,calc(100%-32px))]"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={busy || !parsed?.ok}
            onClick={() => parsed?.ok && void commitImport(parsed.items)}
          >
            {busy ? <Spinner /> : null} 提交导入（{parsed?.ok ? parsed.items.length : 0}）
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <div className="flex flex-wrap items-center gap-2">
          <Select
            ariaLabel="导入格式"
            value={format}
            onChange={(v) => setFormat(v as ImportFormatId)}
            options={[
              { value: "auto", label: "自动识别格式" },
              ...PROVIDER_IMPORT_FORMATS.map((f) => ({ value: f.id, label: f.label })),
            ]}
            className="w-[180px]"
          />
          <label className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-line-strong px-2.5 py-1 text-[12px] hover:bg-hover">
            <Upload className="size-3.5" /> 选择 JSON 文件
            <input type="file" accept=".json" className="hidden" onChange={(e) => void onFile(e)} />
          </label>
        </div>
        <textarea
          value={raw}
          onChange={(e) => setRaw(e.target.value)}
          rows={8}
          placeholder="粘贴 CPA / sub2api / Codex auth.json / Provider JSON 内容…"
          className="w-full rounded-lg border border-line-strong bg-surface p-2.5 font-mono text-[11.5px] focus:border-accent focus:outline-none"
        />
        {parsed && !parsed.ok && <div className="text-err">{parsed.error}</div>}
        {parsed?.ok && (
          <div className="rounded-lg border border-line p-2.5">
            <div className="mb-1.5 font-medium">
              识别格式：{parsed.format} · 预览 {parsed.items.length} 项（密钥已脱敏）：
            </div>
            <ul className="space-y-1">
              {parsed.items.map((item) => (
                <li key={item.tempId} className="flex items-center justify-between gap-2 text-[11.5px]">
                  <span className="font-medium">{item.name}</span>
                  <span className="font-mono text-fg-3">
                    {item.protocol} · {item.baseUrl} · {item.apiKeyMasked}
                  </span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </Sheet>
  );
}

const PRESETS: { id: string; name: string; baseUrl: string; protocol: Protocol }[] = [
  {
    id: "openai",
    name: "OpenAI",
    baseUrl: "https://api.openai.com/v1",
    protocol: "openai-responses",
  },
  {
    id: "anthropic",
    name: "Anthropic",
    baseUrl: "https://api.anthropic.com",
    protocol: "anthropic",
  },
  {
    id: "groq",
    name: "Groq (OpenAI Compat)",
    baseUrl: "https://api.groq.com/openai/v1",
    protocol: "openai-compat",
  },
  { id: "custom", name: "自定义（OpenAI 兼容）", baseUrl: "https://", protocol: "openai-compat" },
];

function AddProvider({
  open,
  onOpenChange,
  onAdded,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  onAdded: (id: string) => void;
}) {
  const s = useQio();
  const [preset, setPreset] = React.useState("openai");
  const [name, setName] = React.useState("");
  const [url, setUrl] = React.useState("");
  const [protocol, setProtocol] = React.useState<Protocol>("openai-responses");
  const [key, setKey] = React.useState("");
  React.useEffect(() => {
    const p = PRESETS.find((x) => x.id === preset)!;
    setName(p.id === "custom" ? "" : p.name);
    setUrl(p.baseUrl);
    setProtocol(p.protocol);
  }, [preset, open]);
  const add = async () => {
    const id =
      (name || "custom").toLowerCase().replace(/[^a-z0-9]+/g, "-") +
      "-" +
      Date.now().toString(36).slice(-3);
    const created = await s.addProvider({
      id,
      name: name || "自定义",
      baseUrl: url,
      protocol,
      hosts: [url.replace(/^https?:\/\//, "").split("/")[0]],
      keyStored: false,
      enabled: true,
      health: "unknown",
      p50: 0,
      errRate: 0,
      latency: [],
      lastCheckAt: 0,
      price: [0, 0],
    });
    if (!created) return;
    if (key) await s.setProviderKey(id, key);
    onAdded(id);
    onOpenChange(false);
    setKey("");
  };
  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="添加 Provider"
      description="API Key 只保存在 macOS 钥匙串中；导出配置时不包含密钥。"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!url || url === "https://"} onClick={() => void add()}>
            添加
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[76px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">模板</label>
        <Select
          value={preset}
          onChange={setPreset}
          options={PRESETS.map((p) => ({ value: p.id, label: p.name }))}
          size="md"
          className="w-[220px]"
        />
        <label className="text-right text-fg-2">名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">Base URL</label>
        <Input value={url} onChange={(e) => setUrl(e.target.value)} className="h-7 font-mono" />
        <label className="text-right text-fg-2">协议</label>
        <Select
          value={protocol}
          onChange={(v) => setProtocol(v as Protocol)}
          options={protocolOptions}
          size="md"
          className="w-[220px]"
        />
        <label className="text-right text-fg-2">API Key</label>
        <Input
          type="password"
          value={key}
          onChange={(e) => setKey(e.target.value)}
          placeholder="sk-…"
          className="h-7 font-mono"
        />
      </div>
    </Sheet>
  );
}
