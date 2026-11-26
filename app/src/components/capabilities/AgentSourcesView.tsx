import * as React from "react";
import { Plus, Puzzle, RefreshCw, ShieldCheck, Trash2 } from "lucide-react";
import { ago, clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { api } from "@/lib/api/client";
import { getBridge } from "@/lib/api/bridge";
import { DEFAULT_PORTS } from "@/lib/api/schema";
import type { CapabilityUpdateConfig, UpstreamSourceSpec } from "@/lib/capabilities/types";
import { useQio } from "@/store/useQio";
import { AgentIcon, QioLogo } from "@/components/agents/AgentIcon";
import { Button } from "@/components/ui/button";
import { Input, Select, Switch } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";
import { SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function AgentSourcesView() {
  const s = useQio();
  const snap = s.capabilities;
  const upd = s.capabilityUpdates;
  const [addSourceOpen, setAddSourceOpen] = React.useState(false);
  const [pendingPairId, setPendingPairId] = React.useState<string | null>(null);
  const bridge = getBridge();
  const controlPort = bridge.controlPort ?? DEFAULT_PORTS.control;

  React.useEffect(() => {
    let active = true;
    const loadPending = async () => {
      try {
        const { sessions } = await api.listExtensionPairPending();
        if (active) setPendingPairId(sessions[0]?.pairId ?? null);
      } catch {
        if (active) setPendingPairId(null);
      }
    };
    void loadPending();
    const onUpdate = () => void loadPending();
    window.addEventListener("qioqio:extension-pair-requested", onUpdate);
    window.addEventListener("qioqio:extension-pair-resolved", onUpdate);
    return () => {
      active = false;
      window.removeEventListener("qioqio:extension-pair-requested", onUpdate);
      window.removeEventListener("qioqio:extension-pair-resolved", onUpdate);
    };
  }, []);

  const cfg: CapabilityUpdateConfig = upd?.config ?? {
    autoCheckEnabled: true,
    autoUpdateManagedSkills: false,
    autoUpdatePlugins: false,
    checkIntervalHours: 6,
    disabledBuiltinSourceIds: [],
    customSources: [],
  };

  const builtinSources = React.useMemo(
    () => (upd?.sources ?? []).filter((src) => src.builtin),
    [upd?.sources],
  );
  const customSources = React.useMemo(
    () => (upd?.sources ?? []).filter((src) => !src.builtin),
    [upd?.sources],
  );

  const toggleBuiltinSource = (id: string, enabled: boolean) => {
    const disabled = new Set(cfg.disabledBuiltinSourceIds);
    if (enabled) disabled.delete(id);
    else disabled.add(id);
    void s.saveCapabilityUpdateConfig({
      ...cfg,
      disabledBuiltinSourceIds: Array.from(disabled),
    });
  };

  const toggleCustomSource = (src: UpstreamSourceSpec, enabled: boolean) => {
    void s.saveCapabilityUpstreamSource({ ...src, enabled });
  };

  const scanLabel = (st: string) => {
    switch (st) {
      case "ok":
        return "正常";
      case "empty":
        return "目录为空";
      case "error":
        return "读取失败";
      default:
        return "未发现";
    }
  };

  return (
    <div className="flex flex-col gap-4">
      <div className="grid gap-3 md:grid-cols-2">
        {snap.sources.map((src) => (
          <SectionCard
            key={src.id}
            title={
              <>
                {src.id === "qioqio" ? (
                  <QioLogo size={20} className="rounded" />
                ) : (
                  <AgentIcon agent={{ id: src.id, name: src.label, kind: "cli" }} size={20} />
                )}
                <span className="truncate">{src.label}</span>
              </>
            }
            action={
              <StatusIndicator
                tone={src.detected ? "emerald" : "zinc"}
                label={src.detected ? "已发现" : "未发现"}
              />
            }
          >
            <div className="flex flex-col gap-2.5 p-4 text-[12px]">
              <dl className="grid grid-cols-[68px_1fr] gap-x-2 gap-y-1 text-[11.5px]">
                <dt className="text-fg-3">属性</dt>
                <dd className="text-fg-2">{src.readOnly ? "外部配置只读" : "QioQio 托管"}</dd>
                <dt className="text-fg-3">扫描状态</dt>
                <dd
                  className={
                    src.skillScanStatus === "error" || src.mcpScanStatus === "error"
                      ? "text-err"
                      : "text-fg-2"
                  }
                >
                  Skills {scanLabel(src.skillScanStatus)} · MCP {scanLabel(src.mcpScanStatus)}
                </dd>
                {src.binaryPath && (
                  <>
                    <dt className="text-fg-3">可执行文件</dt>
                    <dd className="truncate font-mono text-[11px] text-fg-2">{src.binaryPath}</dd>
                  </>
                )}
                <dt className="text-fg-3">配置目录</dt>
                <dd className="truncate font-mono text-[11px] text-fg-2">
                  {src.configDir ?? "内置目录"}
                </dd>
                <dt className="text-fg-3">最近扫描</dt>
                <dd className="text-fg-3">
                  {clock(src.lastScannedAt)} ({ago(src.lastScannedAt, s.now)})
                </dd>
              </dl>

              {src.notes && <p className="text-[11.5px] text-warn">{src.notes}</p>}

              <div className="flex flex-wrap items-center gap-3 border-t border-line pt-2.5 text-[11.5px] text-fg-2">
                <span>Skills {src.skillCount}</span>
                <span>MCP {src.mcpCount}</span>
                <span>Plugins {src.pluginCount}</span>
                <div className="ml-auto flex items-center gap-1.5">
                  <Button
                    size="xs"
                    onClick={() => {
                      s.setFocusCapabilityAgent(src.id);
                      s.setCapabilitiesTab("skills");
                    }}
                  >
                    查看 Skills
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => s.setCapabilitiesTab("mcp")}
                  >
                    查看 MCP
                  </Button>
                </div>
              </div>
            </div>
          </SectionCard>
        ))}
      </div>

      <SectionCard
        title={
          <>
            <Puzzle className="size-4 text-fg-2" />
            <span>浏览器扩展</span>
          </>
        }
        action={
          pendingPairId ? (
            <Button
              size="xs"
              variant="primary"
              onClick={() =>
                window.dispatchEvent(
                  new CustomEvent("qioqio:extension-pair-open", {
                    detail: { pairId: pendingPairId },
                  }),
                )
              }
            >
              <ShieldCheck className="size-3" /> 立即授权登录
            </Button>
          ) : (
            <span className="font-mono text-[11px] text-fg-3">qioqio://</span>
          )
        }
      >
        <div className="flex flex-col gap-2.5 p-4 text-[12px]">
          <p className="text-[12px] text-fg-2">
            在浏览器扩展侧栏点击「一键从桌面端登录」，即可通过{" "}
            <code className="font-mono text-[11px] text-fg">qioqio://</code> 私有协议唤起本应用并完成授权，无需手动复制口令。
          </p>
          <dl className="grid grid-cols-[72px_1fr] gap-x-2 gap-y-1 text-[11.5px]">
            <dt className="text-fg-3">支持站点</dt>
            <dd className="text-fg-2">DeepSeek · ChatGPT · Gemini 网页版</dd>
            <dt className="text-fg-3">本地端口</dt>
            <dd className="font-mono text-[11px] text-fg-2">{controlPort}</dd>
            <dt className="text-fg-3">扩展目录</dt>
            <dd className="font-mono text-[11px] text-fg-2">extension/</dd>
          </dl>
        </div>
      </SectionCard>

      <SectionCard
        title="上游数据源与自动更新"
        action={
          <div className="flex items-center gap-2">
            {upd && upd.lastCheckedAt > 0 && (
              <span className="text-[11px] text-fg-3">
                上次检查 {ago(upd.lastCheckedAt, s.now)}
              </span>
            )}
            <Button
              size="xs"
              disabled={s.capabilityUpdatesChecking}
              onClick={() => void s.checkCapabilityUpdates()}
            >
              <RefreshCw className={cn("size-3", s.capabilityUpdatesChecking && "animate-spin")} />
              {s.capabilityUpdatesChecking ? "检查中…" : "立即检查"}
            </Button>
            <Button size="xs" variant="primary" onClick={() => setAddSourceOpen(true)}>
              <Plus className="size-3" /> 添加数据源
            </Button>
          </div>
        }
      >
        <div className="divide-y divide-line text-[12px]">
          <div className="flex flex-wrap items-center gap-5 px-4 py-3">
            <label className="flex items-center gap-2 text-fg-2">
              <Switch
                size="sm"
                checked={cfg.autoCheckEnabled}
                onChange={(v) => void s.saveCapabilityUpdateConfig({ ...cfg, autoCheckEnabled: v })}
                label="定时检查更新"
              />
              <span>定时检查更新</span>
            </label>
            <label className="flex items-center gap-2 text-fg-2">
              <Switch
                size="sm"
                checked={cfg.autoUpdateManagedSkills}
                onChange={(v) =>
                  void s.saveCapabilityUpdateConfig({ ...cfg, autoUpdateManagedSkills: v })
                }
                label="自动更新 QioQio 托管 Skill"
              />
              <span>自动更新托管 Skill</span>
            </label>
            <label className="flex items-center gap-2 text-fg-2">
              <Switch
                size="sm"
                checked={cfg.autoUpdatePlugins}
                onChange={(v) => void s.saveCapabilityUpdateConfig({ ...cfg, autoUpdatePlugins: v })}
                label="自动更新声明式插件"
              />
              <span>自动更新插件</span>
            </label>
            <div className="ml-auto flex items-center gap-2">
              <span className="text-[11.5px] text-fg-3">检查周期</span>
              <Select
                ariaLabel="检查周期"
                value={String(cfg.checkIntervalHours)}
                onChange={(v) =>
                  void s.saveCapabilityUpdateConfig({
                    ...cfg,
                    checkIntervalHours: Number(v) || 6,
                  })
                }
                options={[
                  { value: "6", label: "每 6 小时" },
                  { value: "12", label: "每 12 小时" },
                  { value: "24", label: "每天" },
                  { value: "72", label: "每 3 天" },
                ]}
                className="w-[115px]"
              />
            </div>
          </div>

          {builtinSources.length > 0 && (
            <div className="px-4 py-3">
              <div className="mb-2 text-[11px] font-semibold text-fg-3">
                官方可信数据源（{builtinSources.length}）
              </div>
              <div className="divide-y divide-line">
                {builtinSources.map((src) => (
                  <div
                    key={src.id}
                    className="flex flex-wrap items-center justify-between gap-2 py-2"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-fg">{src.name}</span>
                        {src.repo && (
                          <span className="font-mono text-[11px] text-fg-3">{src.repo}</span>
                        )}
                      </div>
                      {src.description && (
                        <div className="mt-0.5 text-[11px] text-fg-3">{src.description}</div>
                      )}
                    </div>
                    <Switch
                      size="sm"
                      checked={src.enabled}
                      onChange={(v) => toggleBuiltinSource(src.id, v)}
                      label={`启用数据源 ${src.name}`}
                    />
                  </div>
                ))}
              </div>
            </div>
          )}

          <div className="px-4 py-3">
            <div className="mb-2 text-[11px] font-semibold text-fg-3">
              自定义数据源（{customSources.length}）
            </div>
            {customSources.length === 0 ? (
              <div className="text-[11.5px] text-fg-3">暂无自定义数据源。</div>
            ) : (
              <div className="divide-y divide-line">
                {customSources.map((src) => (
                  <div
                    key={src.id}
                    className="flex flex-wrap items-center justify-between gap-2 py-2"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-fg">{src.name}</span>
                        <span className="text-[11px] text-fg-3">
                          {src.kind === "github_repo"
                            ? "GitHub 仓库"
                            : src.kind === "plugin_registry"
                              ? "插件索引"
                              : "Skill 索引"}
                        </span>
                      </div>
                      <div className="mt-0.5 truncate font-mono text-[11px] text-fg-3">
                        {src.repo ?? src.url}
                      </div>
                    </div>
                    <div className="flex items-center gap-2">
                      <Switch
                        size="sm"
                        checked={src.enabled}
                        onChange={(v) => toggleCustomSource(src, v)}
                        label={`启用数据源 ${src.name}`}
                      />
                      <Button
                        size="xs"
                        variant="ghost"
                        className="text-err"
                        onClick={() => void s.deleteCapabilityUpstreamSource(src.id)}
                        aria-label={`删除数据源 ${src.name}`}
                      >
                        <Trash2 className="size-3" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </SectionCard>

      <AddUpstreamSourceSheet open={addSourceOpen} onOpenChange={setAddSourceOpen} />
    </div>
  );
}

function AddUpstreamSourceSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [kind, setKind] = React.useState<"github_repo" | "https_registry" | "plugin_registry">(
    "github_repo",
  );
  const [name, setName] = React.useState("");
  const [repoOrUrl, setRepoOrUrl] = React.useState("");
  const [branch, setBranch] = React.useState("main");
  const [prefix, setPrefix] = React.useState("skills");
  const [description, setDescription] = React.useState("");
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (!open) return;
    setKind("github_repo");
    setName("");
    setRepoOrUrl("");
    setBranch("main");
    setPrefix("skills");
    setDescription("");
  }, [open]);

  const submit = async () => {
    if (!name.trim() || !repoOrUrl.trim()) return;
    setSaving(true);
    try {
      const ok = await s.saveCapabilityUpstreamSource({
        id: "",
        name: name.trim(),
        kind,
        url: kind === "github_repo" && !repoOrUrl.includes("://")
          ? `https://github.com/${repoOrUrl.trim()}`
          : repoOrUrl.trim(),
        repo: kind === "github_repo" ? repoOrUrl.trim() : undefined,
        branch: branch.trim() || "main",
        skillsPrefix: kind === "github_repo" ? prefix.trim() : undefined,
        knownSkills: [],
        builtin: false,
        trusted: true,
        enabled: true,
        description: description.trim(),
      });
      if (ok) onOpenChange(false);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="添加上游数据源"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={saving || !name.trim() || !repoOrUrl.trim()}
            onClick={() => void submit()}
          >
            {saving ? "保存中…" : "保存"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[96px_1fr] items-center gap-x-3 gap-y-2.5 px-5 py-3 text-[12px]">
        <label className="text-right text-fg-2">类型</label>
        <Select
          ariaLabel="数据源类型"
          value={kind}
          onChange={(v) => setKind(v as typeof kind)}
          options={[
            { value: "github_repo", label: "GitHub 仓库" },
            { value: "https_registry", label: "Skill 索引 (HTTPS JSON)" },
            { value: "plugin_registry", label: "插件索引 (HTTPS JSON)" },
          ]}
          className="w-full"
        />
        <label className="text-right text-fg-2">名称</label>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="如 Team Skills"
          className="h-7"
        />
        <label className="text-right text-fg-2">
          {kind === "github_repo" ? "仓库" : "HTTPS 地址"}
        </label>
        <Input
          value={repoOrUrl}
          onChange={(e) => setRepoOrUrl(e.target.value)}
          placeholder={kind === "github_repo" ? "owner/repo 或 GitHub 链接" : "https://example.com/registry.json"}
          className="h-7 font-mono"
        />
        {kind === "github_repo" && (
          <>
            <label className="text-right text-fg-2">分支</label>
            <Input
              value={branch}
              onChange={(e) => setBranch(e.target.value)}
              className="h-7 w-36 font-mono"
            />
            <label className="text-right text-fg-2">目录前缀</label>
            <Input
              value={prefix}
              onChange={(e) => setPrefix(e.target.value)}
              placeholder="如 skills（根目录可留空）"
              className="h-7 font-mono"
            />
          </>
        )}
        <label className="text-right text-fg-2">备注</label>
        <Input
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="可选说明"
          className="h-7"
        />
      </div>
    </Sheet>
  );
}
