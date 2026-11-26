import * as React from "react";
import {
  ArrowUpCircle,
  ArrowUpRight,
  Blocks,
  ChevronRight,
  History,
  Plus,
  RefreshCw,
  RotateCcw,
  SlidersHorizontal,
  Trash2,
  X,
} from "lucide-react";
import type { PluginManifest, PluginRecord, PluginValidationResult } from "@/lib/api/schema";
import type { CapabilityUpdateItem } from "@/lib/capabilities/types";
import { isCapabilityUpdateDismissed } from "@/core/dismissedNotices";
import { useQio } from "@/store/useQio";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer, Sheet } from "@/components/ui/dialog";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function PluginsExtensionsView() {
  const s = useQio();
  const [pluginQuery, setPluginQuery] = React.useState("");
  const [installPluginOpen, setInstallPluginOpen] = React.useState(false);
  const [configPlugin, setConfigPlugin] = React.useState<PluginRecord | null>(null);
  const [configDraft, setConfigDraft] = React.useState("{}");
  const [detailPlugin, setDetailPlugin] = React.useState<PluginRecord | null>(null);
  const [techOpen, setTechOpen] = React.useState(false);
  const [updatesOpen, setUpdatesOpen] = React.useState(false);
  const bodyScrollRef = React.useRef<HTMLDivElement>(null);

  React.useEffect(() => {
    if (bodyScrollRef.current) bodyScrollRef.current.scrollTop = 0;
  }, [detailPlugin?.manifest.pluginId]);

  const pluginById = React.useMemo(() => {
    const map = new Map<string, PluginRecord>();
    for (const p of s.plugins) map.set(p.manifest.pluginId, p);
    return map;
  }, [s.plugins]);

  const pluginUpdatesById = React.useMemo(() => {
    const map = new Map<string, CapabilityUpdateItem>();
    for (const it of s.capabilityUpdates?.items ?? []) {
      if (it.targetKind === "plugin") map.set(it.targetId, it);
    }
    return map;
  }, [s.capabilityUpdates]);

  const availablePluginUpdates = React.useMemo(
    () =>
      (s.capabilityUpdates?.items ?? []).filter(
        (it) =>
          it.targetKind === "plugin" &&
          it.status === "update_available" &&
          !isCapabilityUpdateDismissed(s.dismissedNotices, it),
      ),
    [s.capabilityUpdates, s.dismissedNotices],
  );

  React.useEffect(() => {
    if (availablePluginUpdates.length === 0) {
      setUpdatesOpen(false);
    }
  }, [availablePluginUpdates.length]);

  const filteredPlugins = React.useMemo(() => {
    const q = pluginQuery.trim().toLowerCase();
    if (!q) return s.plugins;
    return s.plugins.filter(
      (p) =>
        p.manifest.name.toLowerCase().includes(q) ||
        p.manifest.pluginId.toLowerCase().includes(q) ||
        p.manifest.description.toLowerCase().includes(q),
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
      s.toast({ tone: "err", title: "Config JSON 语法错误" });
    }
  };

  const goRoutingExtensions = () => {
    setDetailPlugin(null);
    s.setRoutingTab("advanced");
    s.setRoutingAdvancedTab("extensions");
    s.setPage("routing");
  };

  const detailContributedMiddlewares = React.useMemo(() => {
    if (!detailPlugin) return [];
    const resSet = new Set(detailPlugin.registeredResources);
    return s.middlewares.filter(
      (m) => m.id.includes(detailPlugin.manifest.pluginId) || resSet.has(m.id),
    );
  }, [detailPlugin, s.middlewares]);

  const detailContributedHooks = React.useMemo(() => {
    if (!detailPlugin) return [];
    const resSet = new Set(detailPlugin.registeredResources);
    return s.hooks.filter(
      (h) => h.id.includes(detailPlugin.manifest.pluginId) || resSet.has(h.id),
    );
  }, [detailPlugin, s.hooks]);

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-start justify-between gap-2.5">
        <SearchInput
          value={pluginQuery}
          onChange={setPluginQuery}
          placeholder="搜索插件"
          className="min-w-[140px] max-w-[220px] flex-1"
        />
        <div className="flex shrink-0 items-center gap-2">
          <Button
            size="sm"
            disabled={s.capabilityUpdatesChecking}
            onClick={() => void s.checkCapabilityUpdates()}
          >
            <RefreshCw className={cn("size-3", s.capabilityUpdatesChecking && "animate-spin")} />
            {s.capabilityUpdatesChecking ? "检查中…" : "检查更新"}
          </Button>
          <Button size="sm" variant="ghost" onClick={goRoutingExtensions}>
            路由扩展 <ArrowUpRight className="size-3" />
          </Button>
          <Button size="sm" variant="primary" onClick={() => setInstallPluginOpen(true)}>
            <Plus className="size-3" /> 安装插件
          </Button>
        </div>
      </div>

      {availablePluginUpdates.length > 0 && (
        <div className="overflow-hidden rounded-xl border border-accent/25 bg-accent-soft/50">
          <div className="flex items-center justify-between gap-3 px-4 py-2.5">
            <button
              type="button"
              onClick={() => setUpdatesOpen((v) => !v)}
              className="flex min-w-0 flex-1 items-center gap-2 text-left text-[12.5px] font-medium text-fg"
            >
              <ChevronRight
                className={cn(
                  "size-3.5 shrink-0 text-fg-3 transition-transform",
                  updatesOpen && "rotate-90",
                )}
              />
              <span className="truncate">
                {`发现 ${availablePluginUpdates.length} 个插件有可用更新`}
              </span>
            </button>
            <div className="flex shrink-0 items-center gap-1.5">
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  setUpdatesOpen(false);
                  s.dismissCapabilityUpdates(availablePluginUpdates);
                }}
              >
                忽略
              </Button>
              <Button size="xs" variant="ghost" onClick={() => setUpdatesOpen((v) => !v)}>
                {updatesOpen ? "收起" : "查看"}
              </Button>
            </div>
          </div>
          {updatesOpen && (
            <div className="divide-y divide-line border-t border-line bg-raised">
              {availablePluginUpdates.map((it) => {
                const targetPlugin = pluginById.get(it.targetId);
                const updating = Boolean(s.capabilityUpdatingIds[`plugin:${it.targetId}`]);
                return (
                  <div
                    key={it.targetId}
                    className="flex items-center justify-between gap-3 px-4 py-2.5 text-[12px]"
                  >
                    <button
                      type="button"
                      onClick={() => {
                        if (targetPlugin) {
                          setTechOpen(false);
                          setDetailPlugin(targetPlugin);
                        }
                      }}
                      className="min-w-0 flex-1 text-left"
                    >
                      <div className="truncate text-[12.5px] font-medium text-fg">{it.name}</div>
                      <div className="truncate text-[11px] text-fg-3">
                        {`v${it.localVersion || "?"} → ${it.remoteVersion ? `v${it.remoteVersion}` : "新版本"}`}
                        {it.sourceLabel ? ` · ${it.sourceLabel}` : ""}
                      </div>
                    </button>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="tinted"
                        disabled={updating}
                        onClick={() => void s.applyCapabilityUpdate("plugin", it.targetId)}
                      >
                        <ArrowUpCircle className="size-3" /> {updating ? "更新中…" : "更新"}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => s.dismissCapabilityUpdates([it])}
                      >
                        忽略
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      <SectionCard>
        {filteredPlugins.length === 0 ? (
          <div className="p-4">
            <EmptyState
              compact
              icon={<Blocks className="size-4" />}
              title={s.plugins.length === 0 ? "暂无插件" : "没有匹配的插件"}
              action={
                pluginQuery ? (
                  <Button size="sm" onClick={() => setPluginQuery("")}>
                    清除筛选
                  </Button>
                ) : (
                  <Button size="sm" onClick={() => setInstallPluginOpen(true)}>
                    安装插件
                  </Button>
                )
              }
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {filteredPlugins.map((p) => {
              const enabled = p.state === "enabled";
              const upd = pluginUpdatesById.get(p.manifest.pluginId);
              const hasActiveUpdate =
                upd?.status === "update_available" &&
                !isCapabilityUpdateDismissed(s.dismissedNotices, upd);
              const updating = Boolean(s.capabilityUpdatingIds[`plugin:${p.manifest.pluginId}`]);
              return (
                <div
                  key={p.manifest.pluginId}
                  onClick={() => {
                    setTechOpen(false);
                    setDetailPlugin(p);
                  }}
                  className="flex cursor-default items-center justify-between gap-3 px-3.5 py-2 text-[12px] hover:bg-hover"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-[13px] font-medium text-fg">{p.manifest.name}</span>
                      <span className="shrink-0 text-[11.5px] text-fg-3">
                        v{p.manifest.version} · {p.origin === "builtin_official" ? "内置" : "本地"}
                      </span>
                      <StatusIndicator
                        tone={enabled ? "emerald" : p.lastError ? "amber" : "zinc"}
                        label={enabled ? "已启用" : p.lastError ? "异常" : "已停用"}
                        compact
                      />
                      {hasActiveUpdate && upd && (
                        <Chip tone="info">
                          有更新{upd.remoteVersion ? ` v${upd.remoteVersion}` : ""}
                        </Chip>
                      )}
                    </div>
                    {p.manifest.description && (
                      <div className="mt-0.5 line-clamp-1 text-[11.5px] text-fg-2">{p.manifest.description}</div>
                    )}
                    {p.lastError && (
                      <div className="mt-0.5 truncate font-mono text-[11px] text-err">{p.lastError}</div>
                    )}
                  </div>
                  <div
                    className="flex shrink-0 items-center gap-2"
                    onClick={(e) => e.stopPropagation()}
                  >
                    {hasActiveUpdate && upd && (
                      <>
                        <Button
                          size="xs"
                          variant="tinted"
                          disabled={updating}
                          onClick={() => void s.applyCapabilityUpdate("plugin", p.manifest.pluginId)}
                        >
                          <ArrowUpCircle className="size-3" /> {updating ? "更新中…" : "更新"}
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => s.dismissCapabilityUpdates([upd])}
                        >
                          忽略
                        </Button>
                      </>
                    )}
                    <Button size="xs" onClick={() => openConfig(p)}>
                      <SlidersHorizontal className="size-3" /> 配置
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        setTechOpen(false);
                        setDetailPlugin(p);
                      }}
                    >
                      <History className="size-3" /> 详情
                    </Button>
                    {p.previousVersion && (
                      <Button
                        size="xs"
                        variant="ghost"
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
                          if (window.confirm(`确认卸载插件「${p.manifest.name}」？`)) {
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

      <InstallPluginSheet open={installPluginOpen} onOpenChange={setInstallPluginOpen} />

      <Sheet
        open={Boolean(configPlugin)}
        onOpenChange={(v) => !v && setConfigPlugin(null)}
        title={configPlugin ? `配置 ${configPlugin.manifest.name}` : "配置插件"}
        footer={
          <>
            <Button size="md" onClick={() => setConfigPlugin(null)}>
              取消
            </Button>
            <Button size="md" variant="primary" onClick={() => void saveConfig()}>
              保存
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
        open={Boolean(detailPlugin)}
        onOpenChange={(v) => !v && setDetailPlugin(null)}
        label="插件详情"
        width={440}
      >
        {detailPlugin && (
          <div className="flex h-full min-h-0 flex-col">
            <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2.5">
              <DialogTitle className="flex-1 truncate text-[14px] font-semibold">
                {detailPlugin.manifest.name}
              </DialogTitle>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div
              ref={bodyScrollRef}
              className="thin-scroll min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-3 text-[11.5px]"
            >
              {detailPlugin.manifest.description && (
                <p className="text-[12.5px] text-fg-2">{detailPlugin.manifest.description}</p>
              )}

              <div>
                <div className="mb-1.5 flex items-center justify-between">
                  <span className="text-[11px] font-semibold text-fg-3">扩展与管线</span>
                  <Button size="xs" variant="ghost" onClick={goRoutingExtensions}>
                    在路由扩展中管理 <ArrowUpRight className="size-3" />
                  </Button>
                </div>
                {detailContributedMiddlewares.length === 0 && detailContributedHooks.length === 0 ? (
                  <div className="text-fg-3">该插件未注册网关 Middleware 或 Hook。</div>
                ) : (
                  <div className="space-y-1.5 rounded-lg border border-line p-2.5">
                    {detailContributedMiddlewares.map((m) => (
                      <div key={m.id} className="flex items-center justify-between gap-2">
                        <span>Middleware · {m.name}</span>
                        <span className="text-[11px] text-fg-3">{m.enabled ? "已启用" : "已停用"}</span>
                      </div>
                    ))}
                    {detailContributedHooks.map((h) => (
                      <div key={h.id} className="flex items-center justify-between gap-2">
                        <span>Hook · {h.name}</span>
                        <span className="text-[11px] text-fg-3">{h.enabled ? "已启用" : "已停用"}</span>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              <div>
                <div className="mb-1.5 text-[11px] font-semibold text-fg-3">
                  变更历史（{detailPlugin.history.length}）
                </div>
                {detailPlugin.history.length === 0 ? (
                  <div className="text-fg-3">暂无记录。</div>
                ) : (
                  <div className="divide-y divide-line rounded-lg border border-line">
                    {detailPlugin.history.map((h, i) => (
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

              <DisclosureSection
                variant="plain"
                title="技术信息"
                open={techOpen}
                onToggle={() => setTechOpen((v) => !v)}
              >
                <dl className="space-y-1.5 pt-1 text-[11.5px] text-fg-2">
                  <div>
                    Plugin ID：<span className="font-mono">{detailPlugin.manifest.pluginId}</span>
                  </div>
                  <div>能力：{detailPlugin.manifest.capabilities.join(", ") || "—"}</div>
                  <div>已授权限：{detailPlugin.grantedPermissions.join(", ") || "无"}</div>
                  <div>隔离边界：{detailPlugin.trustBoundary}</div>
                  {detailPlugin.manifest.updateUrl && (
                    <div className="break-all">
                      更新地址：<span className="font-mono">{detailPlugin.manifest.updateUrl}</span>
                    </div>
                  )}
                  {detailPlugin.registeredResources.length > 0 && (
                    <div>注册资源：{detailPlugin.registeredResources.join(", ")}</div>
                  )}
                </dl>
              </DisclosureSection>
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
      title="安装声明式插件"
      className="w-[min(640px,calc(100%-32px))]"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button size="md" onClick={() => void runValidate()}>
            校验
          </Button>
          <Button size="md" variant="primary" onClick={() => void install()}>
            校验并安装
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12px]">
        <label className="text-[11.5px] font-medium text-fg-2">Manifest JSON</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={manifestText}
          onChange={(e) => setManifestText(e.target.value)}
          rows={11}
          className="w-full rounded-lg border border-line bg-surface p-2.5 font-mono text-[11.5px]"
        />
        <label className="text-[11.5px] font-medium text-fg-2">初始配置 JSON</label>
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
              {validation.valid ? "校验通过" : "校验未通过"}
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
