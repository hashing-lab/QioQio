import * as React from "react";
import { Dialog } from "@base-ui/react/dialog";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  KeyRound,
  Laptop,
  MinusCircle,
  Network,
  Server,
  ShieldCheck,
  Terminal,
  X,
  XCircle,
} from "lucide-react";
import type { IngressMode } from "@/data/types";
import { INGRESS_MODE_LABEL } from "@/lib/api/schema";
import { ApiError, api } from "@/lib/api/client";
import type { EnvCheckResult, GatewayTestRequestResult, OnboardingBackupResult, RuntimeStatus } from "@/lib/api/schema";
import { useQio } from "@/store/useQio";
import { refreshDiscovery } from "@/store/serverSync";
import { windowRef } from "@/components/ui/window-ref";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Spinner } from "@/components/ui/controls";
import { QioLogo } from "@/components/agents/AgentIcon";
import { cn } from "@/lib/cn";

const STEPS = [
  "检查 macOS 环境",
  "检查 Daemon 与端口",
  "选择接入方式",
  "保存原始代理配置",
  "配置第一个 Provider",
  "执行测试请求",
  "启用接管",
];

type ItemState = "pending" | "running" | "ok" | "warn" | "err" | "off";

type CheckRow = { label: string; state: ItemState; detail?: string };

type StepRun<T> = { status: "idle" | "running" | "ok" | "error"; data?: T; error?: string };

/**
 * 7 步引导真实化（08_STAGE_7 C / 00-ui-migration-map.md §1 Onboarding 行）：
 * 每一步读取真实后端结果（env-check / daemon health / backup / provider / test-request），
 * 步骤动画保留但由真实检查结果驱动；「快照已保存」仅在 backup 200 后显示真实路径。
 */
export function Onboarding() {
  const s = useQio();
  const [step, setStep] = React.useState(0);

  // step 0：POST /api/onboarding/env-check
  const [env, setEnv] = React.useState<StepRun<EnvCheckResult>>({ status: "idle" });
  // step 1：GET /api/daemon/health（RuntimeStatus，含端口）
  const [gw, setGw] = React.useState<StepRun<RuntimeStatus>>({ status: "idle" });
  // step 3：POST /api/onboarding/backup（真实快照路径）
  const [backup, setBackup] = React.useState<StepRun<OnboardingBackupResult>>({ status: "idle" });
  // step 4：POST /api/onboarding/provider
  const [provider, setProvider] = React.useState<StepRun<{ name: string }>>({ status: "idle" });
  const [providerPreset, setProviderPreset] = React.useState("anthropic");
  const [providerKey, setProviderKey] = React.useState("");
  // step 5：POST /api/gateway/test-request
  const [test, setTest] = React.useState<StepRun<GatewayTestRequestResult>>({ status: "idle" });

  React.useEffect(() => {
    if (s.onboardingOpen) {
      setStep(0);
      setEnv({ status: "idle" });
      setGw({ status: "idle" });
      setBackup({ status: "idle" });
      setProvider({ status: "idle" });
      setTest({ status: "idle" });
      setProviderKey("");
    }
  }, [s.onboardingOpen]);

  const runEnv = React.useCallback(() => {
    setEnv({ status: "running" });
    api
      .onboardingEnvCheck()
      .then((r) => setEnv({ status: "ok", data: r }))
      .catch((e) => setEnv({ status: "error", error: msg(e) }));
  }, []);
  const runGw = React.useCallback(() => {
    setGw({ status: "running" });
    api
      .daemonHealth()
      .then((r) => setGw({ status: "ok", data: r }))
      .catch((e) => setGw({ status: "error", error: msg(e) }));
  }, []);
  const runBackup = React.useCallback(() => {
    setBackup({ status: "running" });
    api
      .onboardingBackup()
      .then((r) => setBackup({ status: "ok", data: r }))
      .catch((e) => setBackup({ status: "error", error: msg(e) }));
  }, []);
  const runTest = React.useCallback(() => {
    setTest({ status: "running" });
    const hasConfiguredProvider =
      provider.status === "ok" ||
      s.providers.some((p) => p.enabled && (p.local || p.keyStored));
    api
      .gatewayTestRequest({ dryRun: !hasConfiguredProvider })
      .then((r) => setTest({ status: "ok", data: r }))
      .catch((e) => setTest({ status: "error", error: msg(e) }));
  }, [provider.status, s.providers]);

  // 进入相应步骤时自动执行真实检查（失败显示错误与重试，不用定时器伪造进度）。
  React.useEffect(() => {
    if (!s.onboardingOpen) return;
    if (step === 0 && env.status === "idle") runEnv();
    if (step === 1 && gw.status === "idle") runGw();
    if (step === 3 && backup.status === "idle") runBackup();
    if (step === 5 && test.status === "idle") runTest();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [step, s.onboardingOpen]);

  // 第 6 步摘要使用真实发现结果。
  React.useEffect(() => {
    if (step === 6) void refreshDiscovery();
  }, [step]);

  const envRows: CheckRow[] = React.useMemo(() => {
    if (env.status === "running")
      return [
        { label: "检查 macOS 版本", state: "running" },
        { label: "检查 networksetup 可用性", state: "running" },
        { label: "读取现有代理 / PAC 配置", state: "running" },
        { label: "检测端口占用", state: "running" },
      ];
    if (env.status === "error")
      return [{ label: `环境检查失败：${env.error}`, state: "err" as ItemState }];
    const r = env.data;
    if (!r) return [];
    const proxy = Object.keys(r.existingProxy ?? {}).length
      ? "已存在代理/PAC 配置（接管前会完整备份）"
      : "未检测到现有代理配置";
    return [
      { label: `macOS ${r.macOS}`, state: "ok" },
      {
        label: "networksetup 可用",
        state: r.networksetupAvailable ? "ok" : "warn",
        detail: r.networksetupAvailable ? undefined : "系统代理接管不可用，仅 CLI 接入可",
      },
      { label: proxy, state: "ok" },
      {
        label: r.conflictPorts.length
          ? `端口冲突：${r.conflictPorts.map((c) => `${c.port}${c.holder ? `（${c.holder}）` : ""}`).join("、")}`
          : "无端口冲突",
        state: r.conflictPorts.length ? "warn" : "ok",
      },
    ];
  }, [env]);

  const gwRows: CheckRow[] = React.useMemo(() => {
    if (gw.status === "running")
      return [
        { label: "连接 Daemon（GET /api/daemon/health）", state: "running" },
        { label: "读取服务端口配置", state: "pending" },
      ];
    if (gw.status === "error")
      return [
        {
          label: `Daemon 不可达：${gw.error}`,
          state: "err" as ItemState,
        },
        { label: "修复入口：启动 qioqiod 后点「重试」", state: "pending" as ItemState },
      ];
    const r = gw.data;
    if (!r) return [];
    // 契约 §1.1 四态：disabled = 用户有意未启用，不是故障（≠ down）。
    const st = (state: string): ItemState =>
      state === "ok" ? "ok" : state === "degraded" ? "warn" : state === "disabled" ? "off" : "err";
    return [
      { label: `Daemon 阶段：${r.phase}`, state: "ok" },
      { label: `Gateway 127.0.0.1:${r.gateway.port}`, state: st(r.gateway.state) },
      { label: `HTTP Frontend 127.0.0.1:${r.frontend.port}`, state: st(r.frontend.state) },
      {
        label: `SOCKS5 127.0.0.1:${r.socks.port}${r.socks.state === "disabled" ? "（未启用，可在设置中开启）" : ""}`,
        state: st(r.socks.state),
      },
      { label: `Internal MITM 127.0.0.1:${r.mitm.port}（内部，只读）`, state: st(r.mitm.state) },
      // UI 正在与之通信的就是 Control API；端口读真实配置（不再硬编码 18082）。
      { label: `Control API 127.0.0.1:${s.settings.ports.control}（UI 经 token 桥访问）`, state: "ok" },
    ];
  }, [gw, s.settings.ports.control]);

  const testRows: CheckRow[] = React.useMemo(() => {
    if (test.status === "running")
      return [
        { label: "请求 → Gateway", state: "ok" },
        { label: "Gateway → Provider（真实探测请求）", state: "running" },
        { label: "等待响应…", state: "pending" },
      ];
    if (test.status === "error") return [{ label: `测试请求失败：${test.error}`, state: "err" as ItemState }];
    const r = test.data;
    if (!r) return [];
    return [
      { label: "请求 → Gateway", state: "ok" },
      { label: "Gateway → Provider", state: r.ok ? "ok" : "err" },
      { label: `响应 ← 首 Token ${Math.round(r.ttftMs)} ms（marker ${r.marker}）`, state: r.ok ? "ok" : "err" },
    ];
  }, [test]);

  const readyByStep = [
    env.status === "ok", // 0
    gw.status === "ok", // 1
    true, // 2：接入方式可跳过
    backup.status === "ok", // 3
    provider.status === "ok", // 4（可用「稍后配置」跳过）
    test.status === "ok" && test.data?.ok === true, // 5
    true, // 6
  ][step];

  const saveProvider = async () => {
    const preset = PROVIDER_PRESETS.find((p) => p.id === providerPreset)!;
    setProvider({ status: "running" });
    try {
      const created = await api.onboardingProvider({
        provider: {
          id: `onboarding-${preset.id}-${Date.now().toString(36).slice(-4)}`,
          name: preset.name,
          baseUrl: preset.baseUrl,
          protocol: preset.protocol,
          hosts: [hostOf(preset.baseUrl)],
          keyStored: false,
          enabled: true,
          health: "unknown",
        },
        key: providerKey || undefined,
      });
      // Key 已随请求交给后端写入 Keychain；UI 立即丢弃明文，不回显。
      setProviderKey("");
      setProvider({ status: "ok", data: { name: created.name } });
    } catch (e) {
      setProvider({ status: "error", error: msg(e) });
    }
  };

  const finish = () => {
    s.finishOnboarding();
    s.toast({
      tone: "ok",
      title: "设置完成",
      detail: "所有 Agent 默认「保持原模型」（keep）：先观察，不改写",
    });
  };

  return (
    <Dialog.Root
      open={s.onboardingOpen}
      onOpenChange={(v) =>
        v ? s.setOnboarding(true) : useQio.setState({ onboardingOpen: false, onboarded: true })
      }
    >
      <Dialog.Portal container={windowRef}>
        <Dialog.Backdrop className="absolute inset-0 z-[90] bg-black/25 backdrop-blur-[2px] dark:bg-black/50" />
        <Dialog.Popup className="shadow-pop absolute top-1/2 left-1/2 z-[91] flex h-[min(540px,calc(100%-40px))] w-[min(760px,calc(100%-32px))] -translate-x-1/2 -translate-y-1/2 overflow-hidden rounded-[14px] bg-raised outline-none">
          <aside className="hidden w-[220px] shrink-0 flex-col border-r border-line bg-side p-5 sm:flex">
            <div className="mb-5 flex items-center gap-2">
              <QioLogo size={26} />
              <div>
                <Dialog.Title className="text-[14px] font-semibold">欢迎使用 QioQio</Dialog.Title>
                <div className="text-[11px] text-fg-3">约 1 分钟完成设置</div>
              </div>
            </div>
            <ol className="flex flex-col gap-1">
              {STEPS.map((t, i) => (
                <li
                  key={t}
                  className={cn(
                    "flex items-center gap-2.5 rounded-[7px] px-2 py-1.5 text-[12.5px]",
                    i === step
                      ? "bg-black/[0.07] font-medium dark:bg-white/10"
                      : i < step
                        ? "text-fg-2"
                        : "text-fg-3",
                  )}
                >
                  <span
                    className={cn(
                      "flex size-[18px] items-center justify-center rounded-full text-[10.5px] font-semibold",
                      i < step
                        ? "bg-ok text-white"
                        : i === step
                          ? "bg-accent text-white"
                          : "border border-line-strong",
                    )}
                  >
                    {i < step ? <Check className="size-3" strokeWidth={3} /> : i + 1}
                  </span>
                  {t}
                </li>
              ))}
            </ol>
          </aside>
          <div className="flex min-w-0 flex-1 flex-col">
            <div className="flex items-center px-6 pt-5">
              <span className="text-[11px] font-medium text-fg-3">
                步骤 {step + 1} / {STEPS.length}
              </span>
              <Dialog.Close
                aria-label="稍后设置"
                className="ml-auto flex size-6 items-center justify-center rounded-full text-fg-3 hover:bg-hover hover:text-fg"
              >
                <X className="size-3.5" />
              </Dialog.Close>
            </div>
            <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-6 pt-2 pb-4">
              <h2 className="mb-1 text-[18px] font-semibold tracking-tight">{STEPS[step]}</h2>
              {step === 0 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    QioQio 是本机 AI 流量控制中心：接管 AI 应用的 LLM
                    请求，按你的规则路由到不同模型与 Provider。以下结果来自真实环境检查（POST
                    /api/onboarding/env-check）。
                  </p>
                  <CheckList rows={envRows} />
                  {env.status === "error" && (
                    <Button size="sm" className="mt-3" onClick={runEnv}>
                      重试
                    </Button>
                  )}
                </>
              )}
              {step === 1 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    qioqiod 是独立的后台服务，关闭窗口或 UI
                    崩溃都不会让它停止，也不会让系统代理处于错误状态。各服务端口相互独立、只监听
                    127.0.0.1。
                  </p>
                  <CheckList rows={gwRows} />
                  {gw.status === "error" && (
                    <Button size="sm" className="mt-3" onClick={runGw}>
                      重试
                    </Button>
                  )}
                </>
              )}
              {step === 2 && (
                <>
                  <div className="mt-3 flex flex-col gap-2">
                    {(
                      ["system_proxy", "cli_wrapper", "console_launch"] as IngressMode[]
                    ).map((mode) => (
                      <ModeCard
                        key={mode}
                        mode={mode}
                        icon={
                          mode === "system_proxy" ? (
                            <Laptop />
                          ) : mode === "cli_wrapper" ? (
                            <Terminal />
                          ) : (
                            <Server />
                          )
                        }
                      />
                    ))}
                    <div className="flex items-center gap-2 rounded-[10px] px-3.5 py-2.5 text-left opacity-60 shadow-[inset_0_0_0_0.5px_var(--qq-line-strong)]">
                      <span className="mt-0.5 [&_svg]:size-5 text-fg-2">
                        <Network />
                      </span>
                      <span>
                        <span className="block text-[13px] font-medium">
                          Network Extension（只读展示）
                        </span>
                        <span className="mt-0.5 block text-[12px] leading-snug text-fg-2">
                          保留既有透明捕获路线，本轮不重新实现；接入方式可并存，互不排斥。
                        </span>
                      </span>
                    </div>
                  </div>
                  <div className="mt-4 flex gap-2 rounded-[9px] bg-warn-soft px-3 py-2.5 text-[12px] leading-relaxed">
                    <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-warn" />
                    <span>
                      <b>接管不等于能解析所有请求。</b>
                      证书固定的应用、不遵循系统代理的应用和不兼容的协议无法被解析或改写——QioQio
                      会对它们安全透传，或在「绕过列表」中直接放行，不会强行改写。
                    </span>
                  </div>
                  {s.settings.ingress.some(
                    (i) => i.mode === "system_proxy" && i.enabled,
                  ) && (
                    <div className="mt-3 flex items-center gap-2 text-[12px] text-fg-2">
                      <ShieldCheck className="size-4 text-ok" /> HTTPS 解析需要信任「QioQio Local
                      CA」到登录钥匙串（仅本机有效，可随时移除；信任操作由系统钥匙串完成）
                    </div>
                  )}
                </>
              )}
              {step === 3 && (
                <>
                  <p className="mb-3 text-[12.5px] text-fg-2">
                    修改前保存每个网络服务的完整代理配置到 Recovery
                    Journal。停止接管、退出或故障时都会恢复到这份快照；如果运行期间你或其他程序修改了代理，QioQio
                    会先询问，不会直接覆盖。
                  </p>
                  {backup.status === "running" && (
                    <div className="flex items-center gap-2 text-[12.5px] text-fg-2">
                      <Spinner className="size-3.5 text-accent" /> 正在快照当前系统代理配置（POST
                      /api/onboarding/backup）…
                    </div>
                  )}
                  {backup.status === "ok" && backup.data && (
                    <div className="mt-3 flex items-start gap-2 text-[12px] text-ok">
                      <CheckCircle2 className="mt-px size-4 shrink-0" />
                      <span>
                        快照已保存到 <span className="font-mono">{backup.data.snapshotPath}</span>
                        （真实写入 Recovery Journal，先落盘、后改代理）
                      </span>
                    </div>
                  )}
                  {backup.status === "error" && (
                    <div className="mt-3 flex flex-col gap-2 text-[12px] text-err">
                      <span className="flex items-center gap-2">
                        <XCircle className="size-4" /> 备份失败：{backup.error}
                      </span>
                      <Button size="sm" onClick={runBackup}>
                        重试
                      </Button>
                    </div>
                  )}
                </>
              )}
              {step === 4 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    先配置一个上游，之后可在「模型与上游」中添加更多。API Key 经 POST
                    /api/onboarding/provider 写入 macOS 钥匙串，QioQio 不回显、不落盘。
                  </p>
                  <div className="grid grid-cols-[76px_1fr] items-center gap-3 text-[12.5px]">
                    <label className="text-fg-2">Provider</label>
                    <Select
                      value={providerPreset}
                      onChange={(v) => {
                        setProviderPreset(v);
                        if (provider.status !== "idle") setProvider({ status: "idle" });
                      }}
                      options={PROVIDER_PRESETS.map((p) => ({ value: p.id, label: p.label }))}
                      size="md"
                      className="w-[240px]"
                    />
                    {providerPreset !== "ollama" && (
                      <>
                        <label className="text-fg-2">API Key</label>
                        <Input
                          type="password"
                          value={providerKey}
                          onChange={(e) => setProviderKey(e.target.value)}
                          placeholder="粘贴 API Key（可留空稍后设置）"
                          className="h-7 font-mono"
                        />
                        <span />
                        <span className="flex items-center gap-1.5 text-[11.5px] text-fg-3">
                          <KeyRound className="size-3" /> 提交后立即从界面内存丢弃明文
                        </span>
                      </>
                    )}
                  </div>
                  {provider.status === "running" && (
                    <div className="mt-3 flex items-center gap-2 text-[12px] text-fg-2">
                      <Spinner className="size-3.5 text-accent" /> 正在创建 Provider 并写入钥匙串…
                    </div>
                  )}
                  {provider.status === "error" && (
                    <div className="mt-3 text-[12px] text-err">保存失败：{provider.error}</div>
                  )}
                  <div className="mt-3">
                    <Button
                      size="md"
                      variant="primary"
                      disabled={provider.status === "running"}
                      onClick={() => void saveProvider()}
                    >
                      {provider.status === "running" ? <Spinner /> : null}
                      {provider.status === "ok" ? "已保存（可重新保存）" : "保存 Provider"}
                    </Button>
                  </div>
                </>
              )}
              {step === 5 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    发送一个最小测试请求（1 个 Token），确认 Gateway 到 Provider 的链路畅通。结果
                    来自 POST /api/gateway/test-request 的真实探测。
                  </p>
                  <div className="mb-4 flex items-center justify-between rounded-[10px] bg-black/[0.03] px-5 py-4 dark:bg-white/[0.04]">
                    {[<Terminal key="t" />, <QioLogo key="q" size={22} />, <Server key="s" />].map(
                      (ic, i) => (
                        <React.Fragment key={i}>
                          <span
                            className={cn(
                              "flex size-10 items-center justify-center rounded-[10px] bg-raised shadow-[0_0_0_0.5px_var(--qq-line-strong)] [&_svg]:size-5",
                              (test.status === "ok" || i === 0) && i === 0
                                ? "text-accent"
                                : test.status === "ok" && i <= 1
                                  ? "text-accent"
                                  : test.status === "running" && i === 0
                                    ? "text-accent"
                                    : "text-fg-3",
                            )}
                          >
                            {ic}
                          </span>
                          {i < 2 && (
                            <span
                              className={cn(
                                "mx-2 h-[2px] flex-1 rounded-full transition-colors duration-300",
                                test.status === "ok" ? "bg-accent" : "bg-line-strong",
                              )}
                            />
                          )}
                        </React.Fragment>
                      ),
                    )}
                  </div>
                  <CheckList rows={testRows} />
                  {(test.status === "error" || (test.status === "ok" && !test.data?.ok)) && (
                    <Button size="sm" className="mt-3" onClick={runTest}>
                      重试
                    </Button>
                  )}
                </>
              )}
              {step === 6 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    一切就绪。启用后，所有 Agent 默认「保持原模型」（keep）：请求经过 Gateway
                    并被记录，但不改写——你可以在控制中心逐个设置策略。
                  </p>
                  <ul className="flex flex-col gap-1.5 text-[12.5px]">
                    <li>
                      · 接入方式：
                      {s.settings.ingress.filter((i) => i.enabled).length
                        ? s.settings.ingress
                            .filter((i) => i.enabled)
                            .map((i) => INGRESS_MODE_LABEL[i.mode])
                            .join(" + ")
                        : "未启用（可稍后在设置中开启）"}
                    </li>
                    <li>
                      · 服务端口：Gateway 127.0.0.1:
                      {gw.data?.gateway.port ?? s.settings.ports.gateway} · HTTP Frontend 127.0.0.1:
                      {gw.data?.frontend.port ?? s.settings.ports.frontend}
                    </li>
                    <li>
                      · 原始代理配置：
                      {backup.status === "ok" && backup.data
                        ? `已备份（${backup.data.snapshotPath}）`
                        : "未备份"}
                    </li>
                    <li>· Provider：{provider.data?.name ?? "未配置（可稍后添加）"}</li>
                    <li>· 已发现 Agent：{s.agents.length} 个（daemon 真实发现）</li>
                  </ul>
                </>
              )}
            </div>
            <div className="flex items-center gap-2 border-t border-line px-6 py-3">
              {step > 0 && (
                <Button size="md" onClick={() => setStep(step - 1)}>
                  上一步
                </Button>
              )}
              <div className="flex-1" />
              {step === 4 && (
                <Button size="md" variant="ghost" onClick={() => setStep(5)}>
                  稍后配置
                </Button>
              )}
              {step < STEPS.length - 1 ? (
                <Button
                  size="md"
                  variant="primary"
                  disabled={!readyByStep}
                  onClick={() => setStep(step + 1)}
                >
                  继续
                </Button>
              ) : (
                <Button size="md" variant="primary" onClick={finish}>
                  完成引导
                </Button>
              )}
            </div>
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const PROVIDER_PRESETS = [
  { id: "anthropic", label: "Anthropic", name: "Anthropic", baseUrl: "https://api.anthropic.com", protocol: "anthropic" as const },
  { id: "openai", label: "OpenAI", name: "OpenAI", baseUrl: "https://api.openai.com/v1", protocol: "openai-chat" as const },
  { id: "openrouter", label: "OpenRouter", name: "OpenRouter", baseUrl: "https://openrouter.ai/api/v1", protocol: "openai-compat" as const },
  { id: "ollama", label: "Ollama（本机，无需密钥）", name: "Ollama", baseUrl: "http://127.0.0.1:11434", protocol: "openai-compat" as const },
];

function hostOf(url: string) {
  return url.replace(/^https?:\/\//, "").split("/")[0];
}

function msg(e: unknown) {
  return e instanceof ApiError ? e.userMessage : String(e);
}

function CheckList({ rows }: { rows: CheckRow[] }) {
  return (
    <ul className="flex flex-col gap-2">
      {rows.map((row, i) => (
        <li key={row.label + i} className="flex items-center gap-2.5 text-[12.5px]">
          {row.state === "pending" ? (
            <span className="size-4 rounded-full border border-line-strong" />
          ) : row.state === "running" ? (
            <Spinner className="size-3.5 text-accent" />
          ) : row.state === "ok" ? (
            <CheckCircle2 className="size-4 text-ok" />
          ) : row.state === "warn" ? (
            <AlertTriangle className="size-4 text-warn" />
          ) : row.state === "off" ? (
            <MinusCircle className="size-4 text-fg-3" />
          ) : (
            <XCircle className="size-4 text-err" />
          )}
          <span className={cn((row.state === "pending" || row.state === "off") && "text-fg-3")}>
            {row.label}
          </span>
          {row.detail && <span className="text-[11px] text-fg-3">{row.detail}</span>}
        </li>
      ))}
    </ul>
  );
}

/** 接入方式卡片：多选 toggles（真实 PATCH /api/ingress/{mode}），不再是互斥单选。 */
function ModeCard({ mode, icon }: { mode: IngressMode; icon: React.ReactNode }) {
  const s = useQio();
  const row = s.settings.ingress.find((i) => i.mode === mode);
  const enabled = !!row?.enabled;
  const active = !!row?.active;
  const offline = s.connection !== "open";
  return (
    <button
      role="checkbox"
      aria-checked={enabled}
      disabled={offline}
      onClick={() => s.setIngressMode(mode, !enabled)}
      className={cn(
        "flex items-start gap-3 rounded-[10px] px-3.5 py-3 text-left transition-colors",
        enabled
          ? "bg-accent-soft shadow-[inset_0_0_0_1.5px_var(--qq-accent)]"
          : "shadow-[inset_0_0_0_0.5px_var(--qq-line-strong)] hover:bg-hover",
        offline && "opacity-60",
      )}
    >
      <span className={cn("mt-0.5 [&_svg]:size-5", enabled ? "text-accent" : "text-fg-2")}>
        {icon}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex items-center gap-2 text-[13px] font-medium">
          {INGRESS_MODE_LABEL[mode]}
          {active && <Chip tone="ok">已生效</Chip>}
          <span className={cn("ml-auto text-[11px]", enabled ? "text-accent-fg" : "text-fg-3")}>
            {enabled ? "已启用（点击关闭）" : "未启用（点击开启）"}
          </span>
        </span>
        <span className="mt-0.5 block text-[12px] leading-snug text-fg-2">
          {mode === "system_proxy"
            ? "接管 macOS 系统代理，桌面应用与 CLI 都能接入。需要信任 QioQio 本地证书才能解析 HTTPS。"
            : mode === "cli_wrapper"
              ? "不修改系统代理，通过 Shell 集成为终端注入 HTTPS_PROXY。适合只用 Claude Code、Codex 等 CLI 的场景。"
              : "从控制台直接启动 Agent，创建 Launch Session 与专属本地代理入口（权威归因）。"}
        </span>
      </span>
    </button>
  );
}
