import * as React from "react";
import { ChevronRight, Download, Upload } from "lucide-react";
import { useQio } from "@/store/useQio";
import { Button } from "@/components/ui/button";
import { Input, Segmented, Select, Switch } from "@/components/ui/controls";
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
  const [port, setPort] = React.useState(String(st.port));
  React.useEffect(() => setPort(String(st.port)), [st.port]);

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

        <Group title="网络" footer="监听地址固定为 127.0.0.1，Gateway 永远不对局域网开放。">
          <Item
            label="接入方式"
            desc={
              st.accessMode === "system"
                ? "接管 macOS 系统代理；CLI 同时通过 Shell 集成接入"
                : "只为 CLI 注入代理环境变量，不修改系统代理；桌面应用不经过 QioQio"
            }
          >
            <Select
              value={st.accessMode}
              onChange={(v) => up({ accessMode: v as "system" | "cli" })}
              options={[
                { value: "system", label: "系统代理（推荐）" },
                { value: "cli", label: "仅 CLI 环境变量" },
              ]}
              className="w-[170px]"
            />
          </Item>
          <Item label="监听端口">
            <form
              className="flex gap-1.5"
              onSubmit={(e) => {
                e.preventDefault();
                const n = Number(port);
                if (n >= 1024 && n <= 65535) {
                  up({ port: n });
                  s.toast({
                    tone: "ok",
                    title: `端口已改为 ${n}`,
                    detail: "系统代理与 Shell 集成已同步更新",
                  });
                } else s.toast({ tone: "err", title: "端口需在 1024–65535 之间" });
              }}
            >
              <Input
                value={port}
                onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
                className="w-[72px] text-right font-mono tabular"
                aria-label="端口"
              />
              <Button size="sm" type="submit" disabled={port === String(st.port)}>
                应用
              </Button>
            </form>
          </Item>
          <Item label="监听地址">
            <span className="font-mono text-[12px] text-fg-2">127.0.0.1</span>
          </Item>
          <Item label="HTTPS 解析" desc="需要信任 QioQio 本地证书；关闭后所有请求只能透传">
            <Switch
              checked={st.httpsInspection}
              onChange={(v) => up({ httpsInspection: v })}
              label="HTTPS 解析"
            />
          </Item>
        </Group>

        <Group title="隐私与日志" footer="请求元数据（模型、Token、延迟、状态）始终保存在本机。">
          <Item
            label="保存请求正文（调试捕获）"
            desc={
              st.storeBodies
                ? "已开启：正文 24 小时后自动删除"
                : "默认关闭：不保存 Prompt 与响应内容"
            }
          >
            <Switch
              checked={st.storeBodies}
              onChange={(v) => up({ storeBodies: v })}
              label="保存请求正文"
            />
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
          <Item label="脱敏 Authorization 与 API Key">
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
            </div>
          )}
        </section>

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
