import * as React from "react";
import { AlertTriangle, ArrowRight, Download, Power, RefreshCw, RotateCcw } from "lucide-react";
import type { BabelTeleCompressionBackend, StorageStats } from "@/lib/api/schema";
import { LEGACY_DEFAULT_SETTINGS } from "@/lib/api/adapters";
import { SETTINGS_META, type SettingMetaEntry } from "@/core/settingsMeta";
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
  meta,
  children,
}: {
  label: string;
  desc?: string;
  meta?: SettingMetaEntry;
  children: React.ReactNode;
}) {
  return (
    <div className="flex min-h-[46px] items-center gap-4 px-4 py-2.5">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-[13px] font-medium text-fg">{label}</span>
          {meta && <Chip tone={meta.tone}>{meta.effectTiming}</Chip>}
        </div>
        {(desc || meta?.consumer) && (
          <div className="mt-0.5 text-[11.5px] leading-snug text-fg-3">
            {desc}
            {meta ? `${desc ? " · " : ""}消费者：${meta.consumer}` : ""}
          </div>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function Settings() {
  const s = useQio();
  const st = s.settings;
  const offline = s.connection !== "open";
  const [experimentalOpen, setExperimentalOpen] = React.useState(false);
  const [restartDirtyLabels, setRestartDirtyLabels] = React.useState<string[]>([]);
  const [restartingDaemon, setRestartingDaemon] = React.useState(false);
  const [fontSizePreset, setFontSizePreset] = useFontSizePreset();
  const activeFontOption = getFontSizeOption(fontSizePreset);
  const canRestartFromHost = hasTauriRuntime();

  const handleRestartDaemon = async () => {
    if (restartingDaemon) return;
    setRestartingDaemon(true);
    try {
      const res = await restartDaemonFromHost();
      if (!res.ok) {
        s.toast({
          tone: "err",
          title: "重启 Daemon 失败",
          detail: res.detail,
        });
        return;
      }
      const ready = await awaitDaemonReconnect(() => api.health());
      s.retryConnection();
      if (ready) {
        setRestartDirtyLabels([]);
        s.toast({
          tone: "ok",
          title: "qioqio-daemon 已重启并重新连接",
          detail: res.detail,
        });
      } else {
        s.toast({
          tone: "warn",
          title: "已发送重启指令",
          detail: "Daemon 仍在启动中，请稍候或点击「重新检测」",
        });
      }
    } catch (e) {
      s.toast({
        tone: "err",
        title: "重启 Daemon 异常",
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
    if (!window.confirm("确认将常规、日志、脱敏与网关连接设置恢复为默认值？不会删除规则或 Provider。")) {
      return;
    }
    s.updateSettings({ ...LEGACY_DEFAULT_SETTINGS });
    resetFontSizePreset();
    setRestartDirtyLabels(["HTTPS MITM 解析", "保存请求正文", "开发模式（保留所有字段）", "网关参数"]);
    s.toast({
      tone: "ok",
      title: "已恢复默认偏好设置",
      detail: "已保存至 config.json，部分字段将在重启 qioqio-daemon 后完全生效",
    });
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
    s.toast({ tone: "ok", title: "已导出配置快照", detail: "qioqio-config.json · 零 API Key / 零密钥" });
  };

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 py-5">
      <div className="mx-auto flex max-w-[740px] flex-col gap-6 pb-8">
        {offline && (
          <div className="flex items-center gap-2 rounded-xl border border-warn/30 bg-warn-soft px-4 py-2.5 text-[12px] text-fg">
            <AlertTriangle className="size-4 shrink-0 text-warn" />
            <span>
              qioqio-daemon 当前未连接：需要写入 `config.json` 或操纵磁盘存储的设置已禁用。
            </span>
          </div>
        )}

        {restartDirtyLabels.length > 0 && (
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-warn/30 bg-warn-soft px-4 py-2.5 text-[12px] text-fg">
            <div className="flex items-start gap-2">
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warn" />
              <div>
                <div className="font-medium">以下设置已保存到 config.json，需重启 qioqio-daemon 后生效</div>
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
                  {restartingDaemon ? "重启中..." : "立即重启 Daemon"}
                </Button>
              )}
              <Button size="xs" variant="ghost" onClick={() => setRestartDirtyLabels([])}>
                知道了
              </Button>
            </div>
          </div>
        )}

        <Group title="常规与外观">
          <Item
            label="登录时启动"
            meta={SETTINGS_META.launchAtLogin}
            desc="写入持久化开关；由外部 launchd plist 控制随登录拉起 qioqiod"
          >
            <Switch
              checked={st.launchAtLogin}
              disabled={offline}
              onChange={(v) => applySetting("launchAtLogin", { launchAtLogin: v })}
              label="登录时启动"
            />
          </Item>
          <Item
            label="关闭窗口时"
            meta={SETTINGS_META.closeBehavior}
            desc={
              st.closeBehavior === "hide"
                ? "仅隐藏窗口，Gateway 与后台服务继续运行"
                : "退出桌面壳进程（不影响独立的 launchd daemon）"
            }
          >
            <Select
              value={st.closeBehavior}
              disabled={offline}
              onChange={(v) => applySetting("closeBehavior", { closeBehavior: v as "hide" | "quit" })}
              options={[
                { value: "hide", label: "保持后台运行" },
                { value: "quit", label: "退出应用窗口" },
              ]}
              className="min-w-[165px]"
            />
          </Item>
          <Item label="主题外观" meta={SETTINGS_META.appearance}>
            <Segmented
              value={st.appearance}
              onChange={(v) => applySetting("appearance", { appearance: v })}
              options={[
                { value: "system", label: "跟随系统" },
                { value: "light", label: "浅色" },
                { value: "dark", label: "深色" },
              ]}
            />
          </Item>
          <Item
            label="文字字号"
            meta={SETTINGS_META.fontSize}
            desc={`全局按比例缩放所有文字（原基准 13px → 当前约 ${activeFontOption.bodyPx}px · ${activeFontOption.summary}）`}
          >
            <Segmented
              value={fontSizePreset}
              onChange={(v) => setFontSizePreset(v)}
              options={FONT_SIZE_PRESETS.map((opt) => ({
                value: opt.id,
                label: opt.label,
              }))}
            />
          </Item>
          <Item
            label="菜单栏图标"
            meta={SETTINGS_META.menubarIcon}
            desc="在 macOS 顶部菜单栏常驻显示 QioQio 图标，点击弹出快速状态与治理菜单"
          >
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
          <Item
            label="HTTPS MITM 解析"
            meta={SETTINGS_META.httpsInspection}
            desc="仅针对已登记且允许解析的 LLM Endpoint，需先在系统信任本地 CA"
          >
            <Switch
              checked={st.httpsInspection}
              disabled={offline}
              onChange={(v) => applySetting("httpsInspection", { httpsInspection: v })}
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
            meta={SETTINGS_META.storeBodies}
            desc="默认每侧截断 64KiB；关闭后仅保留元数据，不写正文"
          >
            <Switch
              checked={st.storeBodies}
              disabled={offline}
              onChange={(v) => applySetting("storeBodies", { storeBodies: v })}
              label="保存请求正文"
            />
          </Item>
          <Item
            label="开发模式（保留所有字段）"
            meta={SETTINGS_META.devMode}
            desc="正文不截断，并记录请求头、上游改写头、响应头与完整 URL"
          >
            <Switch
              checked={st.devMode}
              disabled={offline}
              onChange={(v) => applySetting("devMode", { devMode: v })}
              label="开发模式"
            />
          </Item>
          <Item
            label="脱敏 Authorization 与 API Key"
            meta={SETTINGS_META.redact}
            desc="对请求头与 query 里的凭据折叠掩码（如 Bearer sk-a…7890）"
          >
            <Switch
              checked={st.redact}
              disabled={offline}
              onChange={(v) => applySetting("redact", { redact: v })}
              label="脱敏"
            />
          </Item>
          <Item label="日志保留天数" meta={SETTINGS_META.logRetention}>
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
          <Item label="日志磁盘空间上限" meta={SETTINGS_META.logStorageLimitMb} desc="默认 5 GB">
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
              className="min-w-[145px]"
            />
          </Item>
          <StorageQuotaItem
            limitMb={st.logStorageLimitMb}
            connected={!offline}
            onToast={s.toast}
          />
        </Group>

        <Group
          title="网关限流与连接"
          footer="「网络接入模式」「服务端口」「TLS 指纹画像与 Egress Profile」归口于「网络与接入」模块；telemetry 仅本地保持 false（零外发遥测，已从界面收敛）。"
        >
          <Item
            label="上游连接等待上限"
            meta={SETTINGS_META.timeout}
            desc="映射到 gateway upstream_connect（收紧至 1–10 秒）"
          >
            <Select
              value={String(st.timeout)}
              disabled={offline}
              onChange={(v) => applySetting("timeout", { timeout: Number(v) })}
              options={["10", "30", "60", "120"].map((x) => ({ value: x, label: `${x} 秒` }))}
              className="min-w-[105px]"
            />
          </Item>
          <Item
            label="预发送建连重试次数"
            meta={SETTINGS_META.retries}
            desc="仅重试发送任何请求字节前的 TCP 建连瞬断/超时（0–5 次）"
          >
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
          <Item
            label="网关最大并发请求数"
            meta={SETTINGS_META.concurrency}
            desc="映射到前端在途请求信号量（1–512）"
          >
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
        </Group>

        <DisclosureSection
          title="实验性能力：BabelTele 上下文压缩"
          summary="实时热切换 · 按 Agent 在「Agents → 详情」单独开启"
          open={experimentalOpen}
          onToggle={() => setExperimentalOpen((v) => !v)}
        >
          <div className="divide-y divide-line">
            <div className="flex items-center justify-between gap-4 py-2.5">
              <div>
                <div className="flex items-center gap-2 text-[12.5px] font-medium">
                  <span>已启用优化的 Agent</span>
                  <Chip tone="ok">{SETTINGS_META.babelTele.effectTiming}</Chip>
                </div>
                <div className="text-[11px] text-fg-3">随时可一键全部重置为关闭</div>
              </div>
              <div className="flex items-center gap-2">
                <Chip tone={Object.keys(st.babelTeleAgents ?? {}).length > 0 ? "warn" : "neutral"}>
                  {Object.keys(st.babelTeleAgents ?? {}).length > 0
                    ? `${Object.keys(st.babelTeleAgents ?? {}).length} 个 Agent`
                    : "全部关闭"}
                </Chip>
                {Object.keys(st.babelTeleAgents ?? {}).length > 0 && (
                  <Button size="xs" disabled={offline} onClick={() => s.clearBabelTele()}>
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
                disabled={offline}
                onChange={(v) =>
                  s.setBabelTeleOptions({
                    compressionBackend: v as BabelTeleCompressionBackend,
                  })
                }
                options={[
                  { value: "deterministic", label: "Deterministic（规则）" },
                  { value: "llm", label: "LLM（BT-Core）" },
                ]}
                className="min-w-[190px]"
              />
            </div>
          </div>
        </DisclosureSection>

        <Group
          title="版本与运行态一致性"
          footer={`Control API: ${s.daemonCompatibility.controlOrigin}${s.appBuildInfo.appHomeDir ? ` · QIOQIO_HOME: ${s.appBuildInfo.appHomeDir}` : ""}`}
        >
          {(() => {
            const daemonInfo = s.runtime?.daemon ?? s.daemonHealth?.daemon;
            const compat = s.daemonCompatibility;
            const daemonRev = daemonInfo?.apiRevision ?? "未知";
            const daemonBuild = daemonInfo?.buildId ?? "旧版 Daemon（无构建元数据）";
            const daemonPid = s.runtime?.gateway.pid ?? s.runtime?.frontend.pid ?? "—";
            const daemonBin = daemonInfo?.binaryPath ?? "未上报";
            return (
              <>
                <Item
                  label="版本兼容状态"
                  desc={compat.detail}
                >
                  <div className="flex items-center gap-2.5">
                    <Chip
                      tone={
                        compat.status === "compatible"
                          ? "ok"
                          : compat.status === "build_skew"
                            ? "warn"
                            : compat.status === "unknown"
                              ? "neutral"
                              : "err"
                      }
                    >
                      {compat.headline}
                    </Chip>
                    <Button size="xs" onClick={() => s.retryConnection()}>
                      <RefreshCw className="size-3" /> 重新检测
                    </Button>
                  </div>
                </Item>
                <Item
                  label="QioQio App 构建"
                  desc={`Version ${s.appBuildInfo.version} · Git ${s.appBuildInfo.gitSha} · Profile ${s.appBuildInfo.buildProfile} · 期望 API rev ${s.appBuildInfo.expectedApiRevision}`}
                >
                  <span className="font-mono text-[11.5px] text-fg-2">{s.appBuildInfo.buildId}</span>
                </Item>
                <Item
                  label="运行中 Daemon 构建"
                  desc={`PID ${daemonPid} · API rev ${String(daemonRev)} · 路径：${daemonBin}`}
                >
                  <span className="font-mono text-[11.5px] text-fg-2">{daemonBuild}</span>
                </Item>
              </>
            );
          })()}
        </Group>

        <Group title="配置与服务控制">
          <Item
            label="导出配置快照"
            desc="设置、规则、路由组、Middleware/Hooks、Provider 元数据（零密钥）与能力治理配置"
          >
            <Button size="sm" onClick={exportConfig}>
              <Download className="size-3" /> 导出 JSON
            </Button>
          </Item>
          <Item label="恢复默认偏好设置" desc="将本页可编辑开关与数值还原为 canonical 默认值">
            <Button size="sm" disabled={offline} onClick={restoreDefaults}>
              <RotateCcw className="size-3" /> 恢复默认
            </Button>
          </Item>
          <Item label="Daemon 服务状态" desc={`Control API 127.0.0.1:${st.ports.control}`}>
            <div className="flex flex-wrap items-center gap-2.5">
              <StatusIndicator
                tone={!offline ? "emerald" : "zinc"}
                label={!offline ? "已连接" : "未连接"}
              />
              <Button
                size="sm"
                disabled={restartingDaemon || !canRestartFromHost}
                title={
                  canRestartFromHost
                    ? "通过 macOS launchd 重启 qioqio-daemon"
                    : "仅桌面应用支持通过 launchd 一键重启 Daemon"
                }
                onClick={() => void handleRestartDaemon()}
              >
                <RefreshCw className={`size-3 ${restartingDaemon ? "animate-spin" : ""}`} />{" "}
                {restartingDaemon ? "重启中..." : "重启 Daemon"}
              </Button>
              <Button
                size="sm"
                variant="danger"
                disabled={offline || restartingDaemon}
                onClick={() => {
                  if (window.confirm("停止 qioqio-daemon 后台服务？停止前将自动恢复已接管的系统代理。")) {
                    void api
                      .shutdown()
                      .then(() =>
                        s.toast({
                          tone: "info",
                          title: "正在停止 qioqio-daemon",
                          detail: "系统代理将在退出前自动恢复",
                        }),
                      )
                      .catch((e) =>
                        s.toast({
                          tone: "err",
                          title: "停止服务失败",
                          detail: String(e),
                        }),
                      );
                  }
                }}
              >
                <Power className="size-3" /> 停止服务
              </Button>
            </div>
          </Item>
        </Group>

        <Group
          title={`能力中心与扩展（Plugin API v${s.pluginApiVersion}）`}
          footer="Skills、Tools、外部 MCP、Agent 来源、冲突去重、策略与声明式插件统一归口至左侧「能力中心」管理。"
        >
          <Item
            label="声明式插件宿主"
            desc={`已加载 ${s.plugins.length} 个插件（已启用 ${s.plugins.filter((p) => p.state === "enabled").length} 个）；Deny-by-Default 权能隔离`}
          >
            <Button
              size="sm"
              onClick={() => {
                s.setCapabilitiesTab("plugins");
                s.setPage("capabilities");
              }}
            >
              打开插件管理 <ArrowRight className="size-3" />
            </Button>
          </Item>
          <Item
            label="Capability Center 与外部 MCP"
            desc={`已发现 ${s.capabilities.mcpServers.length} 个 MCP Server、${s.capabilities.skills.length} 个 Skills（外部目录只读）`}
          >
            <Button
              size="sm"
              onClick={() => {
                s.setCapabilitiesTab("mcp");
                s.setPage("capabilities");
              }}
            >
              打开能力中心 <ArrowRight className="size-3" />
            </Button>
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
      void refreshRequests();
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

  const clearAll = async () => {
    if (!window.confirm("确认清空全部请求记录、正文与独立附件？此操作不可恢复，不会影响任何规则、Provider 或配置。")) {
      return;
    }
    setBusy(true);
    try {
      const res = await api.clearAllStorage();
      setStats(res.stats);
      void refreshRequests();
      onToast({
        tone: "ok",
        title: "已清空全部日志与存储",
        detail: `共释放 ${bytes(res.freedBytes)}`,
      });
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
          <div className="text-[13px] font-medium text-fg">磁盘占用与清理</div>
          <div className="mt-0.5 text-[11.5px] leading-snug text-fg-3">
            {stats
              ? `已用 ${bytes(totalBytes)} / 上限 ${bytes(limitBytes)} · 文本 ${bytes(stats.textBodiesBytes)} · 附件 ${bytes(stats.mediaBytes)} · 元数据 ${bytes(stats.metaBytes + stats.eventsBytes)}`
              : connected
                ? "正在读取磁盘占用…"
                : "daemon 未连接，仅显示配置上限"}
          </div>
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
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
          <Button
            size="xs"
            variant="danger"
            disabled={!connected || busy || totalBytes === 0}
            onClick={() => void clearAll()}
          >
            清空全部存储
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
