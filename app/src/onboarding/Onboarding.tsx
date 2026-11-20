import * as React from "react";
import { Dialog } from "@base-ui/react/dialog";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  KeyRound,
  Laptop,
  Network,
  Server,
  ShieldCheck,
  Terminal,
  X,
} from "lucide-react";
import { useQio } from "@/store/useQio";
import { windowRef } from "@/components/ui/window-ref";
import { Button } from "@/components/ui/button";
import { Input, Select, Spinner } from "@/components/ui/controls";
import { QioLogo } from "@/components/agents/AgentIcon";
import { ORIGINAL_PROXY } from "@/data/mock";
import { cn } from "@/lib/cn";

const STEPS = [
  "检查 macOS 环境",
  "检查 Gateway 与端口",
  "选择接入方式",
  "保存原始代理配置",
  "配置第一个 Provider",
  "执行测试请求",
  "启用 Gateway",
];

function useChecks(active: boolean, items: string[], delay = 380) {
  const [done, setDone] = React.useState(0);
  React.useEffect(() => {
    if (!active) return;
    setDone(0);
    const ts = items.map((_, i) => window.setTimeout(() => setDone(i + 1), (i + 1) * delay));
    return () => ts.forEach(clearTimeout);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active]);
  return done;
}

function CheckList({ items, done, warnAt }: { items: string[]; done: number; warnAt?: number }) {
  return (
    <ul className="flex flex-col gap-2">
      {items.map((it, i) => (
        <li key={it} className="flex items-center gap-2.5 text-[12.5px]">
          {i < done ? (
            warnAt === i ? (
              <AlertTriangle className="size-4 text-warn" />
            ) : (
              <CheckCircle2 className="size-4 text-ok" />
            )
          ) : i === done ? (
            <Spinner className="size-3.5 text-accent" />
          ) : (
            <span className="size-4 rounded-full border border-line-strong" />
          )}
          <span className={cn(i > done && "text-fg-3")}>{it}</span>
        </li>
      ))}
    </ul>
  );
}

export function Onboarding() {
  const s = useQio();
  const [step, setStep] = React.useState(0);
  const [mode, setMode] = React.useState<"system" | "cli">("system");
  const [port, setPort] = React.useState(7890);
  const [provider, setProvider] = React.useState("anthropic");
  const [key, setKey] = React.useState("");
  React.useEffect(() => {
    if (s.onboardingOpen) setStep(0);
  }, [s.onboardingOpen]);

  const envItems = [
    "macOS 15.1（Sequoia）",
    "网络服务：Wi‑Fi、Ethernet、Thunderbolt Bridge",
    "可写入系统代理（需要一次管理员授权）",
    "钥匙串可用",
  ];
  const gwItems = ["qioqiod 已安装（LaunchAgent）", `端口 ${port} 可用`, "Daemon 独立于窗口运行"];
  const env = useChecks(s.onboardingOpen && step === 0, envItems);
  const gw = useChecks(s.onboardingOpen && step === 1, gwItems);
  const test = useChecks(
    s.onboardingOpen && step === 5,
    [
      "请求 → Gateway",
      "Gateway → " +
        (provider === "anthropic" ? "Anthropic" : provider === "openai" ? "OpenAI" : "OpenRouter"),
      "响应 ← 首 Token 612 ms",
    ],
    600,
  );
  const ready = [
    env >= envItems.length,
    gw >= gwItems.length,
    true,
    true,
    key.length > 0 || provider === "ollama",
    test >= 3,
    true,
  ][step];

  const finish = () => {
    s.updateSettings({ accessMode: mode, port });
    s.finishOnboarding();
    s.toast({ tone: "ok", title: "设置完成", detail: "原始代理已备份，可随时从菜单栏恢复" });
  };

  return (
    <Dialog.Root
      open={s.onboardingOpen}
      onOpenChange={(v) =>
        v ? s.setOnboarding(true) : useQio.setState({ onboardingOpen: false, onboarded: true })
      }
    >
      <Dialog.Portal container={windowRef}>
        <Dialog.Backdrop className="absolute inset-0 z-[90] bg-black/25 backdrop-blur-[2px] transition-opacity duration-150 data-ending-style:opacity-0 data-starting-style:opacity-0 dark:bg-black/50" />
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
                    请求，按你的规则路由到不同模型与 Provider。
                  </p>
                  <CheckList items={envItems} done={env} />
                </>
              )}
              {step === 1 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    Gateway 是独立的后台服务，关闭窗口或 UI
                    崩溃都不会让它停止，也不会让系统代理处于错误状态。
                  </p>
                  <CheckList items={gwItems} done={gw} />
                  <div className="mt-4 flex items-center gap-2 text-[12px] text-fg-2">
                    端口
                    <Select
                      value={String(port)}
                      onChange={(v) => setPort(Number(v))}
                      options={["7890", "7891", "8899"].map((x) => ({ value: x, label: x }))}
                      className="w-[80px]"
                    />
                    <span className="text-fg-3">只监听 127.0.0.1</span>
                  </div>
                </>
              )}
              {step === 2 && (
                <>
                  <div className="mt-3 flex flex-col gap-2">
                    <ModeCard
                      active={mode === "system"}
                      onClick={() => setMode("system")}
                      icon={<Laptop />}
                      title="系统代理（推荐）"
                      desc="接管 macOS 系统代理，桌面应用与 CLI 都能接入。需要信任 QioQio 本地证书才能解析 HTTPS。"
                    />
                    <ModeCard
                      active={mode === "cli"}
                      onClick={() => setMode("cli")}
                      icon={<Terminal />}
                      title="仅 CLI 环境变量"
                      desc="不修改系统代理，只通过 Shell 集成为终端注入 HTTPS_PROXY。适合只用 Claude Code、Codex 等 CLI 的场景。"
                    />
                  </div>
                  <div className="mt-4 flex gap-2 rounded-[9px] bg-warn-soft px-3 py-2.5 text-[12px] leading-relaxed">
                    <AlertTriangle className="mt-0.5 size-3.5 shrink-0 text-warn" />
                    <span>
                      <b>接管不等于能解析所有请求。</b>
                      证书固定的应用、不遵循系统代理的应用和不兼容的协议无法被解析或改写——QioQio
                      会对它们安全透传，或在「绕过列表」中直接放行，不会强行改写。
                    </span>
                  </div>
                  {mode === "system" && (
                    <div className="mt-3 flex items-center gap-2 text-[12px] text-fg-2">
                      <ShieldCheck className="size-4 text-ok" /> 将安装「QioQio Local
                      CA」到登录钥匙串（仅本机有效，可随时移除）
                    </div>
                  )}
                </>
              )}
              {step === 3 && (
                <>
                  <p className="mb-3 text-[12.5px] text-fg-2">
                    修改前保存每个网络服务的完整代理配置。停止接管、退出或故障时都会恢复到这份快照；如果运行期间你或其他程序修改了代理，QioQio
                    会先询问，不会直接覆盖。
                  </p>
                  <div className="overflow-hidden rounded-[9px] shadow-[0_0_0_0.5px_var(--qq-line-strong)]">
                    {ORIGINAL_PROXY.map((p) => (
                      <div
                        key={p.name}
                        className="flex items-center gap-3 border-b border-line px-3 py-2 text-[12px] last:border-0"
                      >
                        <Network className="size-3.5 text-fg-3" />
                        <span className="w-[130px] font-medium">{p.name}</span>
                        <span className="font-mono text-[11px] text-fg-2">
                          HTTP {p.http} · HTTPS {p.https} · 例外 {p.bypass}
                        </span>
                      </div>
                    ))}
                  </div>
                  <div className="mt-3 flex items-center gap-2 text-[12px] text-ok">
                    <CheckCircle2 className="size-4" /> 快照已保存到 ~/Library/Application
                    Support/QioQio/proxy-backup.json
                  </div>
                </>
              )}
              {step === 4 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    先配置一个上游，之后可在「模型与上游」中添加更多。
                  </p>
                  <div className="grid grid-cols-[76px_1fr] items-center gap-3 text-[12.5px]">
                    <label className="text-fg-2">Provider</label>
                    <Select
                      value={provider}
                      onChange={setProvider}
                      options={[
                        { value: "anthropic", label: "Anthropic" },
                        { value: "openai", label: "OpenAI" },
                        { value: "openrouter", label: "OpenRouter" },
                        { value: "ollama", label: "Ollama（本机，无需密钥）" },
                      ]}
                      size="md"
                      className="w-[240px]"
                    />
                    {provider !== "ollama" && (
                      <>
                        <label className="text-fg-2">API Key</label>
                        <Input
                          type="password"
                          value={key}
                          onChange={(e) => setKey(e.target.value)}
                          placeholder="粘贴 API Key"
                          className="h-7 font-mono"
                        />
                        <span />
                        <span className="flex items-center gap-1.5 text-[11.5px] text-fg-3">
                          <KeyRound className="size-3" /> 只保存在 macOS 钥匙串中
                        </span>
                      </>
                    )}
                  </div>
                </>
              )}
              {step === 5 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    发送一个最小测试请求（1 个 Token），确认 Gateway 到 Provider 的链路畅通。
                  </p>
                  <div className="mb-4 flex items-center justify-between rounded-[10px] bg-black/[0.03] px-5 py-4 dark:bg-white/[0.04]">
                    {[<Terminal key="t" />, <QioLogo key="q" size={22} />, <Server key="s" />].map(
                      (ic, i) => (
                        <React.Fragment key={i}>
                          <span
                            className={cn(
                              "flex size-10 items-center justify-center rounded-[10px] bg-raised shadow-[0_0_0_0.5px_var(--qq-line-strong)] [&_svg]:size-5",
                              test > i && "text-accent",
                            )}
                          >
                            {ic}
                          </span>
                          {i < 2 && (
                            <span
                              className={cn(
                                "mx-2 h-[2px] flex-1 rounded-full transition-colors duration-300",
                                test > i ? "bg-accent" : "bg-line-strong",
                              )}
                            />
                          )}
                        </React.Fragment>
                      ),
                    )}
                  </div>
                  <CheckList
                    items={["请求 → Gateway", "Gateway → Provider", "响应 ← 首 Token 612 ms"]}
                    done={test}
                  />
                </>
              )}
              {step === 6 && (
                <>
                  <p className="mb-4 text-[12.5px] text-fg-2">
                    一切就绪。启用后，所有 Agent 默认「保持原模型」：请求经过 Gateway
                    并被记录，但不改写——你可以在控制中心逐个设置策略。
                  </p>
                  <ul className="flex flex-col gap-1.5 text-[12.5px]">
                    <li>
                      · 接入方式：{mode === "system" ? "系统代理 + Shell 集成" : "仅 CLI 环境变量"}
                    </li>
                    <li>· Gateway：127.0.0.1:{port}</li>
                    <li>· 原始代理配置：已备份</li>
                    <li>· Provider：{provider}</li>
                    <li>· 已发现 Agent：Claude Code、Codex、Cursor、Zed 等 8 个</li>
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
                  disabled={!ready}
                  onClick={() => setStep(step + 1)}
                >
                  继续
                </Button>
              ) : (
                <Button size="md" variant="primary" onClick={finish}>
                  启用接管
                </Button>
              )}
            </div>
          </div>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ModeCard({
  active,
  onClick,
  icon,
  title,
  desc,
}: {
  active: boolean;
  onClick: () => void;
  icon: React.ReactNode;
  title: string;
  desc: string;
}) {
  return (
    <button
      role="radio"
      aria-checked={active}
      onClick={onClick}
      className={cn(
        "flex items-start gap-3 rounded-[10px] px-3.5 py-3 text-left",
        active
          ? "bg-accent-soft shadow-[inset_0_0_0_1.5px_var(--qq-accent)]"
          : "shadow-[inset_0_0_0_0.5px_var(--qq-line-strong)] hover:bg-hover",
      )}
    >
      <span className={cn("mt-0.5 [&_svg]:size-5", active ? "text-accent" : "text-fg-2")}>
        {icon}
      </span>
      <span>
        <span className="block text-[13px] font-medium">{title}</span>
        <span className="mt-0.5 block text-[12px] leading-snug text-fg-2">{desc}</span>
      </span>
    </button>
  );
}
