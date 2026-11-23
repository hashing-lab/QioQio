import * as React from "react";
import { ChevronRight, Download, Upload } from "lucide-react";
import type {
  BabelTeleCompressionBackend,
  EgressTlsConfigSnapshot,
  EgressTlsFallbackMode,
  FingerprintProfilesSnapshot,
  IngressMode,
  StorageStats,
} from "@/lib/api/schema";
import { INGRESS_MODE_LABEL } from "@/lib/api/schema";
import { useQio } from "@/store/useQio";
import { api } from "@/lib/api/client";
import { bytes } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { cn } from "@/lib/cn";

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
      <div className="divide-y divide-line rounded-[10px] bg-black/[0.025] shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]">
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
    <div className="flex min-h-[44px] items-center gap-4 px-3.5 py-2">
      <div className="min-w-0 flex-1">
        <div className="text-[13px]">{label}</div>
        {desc && <div className="text-[11.5px] leading-snug text-fg-3">{desc}</div>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function Settings() {
  const s = useQio();
  const st = s.settings;
  const up = s.updateSettings;
  const [advanced, setAdvanced] = React.useState(false);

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
    <div className="thin-scroll h-full overflow-y-auto">
      <div className="mx-auto flex max-w-[680px] flex-col gap-6 px-5 pt-5 pb-10">
        <Group title="通用">
          <Item label="登录时启动" desc="启动 qioqiod 后台服务与菜单栏图标">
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
                ? "窗口隐藏，Gateway 与菜单栏继续运行"
                : "退出应用：停止 Gateway 并恢复原始代理"
            }
          >
            <Select
              value={st.closeBehavior}
              onChange={(v) => up({ closeBehavior: v as "hide" | "quit" })}
              options={[
                { value: "hide", label: "保持后台运行" },
                { value: "quit", label: "退出并恢复代理" },
              ]}
              className="w-[150px]"
            />
          </Item>
          <Item label="外观">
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
          <Item label="在菜单栏显示图标" desc="关闭后，只能通过 Dock 或 Spotlight 打开主窗口">
            <Switch
              checked={st.menubarIcon}
              onChange={(v) => up({ menubarIcon: v })}
              label="菜单栏图标"
            />
          </Item>
        </Group>

        <Group title="接入方式（可并存，非互斥单选）" footer="各接入方式独立开关；开启 ≠ 已生效，实际生效状态见「网络诊断」。">
          {(
            ["system_proxy", "cli_wrapper", "console_launch", "network_extension"] as IngressMode[]
          ).map((mode) => {
            const row = st.ingress.find((i) => i.mode === mode);
            const readOnly = mode === "network_extension";
            const offline = s.connection !== "open";
            return (
              <Item
                key={mode}
                label={INGRESS_MODE_LABEL[mode]}
                desc={
                  readOnly
                    ? "保留既有透明捕获路线，本轮只读展示（不重新实现）"
                    : row?.detail ??
                      (mode === "system_proxy"
                        ? "接管 macOS 系统代理，遵循系统代理的应用经过 QioQio"
                        : mode === "cli_wrapper"
                          ? "Shell 集成为终端命令注入代理环境变量"
                          : "控制台启动创建 Launch Session 与专属本地代理入口")
                }
              >
                <div className="flex items-center gap-2">
                  {row?.active && <Chip tone="ok">已生效</Chip>}
                  <Switch
                    checked={!!row?.enabled}
                    disabled={readOnly || offline || !row}
                    onChange={(v) => s.setIngressMode(mode, v)}
                    label={`启用 ${INGRESS_MODE_LABEL[mode]}`}
                  />
                </div>
              </Item>
            );
          })}
        </Group>

        <Group
          title="服务端口"
          footer="唯一配置落点为 daemon 的 PortsConfig（~/Library/Application Support/QioQio/config.json）；监听地址固定 127.0.0.1，启动前由后端做冲突检测。"
        >
          <PortItem
            label="HTTP Frontend"
            desc="系统代理与 CLI 接入的 HTTP 入口"
            value={st.ports.frontend}
            onSubmit={(n) => s.setPorts({ frontend: n })}
          />
          <PortItem
            label="Gateway"
            desc="本地 LLM Gateway"
            value={st.ports.gateway}
            onSubmit={(n) => s.setPorts({ gateway: n })}
          />
          <PortItem
            label="SOCKS5 Frontend"
            desc="第一版仅 TCP CONNECT"
            value={st.ports.socks}
            onSubmit={(n) => s.setPorts({ socks: n })}
          />
          <Item label="Console Launch 端口池" desc="每个 Launch Session 分配的动态 loopback 端口区间">
            <LaunchPoolInput
              value={st.ports.launchPool}
              onSubmit={([lo, hi]) => s.setPorts({ launchPool: [lo, hi] })}
            />
          </Item>
          <Item label="上游（Upstream）" desc="用户自己的上游代理（如 Clash 127.0.0.1:7890）；auto=自动，none=直连。它不是 QioQio 的监听端口。">
            <UpstreamInput value={st.ports.upstream} onSubmit={(v) => s.setPorts({ upstream: v })} />
          </Item>
          <Item label="Internal MITM" desc="仅 Frontend 携带私有 token 访问；UI 不提供修改入口">
            <span className="font-mono text-[12px] text-fg-2">
              127.0.0.1:{st.ports.mitm}（只读）
            </span>
          </Item>
          <Item label="Control API" desc="UI 经 UDS/token 桥访问，不直连该端口">
            <span className="font-mono text-[12px] text-fg-2">
              127.0.0.1:{st.ports.control}（只读）
            </span>
          </Item>
          <Item label="HTTPS 解析" desc="需要信任 QioQio 本地证书；关闭后所有请求只能透传">
            <Switch
              checked={st.httpsInspection}
              onChange={(v) => up({ httpsInspection: v })}
              label="HTTPS 解析"
            />
          </Item>
        </Group>

        <Group
          title="隐私与日志"
          footer="请求正文经 gzip 压缩与内容去重持久化落盘；内联 Base64 大文件自动剥离独立存放，二进制大文件流式透传且跳过正文捕获。超过磁盘上限时自动优先清理独立附件，再清空最旧 1/5 历史记录。"
        >
          <Item
            label="保存请求正文"
            desc="保存请求/响应文本正文（默认每侧最多 64KiB，含 Base64 附件时自动剥离并完整保留文本）；在「流量 › 请求详情 › Exchange」查看。"
          >
            <Switch
              checked={st.storeBodies}
              onChange={(v) => up({ storeBodies: v })}
              label="保存请求正文"
            />
          </Item>
          <Item
            label="开发模式（保留所有字段）"
            desc="正文不再截断，并额外记录请求头、实际发往上游的请求头、响应头与 URL。仅供本机调试；重启 daemon 生效。"
          >
            <Switch checked={st.devMode} onChange={(v) => up({ devMode: v })} label="开发模式" />
          </Item>
          <Item label="日志保留">
            <Select
              value={String(st.logRetention)}
              onChange={(v) => up({ logRetention: Number(v) })}
              options={[
                { value: "1", label: "1 天" },
                { value: "7", label: "7 天" },
                { value: "30", label: "30 天" },
              ]}
              className="w-[90px]"
            />
          </Item>
          <Item
            label="日志磁盘空间上限"
            desc="超出后自动清空最旧 1/5 的旧历史部分（优先淘汰可丢失的大文件附件，尽量保留文本与统计）"
          >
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
              className="w-[125px]"
            />
          </Item>
          <StorageQuotaItem
            limitMb={st.logStorageLimitMb}
            connected={s.connection === "open"}
            onToast={s.toast}
          />
          <Item
            label="脱敏 Authorization 与 API Key"
            desc="开发模式下，请求头与 query 里的凭据值显示为指纹（如 Bearer sk-a…7890）；关闭后保留原值。"
          >
            <Switch checked={st.redact} onChange={(v) => up({ redact: v })} label="脱敏" />
          </Item>
        </Group>

        <section>
          <button
            onClick={() => setAdvanced((v) => !v)}
            className="mb-1.5 flex items-center gap-1 px-1 text-[12px] font-semibold text-fg-2 hover:text-fg"
            aria-expanded={advanced}
          >
            <ChevronRight
              className={cn("size-3.5 transition-transform", advanced && "rotate-90")}
            />
            高级
          </button>
          {advanced && (
            <div className="divide-y divide-line rounded-[10px] bg-black/[0.025] shadow-[0_0_0_0.5px_var(--qq-line-strong)] dark:bg-white/[0.03]">
              <Item label="上游超时" desc="流式请求的总超时">
                <Select
                  value={String(st.timeout)}
                  onChange={(v) => up({ timeout: Number(v) })}
                  options={["60", "120", "300"].map((x) => ({ value: x, label: `${x} 秒` }))}
                  className="w-[90px]"
                />
              </Item>
              <Item label="失败重试次数" desc="仅对 429 / 连接错误重试，不重试已开始输出的流">
                <Select
                  value={String(st.retries)}
                  onChange={(v) => up({ retries: Number(v) })}
                  options={["0", "1", "2", "3"].map((x) => ({ value: x, label: x }))}
                  className="w-[70px]"
                />
              </Item>
              <Item label="最大并发上游连接">
                <Select
                  value={String(st.concurrency)}
                  onChange={(v) => up({ concurrency: Number(v) })}
                  options={["8", "16", "32", "64"].map((x) => ({ value: x, label: x }))}
                  className="w-[70px]"
                />
              </Item>
              <Item label="匿名使用统计">
                <Switch
                  checked={st.telemetry}
                  onChange={(v) => up({ telemetry: v })}
                  label="匿名使用统计"
                />
              </Item>
              <Item
                label="BabelTele 上下文压缩（实验性）"
                desc="默认全部关闭；请在「应用 / Agents」检查器中为单个 Agent 开启观察模式、方案 A 或方案 B。"
              >
                <div className="flex items-center gap-2">
                  <Chip tone={Object.keys(st.babelTeleAgents ?? {}).length > 0 ? "warn" : "neutral"}>
                    {Object.keys(st.babelTeleAgents ?? {}).length > 0
                      ? `${Object.keys(st.babelTeleAgents ?? {}).length} 个 Agent 已配置`
                      : "全部关闭"}
                  </Chip>
                  {Object.keys(st.babelTeleAgents ?? {}).length > 0 && (
                    <Button size="sm" onClick={() => s.clearBabelTele()}>
                      全部关闭
                    </Button>
                  )}
                </div>
              </Item>
              <Item
                label="BabelTele 压缩引擎"
                desc={`Deterministic 为本地零成本规则引擎；LLM 为 BT-Core 语义压缩（阈值 ≥ ${st.babelTeleOptions?.llmMinSegmentTokens ?? 2000} tokens，默认关闭思考）。`}
              >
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
                  className="w-[180px]"
                />
              </Item>
            </div>
          )}
        </section>

        <FingerprintAndEgressGroup connected={s.connection === "open"} onToast={s.toast} />

        <Group title="配置">
          <Item label="导出配置" desc="规则、Provider（不含密钥）、白名单与设置">
            <Button size="sm" onClick={exportConfig}>
              <Download className="size-3" /> 导出…
            </Button>
          </Item>
          <Item label="导入配置" desc="导入前会显示差异并备份当前配置">
            <Button
              size="sm"
              onClick={() =>
                s.toast({
                  tone: "info",
                  title: "原型中未实现文件选择",
                  detail: "正式版会先显示将要变更的规则与 Provider",
                })
              }
            >
              <Upload className="size-3" /> 导入…
            </Button>
          </Item>
          <Item label="首次启动引导">
            <Button size="sm" onClick={() => s.setOnboarding(true)}>
              重新运行
            </Button>
          </Item>
        </Group>
      </div>
    </div>
  );
}

/** 分项端口编辑（00-port-map.md §6）：提交走 PATCH /api/config ports；冲突由后端校验并返回 409。 */
function PortItem({
  label,
  desc,
  value,
  onSubmit,
}: {
  label: string;
  desc?: string;
  value: number;
  onSubmit: (n: number) => void;
}) {
  const [v, setV] = React.useState(String(value));
  React.useEffect(() => setV(String(value)), [value]);
  const n = Number(v);
  const valid = Number.isFinite(n) && n >= 1024 && n <= 65535 && n !== value;
  return (
    <Item label={label} desc={desc}>
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (valid) onSubmit(n);
        }}
      >
        <Input
          value={v}
          onChange={(e) => setV(e.target.value.replace(/\D/g, ""))}
          className="w-[80px] text-right font-mono tabular"
          aria-label={label}
        />
        <Button size="sm" type="submit" disabled={!valid}>
          应用
        </Button>
      </form>
    </Item>
  );
}

function LaunchPoolInput({
  value,
  onSubmit,
}: {
  value: [number, number];
  onSubmit: (range: [number, number]) => void;
}) {
  const [v, setV] = React.useState(`${value[0]}-${value[1]}`);
  React.useEffect(() => setV(`${value[0]}-${value[1]}`), [value[0], value[1]]);
  const m = v.match(/^(\d+)\s*-\s*(\d+)$/);
  const lo = m ? Number(m[1]) : NaN;
  const hi = m ? Number(m[2]) : NaN;
  const valid =
    Number.isFinite(lo) &&
    Number.isFinite(hi) &&
    lo >= 1024 &&
    hi <= 65535 &&
    lo < hi &&
    (lo !== value[0] || hi !== value[1]);
  return (
    <form
      className="flex gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (valid) onSubmit([lo, hi]);
      }}
    >
      <Input
        value={v}
        onChange={(e) => setV(e.target.value)}
        className="w-[120px] text-right font-mono tabular"
        aria-label="Launch 端口池"
      />
      <Button size="sm" type="submit" disabled={!valid}>
        应用
      </Button>
    </form>
  );
}

function UpstreamInput({
  value,
  onSubmit,
}: {
  value: string;
  onSubmit: (v: string) => void;
}) {
  const [v, setV] = React.useState(value);
  React.useEffect(() => setV(value), [value]);
  const valid =
    (v === "auto" || v === "none" || /^https?:\/\/.+:\d+$/.test(v.trim())) && v !== value;
  return (
    <form
      className="flex gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        if (valid) onSubmit(v.trim());
      }}
    >
      <Input
        value={v}
        onChange={(e) => setV(e.target.value)}
        className="w-[220px] font-mono"
        aria-label="上游"
      />
      <Button size="sm" type="submit" disabled={!valid}>
        应用
      </Button>
    </form>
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
      /* daemon 不可用时保持空态 */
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
        detail: `释放 ${bytes(res.freedBytes)}（文本请求/响应与元数据已完整保留）`,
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
        detail: `释放 ${bytes(res.freedBytes)}（元数据与 Token 用量统计已保留）`,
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
    <div className="flex flex-col gap-2 px-3.5 py-2.5">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-[13px]">存储占用与清理</div>
          <div className="text-[11.5px] leading-snug text-fg-3">
            {stats
              ? `已用 ${bytes(totalBytes)} / 上限 ${bytes(limitBytes)} · 文本正文 ${bytes(stats.textBodiesBytes)} · 独立附件 ${bytes(stats.mediaBytes)} · 元数据与事件 ${bytes(stats.metaBytes + stats.eventsBytes)}`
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

function FingerprintAndEgressGroup({
  connected,
  onToast,
}: {
  connected: boolean;
  onToast: (t: { tone: "ok" | "err" | "info"; title: string; detail?: string }) => void;
}) {
  const [fpSnap, setFpSnap] = React.useState<FingerprintProfilesSnapshot | null>(null);
  const [egressSnap, setEgressSnap] = React.useState<EgressTlsConfigSnapshot | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [target, setTarget] = React.useState("provider:openai");
  const [preset, setPreset] = React.useState("chrome_131");
  const [fallbackMode, setFallbackMode] = React.useState<EgressTlsFallbackMode>("strict");
  const [bindInputs, setBindInputs] = React.useState<Record<string, string>>({});

  const load = React.useCallback(async () => {
    if (!connected) return;
    try {
      const [fp, eg] = await Promise.all([api.fingerprintProfiles(), api.egressTlsConfig()]);
      setFpSnap(fp);
      setEgressSnap(eg);
      if (eg.availablePresets.length > 0 && !eg.availablePresets.includes(preset)) {
        setPreset(eg.availablePresets[0]);
      }
    } catch {
      /* daemon 不可用或未就绪时保留空态 */
    }
  }, [connected, preset]);

  React.useEffect(() => {
    void load();
  }, [load]);

  const bindJa4 = async (ja4: string, appName: string) => {
    const trimmed = appName.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const next = await api.upsertFingerprintBinding({ ja4, appName: trimmed });
      setFpSnap(next);
      onToast({ tone: "ok", title: "已保存手工 JA4 绑定", detail: `${ja4} -> ${trimmed}` });
    } catch (e) {
      onToast({ tone: "err", title: "保存绑定失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const revokeJa4 = async (ja4: string) => {
    setBusy(true);
    try {
      const next = await api.deleteFingerprintBinding(ja4);
      setFpSnap(next);
      onToast({ tone: "ok", title: "已撤销手工绑定", detail: ja4 });
    } catch (e) {
      onToast({ tone: "err", title: "撤销失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const saveEgressBinding = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = target.trim();
    if (!trimmed) return;
    setBusy(true);
    try {
      const next = await api.patchEgressTlsConfig({
        target: trimmed,
        binding: { enabled: true, profile: preset, fallbackMode },
      });
      setEgressSnap(next);
      onToast({ tone: "ok", title: "已更新出站 TLS Profile", detail: `${trimmed} -> ${preset}` });
    } catch (err) {
      onToast({ tone: "err", title: "更新失败", detail: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const removeEgressBinding = async (tgt: string) => {
    setBusy(true);
    try {
      const next = await api.patchEgressTlsConfig({ removeTarget: tgt });
      setEgressSnap(next);
      onToast({ tone: "ok", title: "已恢复默认标准栈", detail: tgt });
    } catch (err) {
      onToast({ tone: "err", title: "移除失败", detail: String(err) });
    } finally {
      setBusy(false);
    }
  };

  const manualByJa4 = new Map((fpSnap?.manualBindings ?? []).map((b) => [b.ja4, b]));
  const presets = egressSnap?.availablePresets ?? ["chrome_131", "firefox_133", "safari_18", "okhttp_4"];
  const egressEntries = Object.entries(egressSnap?.profiles ?? {});

  return (
    <Group
      title="TLS 指纹、归因与 Egress Profile"
      footer="入站 JA4/JA3 仅做被动辅助标注与手工绑定，绝不进入 PolicyEvaluator 策略键；出站 TLS 伪装默认走 standard 原生栈，仅按显式 target 启用。"
    >
      <Item
        label="QUIC Initial 实时采集状态"
        desc={
          fpSnap?.quicCapability.reason ??
          "当前仅监听 TCP 代理端口；解耦版 RFC 9001/9369 QUIC Initial 与 JA4 q 解析器已就绪。"
        }
      >
        <Chip tone="neutral">{fpSnap?.quicCapability.status ?? "unobservable"}</Chip>
      </Item>

      <div className="px-3.5 py-2.5">
        <div className="mb-1.5 flex items-center justify-between">
          <span className="text-[13px]">入站 JA4 指纹画像（{fpSnap?.profiles.length ?? 0}）</span>
          <span className="text-[11px] text-fg-3">
            手工绑定 {fpSnap?.manualBindings.length ?? 0} 项
          </span>
        </div>
        {!fpSnap || fpSnap.profiles.length === 0 ? (
          <div className="text-[11.5px] text-fg-3">
            {connected ? "暂未采集到入站 TLS JA4 样本" : "daemon 未连接"}
          </div>
        ) : (
          <div className="flex flex-col gap-2">
            {fpSnap.profiles.slice(0, 8).map((prof) => {
              const bound = manualByJa4.get(prof.ja4);
              const draft = bindInputs[prof.ja4] ?? bound?.appName ?? prof.suggestedApp ?? "";
              return (
                <div
                  key={prof.ja4}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-[8px] border border-line bg-black/[0.015] px-2.5 py-1.5 dark:bg-white/[0.02]"
                >
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-mono text-[11px]">{prof.ja4}</span>
                      <Chip tone={prof.ambiguous ? "warn" : "neutral"}>
                        {prof.ambiguous ? "共享碰撞" : prof.suggestedApp ?? "未确定"}
                      </Chip>
                      {bound && <Chip tone="violet">手工: {bound.appName}</Chip>}
                    </div>
                    <div className="text-[11px] text-fg-3">
                      观测 {prof.totalObservations} 次 · 已知应用:{" "}
                      {prof.observedApps.length > 0 ? prof.observedApps.join(", ") : "暂无强 PID"}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <Input
                      value={draft}
                      onChange={(e) =>
                        setBindInputs((prev) => ({ ...prev, [prof.ja4]: e.target.value }))
                      }
                      placeholder="应用名"
                      className="h-7 w-[110px] text-[11px]"
                      aria-label={`绑定 ${prof.ja4}`}
                    />
                    <Button
                      size="xs"
                      disabled={!connected || busy || !draft.trim()}
                      onClick={() => void bindJa4(prof.ja4, draft)}
                    >
                      绑定
                    </Button>
                    {bound && (
                      <Button
                        size="xs"
                        disabled={!connected || busy}
                        onClick={() => void revokeJa4(prof.ja4)}
                      >
                        撤销
                      </Button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      <div className="px-3.5 py-2.5">
        <div className="mb-1.5 text-[13px]">出站 Egress TLS Profile（仅按显式目标生效）</div>
        {egressEntries.length > 0 ? (
          <div className="mb-2 flex flex-col gap-1.5">
            {egressEntries.map(([tgt, cfg]) => (
              <div
                key={tgt}
                className="flex items-center justify-between gap-2 rounded-[8px] border border-line px-2.5 py-1.5 text-[11.5px]"
              >
                <span className="font-mono">
                  {tgt} · {cfg.profile} · {cfg.fallbackMode}
                  {cfg.enabled ? "" : "（停用）"}
                </span>
                <Button
                  size="xs"
                  disabled={!connected || busy}
                  onClick={() => void removeEgressBinding(tgt)}
                >
                  移除
                </Button>
              </div>
            ))}
          </div>
        ) : (
          <div className="mb-2 text-[11.5px] text-fg-3">
            当前全部目标均走标准原生 TLS 栈（standard）
          </div>
        )}
        <form className="flex flex-wrap items-center gap-1.5" onSubmit={(e) => void saveEgressBinding(e)}>
          <Input
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            placeholder="provider:openai / host:..."
            className="h-7 w-[180px] font-mono text-[11.5px]"
            aria-label="Egress 目标"
          />
          <Select
            value={preset}
            onChange={setPreset}
            options={presets.map((p) => ({ value: p, label: p }))}
            className="w-[130px]"
          />
          <Select
            value={fallbackMode}
            onChange={(v) => setFallbackMode(v as EgressTlsFallbackMode)}
            options={[
              { value: "strict", label: "strict" },
              { value: "compatibility", label: "compatibility" },
            ]}
            className="w-[125px]"
          />
          <Button size="sm" type="submit" disabled={!connected || busy || !target.trim()}>
            添加 / 更新
          </Button>
        </form>
      </div>
    </Group>
  );
}
