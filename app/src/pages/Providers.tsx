import * as React from "react";
import {
  CheckCircle2,
  Cpu,
  KeyRound,
  Plus,
  Server,
  Upload,
  UserCheck,
  XCircle,
  Zap,
} from "lucide-react";
import type { Protocol, Provider } from "@/data/types";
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
import {
  EmptyState,
  NotImplementedBanner,
  SearchInput,
  SectionCard,
} from "@/components/ui/Primitives";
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
            { value: "subscriptions", label: "Subscriptions · 0" },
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
            {testing ? <Spinner /> : <Zap className="size-3" />} 测试连通性
          </Button>
          <Button
            size="sm"
            variant="ghost"
            className="text-err"
            onClick={() => {
              if (window.confirm(`删除 Provider「${p.name}」？使用它的路由规则需要先调整。`)) {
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
          </div>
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

  const filtered = React.useMemo(
    () => filterModels(s.models, s.providers, { search, providerId: providerFilter, onlyEnabled }),
    [s.models, s.providers, search, providerFilter, onlyEnabled],
  );
  const sliced = React.useMemo(() => paginateItems(filtered, page, 25), [filtered, page]);

  React.useEffect(() => {
    setPage(1);
  }, [search, providerFilter, onlyEnabled]);

  return (
    <div className="flex flex-col gap-4">
      {s.apiCapabilities.models === "not_implemented" && (
        <NotImplementedBanner
          title="模型目录读写接口暂未接线 (501)"
          detail="当前 Rust daemon 尚未开放 /api/models/catalog（将在阶段 03 落地）；此处如实显示空状态或已有配置，不生成虚假模型价格。"
        />
      )}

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
          共 {filtered.length} 个模型
        </span>
      </div>

      {sliced.items.length === 0 ? (
        <EmptyState
          icon={<Cpu className="size-5" />}
          title="暂无可展示的模型目录"
          description={
            s.apiCapabilities.models === "not_implemented"
              ? "等待阶段 03 补齐 Provider 模型发现与 /api/models/catalog 持久化。"
              : "未匹配到符合筛选条件的模型。"
          }
        />
      ) : (
        <SectionCard>
          <div className="overflow-x-auto">
            <table className="w-full min-w-[760px] text-[12.5px]">
              <thead>
                <tr className="h-8 border-b border-line text-left text-[11px] text-fg-3">
                  <th className="px-4 font-medium">模型 ID</th>
                  <th className="px-3 font-medium">名称 / 别名</th>
                  <th className="px-3 font-medium">所属 Provider</th>
                  <th className="px-3 font-medium">上下文</th>
                  <th className="px-3 font-medium">输入/输出价格</th>
                  <th className="px-4 text-right font-medium">启用</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-line">
                {sliced.items.map((m) => {
                  const firstProv = s.providers.find((p) => m.providers.includes(p.id));
                  return (
                    <tr key={m.id} className="h-10 hover:bg-hover">
                      <td className="px-4 font-mono text-[11.5px]">{m.id}</td>
                      <td className="px-3">
                        <div className="font-medium text-fg">{m.label}</div>
                        {m.alias && (
                          <div className="font-mono text-[10.5px] text-fg-3">@{m.alias}</div>
                        )}
                      </td>
                      <td className="px-3 text-[12px] text-fg-2">
                        {m.providers
                          .map((pid) => s.providers.find((p) => p.id === pid)?.name ?? pid)
                          .join("、") || "—"}
                      </td>
                      <td className="px-3 text-fg-2 tabular">{formatContextLabel(m.context)}</td>
                      <td className="px-3 text-fg-3 tabular">
                        {formatProviderPrice(firstProv?.price)}
                      </td>
                      <td className="px-4 text-right">
                        <Switch
                          size="sm"
                          checked={m.enabled}
                          onChange={(v) => s.updateModel(m.id, { enabled: v })}
                          label={`启用 ${m.id}`}
                        />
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
    </div>
  );
}

function SubscriptionsTab() {
  return (
    <div className="flex flex-col gap-4">
      <NotImplementedBanner
        title="官方订阅账号接入（阶段 03 落地）"
        detail="只实现官方公开或服务条款允许的 OAuth / Device Auth 登录；在未读取真实授权额度前，状态与额度一律显示 Unknown，绝不估算或伪造。"
      />
      <EmptyState
        icon={<UserCheck className="size-5" />}
        title="暂无官方订阅账号"
        description="后续支持 Codex、Claude、OpenCode、Gemini 等官方授权流程绑定，并展示凭据来源、过期刷新与真实可用额度。"
      />
    </div>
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
