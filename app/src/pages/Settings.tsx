import * as React from "react";
import { Download, Plus, Power, RotateCcw, ShieldCheck, Trash2 } from "lucide-react";
import type {
  BabelTeleCompressionBackend,
  ExternalMcpServerConfig,
  PluginManifest,
  PluginValidationResult,
  StorageStats,
} from "@/lib/api/schema";
import { useQio } from "@/store/useQio";
import { api } from "@/lib/api/client";
import { bytes } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { DisclosureSection } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

function Group({
  title,
  children,
  footer,
}: {
  title: string;
  children: React.ReactNode;
  footer?: React.ReactNode;
}) {
  return (
    <section>
      <h3 className="mb-1.5 px-1 text-[12px] font-semibold text-fg-2">{title}</h3>
      <div className="divide-y divide-line rounded-xl border border-line bg-raised">
        {children}
      </div>
      {footer && <p className="mt-1.5 px-1 text-[11.5px] leading-snug text-fg-3">{footer}</p>}
    </section>
  );
}

function Item({
  label,
  desc,
  children,
}: {
  label: string;
  desc?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex min-h-[46px] items-center gap-4 px-4 py-2.5">
      <div className="min-w-0 flex-1">
        <div className="text-[13px] font-medium text-fg">{label}</div>
        {desc && <div className="mt-0.5 text-[11.5px] leading-snug text-fg-3">{desc}</div>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function Settings() {
  const s = useQio();
  const st = s.settings;
  const up = s.updateSettings;
  const [experimentalOpen, setExperimentalOpen] = React.useState(false);
  const [installPluginOpen, setInstallPluginOpen] = React.useState(false);
  const [mcpName, setMcpName] = React.useState("");
  const [mcpTransport, setMcpTransport] = React.useState<"stdio" | "sse" | "streamable_http">("stdio");
  const [mcpCmd, setMcpCmd] = React.useState("");
  const [mcpEnvKeys, setMcpEnvKeys] = React.useState("");

  const exportConfig = () => {
    const data = {
      version: 1,
      settings: st,
      rules: s.rules,
      endpoints: s.endpoints,
      bypass: s.bypass,
      providers: s.providers.map(({ id, name, baseUrl, protocol }) => ({
        id,
        name,
        baseUrl,
        protocol,
      })),
    };
    const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = "qioqio-config.json";
    a.click();
    URL.revokeObjectURL(a.href);
    s.toast({ tone: "ok", title: "已导出配置", detail: "qioqio-config.json · 不包含任何 API Key" });
  };

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[700px] flex-col gap-6 pb-8">
        <Group title="常规与外观">
          <Item label="登录时启动" desc="登录 macOS 时由 launchd 启动 qioqiod 后台服务">
            <Switch
              checked={st.launchAtLogin}
              onChange={(v) => up({ launchAtLogin: v })}
              label="登录时启动"
            />
          </Item>
          <Item
            label="关闭窗口时"
            desc={
              st.closeBehavior === "hide"
                ? "仅隐藏窗口，Gateway 与后台服务继续运行"
                : "退出桌面壳进程（不影响独立的 launchd daemon）"
            }
          >
            <Select
              value={st.closeBehavior}
              onChange={(v) => up({ closeBehavior: v as "hide" | "quit" })}
              options={[
                { value: "hide", label: "保持后台运行" },
                { value: "quit", label: "退出应用窗口" },
              ]}
              className="w-[155px]"
            />
          </Item>
          <Item label="主题外观">
            <Segmented
              value={st.appearance}
              onChange={(v) => up({ appearance: v })}
              options={[
                { value: "system", label: "跟随系统" },
                { value: "light", label: "浅色" },
                { value: "dark", label: "深色" },
              ]}
            />
          </Item>
          <Item label="菜单栏图标" desc="在系统状态栏显示快捷控制入口">
            <Switch
              checked={st.menubarIcon}
              onChange={(v) => up({ menubarIcon: v })}
              label="菜单栏图标"
            />
          </Item>
          <Item label="HTTPS MITM 解析" desc="仅针对已登记且允许解析的 LLM Endpoint，需先在系统信任本地 CA">
            <Switch
              checked={st.httpsInspection}
              onChange={(v) => up({ httpsInspection: v })}
              label="HTTPS 解析"
            />
          </Item>
        </Group>

        <Group
          title="隐私与日志存储"
          footer="请求正文经 gzip 压缩与 CAS 去重落盘；内联 Base64 大文件自动剥离独立存放。超限后优先清理附件，再淘汰最旧 1/5 文本记录。"
        >
          <Item
            label="保存请求正文"
            desc="默认每侧截断 64KiB；关闭后仅保留元数据，不写正文。"
          >
            <Switch
              checked={st.storeBodies}
              onChange={(v) => up({ storeBodies: v })}
              label="保存请求正文"
            />
          </Item>
          <Item
            label="开发模式（保留所有字段）"
            desc="正文不截断，并记录请求头、上游改写头、响应头与完整 URL；重启 daemon 生效。"
          >
            <Switch checked={st.devMode} onChange={(v) => up({ devMode: v })} label="开发模式" />
          </Item>
          <Item
            label="脱敏 Authorization 与 API Key"
            desc="开发模式下对请求头与 query 里的凭据折叠掩码（如 Bearer sk-a…7890）。"
          >
            <Switch checked={st.redact} onChange={(v) => up({ redact: v })} label="脱敏" />
          </Item>
          <Item label="日志保留天数">
            <Select
              value={String(st.logRetention)}
              onChange={(v) => up({ logRetention: Number(v) })}
              options={[
                { value: "1", label: "1 天" },
                { value: "7", label: "7 天" },
                { value: "30", label: "30 天" },
              ]}
              className="w-[95px]"
            />
          </Item>
          <Item label="日志磁盘空间上限" desc="默认 5 GB">
            <Select
              value={String(st.logStorageLimitMb)}
              onChange={(v) => up({ logStorageLimitMb: Number(v) })}
              options={[
                { value: "1024", label: "1 GB" },
                { value: "2048", label: "2 GB" },
                { value: "5120", label: "5 GB（默认）" },
                { value: "10240", label: "10 GB" },
                { value: "20480", label: "20 GB" },
                { value: "51200", label: "50 GB" },
              ]}
              className="w-[130px]"
            />
          </Item>
          <StorageQuotaItem
            limitMb={st.logStorageLimitMb}
            connected={s.connection === "open"}
            onToast={s.toast}
          />
        </Group>

        <Group
          title="网关与保留参数"
          footer="「网络接入模式」「服务端口」「TLS 指纹画像与 Egress Profile」已归入左侧「网络与接入」模块统一管理。"
        >
          <Item
            label="上游连接等待上限"
            desc="映射到 gateway upstream_connect（收紧至 1–10 秒）；修改后下次启动 daemon 生效。"
          >
            <Select
              value={String(st.timeout)}
              onChange={(v) => up({ timeout: Number(v) })}
              options={["10", "30", "60", "120"].map((x) => ({ value: x, label: `${x} 秒` }))}
              className="w-[95px]"
            />
          </Item>
          <Item
            label="失败重试与并发限制（阶段 05 接线）"
            desc={`当前后端保留字段：retries=${st.retries}，concurrency=${st.concurrency}（暂不触发上游自动重试）。`}
          >
            <Chip tone="neutral">只读保留</Chip>
          </Item>
        </Group>

        <DisclosureSection
          title="实验性能力：BabelTele 上下文压缩"
          summary="默认关闭；按 Agent 在「Agents → 详情」单独开启"
          open={experimentalOpen}
          onToggle={() => setExperimentalOpen((v) => !v)}
        >
          <div className="divide-y divide-line">
            <div className="flex items-center justify-between gap-4 py-2.5">
              <div>
                <div className="text-[12.5px] font-medium">已启用优化的 Agent</div>
                <div className="text-[11px] text-fg-3">随时可一键全部重置为关闭</div>
              </div>
              <div className="flex items-center gap-2">
                <Chip tone={Object.keys(st.babelTeleAgents ?? {}).length > 0 ? "warn" : "neutral"}>
                  {Object.keys(st.babelTeleAgents ?? {}).length > 0
                    ? `${Object.keys(st.babelTeleAgents ?? {}).length} 个 Agent`
                    : "全部关闭"}
                </Chip>
                {Object.keys(st.babelTeleAgents ?? {}).length > 0 && (
                  <Button size="xs" onClick={() => s.clearBabelTele()}>
                    全部关闭
                  </Button>
                )}
              </div>
            </div>
            <div className="flex items-center justify-between gap-4 py-2.5">
              <div>
                <div className="text-[12.5px] font-medium">压缩后端引擎</div>
                <div className="text-[11px] text-fg-3">
                  Deterministic 为本地规则；LLM 仅对 ≥ {st.babelTeleOptions?.llmMinSegmentTokens ?? 2000} tokens 段落启用
                </div>
              </div>
              <Select
                value={st.babelTeleOptions?.compressionBackend ?? "deterministic"}
                onChange={(v) =>
                  s.setBabelTeleOptions({
                    compressionBackend: v as BabelTeleCompressionBackend,
                  })
                }
                options={[
                  { value: "deterministic", label: "Deterministic（规则）" },
                  { value: "llm", label: "LLM（BT-Core）" },
                ]}
                className="w-[175px]"
              />
            </div>
          </div>
        </DisclosureSection>

        <Group title="配置与服务控制">
          <Item label="导出配置快照" desc="规则、Provider 元数据（不含 Key）、白名单与设置">
            <Button size="sm" onClick={exportConfig}>
              <Download className="size-3" /> 导出 JSON
            </Button>
          </Item>
          <Item label="Daemon 服务状态" desc={`Control API 127.0.0.1:${st.ports.control}`}>
            <div className="flex items-center gap-3">
              <StatusIndicator
                tone={s.connection === "open" ? "emerald" : "zinc"}
                label={s.connection === "open" ? "已连接" : "未连接"}
              />
              <Button
                size="sm"
                className="text-err"
                disabled={s.connection !== "open"}
                onClick={() => {
                  if (window.confirm("停止 qioqio-daemon 后台服务？停止前将自动恢复已接管的系统代理。")) {
                    void api.shutdown().catch(() => undefined);
                  }
                }}
              >
                <Power className="size-3" /> 停止服务
              </Button>
            </div>
          </Item>
        </Group>

        <Group
          title={`插件系统与扩展生态（Plugin API v${s.pluginApiVersion}）`}
          footer="未知 API 版本、未知 Capability 与越权 Permission（跨 Provider 读取密钥、修改系统代理、信任 CA、内置工具执行）默认拒绝；禁用/卸载清理注册资源。"
        >
          <Item
            label="安装声明式插件"
            desc={`已加载 ${s.plugins.length} 个插件（官方内置不可卸载，第三方声明式遵循严格权能隔离）`}
          >
            <Button size="sm" onClick={() => setInstallPluginOpen(true)}>
              <Plus className="size-3" /> 安装声明式插件
            </Button>
          </Item>
          {s.plugins.map((p) => {
            const enabled = p.state === "enabled";
            return (
              <div key={p.manifest.pluginId} className="flex flex-wrap items-center gap-3 px-4 py-3 text-[12px]">
                <div className="min-w-[200px] flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="text-[13px] font-medium text-fg">{p.manifest.name}</span>
                    <Chip mono>v{p.manifest.version}</Chip>
                    <Chip>{p.origin === "builtin_official" ? "官方内置" : "本地声明式"}</Chip>
                    <Chip>{p.trustBoundary}</Chip>
                    {p.manifest.uiSlot && <Chip>UI Slot: {p.manifest.uiSlot}</Chip>}
                  </div>
                  <div className="mt-0.5 text-[11.5px] text-fg-3">
                    {p.manifest.description} · Capabilities: {p.manifest.capabilities.join(", ")} · Granted:{" "}
                    {p.grantedPermissions.join(", ") || "none"}
                  </div>
                  {p.lastError && <div className="mt-0.5 font-mono text-[11px] text-err">{p.lastError}</div>}
                </div>
                <div className="flex items-center gap-2">
                  {p.previousVersion && (
                    <Button
                      size="xs"
                      onClick={() => void s.rollbackPlugin(p.manifest.pluginId)}
                      title={`回滚至 v${p.previousVersion.version}`}
                    >
                      <RotateCcw className="size-3" /> 回滚
                    </Button>
                  )}
                  <Switch
                    size="sm"
                    checked={enabled}
                    onChange={(v) =>
                      void (v
                        ? s.enablePlugin(p.manifest.pluginId)
                        : s.disablePlugin(p.manifest.pluginId))
                    }
                    label={`启用插件 ${p.manifest.name}`}
                  />
                  {p.origin !== "builtin_official" && (
                    <Button
                      size="xs"
                      variant="ghost"
                      className="text-err"
                      onClick={() => s.uninstallPlugin(p.manifest.pluginId)}
                    >
                      <Trash2 className="size-3" />
                    </Button>
                  )}
                </div>
              </div>
            );
          })}
        </Group>

        <Group
          title="外部 MCP Server 配置适配（非工具运行时）"
          footer="仅管理外部 Agent 的 MCP 配置元数据（仅声明环境变量键名，严禁填写任何明文密钥）；QioQio 绝不自建 MCP Tool Server 或执行工具调用。"
        >
          <div className="flex flex-wrap items-center gap-2 px-4 py-3 text-[12px]">
            <Input
              value={mcpName}
              onChange={(e) => setMcpName(e.target.value)}
              placeholder="名称（如 github-mcp）"
              className="h-7 w-[150px]"
            />
            <Select
              ariaLabel="MCP 传输"
              value={mcpTransport}
              onChange={(v) => setMcpTransport(v as "stdio" | "sse" | "streamable_http")}
              options={[
                { value: "stdio", label: "stdio" },
                { value: "sse", label: "sse" },
                { value: "streamable_http", label: "streamable_http" },
              ]}
              className="w-[140px]"
            />
            <Input
              value={mcpCmd}
              onChange={(e) => setMcpCmd(e.target.value)}
              placeholder="命令或 URL（如 npx @modelcontextprotocol/server-git）"
              className="h-7 min-w-[200px] flex-1 font-mono"
            />
            <Input
              value={mcpEnvKeys}
              onChange={(e) => setMcpEnvKeys(e.target.value)}
              placeholder="环境变量键名（逗号分隔，仅键名）"
              className="h-7 w-[190px] font-mono"
            />
            <Button
              size="sm"
              variant="primary"
              disabled={!mcpName.trim() || !mcpCmd.trim()}
              onClick={() => {
                const parts = mcpCmd.trim().split(/\s+/);
                const server: ExternalMcpServerConfig = {
                  id: "mcp-" + Date.now().toString(36).slice(-5),
                  name: mcpName.trim(),
                  transport: mcpTransport,
                  commandOrUrl: parts[0],
                  args: parts.slice(1),
                  envKeys: mcpEnvKeys
                    .split(",")
                    .map((k) => k.trim())
                    .filter(Boolean),
                  targetAgents: [],
                  enabled: true,
                };
                void s.upsertExternalMcp(server).then((ok) => {
                  if (ok) {
                    setMcpName("");
                    setMcpCmd("");
                    setMcpEnvKeys("");
                  }
                });
              }}
            >
              <Plus className="size-3" /> 添加配置
            </Button>
          </div>
          {s.externalMcpServers.length === 0 ? (
            <div className="px-4 py-3 text-[12px] text-fg-3">暂无外部 MCP Server 声明配置。</div>
          ) : (
            s.externalMcpServers.map((m) => (
              <div key={m.id} className="flex flex-wrap items-center gap-2 px-4 py-2.5 text-[12px]">
                <span className="font-medium text-fg">{m.name}</span>
                <Chip>{m.transport}</Chip>
                <Chip mono>{m.commandOrUrl} {m.args.join(" ")}</Chip>
                {m.envKeys.length > 0 && <Chip mono>ENV: {m.envKeys.join(", ")}</Chip>}
                <Button
                  size="xs"
                  variant="ghost"
                  className="ml-auto text-err"
                  onClick={() => s.deleteExternalMcp(m.id)}
                >
                  <Trash2 className="size-3" />
                </Button>
              </div>
            ))
          )}
        </Group>

        <InstallPluginSheet open={installPluginOpen} onOpenChange={setInstallPluginOpen} />
      </div>
    </div>
  );
}

function InstallPluginSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [manifestText, setManifestText] = React.useState(
    JSON.stringify(
      {
        pluginId: "com.local.header-note",
        name: "Custom Header Note",
        version: "1.0.0",
        description: "Declarative sample middleware plugin",
        publisher: "Local User",
        pluginApiVersion: 1,
        supportedQioqioVersions: ">=0.1.0",
        capabilities: ["gateway_middleware"],
        requestedPermissions: ["contribute_middleware"],
        entrypoint: "decl::header",
        adapterType: "middleware",
        configSchema: {
          type: "object",
          properties: { headerName: { type: "string" }, headerValue: { type: "string" } },
          required: ["headerName", "headerValue"],
        },
      },
      null,
      2,
    ),
  );
  const [configText, setConfigText] = React.useState(
    '{"headerName":"x-plugin-tag","headerValue":"local-v1"}',
  );
  const [validation, setValidation] = React.useState<PluginValidationResult | null>(null);

  const runValidate = async () => {
    try {
      const m = JSON.parse(manifestText) as PluginManifest;
      setValidation(await s.validatePlugin(m));
    } catch {
      s.toast({ tone: "err", title: "Manifest JSON 语法错误" });
    }
  };

  const install = async () => {
    try {
      const m = JSON.parse(manifestText) as PluginManifest;
      const cfg = JSON.parse(configText) as Record<string, unknown>;
      if (await s.installPlugin(m, cfg)) {
        setValidation(null);
        onOpenChange(false);
      }
    } catch {
      s.toast({ tone: "err", title: "JSON 语法错误" });
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="安装本地声明式插件"
      description="所有 Manifest 经过严格权能校验，未知 API 版本与越权权限默认拒绝。"
      footer={
        <>
          <Button size="md" onClick={() => void runValidate()}>
            <ShieldCheck className="size-3" /> 校验 Manifest
          </Button>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" onClick={() => void install()}>
            校验并安装
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <textarea
          value={manifestText}
          onChange={(e) => setManifestText(e.target.value)}
          rows={11}
          className="w-full rounded-lg border border-line bg-surface p-2 font-mono text-[11px]"
        />
        <Input
          value={configText}
          onChange={(e) => setConfigText(e.target.value)}
          className="h-7 font-mono"
        />
        {validation && (
          <div className="rounded-lg border border-line p-2 text-[11.5px]">
            <Chip>{validation.valid ? "校验通过" : "校验拒绝"}</Chip>
            {validation.errors.map((e, i) => (
              <div key={i} className="mt-1 font-mono text-err">
                • {e}
              </div>
            ))}
          </div>
        )}
      </div>
    </Sheet>
  );
}

function StorageQuotaItem({
  limitMb,
  connected,
  onToast,
}: {
  limitMb: number;
  connected: boolean;
  onToast: (t: { tone: "ok" | "err" | "info"; title: string; detail?: string }) => void;
}) {
  const [stats, setStats] = React.useState<StorageStats | null>(null);
  const [busy, setBusy] = React.useState(false);

  const load = React.useCallback(async () => {
    if (!connected) return;
    try {
      setStats(await api.storage());
    } catch {
      /* ignore */
    }
  }, [connected]);

  React.useEffect(() => {
    void load();
  }, [load, limitMb]);

  const clearMedia = async () => {
    setBusy(true);
    try {
      const res = await api.clearMedia();
      setStats(res.stats);
      onToast({
        tone: "ok",
        title: "已清空独立附件",
        detail: `释放 ${bytes(res.freedBytes)}（文本与元数据已完整保留）`,
      });
    } catch (e) {
      onToast({ tone: "err", title: "清理失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const clearBodies = async () => {
    setBusy(true);
    try {
      const res = await api.clearBodies();
      setStats(res.stats);
      onToast({
        tone: "ok",
        title: "已清空全部正文",
        detail: `释放 ${bytes(res.freedBytes)}（元数据与用量统计已保留）`,
      });
    } catch (e) {
      onToast({ tone: "err", title: "清理失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const limitBytes = stats?.limitBytes ?? limitMb * 1024 * 1024;
  const totalBytes = stats?.totalBytes ?? 0;
  const ratio = limitBytes > 0 ? Math.min(100, Math.round((totalBytes / limitBytes) * 100)) : 0;

  return (
    <div className="flex flex-col gap-2 px-4 py-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="min-w-0">
          <div className="text-[13px] font-medium text-fg">磁盘占用与清理</div>
          <div className="mt-0.5 text-[11.5px] leading-snug text-fg-3">
            {stats
              ? `已用 ${bytes(totalBytes)} / 上限 ${bytes(limitBytes)} · 文本 ${bytes(stats.textBodiesBytes)} · 附件 ${bytes(stats.mediaBytes)} · 元数据 ${bytes(stats.metaBytes + stats.eventsBytes)}`
              : connected
                ? "正在读取磁盘占用…"
                : "daemon 未连接，仅显示配置上限"}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <Button
            size="xs"
            disabled={!connected || busy || (stats?.mediaBytes ?? 0) === 0}
            onClick={() => void clearMedia()}
          >
            仅清空附件
          </Button>
          <Button
            size="xs"
            disabled={!connected || busy || totalBytes === 0}
            onClick={() => void clearBodies()}
          >
            清空全部正文
          </Button>
        </div>
      </div>
      <div className="h-1.5 w-full overflow-hidden rounded-full bg-black/[0.06] dark:bg-white/10">
        <div
          className="h-full rounded-full bg-accent transition-[width]"
          style={{ width: `${ratio}%` }}
        />
      </div>
    </div>
  );
}
