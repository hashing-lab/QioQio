import * as React from "react";
import { Check, CornerDownRight, Lock, X, XCircle } from "lucide-react";
import { useQio } from "@/store/useQio";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { Chip, Segmented } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { clock, ms, tokens, bytes } from "@/lib/format";
import { STRATEGY_META } from "@/lib/routing";
import { cn } from "@/lib/cn";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "./cells";

type Tab = "overview" | "routing" | "usage" | "diag";

export function RequestDrawer() {
  const s = useQio();
  const r = s.requests.find((x) => x.id === s.drawerReqId);
  const [tab, setTab] = React.useState<Tab>("overview");
  React.useEffect(() => setTab("overview"), [s.drawerReqId]);
  const prov = r ? s.providers.find((p) => p.id === r.provider) : undefined;
  // passthrough / tunnel：连接元数据事件；与 Gateway 解析的 LLM 请求分开呈现（08_STAGE_7 C）。
  const isConnectionOnly = r ? r.action === "passthrough" || r.status === "tunnel" : false;

  return (
    <Drawer open={!!r} onOpenChange={(v) => !v && s.openRequest(null)} label="请求详情" width={480}>
      {r && (
        <>
          <div className="flex items-start gap-3 border-b border-line px-5 pt-4 pb-3">
            <div className="min-w-0 flex-1">
              <DialogTitle className="flex items-center gap-2 text-[15px] font-semibold">
                <span className="font-mono text-[13px]">{r.path}</span>
                <StatusCell r={r} />
              </DialogTitle>
              <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-fg-2">
                <AppCell r={r} />
                <span className="font-mono text-[11px]">{r.endpoint}</span>
                <span className="font-mono text-[11px] tabular">
                  {new Date(r.ts).toLocaleDateString("zh-CN")} {clock(r.ts)}
                </span>
              </div>
            </div>
            <DialogClose
              aria-label="关闭"
              className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover hover:text-fg"
            >
              <X className="size-4" />
            </DialogClose>
          </div>
          <div className="border-b border-line px-5 py-2">
            <Segmented
              value={tab}
              onChange={setTab}
              options={[
                { value: "overview", label: "Overview" },
                { value: "routing", label: "Routing" },
                { value: "usage", label: "Usage" },
                { value: "diag", label: "Diagnostics" },
              ]}
            />
          </div>
          <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12.5px]">
            {tab === "overview" && (
              <div className="flex flex-col gap-4">
                {isConnectionOnly ? (
                  <>
                    <Chip tone="violet">连接元数据 · 未解密</Chip>
                    <KV
                      rows={[
                        ["主机", <span className="font-mono text-[11.5px]">{r.endpoint}</span>],
                        ["方法", <span className="font-mono text-[11.5px]">{r.method ?? "CONNECT"}</span>],
                        ["进程", <span className="font-mono text-[11.5px]">{r.processLabel}</span>],
                        ["命中规则", <span>{r.ruleName}</span>],
                        ["动作", <span>{STRATEGY_META[r.action].label}</span>],
                        [
                          "传输",
                          <span className="tabular">
                            {r.bytes ? bytes(r.bytes) : "—"} · {r.status === "streaming" ? "进行中…" : ms(r.latency)}
                          </span>,
                        ],
                        ["出口状态", <span>{r.code ? `HTTP ${r.code}` : r.status === "tunnel" ? "TCP 隧道" : "—"}</span>],
                      ]}
                    />
                    <div className="flex gap-2 rounded-[9px] bg-black/[0.03] px-3 py-2.5 text-[12px] text-fg-2 dark:bg-white/[0.04]">
                      <Lock className="mt-px size-3.5 shrink-0 text-fg-3" />
                      <span>
                        该连接按「透传」处理：QioQio 只记录连接元数据（主机、字节、时长），不解析
                        URL、模型或 Token，也没有请求正文。模型与用量信息不适用于透传连接。
                      </span>
                    </div>
                  </>
                ) : (
                  <>
                    <KV
                      rows={[
                        ["模型", <ModelFlow r={r} />],
                        ["Provider", <ProviderCell r={r} />],
                        ["命中规则", <span>{r.ruleName}</span>],
                        ["动作", <span>{STRATEGY_META[r.action].label}</span>],
                        ["进程", <span className="font-mono text-[11.5px]">{r.processLabel}</span>],
                        [
                          "延迟",
                          <span className="tabular">
                            {r.status === "streaming" ? "进行中…" : ms(r.latency)}
                          </span>,
                        ],
                        [
                          "改写",
                          <span>
                            {r.requestModified
                              ? "请求已被改写（model/Provider）"
                              : "请求未改写（request_modified=false）"}
                          </span>,
                        ],
                      ]}
                    />
                    {r.status !== "error" && <Timeline r={r} />}
                    <div className="flex gap-2 rounded-[9px] bg-black/[0.03] px-3 py-2.5 text-[12px] text-fg-2 dark:bg-white/[0.04]">
                      <Lock className="mt-px size-3.5 shrink-0 text-fg-3" />
                      {/* 后端无正文存储路径（gateway/store.py 白名单只收元数据）：
                          开关的「已开启」分支在本轮不存在，不得宣称正文落盘。 */}
                      <span>
                        请求与响应正文未保存。只记录元数据（模型、Token、延迟、状态）；
                        正文调试捕获属后续阶段（见 设置 › 隐私与日志）。
                      </span>
                    </div>
                  </>
                )}
              </div>
            )}
            {tab === "routing" && (
              <div className="flex flex-col gap-3">
                <p className="text-fg-2">按优先级依次评估，第一条全部条件匹配的规则生效。</p>
                <ol className="flex flex-col gap-1">
                  {r.trace.map((t, i) => (
                    <li
                      key={t.ruleId + i}
                      className={cn(
                        "flex items-center gap-2.5 rounded-[8px] px-2.5 py-1.5",
                        t.matched ? "bg-accent-soft" : "",
                      )}
                    >
                      <span className="w-5 text-right font-mono text-[11px] text-fg-3">
                        {t.ruleId === "-" ? "→" : i + 1}
                      </span>
                      {t.matched ? (
                        <Check className="size-3.5 text-accent" strokeWidth={2.5} />
                      ) : (
                        <XCircle className="size-3.5 text-fg-3" />
                      )}
                      <span className={cn("flex-1", t.matched ? "font-medium" : "text-fg-2")}>
                        {t.name}
                      </span>
                      <span className="text-[11.5px] text-fg-3">{t.note}</span>
                    </li>
                  ))}
                </ol>
                {r.fallback && (
                  <div className="flex gap-2 rounded-[9px] bg-warn-soft px-3 py-2 text-[12px]">
                    <CornerDownRight className="mt-px size-3.5 shrink-0 text-warn" />
                    <span>
                      备用 Provider 已触发：{r.fallback.reason}，请求改发 <b>{r.fallback.to}</b>
                      （同一模型）。
                    </span>
                  </div>
                )}
                <Button
                  size="sm"
                  className="self-start"
                  onClick={() => {
                    s.openRequest(null);
                    s.showRule(r.ruleId);
                  }}
                  disabled={r.ruleId === "-"}
                >
                  在路由规则中打开
                </Button>
              </div>
            )}
            {tab === "usage" && (
              <div className="flex flex-col gap-4">
                {isConnectionOnly ? (
                  <KV
                    rows={[
                      ["传输", <span className="tabular">{bytes(r.bytes)}</span>],
                      ["时长", <span className="tabular">{ms(r.latency)}</span>],
                      ["Token", <span className="text-fg-3">透传请求不解密，无法统计</span>],
                    ]}
                  />
                ) : (
                  <>
                    <div className="flex items-center gap-2">
                      <Chip tone={r.usageQuality === "estimated" ? "warn" : "ok"}>
                        {r.usageQuality === "estimated"
                          ? "Token 用量为估算值（usage.quality=estimated）"
                          : r.usageQuality === "upstream"
                            ? "Token 用量为上游上报（usage.quality=upstream）"
                            : "无 usage 数据"}
                      </Chip>
                    </div>
                    <div className="grid grid-cols-3 gap-2">
                      <Stat k="输入" v={tokens(r.tokensIn)} />
                      <Stat k="缓存命中" v={tokens(r.cached)} />
                      <Stat k="输出" v={tokens(r.tokensOut)} />
                    </div>
                    <KV
                      rows={[
                        [
                          "估算成本",
                          <span className="tabular">
                            {prov && (prov.price[0] > 0 || prov.price[1] > 0)
                              ? `$${(((r.tokensIn - r.cached) * prov.price[0] + r.cached * prov.price[0] * 0.1 + r.tokensOut * prov.price[1]) / 1e6).toFixed(4)}`
                              : "—（原始上游未配置价格）"}
                          </span>,
                        ],
                        ["TTFT", <span className="tabular">{ms(r.ttft)}</span>],
                      ]}
                    />
                  </>
                )}
              </div>
            )}
            {tab === "diag" && (
              <div className="flex flex-col gap-3">
                <KV
                  rows={[
                    [
                      "上游状态",
                      <span>
                        {r.status === "streaming"
                          ? "进行中"
                          : r.code
                            ? `HTTP ${r.code}`
                            : r.status === "tunnel"
                              ? "TCP 隧道正常关闭"
                              : "—"}
                      </span>,
                    ],
                    [
                      "处理阶段",
                      <span>
                        {isConnectionOnly
                          ? "未解密（CONNECT 隧道，pre-TLS 直接转发）"
                          : s.settings.httpsInspection
                            ? "已由 Gateway 解析（HTTPS 需信任 QioQio 本地 CA）"
                            : "已由 Gateway 解析（HTTPS 解析已关闭，仅 HTTP 可解析）"}
                      </span>,
                    ],
                    [
                      "重试",
                      <span>
                        {r.code === 429
                          ? `上游返回 429 · 设置允许重试 ${s.settings.retries} 次（是否重试由后台策略决定）`
                          : "—"}
                      </span>,
                    ],
                    [
                      "错误",
                      r.error ? (
                        <span className="text-err">{r.error}</span>
                      ) : (
                        <span className="text-fg-3">无</span>
                      ),
                    ],
                  ]}
                />
                {r.trace.some((t) => t.ruleId === "-") && (
                  <Chip tone="violet">非白名单 Endpoint · 安全透传</Chip>
                )}
                <p className="text-[11.5px] leading-snug text-fg-3">
                  被「绕过 Gateway」策略处理的流量不会出现在请求记录中（bypass 完全不进入
                  QioQio）；这里的每条记录都经过 QioQio 控制链。
                </p>
              </div>
            )}
          </div>
        </>
      )}
    </Drawer>
  );
}

function KV({ rows }: { rows: [string, React.ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[84px_1fr] gap-x-3 gap-y-2">
      {rows.map(([k, v]) => (
        <React.Fragment key={k}>
          <dt className="text-fg-3">{k}</dt>
          <dd className="min-w-0">{v}</dd>
        </React.Fragment>
      ))}
    </dl>
  );
}

function Stat({ k, v }: { k: string; v: string }) {
  return (
    <div className="rounded-[9px] bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
      <div className="text-[11px] text-fg-3">{k}</div>
      <div className="text-[17px] font-semibold tabular">{v}</div>
    </div>
  );
}

function Timeline({ r }: { r: { ttft: number; latency: number; status: string } }) {
  const total = Math.max(r.latency, 1);
  const steps = [
    { k: "接收", at: 0 },
    { k: "路由", at: 3 },
    { k: "上游连接", at: Math.min(total * 0.12, 180) },
    { k: "首 Token", at: r.ttft },
    { k: "完成", at: total },
  ];
  return (
    <div>
      <div className="mb-2 text-[11px] font-medium text-fg-3">时间线</div>
      <div className="relative h-1.5 rounded-full bg-black/[0.06] dark:bg-white/10">
        <div
          className="absolute inset-y-0 left-0 rounded-full bg-accent/35"
          style={{ width: `${(r.ttft / total) * 100}%` }}
        />
        <div
          className="absolute inset-y-0 rounded-full bg-accent"
          style={{ left: `${(r.ttft / total) * 100}%`, right: 0 }}
        />
      </div>
      <div className="mt-1.5 flex justify-between text-[10.5px] text-fg-3">
        {steps.map((s) => (
          <span key={s.k} className="flex flex-col items-center">
            <span>{s.k}</span>
            <span className="font-mono tabular">
              {s.at < 10 ? `${Math.round(s.at)}ms` : ms(Math.round(s.at))}
            </span>
          </span>
        ))}
      </div>
    </div>
  );
}
