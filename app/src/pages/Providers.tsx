import * as React from "react";
import {
  Check,
  CheckCircle2,
  Cpu,
  ExternalLink,
  KeyRound,
  MoreHorizontal,
  Pencil,
  Plus,
  Radar,
  RefreshCw,
  Server,
  Trash2,
  Upload,
  UserCheck,
  XCircle,
  Zap,
} from "lucide-react";
import type {
  LocalProviderCandidate,
  LocalProviderSourceCategory,
} from "@/lib/api/schema";
import type {
  DeviceAuthStartResponse,
  Model,
  Provider,
  SubscriptionAccount,
  SubscriptionAdapterDescriptor,
  SubscriptionAuthMethod,
} from "@/data/types";
import { useQio } from "@/store/useQio";
import { DEMO_MODE } from "@/lib/demo/demoMode";
import { PROTOCOL_LABEL } from "@/lib/routing";
import { ago, ms } from "@/lib/format";
import {
  buildDefaultAdapterConfig,
  filterNonSecretConfig,
  formatQuotaWindowSummary,
  formatSubscriptionTimestamp,
  formatTopLevelQuotaSummary,
  SUBSCRIPTION_STATUS_META,
} from "@/core/subscriptionFormatting";
import {
  filterModels,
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
import { ModelGlyph, ProviderGlyph, SubscriptionGlyph } from "@/components/ui/BrandIcons";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Spinner, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { DropdownMenu } from "@/components/ui/menu";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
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

const protocolOptions = Object.entries(PROTOCOL_LABEL)
  .filter(([value]) => value !== "custom-web")
  .map(([value, label]) => ({ value, label }));

export function Providers() {
  const s = useQio();
  const tab = s.providersTab;
  const [modelProviderFilter, setModelProviderFilter] = React.useState("all");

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
      </div>

      <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <div key={tab} className="qio-anim-view mx-auto max-w-[1360px]">
          {tab === "providers" && (
            <ProvidersTab
              onViewModels={(pid) => {
                setModelProviderFilter(pid);
                s.setProvidersTab("models");
              }}
            />
          )}
          {tab === "models" && (
            <ModelsTab
              providerFilter={modelProviderFilter}
              onProviderFilterChange={setModelProviderFilter}
            />
          )}
          {tab === "subscriptions" && <SubscriptionsTab />}
        </div>
      </div>
    </div>
  );
}

function ProvidersTab({ onViewModels }: { onViewModels: (providerId: string) => void }) {
  const s = useQio();
  const [selectedId, setSelectedId] = React.useState<string | undefined>(
    s.focusProviderId ?? s.providers[0]?.id,
  );
  const [search, setSearch] = React.useState("");
  const [healthFilter, setHealthFilter] = React.useState<
    "all" | "ok" | "down" | "degraded" | "unknown" | "disabled"
  >("all");
  const [adding, setAdding] = React.useState(false);
  const [importing, setImporting] = React.useState(false);
  const [scanning, setScanning] = React.useState(false);

  React.useEffect(() => {
    if (!s.focusProviderId) return;
    if (s.providers.some((p) => p.id === s.focusProviderId)) {
      setSelectedId(s.focusProviderId);
      s.setFocusProvider(null);
    }
  }, [s.focusProviderId, s.providers, s]);

  const filteredProviders = React.useMemo(() => {
    const q = search.trim().toLowerCase();
    return s.providers.filter((x) => {
      if (healthFilter === "disabled" && x.enabled) return false;
      if (healthFilter !== "all" && healthFilter !== "disabled" && x.health !== healthFilter) {
        return false;
      }
      if (!q) return true;
      return `${x.name} ${x.id} ${x.baseUrl} ${x.protocol}`.toLowerCase().includes(q);
    });
  }, [s.providers, search, healthFilter]);

  const selected =
    filteredProviders.find((x) => x.id === selectedId) ??
    filteredProviders[0] ??
    s.providers.find((x) => x.id === selectedId);
  const offline = s.connection !== "open";

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex flex-wrap items-center gap-2">
          <SearchInput
            value={search}
            onChange={setSearch}
            placeholder="搜索 Provider 名称、ID 或 URL"
            className="w-[220px]"
          />
          <Select
            ariaLabel="按健康状态筛选 Provider"
            value={healthFilter}
            onChange={(v) => setHealthFilter(v as typeof healthFilter)}
            options={[
              { value: "all", label: `全部状态 · ${s.providers.length}` },
              { value: "ok", label: "健康" },
              { value: "down", label: "超时 / 离线" },
              { value: "degraded", label: "降级" },
              { value: "unknown", label: "未测试" },
              { value: "disabled", label: "已禁用" },
            ]}
            className="w-[140px]"
          />
        </div>
        <div className="flex items-center gap-2">
          <Button size="sm" onClick={() => setScanning(true)}>
            <Radar className="size-3" /> 自动探测
          </Button>
          <Button size="sm" onClick={() => setImporting(true)}>
            <Upload className="size-3" /> 导入凭据
          </Button>
          <Button size="sm" variant="primary" onClick={() => setAdding(true)}>
            <Plus className="size-3" /> 添加 Provider
          </Button>
        </div>
      </div>

      {offline && s.providers.length === 0 ? (
        <EmptyState
          compact
          icon={<Server className="size-5" />}
          title="后台服务未连接"
          description="连接服务后可管理供应商并保存密钥。"
        />
      ) : s.providers.length === 0 ? (
        <EmptyState
          compact
          icon={<Server className="size-5" />}
          title="暂无 Provider"
          action={
            <div className="flex items-center gap-2">
              <Button size="sm" onClick={() => setScanning(true)}>
                <Radar className="size-3" /> 自动探测
              </Button>
              <Button size="sm" onClick={() => setImporting(true)}>
                导入凭据
              </Button>
              <Button size="sm" variant="primary" onClick={() => setAdding(true)}>
                添加 Provider
              </Button>
            </div>
          }
        />
      ) : (
        <div className="grid gap-4 lg:grid-cols-[320px_1fr]">
          <SectionCard>
            {filteredProviders.length === 0 ? (
              <div className="p-4 text-center text-[12px] text-fg-3">没有匹配的 Provider</div>
            ) : (
              <div className="divide-y divide-line">
                {filteredProviders.map((x) => (
                  <button
                    key={x.id}
                    type="button"
                    onClick={() => setSelectedId(x.id)}
                    className={cn(
                      "flex w-full items-center gap-3 px-4 py-3 text-left transition-colors hover:bg-hover",
                      selected?.id === x.id && "bg-accent-soft",
                      !x.enabled && "opacity-65",
                    )}
                  >
                    <ProviderGlyph
                      name={x.name}
                      baseUrl={x.baseUrl}
                      protocol={x.protocol}
                      size="sm"
                    />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="truncate text-[13px] font-medium text-fg">{x.name}</span>
                        {x.local && <Chip>本机</Chip>}
                        {!x.enabled && <Chip>已禁用</Chip>}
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
            )}
          </SectionCard>

          {selected && <ProviderDetail key={selected.id} p={selected} onViewModels={onViewModels} />}
        </div>
      )}

      <AddProvider open={adding} onOpenChange={setAdding} onAdded={setSelectedId} />
      <BatchImportSheet open={importing} onOpenChange={setImporting} />
      <LocalProviderScanSheet
        open={scanning}
        onOpenChange={setScanning}
        onImported={(firstId) => {
          if (firstId) setSelectedId(firstId);
        }}
      />
    </div>
  );
}

function isValidHttpUrl(raw: string): boolean {
  try {
    const u = new URL(raw.trim());
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

function ProviderDetail({ p, onViewModels }: { p: Provider; onViewModels: (id: string) => void }) {
  const s = useQio();
  const [nameDraft, setNameDraft] = React.useState(p.name);
  const [urlDraft, setUrlDraft] = React.useState(p.baseUrl);
  const [testing, setTesting] = React.useState(false);
  const [discovering, setDiscovering] = React.useState(false);
  const [result, setResult] = React.useState<{
    ok: boolean;
    latency: number;
    detail: string;
  } | null>(null);
  const [keyEdit, setKeyEdit] = React.useState(false);
  const [key, setKey] = React.useState("");
  const [keySaving, setKeySaving] = React.useState(false);

  React.useEffect(() => {
    setNameDraft(p.name);
    setUrlDraft(p.baseUrl);
  }, [p.id, p.name, p.baseUrl]);

  const urlValid = isValidHttpUrl(urlDraft);
  const dirtyMeta = nameDraft.trim() !== p.name || urlDraft.trim() !== p.baseUrl;
  const models = s.models.filter((m) => m.providers.includes(p.id));
  const usedBy = s.rules.filter(
    (r) =>
      r.action.kind === "route" &&
      (r.action.provider === p.id || r.action.fallbackProvider === p.id),
  );

  const saveMeta = () => {
    if (!nameDraft.trim() || !urlValid) return;
    let hosts = p.hosts;
    try {
      const h = new URL(urlDraft.trim()).host;
      if (h) hosts = [h];
    } catch {
      /* urlValid checked above */
    }
    s.updateProvider(p.id, { name: nameDraft.trim(), baseUrl: urlDraft.trim(), hosts });
    s.toast({ tone: "ok", title: `已保存 Provider「${nameDraft.trim()}」配置` });
  };

  return (
    <SectionCard
      title={
        <>
          <ProviderGlyph name={p.name} baseUrl={p.baseUrl} protocol={p.protocol} size="sm" />
          <span className="truncate">{p.name}</span>
        </>
      }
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
            disabled={testing || discovering}
            onClick={async () => {
              setTesting(true);
              setResult(null);
              const r = await s.testProvider(p.id);
              setResult(r);
              setTesting(false);
            }}
          >
            {testing ? <Spinner /> : <Zap className="size-3" />} 探测连通性
          </Button>
          <Button
            size="sm"
            disabled={discovering || testing}
            onClick={async () => {
              setDiscovering(true);
              await s.discoverProviderModels(p.id);
              setDiscovering(false);
            }}
          >
            {discovering ? <Spinner /> : <RefreshCw className="size-3" />} 发现模型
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
          <label className="text-fg-2">显示名称</label>
          <Input
            value={nameDraft}
            onChange={(e) => setNameDraft(e.target.value)}
            className="h-7.5"
          />
          <label className="text-fg-2">Endpoint URL</label>
          <div className="flex flex-col gap-1">
            <div className="flex items-center gap-2">
              <Input
                value={urlDraft}
                onChange={(e) => setUrlDraft(e.target.value)}
                className="h-7.5 flex-1 font-mono"
              />
              {dirtyMeta && (
                <>
                  <Button
                    size="xs"
                    variant="primary"
                    disabled={!nameDraft.trim() || !urlValid}
                    onClick={saveMeta}
                  >
                    保存更改
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => {
                      setNameDraft(p.name);
                      setUrlDraft(p.baseUrl);
                    }}
                  >
                    重置
                  </Button>
                </>
              )}
            </div>
            {!urlValid && (
              <span className="text-[11px] text-err">请输入有效的 http:// 或 https:// 地址</span>
            )}
          </div>
          <label className="text-fg-2">协议族</label>
          <Select
            value={p.protocol}
            onChange={(v) => s.updateProvider(p.id, { protocol: v as Provider["protocol"] })}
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
          <span className="text-fg-2">状态</span>
          <div className="flex flex-wrap items-center gap-3 text-[12px]">
            <StatusIndicator tone={healthTone(p)} label={healthLabel(p)} />
            <span className="text-fg-3">
              最近检查：{p.lastCheckAt ? ago(p.lastCheckAt, s.now) : "未探测"}
            </span>
            <span className="text-fg-3">引用规则：{usedBy.length} 条</span>
            <button
              type="button"
              onClick={() => onViewModels(p.id)}
              className="text-accent-fg hover:underline"
            >
              关联模型 ({models.length}) →
            </button>
          </div>
          {p.lastError && (
            <>
              <span className="text-fg-2">最近错误</span>
              <span className="rounded bg-err-soft px-2 py-1 font-mono text-[11.5px] text-err">
                {p.lastError}
              </span>
            </>
          )}
        </div>
        {(p.authType || p.configSource || (p.discoveredModels && p.discoveredModels.length > 0)) && (
          <div className="mt-4 border-t border-line pt-3">
            <DisclosureSection
              variant="plain"
              title="更多信息"
              summary={
                p.discoveredModels && p.discoveredModels.length > 0
                  ? `${p.discoveredModels.length} 个已发现模型`
                  : undefined
              }
            >
              <div className="grid grid-cols-[96px_1fr] gap-y-2 text-[12px]">
                {p.authType && (
                  <>
                    <span className="text-fg-2">认证方式</span>
                    <span className="font-mono text-fg-2">{p.authType}</span>
                  </>
                )}
                {p.configSource && (
                  <>
                    <span className="text-fg-2">配置来源</span>
                    <span className="font-mono text-fg-2">{p.configSource}</span>
                  </>
                )}
                {p.discoveredModels && p.discoveredModels.length > 0 && (
                  <>
                    <span className="self-start pt-0.5 text-fg-2">已发现模型</span>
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
            </DisclosureSection>
          </div>
        )}
      </div>
    </SectionCard>
  );
}

function ModelsTab({
  providerFilter,
  onProviderFilterChange,
}: {
  providerFilter: string;
  onProviderFilterChange: (pid: string) => void;
}) {
  const s = useQio();
  const [search, setSearch] = React.useState("");
  const [onlyEnabled, setOnlyEnabled] = React.useState(false);
  const [sortBy, setSortBy] = React.useState<"id" | "label" | "providers">("id");
  const [page, setPage] = React.useState(1);
  const [modelSheetOpen, setModelSheetOpen] = React.useState(false);
  const [editingModel, setEditingModel] = React.useState<Model | null>(null);

  const filtered = React.useMemo(() => {
    const base = filterModels(s.models, s.providers, {
      search,
      providerId: providerFilter,
      onlyEnabled,
    });
    return [...base].sort((a, b) => {
      if (sortBy === "label") return a.label.localeCompare(b.label);
      if (sortBy === "providers") return b.providers.length - a.providers.length;
      return a.id.localeCompare(b.id);
    });
  }, [s.models, s.providers, search, providerFilter, onlyEnabled, sortBy]);
  const sliced = React.useMemo(() => paginateItems(filtered, page, 25), [filtered, page]);

  React.useEffect(() => {
    setPage(1);
  }, [search, providerFilter, onlyEnabled, sortBy]);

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
          className="w-[220px]"
        />
        <Select
          ariaLabel="筛选 Provider"
          value={providerFilter}
          onChange={onProviderFilterChange}
          options={[
            { value: "all", label: "全部 Provider" },
            ...s.providers.map((p) => ({ value: p.id, label: p.name })),
          ]}
          className="w-[155px]"
        />
        <Select
          ariaLabel="模型排序"
          value={sortBy}
          onChange={(v) => setSortBy(v as typeof sortBy)}
          options={[
            { value: "id", label: "按模型 ID" },
            { value: "label", label: "按展示名称" },
            { value: "providers", label: "按绑定数降序" },
          ]}
          className="w-[125px]"
        />
        <label className="flex items-center gap-1.5 text-[12px] text-fg-2">
          <Switch size="sm" checked={onlyEnabled} onChange={setOnlyEnabled} label="仅显示已启用" />
          仅已启用
        </label>
        <span className="ml-auto text-[11.5px] text-fg-3 tabular">{filtered.length} 个模型</span>
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setEditingModel(null);
            setModelSheetOpen(true);
          }}
        >
          <Plus className="size-3" /> 添加模型
        </Button>
      </div>

      {sliced.items.length === 0 ? (
        <EmptyState
          compact
          icon={<Cpu className="size-5" />}
          title="暂无模型"
          description="可先为供应商探测并发现模型，或手动添加。"
        />
      ) : (
        <SectionCard>
          <div className="overflow-x-auto">
            <table className="w-full min-w-[680px] text-[12.5px]">
              <thead>
                <tr className="h-8 border-b border-line text-left text-[11px] text-fg-3">
                  <th className="px-4 font-medium">模型</th>
                  <th className="px-3 font-medium">Provider</th>
                  <th className="px-3 font-medium">价格</th>
                  <th className="px-3 font-medium">启用</th>
                  <th className="px-4 text-right font-medium">操作</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line">
                {sliced.items.map((m) => {
                  const entries = m.providerEntries ?? [];
                  const firstProv = s.providers.find((p) => m.providers.includes(p.id));
                  return (
                    <tr
                      key={m.id}
                      onClick={() => {
                        setEditingModel(m);
                        setModelSheetOpen(true);
                      }}
                      className="cursor-pointer hover:bg-hover"
                    >
                      <td className="px-4 py-2.5 align-top">
                        <div className="flex items-center gap-2">
                          <ModelGlyph
                            modelId={m.id}
                            providerName={firstProv?.name}
                            providerBaseUrl={firstProv?.baseUrl}
                            size="xs"
                          />
                          <div className="min-w-0">
                            <div className="truncate font-mono text-[12px] font-medium text-fg">
                              {m.id}
                            </div>
                            {(m.label !== m.id || m.alias) && (
                              <div className="truncate text-[11px] text-fg-3">
                                {m.label !== m.id ? m.label : ""}
                                {m.alias ? ` @${m.alias}` : ""}
                              </div>
                            )}
                          </div>
                        </div>
                      </td>
                      <td className="px-3 py-2.5 align-top text-[12px] text-fg-2">
                        {entries.length > 0 ? (
                          <div className="flex flex-wrap items-center gap-1.5">
                            {entries.map((e) => {
                              const prov = s.providers.find((p) => p.id === e.providerId);
                              return (
                                <span
                                  key={`${e.providerId}:${e.providerModelId}`}
                                  className="inline-flex items-center gap-1 rounded border border-line bg-surface px-1.5 py-0.5 text-[11.5px]"
                                >
                                  <ProviderGlyph
                                    name={prov?.name ?? e.providerId}
                                    baseUrl={prov?.baseUrl}
                                    protocol={prov?.protocol}
                                    size="xs"
                                  />
                                  <span>{prov?.name ?? e.providerId}</span>
                                </span>
                              );
                            })}
                          </div>
                        ) : (
                          m.providers
                            .map((pid) => s.providers.find((p) => p.id === pid)?.name ?? pid)
                            .join("、") || "—"
                        )}
                      </td>
                      <td className="px-3 py-2.5 align-top text-[11.5px] text-fg-3 tabular">
                        {entries.length > 0 ? (
                          <div className="flex flex-col gap-0.5">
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
                      <td
                        className="px-3 py-2.5 align-top"
                        onClick={(ev) => ev.stopPropagation()}
                      >
                        <Switch
                          size="sm"
                          checked={m.enabled}
                          onChange={(v) => s.updateModel(m.id, { enabled: v })}
                          label={`启用 ${m.id}`}
                        />
                      </td>
                      <td
                        className="px-4 py-2.5 align-top text-right"
                        onClick={(ev) => ev.stopPropagation()}
                      >
                        <div className="inline-flex items-center gap-1">
                          <Button
                            size="xs"
                            variant="ghost"
                            onClick={() => {
                              setEditingModel(m);
                              setModelSheetOpen(true);
                            }}
                            aria-label={`编辑 ${m.id}`}
                          >
                            <Pencil className="size-3" />
                          </Button>
                          <Button
                            size="xs"
                            variant="ghost"
                            className="text-err"
                            onClick={() => {
                              if (window.confirm(`确认删除模型「${m.id}」？`)) {
                                s.removeModel(m.id);
                              }
                            }}
                            aria-label={`删除 ${m.id}`}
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

      <ModelFormSheet
        open={modelSheetOpen}
        initialModel={editingModel}
        onOpenChange={(v) => {
          setModelSheetOpen(v);
          if (!v) setEditingModel(null);
        }}
      />
    </div>
  );
}

function ModelFormSheet({
  open,
  initialModel,
  onOpenChange,
}: {
  open: boolean;
  initialModel: Model | null;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const isEdit = Boolean(initialModel);
  const [modelId, setModelId] = React.useState("");
  const [label, setLabel] = React.useState("");
  const [alias, setAlias] = React.useState("");
  const [providerId, setProviderId] = React.useState(s.providers[0]?.id ?? "");
  const [providerModelId, setProviderModelId] = React.useState("");
  const [contextWindow, setContextWindow] = React.useState("");
  const [priceIn, setPriceIn] = React.useState("");
  const [priceOut, setPriceOut] = React.useState("");
  const [verifiedCaps, setVerifiedCaps] = React.useState(false);

  React.useEffect(() => {
    if (!open) return;
    if (initialModel) {
      const firstEntry = initialModel.providerEntries?.[0];
      setModelId(initialModel.id);
      setLabel(initialModel.label);
      setAlias(initialModel.alias ?? "");
      setProviderId(firstEntry?.providerId ?? initialModel.providers[0] ?? s.providers[0]?.id ?? "");
      setProviderModelId(firstEntry?.providerModelId ?? "");
      setContextWindow(firstEntry?.contextWindow != null ? String(firstEntry.contextWindow) : "");
      setPriceIn(firstEntry?.priceInPer1m != null ? String(firstEntry.priceInPer1m) : "");
      setPriceOut(firstEntry?.priceOutPer1m != null ? String(firstEntry.priceOutPer1m) : "");
      setVerifiedCaps(Boolean(firstEntry?.capabilities?.verified));
    } else {
      setModelId("");
      setLabel("");
      setAlias("");
      setProviderId(s.providers[0]?.id ?? "");
      setProviderModelId("");
      setContextWindow("");
      setPriceIn("");
      setPriceOut("");
      setVerifiedCaps(false);
    }
  }, [open, initialModel, s.providers]);

  const submit = async () => {
    const id = modelId.trim();
    if (!id || !providerId) return;
    const ctxNum = Number(contextWindow);
    const inNum = Number(priceIn);
    const outNum = Number(priceOut);
    const hasPrice =
      priceIn.trim() !== "" &&
      priceOut.trim() !== "" &&
      Number.isFinite(inNum) &&
      Number.isFinite(outNum);
    const nextEntry = {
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
    };
    const existingEntries = initialModel?.providerEntries ?? [];
    const mergedEntries = existingEntries.some((e) => e.providerId === providerId)
      ? existingEntries.map((e) => (e.providerId === providerId ? nextEntry : e))
      : [...existingEntries, nextEntry];
    const mergedProviders = Array.from(
      new Set([...(initialModel?.providers ?? []), providerId]),
    );
    const model: Model = {
      ...(initialModel ?? {}),
      id,
      label: label.trim() || id,
      alias: alias.trim() || undefined,
      context:
        Number.isFinite(ctxNum) && ctxNum > 0
          ? `${Math.round(ctxNum / 1000)}K`
          : initialModel?.context ?? "Unknown",
      providers: mergedProviders,
      enabled: initialModel?.enabled ?? true,
      providerEntries: mergedEntries,
    };
    const ok = await s.upsertModel(model);
    if (ok) {
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title={isEdit ? `编辑模型 · ${initialModel?.id}` : "添加模型"}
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
            {isEdit ? "保存修改" : "保存"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[110px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">模型 ID</label>
        <Input
          value={modelId}
          disabled={isEdit}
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
          onChange={(nextPid) => {
            setProviderId(nextPid);
            if (initialModel) {
              const matched = initialModel.providerEntries?.find((e) => e.providerId === nextPid);
              setProviderModelId(matched?.providerModelId ?? "");
              setContextWindow(matched?.contextWindow != null ? String(matched.contextWindow) : "");
              setPriceIn(matched?.priceInPer1m != null ? String(matched.priceInPer1m) : "");
              setPriceOut(matched?.priceOutPer1m != null ? String(matched.priceOutPer1m) : "");
              setVerifiedCaps(Boolean(matched?.capabilities?.verified));
            }
          }}
          options={s.providers.map((p) => ({ value: p.id, label: p.name }))}
          className="w-[240px]"
        />
        <label className="text-right text-fg-2">输入价格 $/1M</label>
        <Input
          value={priceIn}
          onChange={(e) => setPriceIn(e.target.value)}
          placeholder="留空显示 Unknown"
          className="h-7 font-mono"
        />
        <label className="text-right text-fg-2">输出价格 $/1M</label>
        <Input
          value={priceOut}
          onChange={(e) => setPriceOut(e.target.value)}
          placeholder="留空显示 Unknown"
          className="h-7 font-mono"
        />
        <div className="col-span-2 border-t border-line pt-3">
          <DisclosureSection variant="plain" title="详情与能力">
            <div className="grid grid-cols-[110px_1fr] items-center gap-x-3 gap-y-2.5 text-[12.5px]">
              <label className="text-right text-fg-2">别名</label>
              <Input
                value={alias}
                onChange={(e) => setAlias(e.target.value)}
                placeholder="可选 @alias"
                className="h-7 font-mono"
              />
              <label className="text-right text-fg-2">上游模型 ID</label>
              <Input
                value={providerModelId}
                onChange={(e) => setProviderModelId(e.target.value)}
                placeholder="可选，默认同模型 ID"
                className="h-7 font-mono"
              />
              <label className="text-right text-fg-2">上下文窗口</label>
              <Input
                value={contextWindow}
                onChange={(e) => setContextWindow(e.target.value)}
                placeholder="如 128000"
                className="h-7 font-mono"
              />
              <span className="text-right text-fg-2">已验证能力</span>
              <label className="flex items-center gap-2 text-[12px] text-fg-2">
                <Switch
                  size="sm"
                  checked={verifiedCaps}
                  onChange={setVerifiedCaps}
                  label="支持流式与工具调用"
                />
                支持流式与工具调用
              </label>
            </div>
          </DisclosureSection>
        </div>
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
  revoked: "已吊销",
  disabled: "已禁用",
  error: "异常",
};

const subStatusTone = (
  st: SubscriptionAccount["authStatus"],
): "emerald" | "amber" | "red" | "zinc" => {
  const tone = SUBSCRIPTION_STATUS_META[st]?.tone ?? "muted";
  if (tone === "ok") return "emerald";
  if (tone === "warn") return "amber";
  if (tone === "bad") return "red";
  return "zinc";
};

function parseOAuthCallbackInput(raw: string): { code: string; issuedClientId?: string; state?: string } {
  const trimmed = raw.trim();
  if (trimmed.startsWith("http://") || trimmed.startsWith("https://")) {
    try {
      const u = new URL(trimmed);
      const code = u.searchParams.get("code")?.trim() || trimmed;
      const clientId = u.searchParams.get("client_id")?.trim() || undefined;
      const state = u.searchParams.get("state")?.trim() || undefined;
      return { code, issuedClientId: clientId, state };
    } catch {
      return { code: trimmed };
    }
  }
  return { code: trimmed };
}

function SubscriptionsTab() {
  const s = useQio();
  const [subSearch, setSubSearch] = React.useState("");
  const [subFilter, setSubFilter] = React.useState<"all" | "active" | "disabled" | "needs_auth">(
    "all",
  );
  const [adding, setAdding] = React.useState(false);
  const [editingSub, setEditingSub] = React.useState<SubscriptionAccount | null>(null);
  const [authChallenge, setAuthChallenge] = React.useState<DeviceAuthStartResponse | null>(null);
  const [authCode, setAuthCode] = React.useState("");
  const [issuedClientId, setIssuedClientId] = React.useState("");
  const [busyId, setBusyId] = React.useState<string | null>(null);

  const filteredSubs = React.useMemo(() => {
    const q = subSearch.trim().toLowerCase();
    return s.subscriptions.filter((acc) => {
      if (subFilter === "active" && (!acc.enabled || acc.authStatus !== "active")) return false;
      if (subFilter === "disabled" && acc.enabled) return false;
      if (
        subFilter === "needs_auth" &&
        acc.authStatus !== "pending" &&
        acc.authStatus !== "reauth_required" &&
        acc.authStatus !== "expired" &&
        acc.authStatus !== "revoked"
      ) {
        return false;
      }
      if (!q) return true;
      return `${acc.label} ${acc.providerId} ${acc.adapterId} ${acc.accountIdentity ?? ""}`
        .toLowerCase()
        .includes(q);
    });
  }, [s.subscriptions, subSearch, subFilter]);

  const adapterMap = React.useMemo(() => {
    const map = new Map<string, SubscriptionAdapterDescriptor>();
    for (const d of s.subscriptionAdapters) map.set(d.adapterId, d);
    return map;
  }, [s.subscriptionAdapters]);

  const startAuth = async (acc: SubscriptionAccount) => {
    setBusyId(acc.id);
    const resp = await s.startSubscriptionAuth(acc.id);
    setBusyId(null);
    if (resp) {
      setAuthChallenge(resp);
      setAuthCode("");
      setIssuedClientId("");
    }
  };

  const completeAuth = async () => {
    if (!authChallenge) return;
    setBusyId(authChallenge.accountId);
    const parsed =
      authChallenge.authMethod === "oauth_pkce"
        ? parseOAuthCallbackInput(authCode)
        : { code: undefined, issuedClientId: undefined, state: undefined };
    const ok = await s.completeSubscriptionAuth(authChallenge.accountId, {
      state: parsed.state ?? authChallenge.state,
      code: authChallenge.authMethod === "oauth_pkce" ? parsed.code : undefined,
      issuedClientId: issuedClientId.trim() || parsed.issuedClientId,
    });
    setBusyId(null);
    if (ok) {
      setAuthChallenge(null);
      setAuthCode("");
      setIssuedClientId("");
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={subSearch}
          onChange={setSubSearch}
          placeholder="搜索订阅账号或模型…"
          className="w-[220px]"
        />
        <Select
          ariaLabel="筛选订阅账号"
          value={subFilter}
          onChange={(v) => setSubFilter(v as typeof subFilter)}
          options={[
            { value: "all", label: `全部 · ${s.subscriptions.length}` },
            { value: "active", label: "已授权" },
            { value: "needs_auth", label: "待授权 / 异常" },
            { value: "disabled", label: "已禁用" },
          ]}
          className="w-[140px]"
        />
        <Button size="sm" variant="primary" className="ml-auto" onClick={() => setAdding(true)}>
          <Plus className="size-3" /> 添加订阅账号
        </Button>
      </div>

      {authChallenge && (
        <SectionCard
          title={`完成授权 · ${authChallenge.accountId}`}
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
                  打开授权页 <ExternalLink className="size-3.5" />
                </a>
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
                <>
                  <Input
                    value={authCode}
                    onChange={(e) => setAuthCode(e.target.value)}
                    placeholder="粘贴授权码或回调 URL"
                    className="h-7.5 min-w-[240px] flex-1 font-mono"
                  />
                  <Input
                    value={issuedClientId}
                    onChange={(e) => setIssuedClientId(e.target.value)}
                    placeholder="可选 client_id"
                    className="h-7.5 w-[180px] font-mono"
                  />
                </>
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
                {busyId === authChallenge.accountId ? <Spinner /> : null}{" "}
                {authChallenge.authMethod === "device_auth" ? "检查授权状态" : "完成授权"}
              </Button>
            </div>
          </div>
        </SectionCard>
      )}

      {s.subscriptions.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <SearchInput
            value={subSearch}
            onChange={setSubSearch}
            placeholder="搜索订阅账号标签、Provider 或身份"
            className="w-[240px]"
          />
          <Select
            ariaLabel="按状态筛选订阅账号"
            value={subFilter}
            onChange={(v) => setSubFilter(v as typeof subFilter)}
            options={[
              { value: "all", label: `全部 · ${s.subscriptions.length}` },
              { value: "active", label: "已授权且启用" },
              { value: "needs_auth", label: "待授权 / 需重连" },
              { value: "disabled", label: "已禁用" },
            ]}
            className="w-[155px]"
          />
        </div>
      )}

      {s.subscriptions.length === 0 ? (
        <EmptyState
          icon={<UserCheck className="size-5" />}
          title="暂无官方订阅账号"
          description="点击「添加订阅账号」选择官方适配器（GitHub Copilot、OpenAI Codex、Sign in with ChatGPT 等）并完成授权绑定。"
        />
      ) : filteredSubs.length === 0 ? (
        <EmptyState
          icon={<UserCheck className="size-5" />}
          title="无匹配订阅账号"
          description="请调整搜索关键字或筛选条件。"
        />
      ) : (
        <div className="grid gap-3 md:grid-cols-2">
          {filteredSubs.map((acc) => {
            const desc = adapterMap.get(acc.adapterId);
            const quotaLabel = formatTopLevelQuotaSummary(acc.quota);
            const modelCount = acc.availableModels.length;
            const quotaUpdatedTs = acc.quota?.updatedAt ?? acc.lastRefreshAt ?? acc.updatedAt;
            const needsAuth =
              acc.authStatus === "pending" ||
              acc.authStatus === "reauth_required" ||
              acc.authStatus === "expired" ||
              acc.authStatus === "revoked" ||
              !acc.tokenStored;
            return (
              <SectionCard
                key={acc.id}
                title={
                  <>
                    <SubscriptionGlyph
                      adapterId={acc.adapterId}
                      providerId={acc.providerId}
                      label={acc.label}
                      size="sm"
                    />
                    <span className="truncate">{acc.label}</span>
                  </>
                }
                subtitle={[
                  desc?.displayName ?? acc.providerId,
                  acc.accountIdentity,
                  acc.planType,
                  modelCount > 0 ? `${modelCount} 个模型` : null,
                ]
                  .filter(Boolean)
                  .join(" · ")}
                action={
                  <StatusIndicator
                    tone={subStatusTone(acc.authStatus)}
                    label={subStatusLabel[acc.authStatus]}
                  />
                }
              >
                <div className="flex flex-col gap-2.5 p-4 text-[12px]">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                    <span className="font-medium text-fg">额度：{quotaLabel}</span>
                    {acc.quota?.stale && (
                      <Chip className="border-amber-500/40 bg-amber-500/10 text-amber-600 dark:text-amber-300">
                        缓存已过期
                      </Chip>
                    )}
                    {!acc.enabled && <Chip>已禁用</Chip>}
                  </div>
                  {acc.quota?.windows && acc.quota.windows.length > 0 && (
                    <div className="flex flex-wrap gap-1.5">
                      {acc.quota.windows.map((w) => (
                        <Chip key={`${w.name}-${w.unit}`}>
                          {formatQuotaWindowSummary(w)}
                          {w.stale ? " (过期)" : ""}
                        </Chip>
                      ))}
                    </div>
                  )}
                  <div className="flex flex-wrap gap-x-4 gap-y-0.5 text-[11px] text-fg-3">
                    {acc.quota?.resetAt != null && (
                      <span>下次重置：{formatSubscriptionTimestamp(acc.quota.resetAt)}</span>
                    )}
                    <span>最近更新：{formatSubscriptionTimestamp(quotaUpdatedTs)}</span>
                    {acc.expiresAt != null && (
                      <span>过期时间：{formatSubscriptionTimestamp(acc.expiresAt)}</span>
                    )}
                  </div>

                  {acc.lastError && (
                    <div className="rounded bg-err-soft px-2 py-1 font-mono text-[11px] text-err">
                      {acc.lastError}
                    </div>
                  )}
                  <div className="mt-1 flex items-center gap-2">
                    {needsAuth || !desc?.supportsQuotaQuery ? (
                      <Button
                        size="xs"
                        variant="primary"
                        disabled={busyId === acc.id || !acc.enabled}
                        onClick={() => void startAuth(acc)}
                      >
                        {acc.authStatus === "reauth_required" ||
                        acc.authStatus === "expired" ||
                        acc.authStatus === "revoked"
                          ? "重新授权"
                          : "授权"}
                      </Button>
                    ) : (
                      <Button
                        size="xs"
                        disabled={busyId === acc.id || !acc.enabled || !acc.tokenStored}
                        onClick={async () => {
                          setBusyId(acc.id);
                          await s.refreshSubscriptionQuota(acc.id);
                          setBusyId(null);
                        }}
                      >
                        <RefreshCw className="size-3" /> 更新额度
                      </Button>
                    )}
                    <DropdownMenu
                      trigger={
                        <Button size="xs" variant="ghost" aria-label={`更多操作 · ${acc.label}`}>
                          <MoreHorizontal className="size-3.5" />
                        </Button>
                      }
                      entries={[
                        {
                          type: "item",
                          label: acc.tokenStored ? "重新授权" : "授权",
                          disabled: busyId === acc.id || !acc.enabled,
                          onSelect: () => void startAuth(acc),
                        },
                        {
                          type: "item",
                          label: "刷新令牌",
                          disabled: busyId === acc.id || !acc.enabled || !acc.tokenStored,
                          onSelect: async () => {
                            setBusyId(acc.id);
                            await s.refreshSubscription(acc.id);
                            setBusyId(null);
                          },
                        },
                        ...(desc?.supportsModelDiscovery !== false
                          ? [
                              {
                                type: "item" as const,
                                label: "发现模型",
                                disabled: busyId === acc.id || !acc.enabled || !acc.tokenStored,
                                onSelect: async () => {
                                  setBusyId(acc.id);
                                  await s.discoverSubscriptionModels(acc.id);
                                  setBusyId(null);
                                },
                              },
                            ]
                          : []),
                        ...(desc?.supportsQuotaQuery
                          ? [
                              {
                                type: "item" as const,
                                label: "更新额度",
                                disabled: busyId === acc.id || !acc.enabled || !acc.tokenStored,
                                onSelect: async () => {
                                  setBusyId(acc.id);
                                  await s.refreshSubscriptionQuota(acc.id);
                                  setBusyId(null);
                                },
                              },
                            ]
                          : []),
                        {
                          type: "item",
                          label: "编辑",
                          onSelect: () => setEditingSub(acc),
                        },
                        {
                          type: "item",
                          label: acc.enabled ? "禁用" : "启用",
                          onSelect: async () => {
                            setBusyId(acc.id);
                            await s.toggleSubscriptionEnabled(acc.id, !acc.enabled);
                            setBusyId(null);
                          },
                        },
                        { type: "separator" },
                        {
                          type: "item",
                          label: "删除",
                          danger: true,
                          onSelect: () => {
                            if (window.confirm(`确认删除订阅账号「${acc.label}」？`)) {
                              s.removeSubscription(acc.id);
                            }
                          },
                        },
                      ]}
                    />
                  </div>
                </div>
              </SectionCard>
            );
          })}
        </div>
      )}

      <AddSubscriptionSheet open={adding} onOpenChange={setAdding} />
      <EditSubscriptionSheet
        account={editingSub}
        onOpenChange={(v) => {
          if (!v) setEditingSub(null);
        }}
      />
    </div>
  );
}

const FALLBACK_ADAPTERS: SubscriptionAdapterDescriptor[] = [
  {
    adapterId: "github_copilot",
    providerId: "copilot",
    displayName: "GitHub Copilot",
    authMethods: ["device_auth"],
    supportsModelDiscovery: true,
    supportsQuotaQuery: true,
    supportsTokenRefresh: true,
    configSchema: [],
  },
  {
    adapterId: "openai_chatgpt",
    providerId: "openai",
    displayName: "OpenAI ChatGPT / Codex",
    authMethods: ["oauth_pkce", "device_auth"],
    supportsModelDiscovery: true,
    supportsQuotaQuery: true,
    supportsTokenRefresh: true,
    configSchema: [],
  },
  {
    adapterId: "openai_siwc",
    providerId: "openai",
    displayName: "OpenAI Sign in with ChatGPT (Direct API)",
    authMethods: ["oauth_pkce"],
    supportsModelDiscovery: true,
    supportsQuotaQuery: false,
    supportsTokenRefresh: true,
    configSchema: [],
  },
  {
    adapterId: "generic_oauth",
    providerId: "custom",
    displayName: "Generic OAuth 2.0 / Device Auth",
    authMethods: ["oauth_pkce", "device_auth"],
    supportsModelDiscovery: false,
    supportsQuotaQuery: false,
    supportsTokenRefresh: true,
    configSchema: [],
  },
];

function AddSubscriptionSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const adapters =
    s.subscriptionAdapters.length > 0
      ? s.subscriptionAdapters
      : DEMO_MODE
        ? FALLBACK_ADAPTERS
        : [];
  const [adapterId, setAdapterId] = React.useState(adapters[0]?.adapterId ?? "");
  const selectedDescriptor = React.useMemo(
    () => adapters.find((a) => a.adapterId === adapterId) ?? adapters[0],
    [adapters, adapterId],
  );
  React.useEffect(() => {
    if (!adapterId && adapters[0]) {
      setAdapterId(adapters[0].adapterId);
      setProviderId(adapters[0].providerId);
      setAuthMethod(adapters[0].authMethods[0] ?? "device_auth");
      setAdapterConfig(buildDefaultAdapterConfig(adapters[0]));
    }
  }, [adapterId, adapters]);
  const [providerId, setProviderId] = React.useState(
    selectedDescriptor?.providerId ?? "",
  );
  const [label, setLabel] = React.useState("");
  const [authMethod, setAuthMethod] = React.useState<SubscriptionAuthMethod>(
    selectedDescriptor?.authMethods[0] ?? "device_auth",
  );
  const [adapterConfig, setAdapterConfig] = React.useState<Record<string, string>>(() =>
    buildDefaultAdapterConfig(selectedDescriptor),
  );
  const [authorizeUrl, setAuthorizeUrl] = React.useState("");
  const [deviceAuthUrl, setDeviceAuthUrl] = React.useState("");
  const [tokenUrl, setTokenUrl] = React.useState("");
  const [clientId, setClientId] = React.useState("");

  const handleAdapterChange = (nextId: string) => {
    setAdapterId(nextId);
    const desc = adapters.find((a) => a.adapterId === nextId);
    if (desc) {
      setProviderId(desc.providerId);
      if (desc.authMethods.length > 0 && !desc.authMethods.includes(authMethod)) {
        setAuthMethod(desc.authMethods[0]!);
      }
      setAdapterConfig(buildDefaultAdapterConfig(desc));
    }
  };

  const submit = async () => {
    if (!selectedDescriptor) return;
    const cleanConfig = filterNonSecretConfig(adapterConfig);
    const created = await s.addSubscription({
      adapterId,
      providerId: providerId.trim() || selectedDescriptor.providerId,
      label: label.trim(),
      authMethod,
      adapterConfig: Object.keys(cleanConfig).length > 0 ? cleanConfig : undefined,
      oauthAuthorizeUrl:
        adapterId === "generic_oauth" && authMethod === "oauth_pkce"
          ? authorizeUrl.trim() || undefined
          : undefined,
      deviceAuthUrl:
        adapterId === "generic_oauth" && authMethod === "device_auth"
          ? deviceAuthUrl.trim() || undefined
          : undefined,
      oauthTokenUrl:
        adapterId === "generic_oauth" ? tokenUrl.trim() || undefined : undefined,
      clientId: clientId.trim() || undefined,
    });
    if (created) {
      setLabel("");
      setAuthorizeUrl("");
      setDeviceAuthUrl("");
      setTokenUrl("");
      setClientId("");
      setAdapterConfig(buildDefaultAdapterConfig(selectedDescriptor));
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="添加订阅账号"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={!label.trim() || adapters.length === 0}
            onClick={() => void submit()}
          >
            创建账号
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[132px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        {adapters.length === 0 ? (
          <div className="col-span-2 rounded-lg border border-warn/30 bg-warn-soft px-3 py-2 text-[12px] text-fg">
            Daemon 尚未返回官方订阅适配器列表，请检查与 Daemon 的连接后再试。
          </div>
        ) : (
          <>
            <label className="text-right text-fg-2">官方适配器</label>
            <Select
              value={adapterId}
              onChange={handleAdapterChange}
              options={adapters.map((a) => ({ value: a.adapterId, label: a.displayName }))}
              className="w-[260px]"
            />
          </>
        )}
        <label className="text-right text-fg-2">账号标签</label>
        <Input
          value={label}
          onChange={(e) => setLabel(e.target.value)}
          placeholder="如 Copilot Work / Codex Pro"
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
          options={(selectedDescriptor?.authMethods ?? ["oauth_pkce", "device_auth"]).map((m) => ({
            value: m,
            label: m === "oauth_pkce" ? "OAuth 2.0 PKCE" : "RFC 8628 Device Auth",
          }))}
          className="w-[220px]"
        />
        {selectedDescriptor?.configSchema.map((field) => (
          <React.Fragment key={field.key}>
            <label className="text-right text-fg-2">
              {field.label}
              {field.required ? " *" : ""}
            </label>
            <div className="flex flex-col gap-0.5">
              <Input
                value={adapterConfig[field.key] ?? ""}
                onChange={(e) =>
                  setAdapterConfig((prev) => ({ ...prev, [field.key]: e.target.value }))
                }
                placeholder={field.placeholder ?? field.defaultValue ?? ""}
                className="h-7 font-mono"
              />
              {field.description && (
                <span className="text-[11px] text-fg-3">{field.description}</span>
              )}
            </div>
          </React.Fragment>
        ))}
        {adapterId === "generic_oauth" && (
          <>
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
          </>
        )}
        {selectedDescriptor?.notes && (
          <>
            <span />
            <div className="rounded-lg bg-bg/60 px-2.5 py-1.5 text-[11px] text-fg-3">
              {selectedDescriptor.notes}
            </div>
          </>
        )}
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
      title="导入凭据"
      description="从凭据文件或粘贴内容导入供应商配置，API Key 仅保存在本机钥匙串。"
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
            <Upload className="size-3.5" /> 选择凭据文件
            <input type="file" accept=".json" className="hidden" onChange={(e) => void onFile(e)} />
          </label>
        </div>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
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

const LOCAL_SCAN_CATEGORY_LABEL: Record<LocalProviderSourceCategory, string> = {
  local_service: "本机服务",
  "cc-switch": "cc-switch",
  agent: "Agent 配置",
  magpie: "Magpie",
};

function LocalProviderScanSheet({
  open,
  onOpenChange,
  onImported,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
  onImported: (firstProviderId?: string) => void;
}) {
  const scanLocalProviders = useQio((x) => x.scanLocalProviders);
  const importLocalProviders = useQio((x) => x.importLocalProviders);
  const [scanning, setScanning] = React.useState(false);
  const [importing, setImporting] = React.useState(false);
  const [scanId, setScanId] = React.useState<string | null>(null);
  const [items, setItems] = React.useState<LocalProviderCandidate[]>([]);
  const [selectedIds, setSelectedIds] = React.useState<Set<string>>(new Set());
  const [sourceFilter, setSourceFilter] = React.useState<"all" | LocalProviderSourceCategory>("all");

  const runScan = React.useCallback(async () => {
    setScanning(true);
    const res = await scanLocalProviders();
    setScanning(false);
    if (!res) {
      setScanId(null);
      setItems([]);
      setSelectedIds(new Set());
      return;
    }
    setScanId(res.scanId);
    setItems(res.items);
    setSourceFilter("all");
    setSelectedIds(new Set(res.items.filter((i) => !i.alreadyConfigured).map((i) => i.id)));
  }, [scanLocalProviders]);

  React.useEffect(() => {
    if (open) {
      void runScan();
    }
  }, [open, runScan]);

  const categoryOptions = React.useMemo(() => {
    const counts = new Map<LocalProviderSourceCategory, number>();
    for (const item of items) {
      counts.set(item.source, (counts.get(item.source) ?? 0) + 1);
    }
    const opts: { value: "all" | LocalProviderSourceCategory; label: string }[] = [
      { value: "all", label: `全部 · ${items.length}` },
    ];
    for (const cat of ["local_service", "agent", "cc-switch", "magpie"] as const) {
      const c = counts.get(cat) ?? 0;
      if (c > 0) {
        opts.push({ value: cat, label: `${LOCAL_SCAN_CATEGORY_LABEL[cat]} · ${c}` });
      }
    }
    return opts;
  }, [items]);

  const filtered = React.useMemo(
    () => (sourceFilter === "all" ? items : items.filter((i) => i.source === sourceFilter)),
    [items, sourceFilter],
  );

  const toggleItem = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const commit = async () => {
    if (!scanId || selectedIds.size === 0) return;
    setImporting(true);
    const res = await importLocalProviders(scanId, Array.from(selectedIds));
    setImporting(false);
    if (res && res.imported + res.updated > 0) {
      onImported(res.providerIds[0]);
      onOpenChange(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="自动探测本机供应商"
      description="只读扫描本机运行中的模型服务与已安装工具配置，密钥仅脱敏预览并在导入后存入本机钥匙串。"
      className="w-[min(640px,calc(100%-32px))]"
      footer={
        <div className="flex w-full items-center justify-between gap-3">
          <span className="text-[11.5px] text-fg-3 tabular">
            已选择 {selectedIds.size} / {items.length} 项
          </span>
          <div className="flex items-center gap-2">
            <Button size="md" onClick={() => void runScan()} disabled={scanning || importing}>
              <RefreshCw className={cn("size-3", scanning && "animate-spin")} /> 重新探测
            </Button>
            <Button size="md" onClick={() => onOpenChange(false)}>
              取消
            </Button>
            <Button
              size="md"
              variant="primary"
              disabled={!scanId || selectedIds.size === 0 || scanning || importing}
              onClick={() => void commit()}
            >
              {importing ? <Spinner /> : null} 导入所选（{selectedIds.size}）
            </Button>
          </div>
        </div>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        {scanning ? (
          <div className="flex flex-col items-center justify-center gap-2.5 py-12 text-center">
            <Spinner className="size-5 text-accent" />
            <div className="text-[12.5px] font-medium text-fg">正在探测本机服务与配置…</div>
            <div className="font-mono text-[11px] text-fg-3">
              Ollama / LM Studio / Claude Code / Codex / OpenCode / cc-switch
            </div>
          </div>
        ) : items.length === 0 ? (
          <EmptyState
            compact
            icon={<Radar className="size-5" />}
            title="未探测到本机供应商"
            description="未在本机发现运行中的模型服务或包含端点/凭据的客户端配置。"
            action={
              <Button size="sm" onClick={() => void runScan()}>
                <RefreshCw className="size-3" /> 重新探测
              </Button>
            }
          />
        ) : (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2">
              {categoryOptions.length > 2 ? (
                <Segmented
                  size="sm"
                  value={sourceFilter}
                  onChange={setSourceFilter}
                  options={categoryOptions}
                />
              ) : (
                <span className="text-[11.5px] text-fg-3">发现 {items.length} 个供应商</span>
              )}
              <div className="flex items-center gap-2 text-[11.5px] text-fg-3">
                <button
                  type="button"
                  className="hover:text-fg"
                  onClick={() =>
                    setSelectedIds(
                      new Set(filtered.filter((i) => !i.alreadyConfigured).map((i) => i.id)),
                    )
                  }
                >
                  仅选新增
                </button>
                <span>·</span>
                <button
                  type="button"
                  className="hover:text-fg"
                  onClick={() => setSelectedIds(new Set(filtered.map((i) => i.id)))}
                >
                  全选
                </button>
                <span>·</span>
                <button
                  type="button"
                  className="hover:text-fg"
                  onClick={() => setSelectedIds(new Set())}
                >
                  清空
                </button>
              </div>
            </div>

            <div className="max-h-[380px] divide-y divide-line overflow-y-auto rounded-xl border border-line bg-surface">
              {filtered.map((item) => {
                const checked = selectedIds.has(item.id);
                return (
                  <label
                    key={item.id}
                    className={cn(
                      "flex cursor-pointer items-start gap-3 px-3.5 py-2.5 transition-colors",
                      checked ? "bg-accent-soft" : "hover:bg-hover",
                    )}
                  >
                    <button
                      type="button"
                      role="checkbox"
                      aria-checked={checked}
                      aria-label={`选择 ${item.name}`}
                      onClick={(e) => {
                        e.preventDefault();
                        toggleItem(item.id);
                      }}
                      className={cn(
                        "mt-0.5 flex size-4 shrink-0 items-center justify-center rounded border transition-colors",
                        checked
                          ? "border-accent bg-accent text-white"
                          : "border-line-strong bg-bg",
                      )}
                    >
                      {checked && <Check className="size-3 stroke-[2.5]" />}
                    </button>
                    <ProviderGlyph
                      name={item.name}
                      baseUrl={item.baseUrl}
                      protocol={item.protocol}
                      size="sm"
                    />
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <span className="truncate text-[12.5px] font-medium text-fg">
                            {item.name}
                          </span>
                          <span className="shrink-0 text-[11px] text-fg-3">
                            {item.sourceLabel}
                          </span>
                        </div>
                        <span
                          className={cn(
                            "shrink-0 text-[11px] font-medium",
                            item.alreadyConfigured ? "text-fg-3" : "text-ok",
                          )}
                        >
                          {item.alreadyConfigured ? "已存在" : "新增"}
                        </span>
                      </div>
                      <div className="truncate font-mono text-[11px] text-fg-2">
                        {PROTOCOL_LABEL[item.protocol]} · {item.baseUrl}
                      </div>
                      <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[10.5px] text-fg-3">
                        <span className="truncate">{item.configPath}</span>
                        <span>·</span>
                        <span>{item.apiKeyMasked}</span>
                        {item.models.length > 0 && (
                          <>
                            <span>·</span>
                            <span>{item.models.length} 个模型</span>
                          </>
                        )}
                      </div>
                    </div>
                  </label>
                );
              })}
            </div>
          </>
        )}
      </div>
    </Sheet>
  );
}

const PRESETS: { id: string; name: string; baseUrl: string; protocol: Provider["protocol"] }[] = [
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
  const [protocol, setProtocol] = React.useState<Provider["protocol"]>("openai-responses");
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
    let parsedHost = "";
    try {
      parsedHost = new URL(url).host;
    } catch {
      parsedHost = url.replace(/^https?:\/\//, "").split("/")[0] ?? "";
    }
    const created = await s.addProvider({
      id,
      name: name || "自定义",
      baseUrl: url,
      protocol,
      hosts: parsedHost ? [parsedHost] : [],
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
      description="API Key 仅保存在本机钥匙串。"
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
          onChange={(v) => setProtocol(v as Provider["protocol"])}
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

function EditSubscriptionSheet({
  account,
  onOpenChange,
}: {
  account: SubscriptionAccount | null;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [label, setLabel] = React.useState("");
  const [identity, setIdentity] = React.useState("");
  const [planType, setPlanType] = React.useState("");
  const [modelsText, setModelsText] = React.useState("");
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (!account) return;
    setLabel(account.label);
    setIdentity(account.accountIdentity ?? "");
    setPlanType(account.planType ?? "");
    setModelsText(account.availableModels.join(", "));
  }, [account]);

  const submit = async () => {
    if (!account || !label.trim()) return;
    setSaving(true);
    const models = modelsText
      .split(",")
      .map((x) => x.trim())
      .filter(Boolean);
    const ok = await s.patchSubscription(account.id, {
      label: label.trim(),
      accountIdentity: identity.trim() || undefined,
      planType: planType.trim() || undefined,
      availableModels: models,
    });
    setSaving(false);
    if (ok) onOpenChange(false);
  };

  return (
    <Sheet
      open={Boolean(account)}
      onOpenChange={onOpenChange}
      title={account ? `编辑订阅账号 · ${account.label}` : "编辑订阅账号"}
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={!label.trim() || saving}
            onClick={() => void submit()}
          >
            {saving ? <Spinner /> : null} 保存
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[110px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <label className="text-right text-fg-2">账号标签</label>
        <Input value={label} onChange={(e) => setLabel(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">账号标识</label>
        <Input
          value={identity}
          onChange={(e) => setIdentity(e.target.value)}
          placeholder="可选，如 user@example.com"
          className="h-7"
        />
        <label className="text-right text-fg-2">套餐档位</label>
        <Input
          value={planType}
          onChange={(e) => setPlanType(e.target.value)}
          placeholder="可选，如 pro / team"
          className="h-7"
        />
        <label className="text-right text-fg-2">可用模型</label>
        <Input
          value={modelsText}
          onChange={(e) => setModelsText(e.target.value)}
          placeholder="逗号分隔模型 ID"
          className="h-7 font-mono"
        />
      </div>
    </Sheet>
  );
}
