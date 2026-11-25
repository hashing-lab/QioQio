import * as React from "react";
import { Blocks, Cpu, History, Layers, Plus, RotateCcw, SlidersHorizontal, Trash2, X } from "lucide-react";
import type { PluginManifest, PluginRecord, PluginValidationResult } from "@/lib/api/schema";
import { useQio } from "@/store/useQio";
import { clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer, Sheet } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function PluginsExtensionsView() {
  const s = useQio();
  const [pluginQuery, setPluginQuery] = React.useState("");
  const [installPluginOpen, setInstallPluginOpen] = React.useState(false);
  const [configPlugin, setConfigPlugin] = React.useState<PluginRecord | null>(null);
  const [configDraft, setConfigDraft] = React.useState("{}");
  const [historyPlugin, setHistoryPlugin] = React.useState<PluginRecord | null>(null);

  const filteredPlugins = React.useMemo(() => {
    const q = pluginQuery.trim().toLowerCase();
    if (!q) return s.plugins;
    return s.plugins.filter(
      (p) =>
        p.manifest.name.toLowerCase().includes(q) ||
        p.manifest.pluginId.toLowerCase().includes(q) ||
        p.manifest.description.toLowerCase().includes(q) ||
        p.manifest.capabilities.some((c) => c.toLowerCase().includes(q)),
    );
  }, [s.plugins, pluginQuery]);

  const openConfig = (p: PluginRecord) => {
    setConfigPlugin(p);
    setConfigDraft(JSON.stringify(p.config ?? {}, null, 2));
  };

  const saveConfig = async () => {
    if (!configPlugin) return;
    try {
      const parsed = JSON.parse(configDraft) as Record<string, unknown>;
      const ok = await s.configurePlugin(configPlugin.manifest.pluginId, parsed);
      if (ok) setConfigPlugin(null);
    } catch {
      s.toast({ tone: "err", title: "插件 Config JSON 语法错误" });
    }
  };

  const goRoutingExtensions = () => {
    s.setRoutingTab("extensions");
    s.setPage("routing");
  };

  return (
    <div className="flex flex-col gap-4">
      <SectionCard
        title={`声明式插件宿主（Plugin API v${s.pluginApiVersion}）`}
        subtitle="Deny-by-Default 权能隔离；停用或卸载自动清理插件注册的 Middleware 与 Hooks"
        action={
          <div className="flex flex-wrap items-center gap-2">
            <SearchInput
              value={pluginQuery}
              onChange={setPluginQuery}
              placeholder="搜索插件名称 / ID / 能力…"
              className="w-[210px]"
            />
            <Button size="sm" variant="primary" onClick={() => setInstallPluginOpen(true)}>
              <Plus className="size-3" /> 安装声明式插件
            </Button>
          </div>
        }
      >
        {filteredPlugins.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Blocks className="size-5" />}
              title={s.plugins.length === 0 ? "尚未加载插件记录" : "没有匹配的插件"}
              description={
                s.plugins.length === 0
                  ? "连接本地 qioqio-daemon 后将自动显示内置与已安装声明式插件。"
                  : "请调整搜索关键词后再试。"
              }
              action={
                pluginQuery ? (
                  <Button size="sm" onClick={() => setPluginQuery("")}>
                    清除筛选
                  </Button>
                ) : undefined
              }
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {filteredPlugins.map((p) => {
              const enabled = p.state === "enabled";
              return (
                <div
                  key={p.manifest.pluginId}
                  className="flex flex-wrap items-center gap-3 px-4 py-3 text-[12px]"
                >
                  <div className="min-w-[240px] flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-[13px] font-medium text-fg">{p.manifest.name}</span>
                      <Chip mono>v{p.manifest.version}</Chip>
                      <Chip>{p.origin === "builtin_official" ? "官方内置" : "本地声明式"}</Chip>
                      <Chip>{p.trustBoundary}</Chip>
                      {p.manifest.uiSlot && <Chip tone="info">UI Slot: {p.manifest.uiSlot}</Chip>}
                    </div>
                    <div className="mt-1 text-[11.5px] text-fg-2">{p.manifest.description}</div>
                    <div className="mt-0.5 text-[11px] text-fg-3">
                      ID: <span className="font-mono">{p.manifest.pluginId}</span> · Capabilities:{" "}
                      {p.manifest.capabilities.join(", ")} · Granted:{" "}
                      {p.grantedPermissions.join(", ") || "none"}
                    </div>
                    {p.lastError && (
                      <div className="mt-1 font-mono text-[11px] text-err">{p.lastError}</div>
                    )}
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <StatusIndicator
                      tone={enabled ? "emerald" : p.lastError ? "amber" : "zinc"}
                      label={enabled ? "已启用" : "已停用"}
                    />
                    <Button size="xs" onClick={() => openConfig(p)}>
                      <SlidersHorizontal className="size-3" /> 配置
                    </Button>
                    <Button size="xs" variant="ghost" onClick={() => setHistoryPlugin(p)}>
                      <History className="size-3" /> 历史 ({p.history.length})
                    </Button>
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
                        onClick={() => {
                          if (
                            window.confirm(
                              `确认卸载插件「${p.manifest.name}」并清理全部注册扩展？`,
                            )
                          ) {
                            s.uninstallPlugin(p.manifest.pluginId);
                          }
                        }}
                        aria-label={`卸载 ${p.manifest.name}`}
                      >
                        <Trash2 className="size-3" />
                      </Button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      <div className="grid gap-4 lg:grid-cols-2">
        <SectionCard
          title={`Gateway Middleware 管道（${s.middlewares.length} · v${s.middlewareVersion}）`}
          subtitle="插件贡献项前缀 mw-plugin-，停用插件即刻销毁"
          action={
            <Button size="xs" onClick={goRoutingExtensions}>
              <Layers className="size-3" /> 在 Routing 编辑
            </Button>
          }
        >
          {s.middlewares.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">当前无启用 Middleware，请求走直通基线。</div>
          ) : (
            <div className="divide-y divide-line">
              {s.middlewares.map((m) => (
                <div key={m.id} className="flex flex-wrap items-center gap-2 px-4 py-2.5 text-[12px]">
                  <Chip mono>#{m.order}</Chip>
                  <span className="font-medium text-fg">{m.name}</span>
                  <Chip mono>{m.kind}</Chip>
                  {m.id.startsWith("mw-plugin-") && <Chip tone="violet">插件贡献</Chip>}
                  <div className="ml-auto">
                    <StatusIndicator
                      tone={m.enabled ? "emerald" : "zinc"}
                      label={m.enabled ? "已启用" : "已停用"}
                      compact
                    />
                  </div>
                </div>
              ))}
            </div>
          )}
        </SectionCard>

        <SectionCard
          title={`Lifecycle Hooks（${s.hooks.length}）`}
          subtitle="异步隔离订阅；仅允许本机 loopback Webhook"
          action={
            <Button size="xs" onClick={goRoutingExtensions}>
              <Cpu className="size-3" /> 测试与管理 Hooks
            </Button>
          }
        >
          {s.hooks.length === 0 ? (
            <div className="p-4 text-[12px] text-fg-3">暂无已注册 Lifecycle Hooks。</div>
          ) : (
            <div className="divide-y divide-line">
              {s.hooks.map((h) => (
                <div key={h.id} className="flex flex-wrap items-center gap-2 px-4 py-2.5 text-[12px]">
                  <span className="font-medium text-fg">{h.name}</span>
                  <Chip mono>{h.kind}</Chip>
                  <Chip>{h.mode}</Chip>
                  {h.id.startsWith("hk-plugin-") && <Chip tone="violet">插件贡献</Chip>}
                  <div className="ml-auto">
                    <StatusIndicator
                      tone={h.enabled ? "emerald" : "zinc"}
                      label={h.enabled ? "已启用" : "已停用"}
                      compact
                    />
                  </div>
                </div>
              ))}
            </div>
          )}
        </SectionCard>
      </div>

      <InstallPluginSheet open={installPluginOpen} onOpenChange={setInstallPluginOpen} />

      <Sheet
        open={Boolean(configPlugin)}
        onOpenChange={(v) => !v && setConfigPlugin(null)}
        title={configPlugin ? `配置插件 · ${configPlugin.manifest.name}` : "配置插件"}
        description="保存后即时下发到 PluginHost 并刷新关联扩展能力。"
        footer={
          <>
            <Button size="md" onClick={() => setConfigPlugin(null)}>
              取消
            </Button>
            <Button size="md" variant="primary" onClick={() => void saveConfig()}>
              保存配置
            </Button>
          </>
        }
      >
        <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
          {configPlugin?.manifest.configSchema && (
            <pre className="max-h-36 overflow-auto rounded-lg border border-line bg-surface p-2 font-mono text-[11px] text-fg-2">
              {JSON.stringify(configPlugin.manifest.configSchema, null, 2)}
            </pre>
          )}
          <textarea
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            value={configDraft}
            onChange={(e) => setConfigDraft(e.target.value)}
            rows={8}
            className="w-full rounded-lg border border-line bg-surface p-2.5 font-mono text-[11.5px]"
          />
        </div>
      </Sheet>

      <Drawer
        open={Boolean(historyPlugin)}
        onOpenChange={(v) => !v && setHistoryPlugin(null)}
        label="插件生命周期历史"
        width={480}
      >
        {historyPlugin && (
          <div className="flex h-full flex-col">
            <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
              <DialogTitle className="flex-1 truncate text-[15px] font-semibold">
                {historyPlugin.manifest.name} · 生命周期与注册资源
              </DialogTitle>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div className="thin-scroll min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4 text-[12px]">
              <div>
                <div className="mb-1.5 text-[11px] font-semibold text-fg-3">已注册资源</div>
                {historyPlugin.registeredResources.length === 0 ? (
                  <div className="text-fg-3">当前无活跃注册资源。</div>
                ) : (
                  <div className="flex flex-wrap gap-1.5">
                    {historyPlugin.registeredResources.map((r) => (
                      <Chip key={r} mono>
                        {r}
                      </Chip>
                    ))}
                  </div>
                )}
              </div>
              <div>
                <div className="mb-1.5 text-[11px] font-semibold text-fg-3">
                  生命周期变更历史（{historyPlugin.history.length}）
                </div>
                {historyPlugin.history.length === 0 ? (
                  <div className="text-fg-3">暂无生命周期记录。</div>
                ) : (
                  <div className="divide-y divide-line rounded-lg border border-line">
                    {historyPlugin.history.map((h, i) => (
                      <div key={i} className="px-3 py-2 text-[11.5px]">
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-medium text-fg">{h.action}</span>
                          <Chip tone={h.ok ? "ok" : "err"}>{h.ok ? "成功" : "失败"}</Chip>
                        </div>
                        {h.detail && <div className="mt-0.5 text-fg-3">{h.detail}</div>}
                        <div className="mt-0.5 font-mono text-[10.5px] text-fg-3">
                          {clock(h.ts)}
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </div>
          </div>
        )}
      </Drawer>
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
      description="拒绝未知 API 版本、未知 Capability 与越权 Permission；支持安装前沙箱预检。"
      className="w-[min(640px,calc(100%-32px))]"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" onClick={() => void runValidate()}>
            校验 Manifest
          </Button>
          <Button size="md" variant="primary" onClick={() => void install()}>
            校验并安装
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <label className="text-[11.5px] font-medium text-fg-2">Plugin Manifest JSON</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={manifestText}
          onChange={(e) => setManifestText(e.target.value)}
          rows={11}
          className="w-full rounded-lg border border-line bg-surface p-2.5 font-mono text-[11.5px]"
        />
        <label className="text-[11.5px] font-medium text-fg-2">初始 Config JSON</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={configText}
          onChange={(e) => setConfigText(e.target.value)}
          rows={2}
          className="w-full rounded-lg border border-line bg-surface p-2 font-mono text-[11.5px]"
        />
        {validation && (
          <div className="rounded-lg border border-line p-2.5">
            <div className="font-medium">
              {validation.valid ? "✓ Manifest 校验通过" : "✕ Manifest 校验被拒绝"}
            </div>
            {validation.errors.length > 0 && (
              <ul className="mt-1 list-disc pl-4 text-err">
                {validation.errors.map((err, i) => (
                  <li key={i}>{err}</li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </Sheet>
  );
}
