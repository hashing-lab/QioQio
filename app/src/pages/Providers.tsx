import * as React from "react";
import { CheckCircle2, KeyRound, Plus, XCircle, Zap } from "lucide-react";
import type { Protocol, Provider } from "@/data/types";
import { useQio } from "@/store/useQio";
import { PROTOCOL_LABEL } from "@/lib/routing";
import { ago, ms } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Card, Chip, Dot, Input, Select, Spinner, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { useLayout } from "@/components/shell/layout";

const healthTone = (p: Provider) =>
  p.health === "ok"
    ? "ok"
    : p.health === "down"
      ? "err"
      : p.health === "degraded"
        ? "warn"
        : "neutral";
const protocolOptions = Object.entries(PROTOCOL_LABEL).map(([value, label]) => ({ value, label }));

export function Providers() {
  const s = useQio();
  const { narrow } = useLayout();
  const [sel, setSel] = React.useState(s.providers[0]?.id);
  const [adding, setAdding] = React.useState(false);
  const p = s.providers.find((x) => x.id === sel) ?? s.providers[0];
  return (
    <div className={cn("flex h-full min-h-0", narrow && "flex-col")}>
      <aside
        className={cn(
          "flex shrink-0 flex-col border-line",
          narrow ? "max-h-[220px] border-b" : "w-[260px] border-r",
        )}
      >
        <div className="flex items-center justify-between px-4 pt-4 pb-2">
          <span className="text-[12px] font-semibold text-fg-2">
            Provider · {s.providers.length}
          </span>
          <Button size="xs" variant="tinted" onClick={() => setAdding(true)}>
            <Plus className="size-3" /> 添加
          </Button>
        </div>
        <div className="thin-scroll flex-1 overflow-y-auto px-2 pb-3">
          {s.providers.map((x) => (
            <button
              key={x.id}
              onClick={() => setSel(x.id)}
              className={cn(
                "flex w-full items-center gap-2.5 rounded-[8px] px-2.5 py-2 text-left",
                sel === x.id ? "bg-accent text-white" : "hover:bg-hover",
              )}
            >
              <Dot tone={healthTone(x)} className={sel === x.id ? "ring-1 ring-white/70" : ""} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[13px] font-medium">{x.name}</span>
                <span
                  className={cn(
                    "block truncate text-[11px]",
                    sel === x.id ? "text-white/75" : "text-fg-3",
                  )}
                >
                  {PROTOCOL_LABEL[x.protocol]}
                </span>
              </span>
              <span
                className={cn(
                  "text-right text-[11px] tabular",
                  sel === x.id ? "text-white/85" : "text-fg-2",
                )}
              >
                {x.health === "down" ? "超时" : x.health === "unknown" ? "未测试" : `${x.p50} ms`}
                <span className="block opacity-75">
                  {x.health === "unknown" ? "" : `${x.errRate}%`}
                </span>
              </span>
            </button>
          ))}
        </div>
      </aside>
      {p && <ProviderDetail key={p.id} p={p} />}
      <AddProvider open={adding} onOpenChange={setAdding} onAdded={setSel} />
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
  const models = s.models.filter((m) => m.providers.includes(p.id));
  const usedBy = s.rules.filter(
    (r) =>
      r.action.kind === "route" &&
      (r.action.provider === p.id || r.action.fallbackProvider === p.id),
  );
  const max = Math.max(...p.latency, 1);
  const pts = p.latency
    .map((v, i) => `${(i / (p.latency.length - 1)) * 200},${40 - (v / max) * 34}`)
    .join(" ");

  return (
    <div className="thin-scroll min-w-0 flex-1 overflow-y-auto px-6 pt-5 pb-8">
      <div className="flex flex-wrap items-center gap-3">
        <h2 className="text-[18px] font-semibold tracking-tight">{p.name}</h2>
        <Chip tone={healthTone(p)}>
          {p.health === "ok"
            ? "健康"
            : p.health === "down"
              ? "连接超时"
              : p.health === "unknown"
                ? "未测试"
                : "降级"}
        </Chip>
        {p.local && <Chip>本机</Chip>}
        <div className="ml-auto flex items-center gap-3">
          <label className="flex items-center gap-2 text-[12px] text-fg-2">
            启用{" "}
            <Switch
              size="sm"
              checked={p.enabled}
              onChange={(v) => s.updateProvider(p.id, { enabled: v })}
              label="启用 Provider"
            />
          </label>
          <Button
            size="md"
            disabled={testing}
            onClick={async () => {
              setTesting(true);
              setResult(null);
              const r = await s.testProvider(p.id);
              setResult(r);
              setTesting(false);
            }}
          >
            {testing ? <Spinner /> : <Zap className="size-3.5" />} 测试连通性
          </Button>
        </div>
      </div>
      {result && (
        <div
          className={cn(
            "qq-fade-in mt-3 flex items-center gap-2 rounded-[9px] px-3 py-2 text-[12px]",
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

      <div className="mt-5 grid gap-4 lg:grid-cols-[1.3fr_1fr]">
        <Card className="p-4">
          <div className="grid grid-cols-[76px_1fr] items-center gap-x-3 gap-y-3 text-[12.5px]">
            <label className="text-fg-2">Base URL</label>
            <Input
              defaultValue={p.baseUrl}
              onBlur={(e) => s.updateProvider(p.id, { baseUrl: e.target.value })}
              className="h-7 font-mono"
            />
            <label className="text-fg-2">协议</label>
            <Select
              value={p.protocol}
              onChange={(v) => s.updateProvider(p.id, { protocol: v as Protocol })}
              options={protocolOptions}
              size="md"
              className="w-[200px]"
            />
            <label className="self-start pt-1 text-fg-2">API Key</label>
            <div>
              {p.local ? (
                <span className="text-fg-2">本机服务，无需密钥</span>
              ) : keyEdit ? (
                <div className="flex gap-2">
                  <Input
                    autoFocus
                    type="password"
                    value={key}
                    onChange={(e) => setKey(e.target.value)}
                    placeholder="粘贴新的 API Key"
                    className="h-7 flex-1 font-mono"
                  />
                  <Button
                    size="md"
                    variant="primary"
                    disabled={!key}
                    onClick={() => {
                      s.updateProvider(p.id, { keyStored: true, keyUpdatedAt: Date.now() });
                      setKeyEdit(false);
                      setKey("");
                      s.toast({
                        tone: "ok",
                        title: `${p.name} 的 API Key 已存入钥匙串`,
                        detail: "QioQio 配置文件中不保存明文",
                      });
                    }}
                  >
                    存入钥匙串
                  </Button>
                  <Button size="md" onClick={() => setKeyEdit(false)}>
                    取消
                  </Button>
                </div>
              ) : (
                <div className="flex flex-wrap items-center gap-2">
                  <KeyRound className={cn("size-3.5", p.keyStored ? "text-ok" : "text-fg-3")} />
                  <span>
                    {p.keyStored
                      ? `已存储于 macOS 钥匙串 · 更新于 ${ago(p.keyUpdatedAt, s.now)}`
                      : "未设置"}
                  </span>
                  <Button size="xs" onClick={() => setKeyEdit(true)}>
                    {p.keyStored ? "替换" : "设置"}
                  </Button>
                  {p.keyStored && (
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() => s.updateProvider(p.id, { keyStored: false })}
                    >
                      移除
                    </Button>
                  )}
                </div>
              )}
            </div>
          </div>
        </Card>
        <Card className="p-4">
          <div className="mb-2 flex items-center justify-between text-[12px]">
            <span className="font-semibold">健康状态</span>
            <span className="text-fg-3">检查于 {ago(p.lastCheckAt, s.now)}</span>
          </div>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <div className="text-[11px] text-fg-3">p50 首字延迟</div>
              <div className="text-[18px] font-semibold tabular">
                {p.health === "down" ? "—" : `${p.p50} ms`}
              </div>
            </div>
            <div>
              <div className="text-[11px] text-fg-3">错误率（1h）</div>
              <div className={cn("text-[18px] font-semibold tabular", p.errRate > 5 && "text-err")}>
                {p.errRate}%
              </div>
            </div>
          </div>
          <svg
            viewBox="0 0 200 42"
            className="mt-2 h-[42px] w-full"
            preserveAspectRatio="none"
            aria-label="延迟趋势"
          >
            <polyline
              points={pts}
              fill="none"
              stroke={p.health === "down" ? "var(--qq-err)" : "var(--qq-accent)"}
              strokeWidth="1.5"
              vectorEffect="non-scaling-stroke"
            />
          </svg>
          <div className="mt-1 text-[11px] text-fg-3">
            {usedBy.length
              ? `被 ${usedBy.length} 条规则使用：${usedBy.map((r) => r.name).join("、")}`
              : "未被任何规则直接使用"}
          </div>
        </Card>
      </div>

      <h3 className="mt-6 mb-2 text-[13px] font-semibold">模型 · {models.length}</h3>
      <div className="overflow-hidden rounded-[10px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
        <table className="w-full text-[12.5px]">
          <thead>
            <tr className="h-7 border-b border-line text-left text-[11px] text-fg-3">
              <th className="px-3 font-medium">模型 ID</th>
              <th className="px-3 font-medium">名称</th>
              <th className="px-3 font-medium">别名</th>
              <th className="px-3 font-medium">上下文</th>
              <th className="px-3 font-medium">其他 Provider</th>
              <th className="px-3 font-medium">启用</th>
            </tr>
          </thead>
          <tbody>
            {models.map((m) => (
              <tr key={m.id} className="h-[34px] border-b border-line last:border-0">
                <td className="px-3 font-mono text-[11.5px]">{m.id}</td>
                <td className="px-3">{m.label}</td>
                <td className="px-3">
                  <Input
                    defaultValue={m.alias ?? ""}
                    placeholder="—"
                    onBlur={(e) => s.updateModel(m.id, { alias: e.target.value || undefined })}
                    className="w-[90px] font-mono"
                    aria-label={`${m.id} 别名`}
                  />
                </td>
                <td className="px-3 text-fg-2 tabular">{m.context}</td>
                <td className="px-3 text-[11.5px] text-fg-2">
                  {m.providers
                    .filter((x) => x !== p.id)
                    .map((x) => s.providers.find((y) => y.id === x)?.name)
                    .join("、") || "—"}
                </td>
                <td className="px-3">
                  <Switch
                    size="sm"
                    checked={m.enabled}
                    onChange={(v) => s.updateModel(m.id, { enabled: v })}
                    label={`启用 ${m.id}`}
                  />
                </td>
              </tr>
            ))}
            {models.length === 0 && (
              <tr>
                <td colSpan={6} className="px-3 py-6 text-center text-[12px] text-fg-3">
                  尚未同步模型列表，先测试连通性
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
      <p className="mt-2 text-[11.5px] text-fg-3">
        别名可在路由中直接引用（如 @sonnet），Dock 上的策略标签也会优先显示别名。
      </p>
    </div>
  );
}

const PRESETS: { id: string; name: string; baseUrl: string; protocol: Protocol }[] = [
  {
    id: "azure",
    name: "Azure OpenAI",
    baseUrl: "https://{resource}.openai.azure.com",
    protocol: "openai-chat",
  },
  {
    id: "google",
    name: "Google Gemini",
    baseUrl: "https://generativelanguage.googleapis.com",
    protocol: "gemini",
  },
  {
    id: "groq",
    name: "Groq",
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
  const [preset, setPreset] = React.useState("google");
  const [name, setName] = React.useState("");
  const [url, setUrl] = React.useState("");
  const [protocol, setProtocol] = React.useState<Protocol>("gemini");
  const [key, setKey] = React.useState("");
  React.useEffect(() => {
    const p = PRESETS.find((x) => x.id === preset)!;
    setName(p.id === "custom" ? "" : p.name);
    setUrl(p.baseUrl);
    setProtocol(p.protocol);
  }, [preset, open]);
  const add = () => {
    const id =
      (name || "custom").toLowerCase().replace(/[^a-z0-9]+/g, "-") +
      "-" +
      Date.now().toString(36).slice(-3);
    s.addProvider({
      id,
      name: name || "自定义",
      baseUrl: url,
      protocol,
      hosts: [url.replace(/^https?:\/\//, "").split("/")[0]],
      keyStored: !!key,
      keyUpdatedAt: key ? Date.now() : undefined,
      enabled: true,
      health: "unknown",
      p50: 700,
      errRate: 0,
      latency: Array(12).fill(700),
      lastCheckAt: Date.now(),
      price: [1, 4],
    });
    onAdded(id);
    onOpenChange(false);
    setKey("");
    s.toast({
      tone: "ok",
      title: `已添加 ${name || "自定义 Provider"}`,
      detail: key ? "API Key 已存入钥匙串，建议立即测试连通性" : "尚未设置 API Key",
    });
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
          <Button size="md" variant="primary" disabled={!url || url === "https://"} onClick={add}>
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
