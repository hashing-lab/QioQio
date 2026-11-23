import * as React from "react";
import { Check, CornerDownRight, Eye, Lock, X, XCircle } from "lucide-react";
import { useQio } from "@/store/useQio";
import { api } from "@/lib/api/client";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { Chip, Input, Segmented } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { clock, ms, tokens, bytes } from "@/lib/format";
import { STRATEGY_META } from "@/lib/routing";
import { redactHeaderPairs, redactQueryString } from "@/core/redaction";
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

type Tab = "exchange" | "routing" | "overview" | "timing" | "usage" | "headers" | "events";

export function RequestDrawer() {
  const s = useQio();
  const r = s.requests.find((x) => x.id === s.drawerReqId);
  const detail = s.requestDetail?.id === s.drawerReqId ? s.requestDetail : null;
  const [tab, setTab] = React.useState<Tab>("overview");
  React.useEffect(() => setTab("overview"), [s.drawerReqId]);
  const prov = r ? s.providers.find((p) => p.id === r.provider) : undefined;
  const isConnectionOnly = r ? r.action === "passthrough" || r.status === "tunnel" : false;

  return (
    <Drawer open={!!r} onOpenChange={(v) => !v && s.openRequest(null)} label="请求详情" width={540}>
      {r && (
        <>
          <div className="flex items-start gap-3 border-b border-line px-5 pt-4 pb-3">
            <div className="min-w-0 flex-1">
              <DialogTitle className="flex items-center gap-2 text-[15px] font-semibold">
                <span className="truncate font-mono text-[13px]">{r.path}</span>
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
          <div className="no-scrollbar overflow-x-auto border-b border-line px-5 py-2">
            <Segmented
              value={tab}
              onChange={setTab}
              options={[
                { value: "overview", label: "概览" },
                { value: "exchange", label: "请求/响应" },
                { value: "routing", label: "路由链" },
                { value: "timing", label: "耗时" },
                { value: "usage", label: "用量/费用" },
                { value: "headers", label: "协议头" },
                { value: "events", label: "事件流" },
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
                    <Note>
                      该连接按「透传」处理：QioQio 只记录连接元数据（主机、字节、时长），不解密也没有请求正文。
                    </Note>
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
                          "上游出口 / Epoch",
                          <span className="font-mono text-[11.5px]">
                            {r.upstreamPath ?? "direct"}
                            {r.upstreamEpoch != null ? ` (epoch ${r.upstreamEpoch})` : ""}
                          </span>,
                        ],
                        ["延迟", <span className="tabular">{r.status === "streaming" ? "进行中…" : ms(r.latency)}</span>],
                        [
                          "改写",
                          <span>{r.requestModified ? "请求已被改写（model/Provider）" : "未改写 (request_modified=false)"}</span>,
                        ],
                        ["错误", r.error ? <span className="text-err">{r.error}</span> : <span className="text-fg-3">无</span>],
                      ]}
                    />
                    <TlsAndAttributionCard
                      ingressTls={detail?.ingressTls ?? r.ingressTls}
                      attribution={detail?.applicationAttribution ?? r.applicationAttribution}
                      egressTls={detail?.egressTlsProfile ?? r.egressTlsProfile}
                      connected={s.connection === "open"}
                      onRefresh={() => r.id && s.openRequest(r.id)}
                      onToast={s.toast}
                    />
                    <Note>{exchangeSummary(detail)}</Note>
                  </>
                )}
              </div>
            )}

            {tab === "exchange" && <Exchange r={r} detail={detail} redact={s.settings.redact} />}

            {tab === "routing" && (
              <div className="flex flex-col gap-3">
                <p className="text-fg-2">由后端唯一 PolicyEvaluator 按顺序评估，第一条全部条件匹配的规则生效。</p>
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
                      备用 Provider 已触发：{r.fallback.reason}，请求改发 <b>{r.fallback.to}</b>。
                    </span>
                  </div>
                )}
                {r.affinityInfo && (
                  <div className="rounded-[9px] border border-line px-3 py-2 text-[12px]">
                    <div className="flex flex-wrap items-center gap-1.5 font-medium">
                      <Chip>Affinity: {r.affinityInfo.mode}</Chip>
                      <Chip>{r.affinityInfo.hit ? "会话命中" : "新建绑定/未复用"}</Chip>
                      <Chip>Key 来源: {r.affinityInfo.sessionKeySource}</Chip>
                      {r.affinityInfo.pinnedCandidateId && (
                        <Chip mono>{r.affinityInfo.pinnedCandidateId}</Chip>
                      )}
                      {r.affinityInfo.switched && <Chip>已切换</Chip>}
                    </div>
                    {r.affinityInfo.sessionKeyLimitation && (
                      <div className="mt-1 text-[11.5px] text-warn">
                        派生局限：{r.affinityInfo.sessionKeyLimitation}
                      </div>
                    )}
                    {r.affinityInfo.switchReason && (
                      <div className="mt-1 font-mono text-[11px] text-fg-2">
                        切换原因：{r.affinityInfo.switchReason}
                      </div>
                    )}
                  </div>
                )}
                {r.retryAttempts && r.retryAttempts.length > 0 && (
                  <div className="rounded-[9px] border border-line px-3 py-2 text-[12px]">
                    <div className="mb-1.5 text-[11.5px] font-medium text-fg-2">
                      Failover / 重试轨迹 ({r.retryAttempts.length} 次尝试)
                    </div>
                    <div className="flex flex-col gap-1">
                      {r.retryAttempts.map((a) => (
                        <div key={`${a.attempt}-${a.candidateId}`} className="font-mono text-[11px] text-fg-2">
                          #{a.attempt} {a.providerId} · {a.outcome}
                          {a.failureKind ? ` [${a.failureKind}]` : ""}
                          {a.reason ? ` — ${a.reason}` : ""}
                        </div>
                      ))}
                    </div>
                  </div>
                )}
                {r.middlewareTrace && r.middlewareTrace.length > 0 && (
                  <div className="rounded-[9px] border border-line px-3 py-2 text-[12px]">
                    <div className="mb-1.5 text-[11.5px] font-medium text-fg-2">
                      Gateway Middleware 执行轨迹 ({r.middlewareTrace.length} 项)
                    </div>
                    <div className="flex flex-col gap-1">
                      {r.middlewareTrace.map((m, i) => (
                        <div key={`${m.id}-${i}`} className="font-mono text-[11px] text-fg-2">
                          {m.id} ({m.kind} · {m.phase}) · {m.status} · {m.durationUs}µs
                          {m.modified ? " [modified]" : ""}
                          {m.promptMutated ? " [promptMutated]" : ""}
                          {m.note ? ` — ${m.note}` : ""}
                        </div>
                      ))}
                    </div>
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

            {tab === "timing" && (
              <div className="flex flex-col gap-4">
                <Timeline r={r} />
                <KV
                  rows={[
                    ["总耗时", <span className="font-mono tabular">{r.status === "streaming" ? "进行中" : ms(r.latency)}</span>],
                    ["TTFT（首 Token）", <span className="font-mono tabular">{r.ttft > 0 ? ms(r.ttft) : "—"}</span>],
                    [
                      "首事件时间",
                      <span className="font-mono tabular">
                        {detail?.dev?.firstEventMs !== undefined ? ms(detail.dev.firstEventMs) : "—"}
                      </span>,
                    ],
                    [
                      "流量字节",
                      <span className="font-mono tabular">
                        {detail?.dev
                          ? `↑ ${bytes(detail.dev.bytesToUpstream)} · ↓ ${bytes(detail.dev.bytesToClient)}`
                          : r.bytes
                            ? bytes(r.bytes)
                            : "—"}
                      </span>,
                    ],
                  ]}
                />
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
                          ? "Token 用量为估算值 (usage.quality=estimated)"
                          : r.usageQuality === "upstream"
                            ? "Token 用量为上游上报 (usage.quality=upstream)"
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
                          "估算费用",
                          <span className="tabular">
                            {prov && (prov.price[0] > 0 || prov.price[1] > 0)
                              ? `$${(((r.tokensIn - r.cached) * prov.price[0] + r.cached * prov.price[0] * 0.1 + r.tokensOut * prov.price[1]) / 1e6).toFixed(4)}`
                              : "Unknown（未配置模型价格表）"}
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
                              "模式 / 引擎",
                              <span>
                                {BT_MODE_LABEL[r.babelTele.mode] ?? r.babelTele.mode} ·{" "}
                                <span className="font-mono text-[11px]">
                                  {r.babelTele.compressionBackend ?? "deterministic"}
                                </span>{" "}
                                → <span className="font-mono text-[11px]">{r.babelTele.effectiveMode}</span>
                              </span>,
                            ],
                            [
                              "压缩执行",
                              <span>
                                {r.babelTele.compressed ? "是" : "否"}（压缩 {r.babelTele.compressedSegments} 段 · 跳过{" "}
                                {r.babelTele.skippedSegments} 段）
                              </span>,
                            ],
                            [
                              "净节省",
                              <span className="tabular">
                                {tokens(r.babelTele.originalEstimatedTokens)} →{" "}
                                {tokens(r.babelTele.compressedEstimatedTokens)} · 净节省{" "}
                                {r.babelTele.netEstimatedSavedTokens ?? 0}（
                                {(r.babelTele.savedRatio * 100).toFixed(1)}%）
                              </span>,
                            ],
                            [
                              "Decoder",
                              <span>
                                {r.babelTele.decoderExecuted ? "已执行" : "未执行"} · {r.babelTele.decoderStatus}
                              </span>,
                            ],
                          ]}
                        />
                      </div>
                    )}
                  </>
                )}
              </div>
            )}

            {tab === "headers" && <HeadersTab detail={detail} redact={s.settings.redact} />}

            {tab === "events" && <EventsTab r={r} detail={detail} />}
          </div>
        </>
      )}
    </Drawer>
  );
}

function HeadersTab({ detail, redact }: { detail: RequestDetail | null; redact: boolean }) {
  if (!detail || detail.state === "loading") return <Note>正在加载协议头…</Note>;
  const dev = detail.dev;
  if (!dev) {
    return (
      <Note>
        未记录协议头详情（需在「偏好设置」中开启开发模式并重启 daemon，或该连接为未解密透传）。
      </Note>
    );
  }
  const reqHeaders = redactHeaderPairs(dev.requestHeaders, redact);
  const upHeaders = redactHeaderPairs(dev.upstreamRequestHeaders, redact);
  const respHeaders = redactHeaderPairs(dev.responseHeaders, redact);
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between text-[11.5px] text-fg-3">
        <span>Authorization / API Key / Cookie 自动脱敏：{redact ? "已开启" : "已关闭"}</span>
      </div>
      <HeaderSection title="客户端 → QioQio 请求头" headers={reqHeaders} />
      <HeaderSection title="QioQio → 上游请求头（改写后）" headers={upHeaders} />
      <HeaderSection title="上游 → QioQio 响应头" headers={respHeaders} />
    </div>
  );
}

function HeaderSection({ title, headers }: { title: string; headers: HeaderPair[] }) {
  return (
    <section className="overflow-hidden rounded-[9px] border border-line">
      <div className="border-b border-line bg-black/[0.02] px-3 py-2 text-[12px] font-medium dark:bg-white/[0.02]">
        {title}（{headers.length}）
      </div>
      <div className="p-3">
        {headers.length === 0 ? (
          <span className="text-[11.5px] text-fg-3">无</span>
        ) : (
          <HeaderList headers={headers} />
        )}
      </div>
    </section>
  );
}

function EventsTab({ r, detail }: { r: RequestLog; detail: RequestDetail | null }) {
  const events: Array<{ at: string; label: string; detail: string }> = [
    {
      at: clock(r.ts),
      label: "request.received",
      detail: `${r.method ?? "REQUEST"} ${r.endpoint}${r.path} · 来源 ${r.processLabel}`,
    },
    {
      at: clock(r.ts),
      label: "request.routed",
      detail: `规则「${r.ruleName}」· 动作 ${STRATEGY_META[r.action].label} → ${r.provider}`,
    },
  ];
  if (r.fallback) {
    events.push({
      at: clock(r.ts),
      label: "route.fallback",
      detail: `${r.fallback.from} → ${r.fallback.to} (${r.fallback.reason})`,
    });
  }
  if (detail?.dev?.firstEventMs !== undefined) {
    events.push({
      at: `+${ms(detail.dev.firstEventMs)}`,
      label: "upstream.first_event",
      detail: `收到上游首字节 / SSE 首事件`,
    });
  }
  if (r.ttft > 0) {
    events.push({
      at: `+${ms(r.ttft)}`,
      label: "upstream.ttft",
      detail: `首 Token 到达客户端`,
    });
  }
  events.push({
    at: r.endAt ? clock(r.endAt) : `+${ms(r.latency)}`,
    label: r.status === "error" ? "request.failed" : r.status === "streaming" ? "stream.active" : "response.completed",
    detail: r.error
      ? r.error
      : r.code
        ? `HTTP ${r.code} · 总耗时 ${ms(r.latency)}`
        : `状态 ${r.status}`,
  });

  return (
    <ol className="flex flex-col gap-2">
      {events.map((ev, i) => (
        <li key={i} className="flex items-start gap-3 rounded-lg border border-line px-3 py-2">
          <span className="w-[64px] shrink-0 font-mono text-[11px] text-fg-3 tabular">{ev.at}</span>
          <div className="min-w-0 flex-1">
            <div className="font-mono text-[11.5px] font-medium text-fg">{ev.label}</div>
            <div className="mt-0.5 text-[11.5px] text-fg-2">{ev.detail}</div>
          </div>
        </li>
      ))}
    </ol>
  );
}

function KV({ rows }: { rows: [string, React.ReactNode][] }) {
  return (
    <dl className="grid grid-cols-[90px_1fr] gap-x-3 gap-y-2">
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
    const resolvedTier =
      attribution.tier ??
      (attribution.attributionSource === "authoritative"
        ? "verified"
        : attribution.attributionSource === "unknown" ||
            attribution.attributionSource === "shared_fingerprint"
          ? "unknown"
          : "inferred");
    rows.push([
      "归因结果",
      <span className="flex flex-wrap items-center gap-1.5">
        <span className="font-medium">{attribution.appName}</span>
        <Chip
          tone={
            resolvedTier === "verified"
              ? "ok"
              : resolvedTier === "inferred"
                ? "info"
                : "neutral"
          }
        >
          {resolvedTier === "verified"
            ? "Verified"
            : resolvedTier === "inferred"
              ? "Inferred"
              : "Unknown"}
        </Chip>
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
    if (attribution.evidence && attribution.evidence.length > 0) {
      rows.push([
        "多维证据",
        <div className="flex flex-col gap-1">
          {attribution.evidence.map((ev, i) => (
            <span key={`${ev.kind}-${i}`} className="flex flex-wrap items-center gap-1 font-mono text-[10.5px]">
              <Chip
                tone={ev.tier === "verified" ? "ok" : ev.tier === "inferred" ? "info" : "neutral"}
                className="px-1 py-0 text-[9.5px]"
              >
                {ev.tier}
              </Chip>
              <span className="text-fg-3">{ev.kind}:</span>
              <span className="break-all text-fg-2">{ev.value}</span>
            </span>
          ))}
        </div>,
      ]);
    }
    if (attribution.explanation) {
      rows.push(["归因说明", <span className="text-fg-2">{attribution.explanation}</span>]);
    }
  }
  if (ingressTls) {
    rows.push([
      "指纹识别状态",
      <span className="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
        <Chip tone={ingressTls.captureStatus === "captured" ? "ok" : "neutral"}>
          {ingressTls.captureStatus}
        </Chip>
        <span>
          {ingressTls.capturePoint}
          {ingressTls.tlsVersion ? ` · ${ingressTls.tlsVersion}` : ""}
          {ingressTls.alpn ? ` · ${ingressTls.alpn}` : ""}
        </span>
      </span>,
    ]);
    rows.push([
      "MITM 状态",
      <span className="font-mono text-[11px]">
        {ingressTls.transport === "quic"
          ? "passthrough_only（仅 QUIC Initial 指纹识别，不做 HTTP/3 MITM 解密）"
          : "tcp_tls_gateway"}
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
          {(attribution?.attributionSource === "manual_binding" || attribution?.conflict) && (
            <Button size="xs" disabled={busy} onClick={() => void handleRevoke()}>
              撤销绑定
            </Button>
          )}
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

const RENDER_CAP = 200_000;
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

function exchangeSummary(detail: RequestDetail | null): string {
  if (!detail || detail.state === "loading") return "请求与响应正文可在「请求/响应」页签按需展开查看。";
  if (detail.state === "failed") return "完整记录不可用（daemon 重启后未落盘的记录会清空）。";
  if (!hasPayload(detail)) {
    return "这条记录没有捕获正文：只保存了元数据（模型、Token、延迟、状态）。";
  }
  return "已捕获请求与响应，完整内容可在「请求/响应」页签展开查看。";
}

function count(n: number): string {
  return n.toLocaleString("zh-CN");
}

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
        <div key={h.name + i} className="grid grid-cols-[minmax(140px,40%)_1fr] gap-x-2">
          <dt className="font-mono text-[11px] break-all text-fg-3">{h.name}</dt>
          <dd className="min-w-0 font-mono text-[11px] break-all">{h.value}</dd>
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
  const [revealed, setRevealed] = React.useState(false);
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
      /* ignore */
    }
  };
  return (
    <section className="overflow-hidden rounded-[9px] border border-line">
      <div className="flex items-center justify-between gap-2 border-b border-line px-3 py-2">
        <span className="text-[12px] font-medium">{title}</span>
        <div className="flex items-center gap-1.5">
          {meta && <span className="text-[11px] text-fg-3 tabular">{meta}</span>}
          {hasBody && (
            <>
              <Button size="xs" variant="ghost" onClick={() => setRevealed((v) => !v)}>
                <Eye className="size-3" /> {revealed ? "收起" : "查看正文"}
              </Button>
              <Button size="xs" variant="ghost" onClick={() => void copy()}>
                {copied ? "已复制" : "复制"}
              </Button>
            </>
          )}
        </div>
      </div>
      {groups
        .filter((g) => (g.headers?.length ?? 0) > 0)
        .map((g) => (
          <details key={g.label} className="border-b border-line px-3 py-2">
            <summary className="cursor-pointer text-[11.5px] text-fg-2 select-none">
              {g.label} · {g.headers?.length}
            </summary>
            <div className="mt-2">
              <HeaderList headers={g.headers ?? []} />
            </div>
          </details>
        ))}
      {hasBody ? (
        revealed ? (
          <div className="thin-scroll max-h-[420px] overflow-auto px-3 py-2">
            <pre className="font-mono text-[11px] leading-[1.6] break-all whitespace-pre-wrap">
              {prettyBody(visible)}
            </pre>
            {body !== undefined && body.length > RENDER_CAP && (
              <p className="mt-2 text-[11px] text-fg-3">
                仅显示前 {count(RENDER_CAP)} 个字符（全文 {count(body.length)} 个字符）；「复制」得到全文。
              </p>
            )}
          </div>
        ) : (
          <div className="flex items-center justify-between px-3 py-2 text-[11.5px] text-fg-3">
            <span>正文已就绪（{count(body.length)} 字符），默认隐藏以保护屏幕隐私。</span>
            <button
              type="button"
              className="font-medium text-accent-fg hover:underline"
              onClick={() => setRevealed(true)}
            >
              展开正文
            </button>
          </div>
        )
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

function Exchange({
  r,
  detail,
  redact,
}: {
  r: RequestLog;
  detail: RequestDetail | null;
  redact: boolean;
}) {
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
    rows.push(["实际发往", <span className="font-mono text-[11.5px] break-all">{dev.upstreamUrl}</span>]);
    if (dev.query) {
      rows.push([
        "Query",
        <span className="font-mono text-[11.5px] break-all">
          {redactQueryString(dev.query, redact)}
        </span>,
      ]);
    }
    rows.push(["决策原因", <span>{dev.reason || "—"}</span>]);
  }
  const chars = (text?: string) => (text === undefined ? "未捕获" : `${count(text.length)} 字符`);
  return (
    <div className="flex flex-col gap-3">
      {rows.length > 0 && <KV rows={rows} />}
      <Payload
        title="请求"
        meta={`${r.method ?? "—"} · ${chars(detail.requestBody)}`}
        groups={[
          { label: "请求头（客户端 → QioQio）", headers: redactHeaderPairs(dev?.requestHeaders, redact) },
          {
            label: "实际发往上游的请求头",
            headers: redactHeaderPairs(dev?.upstreamRequestHeaders, redact),
          },
        ]}
        body={detail.requestBody}
        storageMeta={detail.requestBodyMeta}
      />
      <Payload
        title="响应"
        meta={`${r.code ? `HTTP ${r.code}` : "—"} · ${chars(detail.responseBody)}`}
        groups={[{ label: "响应头（上游 → QioQio）", headers: redactHeaderPairs(dev?.responseHeaders, redact) }]}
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
