import * as React from "react";
import { AlertTriangle, Download, Power, RefreshCw, RotateCcw } from "lucide-react";
import type { BabelTeleCompressionBackend, StorageStats } from "@/lib/api/schema";
import { LEGACY_DEFAULT_SETTINGS } from "@/lib/api/adapters";
import { SETTINGS_META } from "@/core/settingsMeta";
import {
  FONT_SIZE_PRESETS,
  getFontSizeOption,
  resetFontSizePreset,
  useFontSizePreset,
} from "@/core/fontScale";
import { useQio } from "@/store/useQio";
import { refreshRequests } from "@/store/serverSync";
import { api } from "@/lib/api/client";
import {
  awaitDaemonReconnect,
  hasTauriRuntime,
  restartDaemonFromHost,
  setTrayVisibleFromHost,
} from "@/lib/api/bridge";
import { bytes } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Segmented, Select, Switch } from "@/components/ui/controls";
import { DisclosureSection } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

function Group({
  title,
  children,
}: {
  title: string;
  children: React.ReactNode;
}) {
  return (
    <section>
      <h3 className="mb-1.5 px-1 text-[12px] font-semibold text-fg-2">{title}</h3>
      <div className="divide-y divide-line rounded-xl border border-line bg-raised">
        {children}
      </div>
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
  const offline = s.connection !== "open";
  const [restartDirtyLabels, setRestartDirtyLabels] = React.useState<string[]>([]);
  const [restartingDaemon, setRestartingDaemon] = React.useState(false);
  const [fontSizePreset, setFontSizePreset] = useFontSizePreset();
  const activeFontOption = getFontSizeOption(fontSizePreset);
  const canRestartFromHost = hasTauriRuntime();

  const daemonInfo = s.runtime?.daemon ?? s.daemonHealth?.daemon;
  const compat = s.daemonCompatibility;

  const handleRestartDaemon = async () => {
    if (restartingDaemon) return;
    setRestartingDaemon(true);
    try {
      const res = await restartDaemonFromHost();
      if (!res.ok) {
        s.toast({ tone: "err", title: "重启后台服务失败", detail: res.detail });
        return;
      }
      const ready = await awaitDaemonReconnect(() => api.health());
      s.retryConnection();
      if (ready) {
        setRestartDirtyLabels([]);
        s.toast({ tone: "ok", title: "后台服务已重启" });
      } else {
        s.toast({ tone: "warn", title: "已发送重启指令", detail: "请稍候重连" });
      }
    } catch (e) {
      s.toast({
        tone: "err",
        title: "重启后台服务失败",
        detail: e instanceof Error ? e.message : String(e),
      });
    } finally {
      setRestartingDaemon(false);
    }
  };

  const applySetting = (key: keyof typeof SETTINGS_META, patch: Partial<typeof st>) => {
    const meta = SETTINGS_META[key];
    if (meta?.restartRequired) {
      setRestartDirtyLabels((prev) => (prev.includes(meta.label) ? prev : [...prev, meta.label]));
    }
    s.updateSettings(patch);
  };

  const restoreDefaults = () => {
    if (!window.confirm("确认恢复默认设置？不会删除规则或 Provider。")) {
      return;
    }
    s.updateSettings({ ...LEGACY_DEFAULT_SETTINGS });
    resetFontSizePreset();
    setRestartDirtyLabels(["HTTPS MITM 解析", "保存请求正文", "开发模式（保留所有字段）", "网关参数"]);
    s.toast({ tone: "ok", title: "已恢复默认设置" });
  };

  const exportConfig = () => {
    const data = {
      version: 2,
      exportedAt: new Date().toISOString(),
      uiFontSize: fontSizePreset,
      settings: st,
      rules: s.rules,
      routingGroups: s.routingGroups,
      intentConfig: s.intentConfig,
      middlewares: s.middlewares,
      hooks: s.hooks,
      endpoints: s.endpoints,
      bypass: s.bypass,
      providers: s.providers.map(({ id, name, baseUrl, protocol }) => ({
        id,
        name,
        baseUrl,
        protocol,
      })),
      externalMcpServers: s.externalMcpServers,
      capabilitiesGovernance: s.capabilities.governance,
    };
    const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = "qioqio-config.json";
    a.click();
    URL.revokeObjectURL(a.href);
    s.toast({ tone: "ok", title: "已导出配置", detail: "不包含 API Key 或密钥" });
  };

  return (
    <div className="thin-scroll h-full overflow-y-auto px-4 py-3.5">
      <div className="mx-auto flex max-w-[740px] flex-col gap-4 pb-6">
        {offline && (
          <div className="flex items-center gap-2 rounded-xl border border-warn/30 bg-warn-soft px-4 py-2.5 text-[12px] text-fg">
            <AlertTriangle className="size-4 shrink-0 text-warn" />
            <span>后台服务未连接，部分设置暂不可修改。</span>
          </div>
        )}

        {restartDirtyLabels.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-warn/30 bg-warn-soft px-4 py-2.5 text-[12px] text-fg">
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warn" />
              <div>
                <div className="font-medium">以下修改需重启后台服务后生效</div>
                <div className="text-[11px] text-fg-2">{restartDirtyLabels.join("、")}</div>
              </div>
            </div>
            <div className="flex items-center gap-1.5">
              {canRestartFromHost && (
                <Button
                  size="xs"
                  variant="tinted"
                  disabled={restartingDaemon}
                  onClick={() => void handleRestartDaemon()}
                >
                  <RefreshCw className={`size-3 ${restartingDaemon ? "animate-spin" : ""}`} />{" "}
                  {restartingDaemon ? "重启中..." : "立即重启"}
                </Button>
              )}
              <Button size="xs" variant="ghost" onClick={() => setRestartDirtyLabels([])}>
                忽略
              </Button>
            </div>
          </div>
        )}

        <Group title="常规与外观">
          <Item label="主题外观">
            <Segmented
              value={st.appearance}
              onChange={(v) => applySetting("appearance", { appearance: v })}
              options={[
                { value: "system", label: "跟随系统" },
                {
                  value: "light",
                  label: (
                    <span className="inline-flex items-center gap-1.5">
                      <span
                        className="size-2.5 shrink-0 rounded-full border border-black/15 bg-white"
                        aria-hidden="true"
                      />
                      <span>浅色</span>
                    </span>
                  ),
                },
                {
                  value: "dark",
                  label: (
                    <span className="inline-flex items-center gap-1.5">
                      <span
                        className="size-2.5 shrink-0 rounded-full border border-white/20 bg-[#181B20]"
                        aria-hidden="true"
                      />
                      <span>深色</span>
                    </span>
                  ),
                },
                {
                  value: "cream",
                  label: (
                    <span className="inline-flex items-center gap-1.5">
                      <span
                        className="size-2.5 shrink-0 rounded-full border border-[#785A4E]/35 bg-[linear-gradient(135deg,#F6F1EA_55%,#E8A598_55%)]"
                        aria-hidden="true"
                      />
                      <span>奶油</span>
                    </span>
                  ),
                },
              ]}
            />
          </Item>
          <Item label="文字字号" desc={`当前约 ${activeFontOption.bodyPx}px`}>
            <Segmented
              value={fontSizePreset}
              onChange={(v) => setFontSizePreset(v)}
              options={FONT_SIZE_PRESETS.map((opt) => ({
                value: opt.id,
                label: opt.label,
              }))}
            />
          </Item>
          <Item label="登录时启动">
            <Switch
              checked={st.launchAtLogin}
              disabled={offline}
              onChange={(v) => applySetting("launchAtLogin", { launchAtLogin: v })}
              label="登录时启动"
            />
          </Item>
          <Item label="关闭窗口时">
            <Select
              value={st.closeBehavior}
              disabled={offline}
              onChange={(v) => applySetting("closeBehavior", { closeBehavior: v as "hide" | "quit" })}
              options={[
                { value: "hide", label: "保持后台运行" },
                { value: "quit", label: "退出应用" },
              ]}
              className="min-w-[155px]"
            />
          </Item>
          <Item label="菜单栏图标">
            <Switch
              checked={st.menubarIcon}
              disabled={offline}
              onChange={(v) => {
                applySetting("menubarIcon", { menubarIcon: v });
                void setTrayVisibleFromHost(v);
              }}
              label="菜单栏图标"
            />
          </Item>
        </Group>

        <Group title="隐私与存储">
          <Item
            label="HTTPS 解析"
            desc="需先在系统信任本地证书"
          >
            <Switch
              checked={st.httpsInspection}
              disabled={offline}
              onChange={(v) => applySetting("httpsInspection", { httpsInspection: v })}
              label="HTTPS 解析"
            />
          </Item>
          <Item label="保存请求正文" desc="关闭后仅记录元数据">
            <Switch
              checked={st.storeBodies}
              disabled={offline}
              onChange={(v) => applySetting("storeBodies", { storeBodies: v })}
              label="保存请求正文"
            />
          </Item>
          <Item label="脱敏敏感凭据" desc="掩码请求中的密钥与 Cookie">
            <Switch
              checked={st.redact}
              disabled={offline}
              onChange={(v) => applySetting("redact", { redact: v })}
              label="脱敏敏感凭据"
            />
          </Item>
          <Item label="日志保留天数">
            <Select
              value={String(st.logRetention)}
              disabled={offline}
              onChange={(v) => applySetting("logRetention", { logRetention: Number(v) })}
              options={[
                { value: "1", label: "1 天" },
                { value: "7", label: "7 天" },
                { value: "30", label: "30 天" },
              ]}
              className="min-w-[105px]"
            />
          </Item>
          <Item label="日志空间上限">
            <Select
              value={String(st.logStorageLimitMb)}
              disabled={offline}
              onChange={(v) => applySetting("logStorageLimitMb", { logStorageLimitMb: Number(v) })}
              options={[
                { value: "1024", label: "1 GB" },
                { value: "2048", label: "2 GB" },
                { value: "5120", label: "5 GB（默认）" },
                { value: "10240", label: "10 GB" },
                { value: "20480", label: "20 GB" },
                { value: "51200", label: "50 GB" },
              ]}
              className="min-w-[140px]"
            />
          </Item>
          <StorageQuotaItem
            limitMb={st.logStorageLimitMb}
            connected={!offline}
            onToast={s.toast}
          />
        </Group>

        <DisclosureSection variant="card" title="高级设置" summary="开发模式、连接参数与备份">
          <div className="divide-y divide-line">
            <Item label="开发模式" desc="保留完整请求头与正文">
              <Switch
                checked={st.devMode}
                disabled={offline}
                onChange={(v) => applySetting("devMode", { devMode: v })}
                label="开发模式"
              />
            </Item>
            <Item label="上游连接超时">
              <Select
                value={String(st.timeout)}
                disabled={offline}
                onChange={(v) => applySetting("timeout", { timeout: Number(v) })}
                options={["10", "30", "60", "120"].map((x) => ({ value: x, label: `${x} 秒` }))}
                className="min-w-[105px]"
              />
            </Item>
            <Item label="建连失败重试">
              <Select
                value={String(st.retries)}
                disabled={offline}
                onChange={(v) => applySetting("retries", { retries: Number(v) })}
                options={Array.from(new Set([0, 1, 2, 3, 5, st.retries]))
                  .sort((a, b) => a - b)
                  .map((x) => ({ value: String(x), label: `${x} 次` }))}
                className="min-w-[105px]"
              />
            </Item>
            <Item label="最大并发请求数">
              <Select
                value={String(st.concurrency)}
                disabled={offline}
                onChange={(v) => applySetting("concurrency", { concurrency: Number(v) })}
                options={Array.from(new Set([4, 8, 16, 32, 64, st.concurrency]))
                  .sort((a, b) => a - b)
                  .map((x) => ({ value: String(x), label: `${x} 并发` }))}
                className="min-w-[115px]"
              />
            </Item>
            <Item
              label="BabelTele 上下文压缩"
              desc={
                Object.keys(st.babelTeleAgents ?? {}).length > 0
                  ? `已为 ${Object.keys(st.babelTeleAgents ?? {}).length} 个 Agent 启用`
                  : undefined
              }
            >
              <div className="flex items-center gap-2">
                <Select
                  value={st.babelTeleOptions?.compressionBackend ?? "deterministic"}
                  disabled={offline}
                  onChange={(v) =>
                    s.setBabelTeleOptions({
                      compressionBackend: v as BabelTeleCompressionBackend,
                    })
                  }
                  options={[
                    { value: "deterministic", label: "规则压缩" },
                    { value: "llm", label: "LLM 压缩" },
                  ]}
                  className="min-w-[130px]"
                />
                {Object.keys(st.babelTeleAgents ?? {}).length > 0 && (
                  <Button size="xs" disabled={offline} onClick={() => s.clearBabelTele()}>
                    全部关闭
                  </Button>
                )}
              </div>
            </Item>
            <Item label="配置快照" desc="导出规则与设置（不含密钥）">
              <div className="flex items-center gap-2">
                <Button size="xs" onClick={exportConfig}>
                  <Download className="size-3" /> 导出
                </Button>
                <Button size="xs" disabled={offline} onClick={restoreDefaults}>
                  <RotateCcw className="size-3" /> 恢复默认
                </Button>
              </div>
            </Item>
          </div>
        </DisclosureSection>

        <Group title="关于 QioQio">
          <Item label="应用版本" desc={s.appBuildInfo.buildId}>
            <span className="font-mono text-[12px] text-fg-2">v{s.appBuildInfo.version}</span>
          </Item>
          <Item
            label="后台服务"
            desc={daemonInfo?.buildId ?? (offline ? "未连接" : "运行中")}
          >
            <div className="flex flex-wrap items-center gap-2">
              <StatusIndicator
                tone={!offline ? "emerald" : "zinc"}
                label={!offline ? "已连接" : "未连接"}
              />
              {compat.status !== "compatible" && (
                <Chip tone={compat.status === "build_skew" ? "warn" : "err"}>
                  {compat.headline}
                </Chip>
              )}
              <Button size="xs" onClick={() => s.retryConnection()}>
                <RefreshCw className="size-3" /> 重连
              </Button>
              {canRestartFromHost && (
                <Button
                  size="xs"
                  disabled={restartingDaemon}
                  onClick={() => void handleRestartDaemon()}
                >
                  重启服务
                </Button>
              )}
              <Button
                size="xs"
                variant="danger"
                disabled={offline || restartingDaemon}
                onClick={() => {
                  if (window.confirm("停止后台服务？停止前将自动恢复系统代理。")) {
                    void api
                      .shutdown()
                      .then(() => s.toast({ tone: "info", title: "正在停止后台服务" }))
                      .catch((e) => s.toast({ tone: "err", title: "停止失败", detail: String(e) }));
                  }
                }}
              >
                <Power className="size-3" /> 停止
              </Button>
            </div>
          </Item>
        </Group>
      </div>
    </div>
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
      onToast({ tone: "ok", title: "已清空附件", detail: `释放 ${bytes(res.freedBytes)}` });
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
      void refreshRequests();
      onToast({ tone: "ok", title: "已清空正文", detail: `释放 ${bytes(res.freedBytes)}` });
    } catch (e) {
      onToast({ tone: "err", title: "清理失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const clearAll = async () => {
    if (!window.confirm("确认清空全部请求记录、正文与附件？不可恢复，不会影响配置。")) {
      return;
    }
    setBusy(true);
    try {
      const res = await api.clearAllStorage();
      setStats(res.stats);
      void refreshRequests();
      onToast({ tone: "ok", title: "已清空全部存储", detail: `释放 ${bytes(res.freedBytes)}` });
    } catch (e) {
      onToast({ tone: "err", title: "清空失败", detail: String(e) });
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
          <div className="text-[13px] font-medium text-fg">磁盘占用</div>
          <div className="mt-0.5 text-[11.5px] leading-snug text-fg-3">
            {stats
              ? `已用 ${bytes(totalBytes)} / 上限 ${bytes(limitBytes)}`
              : connected
                ? "读取中…"
                : `上限 ${bytes(limitBytes)}`}
          </div>
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          <Button
            size="xs"
            disabled={!connected || busy || (stats?.mediaBytes ?? 0) === 0}
            onClick={() => void clearMedia()}
          >
            清空附件
          </Button>
          <Button
            size="xs"
            disabled={!connected || busy || totalBytes === 0}
            onClick={() => void clearBodies()}
          >
            清空正文
          </Button>
          <Button
            size="xs"
            variant="danger"
            disabled={!connected || busy || totalBytes === 0}
            onClick={() => void clearAll()}
          >
            清空全部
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
