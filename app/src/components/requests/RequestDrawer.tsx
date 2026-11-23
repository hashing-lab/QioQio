import * as React from "react";
import { Check, CornerDownRight, Lock, X, XCircle } from "lucide-react";
import { useQio } from "@/store/useQio";
import { api } from "@/lib/api/client";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { Chip, Input, Segmented } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { clock, ms, tokens, bytes } from "@/lib/format";
import { STRATEGY_META } from "@/lib/routing";
import { cn } from "@/lib/cn";
import type { RequestDetail, RequestLog } from "@/data/types";
import type { BodyStorageMeta, HeaderPair } from "@/lib/api/schema";
import { AppCell, ModelFlow, ProviderCell, StatusCell } from "./cells";

const BT_MODE_LABEL: Record<string, string> = {
  off: "关闭",
  observe: "观察模式",
  direct: "A：直接交付",
  decoder: "B：Decoder 解码交付",
};

type Tab = "overview" | "routing" | "usage" | "diag" | "exchange";

export function RequestDrawer() {
  const s = useQio();
  const r = s.requests.find((x) => x.id === s.drawerReqId);
  const detail = s.requestDetail?.id === s.drawerReqId ? s.requestDetail : null;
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
                { value: "exchange", label: "Exchange" },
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
                    <Note>{exchangeSummary(detail)}</Note>
                  </>
                )}
              </div>
            )}
            {tab === "exchange" && <Exchange r={r} detail={detail} />}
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
                    {r.babelTele && (
                      <div className="rounded-[10px] border border-line bg-black/[0.02] p-3 dark:bg-white/[0.025]">
                        <div className="mb-2 flex items-center justify-between gap-2">
                          <span className="text-[12px] font-semibold">BabelTele 上下文优化</span>
                          <Chip tone="warn">实验性</Chip>
                        </div>
                        <KV
                          rows={[
                            [
                              "模式 / 引擎 / 实际执行",
                              <span>
                                {BT_MODE_LABEL[r.babelTele.mode] ?? r.babelTele.mode} ·{" "}
                                <span className="font-mono text-[11px]">
                                  {r.babelTele.compressionBackend ?? "deterministic"}
                                </span>{" "}
                                →{" "}
                                <span className="font-mono text-[11px]">{r.babelTele.effectiveMode}</span>
                              </span>,
                            ],
                            [
                              "压缩执行",
                              <span>
                                {r.babelTele.compressed ? "是" : "否"}（压缩{" "}
                                {r.babelTele.compressedSegments} 段 · 跳过{" "}
                                {r.babelTele.skippedSegments} 段
                                {r.babelTele.skipReasons?.length
                                  ? ` · ${r.babelTele.skipReasons.join(", ")}`
                                  : ""}
                                ）
                              </span>,
                            ],
                            [
                              "估算 Token / 净节省",
                              <span className="tabular">
                                {tokens(r.babelTele.originalEstimatedTokens)} →{" "}
                                {tokens(r.babelTele.compressedEstimatedTokens)}
                                {r.babelTele.protocolNoteEstimatedTokens
                                  ? ` +${tokens(r.babelTele.protocolNoteEstimatedTokens)} note`
                                  : ""}
                                {" · 净节省 "}
                                {r.babelTele.netEstimatedSavedTokens ?? 0}（
                                {(r.babelTele.savedRatio * 100).toFixed(1)}%）
                              </span>,
                            ],
                            [
                              "编译 / 缓存 / 锚点",
                              <span className="tabular">
                                {ms(r.babelTele.compileDurationMs)} · 缓存 {r.babelTele.cacheHits}/
                                {r.babelTele.cacheHits + r.babelTele.cacheMisses} · 锚点{" "}
                                {r.babelTele.anchorsPreserved}/{r.babelTele.anchorsTotal}
                                {r.babelTele.anchorFallbackCount > 0
                                  ? `（回退 ${r.babelTele.anchorFallbackCount}）`
                                  : ""}
                              </span>,
                            ],
                            ...(r.babelTele.compressionBackend === "llm" ||
                            r.babelTele.compressorExecuted ||
                            (r.babelTele.compressorStatus &&
                              r.babelTele.compressorStatus !== "not_applicable")
                              ? ([
                                  [
                                    "Compressor 状态",
                                    <span>
                                      {r.babelTele.compressorExecuted ? "已执行" : "未执行"}（
                                      <span className="font-mono text-[11px]">
                                        {r.babelTele.compressorStatus ?? "—"}
                                      </span>
                                      {r.babelTele.compressorCalls
                                        ? ` · ${r.babelTele.compressorCalls} calls`
                                        : ""}
                                      {r.babelTele.compressorReasoningStatus
                                        ? ` · ${r.babelTele.compressorReasoningStatus}`
                                        : ""}
                                      ）
                                    </span>,
                                  ],
                                  ...(r.babelTele.compressorExecuted ||
                                  r.babelTele.compressorTokensIn !== undefined ||
                                  r.babelTele.compressorDurationMs !== undefined
                                    ? ([
                                        [
                                          "Compressor 额外用量",
                                          <span className="tabular">
                                            {tokens(r.babelTele.compressorTokensIn ?? 0)} in /{" "}
                                            {tokens(r.babelTele.compressorTokensOut ?? 0)} out
                                            {r.babelTele.compressorUsageQuality
                                              ? ` (${r.babelTele.compressorUsageQuality})`
                                              : ""}
                                            {r.babelTele.compressorDurationMs !== undefined
                                              ? ` · ${ms(r.babelTele.compressorDurationMs)}`
                                              : ""}
                                            {r.babelTele.compressorCostEstimate !== undefined
                                              ? ` · $${r.babelTele.compressorCostEstimate.toFixed(6)}`
                                              : ""}
                                          </span>,
                                        ],
                                      ] as [string, React.ReactNode][])
                                    : []),
                                ] as [string, React.ReactNode][])
                              : []),
                            [
                              "Decoder 状态",
                              <span>
                                {r.babelTele.decoderExecuted ? "已执行" : "未执行"}（
                                <span className="font-mono text-[11px]">{r.babelTele.decoderStatus}</span>
                                {r.babelTele.decoderReason ? ` · ${r.babelTele.decoderReason}` : ""}
                                {r.babelTele.decoderReasoningStatus
                                  ? ` · ${r.babelTele.decoderReasoningStatus}`
                                  : ""}
                                ）
                              </span>,
                            ],
                            ...(r.babelTele.decoderExecuted ||
                            r.babelTele.decoderTokensIn !== undefined ||
                            r.babelTele.decoderDurationMs !== undefined
                              ? ([
                                  [
                                    "Decoder 额外用量",
                                    <span className="tabular">
                                      {tokens(r.babelTele.decoderTokensIn ?? 0)} in /{" "}
                                      {tokens(r.babelTele.decoderTokensOut ?? 0)} out
                                      {r.babelTele.decoderUsageQuality
                                        ? ` (${r.babelTele.decoderUsageQuality})`
                                        : ""}
                                    </span>,
                                  ],
                                  [
                                    "Decoder 耗时 / 成本",
                                    <span className="tabular">
                                      {r.babelTele.decoderDurationMs !== undefined
                                        ? ms(r.babelTele.decoderDurationMs)
                                        : "—"}
                                      {" · "}
                                      {r.babelTele.decoderCostEstimate !== undefined
                                        ? `$${r.babelTele.decoderCostEstimate.toFixed(6)}`
                                        : "—"}
                                    </span>,
                                  ],
                                ] as [string, React.ReactNode][])
                              : []),
                          ]}
                        />
                      </div>
                    )}
                    <TlsAndAttributionCard
                      ingressTls={detail?.ingressTls ?? r.ingressTls}
                      attribution={detail?.applicationAttribution ?? r.applicationAttribution}
                      egressTls={detail?.egressTlsProfile ?? r.egressTlsProfile}
                      connected={s.connection === "open"}
                      onRefresh={() => {
                        if (r.id) s.openRequest(r.id);
                      }}
                      onToast={s.toast}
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

const FUSION_SOURCE_LABEL: Record<string, string> = {
  authoritative: "强归因（本机 PID / Socket / Launch）",
  manual_binding: "手工绑定（JA4 弱辅助）",
  unique_fingerprint: "单义指纹推断（弱特征，非权威）",
  shared_fingerprint: "共享指纹碰撞（拒绝唯一归因）",
  unknown: "未知",
};

function TlsAndAttributionCard({
  ingressTls,
  attribution,
  egressTls,
  connected,
  onRefresh,
  onToast,
}: {
  ingressTls?: RequestLog["ingressTls"];
  attribution?: RequestLog["applicationAttribution"];
  egressTls?: RequestLog["egressTlsProfile"];
  connected: boolean;
  onRefresh: () => void;
  onToast: (t: { tone: "ok" | "err" | "info"; title: string; detail?: string }) => void;
}) {
  const ja4 = ingressTls?.ja4 ?? attribution?.ja4 ?? "";
  const [bindApp, setBindApp] = React.useState(
    attribution?.appName && attribution.appName !== "unknown" ? attribution.appName : "",
  );
  const [busy, setBusy] = React.useState(false);

  React.useEffect(() => {
    setBindApp(attribution?.appName && attribution.appName !== "unknown" ? attribution.appName : "");
  }, [ja4, attribution?.appName]);

  if (!ingressTls && !attribution && !egressTls) return null;

  const handleBind = async () => {
    const trimmed = bindApp.trim();
    if (!ja4 || !trimmed) return;
    setBusy(true);
    try {
      await api.upsertFingerprintBinding({ ja4, appName: trimmed });
      onToast({ tone: "ok", title: "已绑定入站 JA4", detail: `${ja4} -> ${trimmed}` });
      onRefresh();
    } catch (e) {
      onToast({ tone: "err", title: "绑定失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const handleRevoke = async () => {
    if (!ja4) return;
    setBusy(true);
    try {
      await api.deleteFingerprintBinding(ja4);
      onToast({ tone: "ok", title: "已撤销手工绑定", detail: ja4 });
      onRefresh();
    } catch (e) {
      onToast({ tone: "err", title: "撤销失败", detail: String(e) });
    } finally {
      setBusy(false);
    }
  };

  const rows: [string, React.ReactNode][] = [];
  if (attribution) {
    rows.push([
      "归因结果",
      <span className="flex flex-wrap items-center gap-1.5">
        <span className="font-medium">{attribution.appName}</span>
        <Chip tone={attribution.conflict || attribution.ambiguous ? "warn" : "neutral"}>
          {FUSION_SOURCE_LABEL[attribution.attributionSource] ?? attribution.attributionSource}
        </Chip>
        {attribution.conflict && <Chip tone="warn">与手工绑定冲突（已保留强归因）</Chip>}
      </span>,
    ]);
    if (attribution.candidateApps && attribution.candidateApps.length > 0) {
      rows.push([
        "候选应用",
        <span className="font-mono text-[11px]">{attribution.candidateApps.join(", ")}</span>,
      ]);
    }
    if (attribution.explanation) {
      rows.push(["归因说明", <span className="text-fg-2">{attribution.explanation}</span>]);
    }
  }
  if (ingressTls) {
    rows.push([
      "入站采集",
      <span className="font-mono text-[11px]">
        {ingressTls.captureStatus} · {ingressTls.capturePoint}
        {ingressTls.tlsVersion ? ` · ${ingressTls.tlsVersion}` : ""}
        {ingressTls.alpn ? ` · ${ingressTls.alpn}` : ""}
      </span>,
    ]);
    if (ingressTls.ja4) {
      rows.push(["入站 JA4", <span className="font-mono text-[11px] break-all">{ingressTls.ja4}</span>]);
    }
    if (ingressTls.ja3) {
      rows.push(["入站 JA3", <span className="font-mono text-[11px] break-all">{ingressTls.ja3}</span>]);
    }
  }
  if (egressTls) {
    rows.push([
      "出站 Profile",
      <span className="font-mono text-[11px]">
        {egressTls.profile} · {egressTls.status}
        {egressTls.fallbackMode ? ` (${egressTls.fallbackMode})` : ""}
        {egressTls.fallbackUsed ? " · 已回退" : ""}
        {egressTls.reason ? ` · ${egressTls.reason}` : ""}
      </span>,
    ]);
  }

  return (
    <div className="rounded-[10px] border border-line bg-black/[0.02] p-3 dark:bg-white/[0.025]">
      <div className="mb-2 flex items-center justify-between gap-2">
        <span className="text-[12px] font-semibold">TLS 指纹与应用归因</span>
        <Chip tone="neutral">只读观测</Chip>
      </div>
      <KV rows={rows} />
      {ja4 && connected && (
        <div className="mt-2.5 flex flex-wrap items-center gap-1.5 border-t border-line pt-2.5">
          <Input
            value={bindApp}
            onChange={(e) => setBindApp(e.target.value)}
            placeholder="应用名，如 claude / pi"
            className="h-7 w-[160px] text-[11.5px]"
            aria-label="JA4 手工绑定应用名"
          />
          <Button size="xs" disabled={busy || !bindApp.trim()} onClick={() => void handleBind()}>
            手工绑定 JA4
          </Button>
          {attribution?.attributionSource === "manual_binding" || attribution?.conflict ? (
            <Button size="xs" disabled={busy} onClick={() => void handleRevoke()}>
              撤销绑定
            </Button>
          ) : null}
        </div>
      )}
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

/* --------------------------- Exchange：完整请求 / 响应 --------------------------- */

/** 抽屉里直接渲染的正文上限：超过只显示前缀（「复制」仍是全文），避免
 *  开发模式下数 MB 文本拖垮 WebView。 */
const RENDER_CAP = 200_000;
/** JSON 正文美化只在体积可控时做。 */
const PRETTY_JSON_CAP = 1_000_000;

function hasPayload(d: RequestDetail): boolean {
  return (
    d.requestBody !== undefined ||
    d.responseBody !== undefined ||
    d.dev !== undefined ||
    d.requestBodyMeta !== undefined ||
    d.responseBodyMeta !== undefined ||
    (d.mediaRefs?.length ?? 0) > 0
  );
}

/** Overview 页签的一句话状态（如实：未加载不假装有/没有）。 */
function exchangeSummary(detail: RequestDetail | null): string {
  if (!detail || detail.state === "loading") return "请求与响应正文、头部在「Exchange」页签查看。";
  if (detail.state === "failed") return "完整记录不可用（daemon 重启后内存里的记录会清空）。";
  if (!hasPayload(detail)) {
    return "这条记录没有捕获正文：只保存了元数据（模型、Token、延迟、状态）。";
  }
  return "已捕获请求与响应（正文与头部），完整内容在「Exchange」页签。";
}

function count(n: number): string {
  return n.toLocaleString("zh-CN");
}

/** JSON 正文缩进美化；SSE / 非 JSON 原样。 */
function prettyBody(text: string): string {
  if (text.length > PRETTY_JSON_CAP) return text;
  const first = text.trimStart()[0];
  if (first !== "{" && first !== "[") return text;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

function Note({ children }: { children: React.ReactNode }) {
  return (
    <div className="flex gap-2 rounded-[9px] bg-black/[0.03] px-3 py-2.5 text-[12px] text-fg-2 dark:bg-white/[0.04]">
      <Lock className="mt-px size-3.5 shrink-0 text-fg-3" />
      <span>{children}</span>
    </div>
  );
}

function HeaderList({ headers }: { headers: HeaderPair[] }) {
  return (
    <dl className="flex flex-col gap-1">
      {headers.map((h, i) => (
        <div key={h.name + i} className="grid grid-cols-[minmax(150px,42%)_1fr] gap-x-2">
          <dt className="break-all font-mono text-[11px] text-fg-3">{h.name}</dt>
          <dd className="min-w-0 break-all font-mono text-[11px]">{h.value}</dd>
        </div>
      ))}
    </dl>
  );
}

type HeaderGroup = { label: string; headers?: HeaderPair[] };

function Payload({
  title,
  meta,
  groups,
  body,
  storageMeta,
}: {
  title: string;
  meta?: React.ReactNode;
  groups: HeaderGroup[];
  body?: string;
  storageMeta?: BodyStorageMeta;
}) {
  const [copied, setCopied] = React.useState(false);
  const hasBody = body !== undefined;
  const visible =
    body === undefined ? "" : body.length > RENDER_CAP ? body.slice(0, RENDER_CAP) : body;
  const copy = async () => {
    if (body === undefined) return;
    try {
      await navigator.clipboard.writeText(body);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      /* 剪贴板不可用：正文仍可选中复制 */
    }
  };
  return (
    <section className="overflow-hidden rounded-[9px] border border-line">
      <div className="flex items-center justify-between gap-2 border-b border-line px-3 py-2">
        <span className="text-[12px] font-medium">{title}</span>
        <div className="flex items-center gap-1.5">
          {meta && <span className="text-[11px] tabular text-fg-3">{meta}</span>}
          {hasBody && (
            <Button size="xs" variant="ghost" onClick={() => void copy()}>
              {copied ? "已复制" : "复制"}
            </Button>
          )}
        </div>
      </div>
      {groups
        .filter((g) => (g.headers?.length ?? 0) > 0)
        .map((g) => (
          <details key={g.label} className="border-b border-line px-3 py-2">
            <summary className="cursor-pointer select-none text-[11.5px] text-fg-2">
              {g.label} · {g.headers?.length}
            </summary>
            <div className="mt-2">
              <HeaderList headers={g.headers ?? []} />
            </div>
          </details>
        ))}
      {hasBody ? (
        <div className="thin-scroll max-h-[440px] overflow-auto px-3 py-2">
          <pre className="whitespace-pre-wrap break-all font-mono text-[11px] leading-[1.6]">
            {prettyBody(visible)}
          </pre>
          {body !== undefined && body.length > RENDER_CAP && (
            <p className="mt-2 text-[11px] text-fg-3">
              仅显示前 {count(RENDER_CAP)} 个字符（全文 {count(body.length)} 个字符）；「复制」得到全文。
            </p>
          )}
        </div>
      ) : storageMeta?.evicted ? (
        <p className="px-3 py-2 text-[12px] text-fg-3">
          正文已因磁盘空间配额清理，元数据与统计仍保留。
        </p>
      ) : storageMeta?.binaryOmitted ? (
        <p className="px-3 py-2 text-[12px] text-fg-3">
          二进制大文件（{storageMeta.contentType ?? "binary"} · {bytes(storageMeta.rawBytes)}）已流式透传，跳过正文捕获。
        </p>
      ) : (
        <p className="px-3 py-2 text-[12px] text-fg-3">未捕获</p>
      )}
    </section>
  );
}

function Exchange({ r, detail }: { r: RequestLog; detail: RequestDetail | null }) {
  if (!detail || detail.state === "loading") return <Note>正在加载完整记录…</Note>;
  if (detail.state === "failed") {
    return <Note>完整记录不可用（daemon 重启后内存里的记录会清空）。</Note>;
  }
  if (!hasPayload(detail)) {
    return (
      <Note>
        {r.status === "tunnel"
          ? "该连接未解密（CONNECT 隧道直接转发），没有请求/响应正文。"
          : "这条记录没有捕获正文与头部：只保存了元数据。"}
      </Note>
    );
  }
  const dev = detail.dev;
  const rows: [string, React.ReactNode][] = [];
  if (dev) {
    rows.push([
      "实际发往",
      <span className="break-all font-mono text-[11.5px]">{dev.upstreamUrl}</span>,
    ]);
    if (dev.query) {
      rows.push([
        "Query",
        <span className="break-all font-mono text-[11.5px]">{dev.query}</span>,
      ]);
    }
    rows.push(["决策原因", <span>{dev.reason || "—"}</span>]);
    if (dev.detail) {
      rows.push([
        "网关说明",
        <span className="break-all font-mono text-[11.5px]">{dev.detail}</span>,
      ]);
    }
    rows.push([
      "收发字节",
      <span className="tabular">
        ↑ {bytes(dev.bytesToUpstream)} · ↓ {bytes(dev.bytesToClient)}
      </span>,
    ]);
    if (dev.firstEventMs !== undefined) {
      rows.push(["首事件", <span className="tabular">{ms(dev.firstEventMs)}</span>]);
    }
    rows.push([
      "连接",
      <span className="break-all font-mono text-[11.5px]">
        {dev.connectionId} · {dev.listener} · {dev.adapter}
      </span>,
    ]);
  }
  const chars = (text?: string) =>
    text === undefined ? "未捕获" : `${count(text.length)} 字符`;
  return (
    <div className="flex flex-col gap-3">
      {rows.length > 0 && <KV rows={rows} />}
      <Payload
        title="请求"
        meta={`${r.method ?? "—"} · ${chars(detail.requestBody)}`}
        groups={[
          { label: "请求头（客户端 → QioQio）", headers: dev?.requestHeaders },
          { label: "实际发往上游的请求头", headers: dev?.upstreamRequestHeaders },
        ]}
        body={detail.requestBody}
        storageMeta={detail.requestBodyMeta}
      />
      <Payload
        title="响应"
        meta={`${r.code ? `HTTP ${r.code}` : "—"} · ${chars(detail.responseBody)}`}
        groups={[{ label: "响应头（上游 → QioQio）", headers: dev?.responseHeaders }]}
        body={detail.responseBody}
        storageMeta={detail.responseBodyMeta}
      />
      {detail.mediaRefs && detail.mediaRefs.length > 0 && (
        <section className="overflow-hidden rounded-[9px] border border-line">
          <div className="flex items-center justify-between gap-2 border-b border-line px-3 py-2">
            <span className="text-[12px] font-medium">
              已剥离的大文件 / Base64 附件（{detail.mediaRefs.length}）
            </span>
            <span className="text-[11px] text-fg-3">独立存储 · 允许优先清理</span>
          </div>
          <ul className="divide-y divide-line">
            {detail.mediaRefs.map((m, idx) => (
              <li
                key={`${m.sha256}-${m.side}-${idx}`}
                className="flex items-center justify-between gap-2 px-3 py-2 text-[11.5px]"
              >
                <div className="min-w-0">
                  <div className="font-mono text-[11px]">
                    {m.side === "request" ? "请求侧" : "响应侧"} · {m.mime}
                  </div>
                  <div className="truncate font-mono text-[10.5px] text-fg-3">
                    {bytes(m.rawBytes)} · sha256:{m.sha256.slice(0, 12)}
                  </div>
                </div>
                <Chip tone={m.evicted ? "warn" : "ok"}>
                  {m.evicted ? "已清理（允许丢失）" : "已独立存储"}
                </Chip>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
