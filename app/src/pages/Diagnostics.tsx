import * as React from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Circle,
  Info,
  RotateCcw,
  ShieldCheck,
  Stethoscope,
  Wrench,
  XCircle,
} from "lucide-react";
import type { ProxyService } from "@/data/types";
import { useQio } from "@/store/useQio";
import { gatewayStatus, networkStatus, proxyStatus } from "@/store/selectors";
import { ago, clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Card, Chip, Dot, Spinner, type Tone } from "@/components/ui/controls";
import { Sheet } from "@/components/ui/dialog";

export function Diagnostics() {
  const s = useQio();
  const [confirm, setConfirm] = React.useState(false);
  const g = gatewayStatus(s);
  const p = proxyStatus(s);
  const n = networkStatus(s);
  const rt = s.runtime;
  const conflict = s.proxy.status === "conflict";
  const incidents = s.events.filter((e) => e.kind === "incident");
  const repairs = s.events.filter((e) => e.kind === "repair");
  const healthLabel = (st: "ok" | "degraded" | "down" | "disabled" | undefined) =>
    st === "ok" ? "正常" : st === "degraded" ? "降级" : st === "down" ? "不可达" : st === "disabled" ? "未启用" : "—";
  const internetTone: Tone =
    rt?.internet.state === "down" ? "err" : rt?.internet.state === "degraded" ? "warn" : rt ? "ok" : "neutral";
  const servicesActive = rt?.systemProxy.services.length ?? s.proxy.current.length;

  return (
    <div className="thin-scroll h-full overflow-y-auto px-5 pt-4 pb-8">
      <div className="grid gap-4 xl:grid-cols-[1.35fr_1fr]">
        <div className="flex flex-col gap-4">
          <Card>
            <Row
              tone={g.tone}
              title="Gateway"
              value={g.label}
              detail={
                s.gateway.status === "running"
                  ? `qioqiod${rt?.gateway.pid ? ` · PID ${rt.gateway.pid}` : ""} · 127.0.0.1:${s.settings.ports.gateway} · HTTP Frontend 127.0.0.1:${s.settings.ports.frontend} · 独立于窗口运行`
                  : (g.detail ?? "后台服务未连接时不显示推断状态")
              }
            />
            <Row
              tone={p.tone}
              title="系统代理"
              value={p.label}
              detail={
                s.proxy.status === "active"
                  ? servicesActive
                    ? `${servicesActive} 个网络服务指向 QioQio`
                    : "系统代理指向 QioQio"
                  : conflict
                    ? (rt?.systemProxy.services.length
                        ? `被外部修改 · 涉及：${rt.systemProxy.services.join("、")}`
                        : "系统代理被其他程序修改，等待确认")
                    : s.proxy.current.length
                      ? `当前指向 ${s.proxy.current[0]?.https !== "关闭" ? s.proxy.current[0]?.https : "原始配置"}`
                      : "快照不可用（后端未提供 /api/proxy/current）"
              }
            />
            <Row
              tone={s.proxy.backupAt ? "ok" : "warn"}
              title="原始配置备份"
              value={s.proxy.backupAt ? "完整" : "无备份"}
              detail={
                s.proxy.backupAt
                  ? `保存于 ${new Date(s.proxy.backupAt).toLocaleString("zh-CN", { hour12: false })} · 包含 HTTP/HTTPS/SOCKS/PAC/例外列表 · ${s.proxy.backup.length || "—"} 个网络服务`
                  : "尚未备份或后端未提供 /api/proxy/backup"
              }
            />
            <Row
              tone={s.settings.httpsInspection ? "ok" : "warn"}
              title="HTTPS 解析"
              value={s.settings.httpsInspection ? "已开启" : "已关闭"}
              detail={
                s.settings.httpsInspection
                  ? "需要已信任 QioQio 本地 CA（证书信任以系统钥匙串实际状态为准，QioQio 不代答）"
                  : "仅能透传，无法解析和改写"
              }
            />
            <Row
              tone={internetTone}
              title="Internet 可达"
              value={healthLabel(rt?.internet.state)}
              detail={
                rt
                  ? "恢复配置成功 ≠ 网络恢复；此项由后台真实探测（ARCH §8）"
                  : "后台服务未连接"
              }
            />
            <Row
              tone={n.tone}
              title="上游健康"
              value={n.label}
              detail={
                [
                  rt?.upstream.url ? `上游 ${rt.upstream.url}：${healthLabel(rt.upstream.state)}` : `上游：${healthLabel(rt?.upstream.state)}`,
                  ...s.providers.map((x) => `${x.name} ${x.health === "down" ? "超时" : x.health === "unknown" ? "未测试" : "OK"}`),
                ]
                  .filter(Boolean)
                  .join(" · ") || "—"
              }
              last
            />
          </Card>

          <Card className="p-4">
            <div className="mb-3 flex items-center gap-2">
              <h3 className="text-[13px] font-semibold">系统代理：当前 vs 原始备份</h3>
              <span className="ml-auto text-[11px] text-fg-3">
                来源：/api/proxy/current · /api/proxy/backup
              </span>
            </div>
            {s.proxy.current.length === 0 || s.proxy.backup.length === 0 ? (
              <p className="text-[12px] text-fg-3">
                {s.connection !== "open"
                  ? "后台服务未连接，暂不能读取快照。"
                  : s.proxy.backup.length === 0
                    ? "尚无原始备份（可先执行接管，或运行 Onboarding 的备份步骤）。"
                    : "当前系统代理快照不可用（后端可能未实现 /api/proxy/current）。"}
              </p>
            ) : (
              <ProxyDiff current={s.proxy.current} backup={s.proxy.backup} />
            )}
          </Card>

          <Card className="p-4">
            <div className="mb-3 flex items-center gap-2">
              <h3 className="text-[13px] font-semibold">网络检查</h3>
              {s.checks.at && (
                <span className="text-[11px] text-fg-3">上次 {clock(s.checks.at)}</span>
              )}
              <Button
                size="sm"
                className="ml-auto"
                onClick={() => s.runChecks()}
                disabled={s.checks.running || s.connection !== "open"}
              >
                {s.checks.running ? <Spinner /> : <Stethoscope className="size-3" />} 运行检查
              </Button>
            </div>
            {s.checks.items.length === 0 ? (
              <p className="text-[12px] text-fg-3">
                {s.connection !== "open"
                  ? "后台服务未连接，无法执行真实检查。"
                  : "由后台真实执行：端口冲突、上游可达、系统代理指向、Internet 连通（POST /api/diagnostics/checks）。"}
              </p>
            ) : (
              <ul className="flex flex-col">
                {s.checks.items.map((it) => (
                  <li
                    key={it.id}
                    className="flex items-center gap-2.5 border-b border-line py-1.5 text-[12.5px] last:border-0"
                  >
                    {it.state === "pending" ? (
                      <Circle className="size-4 text-fg-3" />
                    ) : it.state === "running" ? (
                      <Spinner className="size-3.5 text-accent" />
                    ) : it.state === "ok" ? (
                      <CheckCircle2 className="size-4 text-ok" />
                    ) : it.state === "warn" ? (
                      <AlertTriangle className="size-4 text-warn" />
                    ) : (
                      <XCircle className="size-4 text-err" />
                    )}
                    <span className={cn("flex-1", it.state === "pending" && "text-fg-3")}>
                      {it.label}
                    </span>
                    <span className="max-w-[55%] truncate text-right text-[11.5px] text-fg-2">
                      {it.detail}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </Card>
        </div>

        <div className="flex flex-col gap-4">
          <Card className={cn("p-4", conflict && "shadow-[0_0_0_1px_var(--qq-warn)]")}>
            <div className="mb-1 flex items-center gap-2">
              <ShieldCheck className="size-4 text-accent" />
              <h3 className="text-[13px] font-semibold">恢复</h3>
            </div>
            {conflict ? (
              <>
                <p className="mb-3 text-[12px] leading-relaxed text-fg-2">
                  检测到运行期间系统代理被其他程序修改。QioQio
                  不会用旧备份直接覆盖你的新设置，请选择：
                </p>
                <div className="flex flex-col gap-2">
                  <Choice
                    title="保留新设置，停止接管系统代理"
                    desc="推荐。另一程序的代理继续生效；Gateway 仍服务 CLI Agent。"
                    primary
                    onClick={() => s.resolveConflict("keep-user")}
                  />
                  <Choice
                    title="基于新设置重新接管"
                    desc="把新设置作为备份，退出 QioQio 时恢复到它。"
                    onClick={() => s.resolveConflict("retake")}
                  />
                  <Choice
                    title="恢复到旧备份"
                    desc="会替换另一程序写入的代理设置。"
                    onClick={() => s.resolveConflict("restore-backup")}
                  />
                </div>
              </>
            ) : (
              <>
                <p className="mb-3 text-[12px] leading-relaxed text-fg-2">
                  把所有网络服务的代理恢复为接管前保存的完整配置。Gateway 继续运行，CLI Agent
                  不受影响。
                </p>
                <Button
                  size="md"
                  variant={s.proxy.status === "inactive" ? "default" : "primary"}
                  onClick={() => setConfirm(true)}
                  disabled={s.proxy.status === "inactive"}
                >
                  <RotateCcw className="size-3.5" /> 恢复原始代理配置
                </Button>
                {s.proxy.status === "inactive" && (
                  <p className="mt-2 text-[11.5px] text-fg-3">系统代理已是原始配置。</p>
                )}
              </>
            )}
            <div className="mt-4 rounded-[8px] bg-black/[0.03] px-3 py-2 text-[11.5px] leading-relaxed text-fg-2 dark:bg-white/[0.04]">
              <b className="text-fg">安全保证</b>：修改前保存完整快照 · Gateway 无响应时自动临时恢复
              · 退出时恢复 · 菜单栏随时可恢复 · 即使 UI 崩溃，Daemon 也会在退出时恢复。
            </div>
          </Card>

          <Card className="p-4">
            <div className="mb-2 flex items-center gap-2">
              <Wrench className="size-4 text-fg-2" />
              <h3 className="text-[13px] font-semibold">自动修复记录</h3>
            </div>
            <Timeline events={repairs} />
          </Card>
          <Card className="p-4">
            <div className="mb-2 flex items-center gap-2">
              <AlertTriangle className="size-4 text-fg-2" />
              <h3 className="text-[13px] font-semibold">最近故障</h3>
            </div>
            <Timeline events={incidents} />
          </Card>
          <Card className="p-4">
            <div className="mb-2 flex items-center gap-2">
              <Info className="size-4 text-fg-2" />
              <h3 className="text-[13px] font-semibold">系统代理接管的局限</h3>
            </div>
            <ul className="flex list-disc flex-col gap-1 pl-4 text-[12px] leading-relaxed text-fg-2">
              <li>证书固定（Certificate Pinning）的应用无法被解密，只能透传或绕过。</li>
              <li>
                不遵循系统代理的应用（部分 Electron、Go、Rust 程序）不会经过 QioQio；CLI 可通过
                Shell 集成的环境变量接入。
              </li>
              <li>非 HTTP 协议、私有协议或无法识别的 LLM 请求，一律安全透传，不强制改写。</li>
            </ul>
          </Card>
        </div>
      </div>

      <Sheet
        open={confirm}
        onOpenChange={setConfirm}
        title="恢复原始代理配置？"
        description="以下网络服务的代理将被改回接管前的备份。正在进行的请求可能中断；Gateway 不会停止。"
        className="w-[min(600px,calc(100%-32px))]"
        footer={
          <>
            <Button size="md" onClick={() => setConfirm(false)}>
              取消
            </Button>
            <Button
              size="md"
              variant="primary"
              onClick={() => {
                s.restoreProxy();
                setConfirm(false);
              }}
            >
              恢复
            </Button>
          </>
        }
      >
        <div className="px-5 pb-4">
          {s.proxy.backup.length === 0 ? (
            <p className="text-[12px] text-warn">
              没有可用的原始备份快照（/api/proxy/backup 不可用或尚未接管）。此时恢复操作由后台按
              Recovery Journal 执行。
            </p>
          ) : (
            <ProxyDiff current={s.proxy.current} backup={s.proxy.backup} afterLabel="恢复后" />
          )}
        </div>
      </Sheet>
    </div>
  );
}

function Row({
  tone,
  title,
  value,
  detail,
  last,
}: {
  tone: Tone;
  title: string;
  value: string;
  detail: string;
  last?: boolean;
}) {
  return (
    <div className={cn("flex items-center gap-3 px-4 py-3", !last && "border-b border-line")}>
      <Dot tone={tone} />
      <span className="w-[96px] shrink-0 text-[12.5px] font-medium">{title}</span>
      <span
        className={cn(
          "w-[72px] shrink-0 text-[12.5px] font-medium",
          tone === "warn" ? "text-warn" : tone === "err" ? "text-err" : "text-fg",
        )}
      >
        {value}
      </span>
      <span className="min-w-0 flex-1 truncate text-[12px] text-fg-2" title={detail}>
        {detail}
      </span>
    </div>
  );
}

function ProxyDiff({
  current,
  backup,
  afterLabel = "原始备份",
}: {
  current: ProxyService[];
  backup: ProxyService[];
  afterLabel?: string;
}) {
  const fields: (keyof ProxyService)[] = ["http", "https", "socks", "bypass"];
  const label: Record<string, string> = {
    http: "HTTP",
    https: "HTTPS",
    socks: "SOCKS",
    bypass: "例外",
  };
  return (
    <div className="overflow-x-auto">
      <table className="w-full min-w-[460px] text-[12px]">
        <thead>
          <tr className="text-left text-[11px] text-fg-3">
            <th className="py-1 pr-3 font-medium">网络服务</th>
            <th className="py-1 pr-3 font-medium">项</th>
            <th className="py-1 pr-3 font-medium">当前</th>
            <th className="py-1 font-medium">{afterLabel}</th>
          </tr>
        </thead>
        <tbody>
          {current.map((c, i) =>
            fields.map((f, j) => {
              const b = backup[i]?.[f] ?? "—";
              const diff = c[f] !== b;
              return (
                <tr key={c.name + f} className={cn(j === 0 && "border-t border-line")}>
                  <td className="py-1 pr-3 font-medium">{j === 0 ? c.name : ""}</td>
                  <td className="py-1 pr-3 text-fg-3">{label[f]}</td>
                  <td
                    className={cn(
                      "max-w-[200px] truncate py-1 pr-3 font-mono text-[11.5px]",
                      diff ? "text-warn" : "text-fg-2",
                    )}
                  >
                    {c[f]}
                  </td>
                  <td
                    className={cn(
                      "max-w-[200px] truncate py-1 font-mono text-[11.5px]",
                      diff ? "text-ok" : "text-fg-3",
                    )}
                  >
                    {b}
                  </td>
                </tr>
              );
            }),
          )}
        </tbody>
      </table>
    </div>
  );
}

function Choice({
  title,
  desc,
  onClick,
  primary,
}: {
  title: string;
  desc: string;
  onClick: () => void;
  primary?: boolean;
}) {
  return (
    <button
      onClick={onClick}
      className={cn(
        "rounded-[9px] px-3 py-2 text-left transition-colors",
        primary
          ? "bg-accent text-white hover:brightness-105"
          : "shadow-[0_0_0_0.5px_var(--qq-line-strong)] hover:bg-hover",
      )}
    >
      <div className="text-[12.5px] font-medium">{title}</div>
      <div className={cn("text-[11.5px]", primary ? "text-white/80" : "text-fg-2")}>{desc}</div>
    </button>
  );
}

function Timeline({
  events,
}: {
  events: { id: string; at: number; level: string; title: string; detail?: string }[];
}) {
  const now = useQio((s) => s.now);
  if (!events.length) return <p className="text-[12px] text-fg-3">暂无记录</p>;
  return (
    <ol className="flex flex-col gap-2.5">
      {events.slice(0, 6).map((e) => (
        <li key={e.id} className="flex gap-2.5">
          <span
            className={cn(
              "mt-[5px] size-[7px] shrink-0 rounded-full",
              e.level === "error"
                ? "bg-err"
                : e.level === "warn"
                  ? "bg-warn"
                  : e.level === "ok"
                    ? "bg-ok"
                    : "bg-accent",
            )}
          />
          <div className="min-w-0 flex-1">
            <div className="text-[12.5px]">{e.title}</div>
            {e.detail && <div className="text-[11.5px] text-fg-2">{e.detail}</div>}
            <div className="text-[11px] text-fg-3">
              {clock(e.at, false)} · {ago(e.at, now)}
            </div>
          </div>
        </li>
      ))}
      {events.length > 6 && <Chip>还有 {events.length - 6} 条</Chip>}
    </ol>
  );
}
