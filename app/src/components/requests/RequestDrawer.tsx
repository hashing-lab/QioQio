import * as React from "react";
import { Check, Copy, CornerDownRight, Eye, Lock, X, XCircle } from "lucide-react";
import { useQio } from "@/store/useQio";
import { api } from "@/lib/api/client";
import { Drawer, DialogClose, DialogTitle } from "@/components/ui/dialog";
import { Chip, Input, Segmented } from "@/components/ui/controls";
import { Button } from "@/components/ui/button";
import { clock, ms, tokens, bytes } from "@/lib/format";
import { STRATEGY_META } from "@/lib/routing";
import {
  buildRedactedRequestExport,
  redactHeaderPairs,
  redactQueryString,
  redactTextSecrets,
} from "@/core/redaction";
import {
  formatCostHonest,
  formatSessionSourceLabel,
  parseConversationPayload,
} from "@/core/requestMonitor";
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
  const detail = s.requestDetail?.id === s.drawerReqId ? s.requestDetail : null;
  const r = s.requests.find((x) => x.id === s.drawerReqId) ?? detail?.log;
  const isConnectionOnly = r ? r.action === "passthrough" || r.status === "tunnel" : false;
  const [tab, setTab] = React.useState<Tab>("exchange");
  const [copiedSummary, setCopiedSummary] = React.useState(false);

  React.useEffect(() => {
    setTab(isConnectionOnly ? "overview" : "exchange");
    setCopiedSummary(false);
  }, [s.drawerReqId, isConnectionOnly]);

  const copySummary = async () => {
    if (!r) return;
    try {
      const payload = buildRedactedRequestExport(r, detail, s.settings.redact);
      await navigator.clipboard.writeText(JSON.stringify(payload, null, 2));
      setCopiedSummary(true);
      window.setTimeout(() => setCopiedSummary(false), 1500);
    } catch {
      /* ignore */
    }
  };

  return (
    <Drawer open={!!s.drawerReqId} onOpenChange={(v) => !v && s.openRequest(null)} label="请求详情" width={580}>
      {!r && s.drawerReqId && (
        <div className="flex h-full flex-col">
          <div className="flex items-center justify-between border-b border-line px-5 pt-4 pb-3">
            <DialogTitle className="font-mono text-[13px] font-semibold">
              {s.drawerReqId}
            </DialogTitle>
            <DialogClose
              aria-label="关闭"
              className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover hover:text-fg"
            >
              <X className="size-4" />
            </DialogClose>
          </div>
          <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-[12px] text-fg-3">
            {detail?.state === "failed" ? (
              <>
                <span className="text-err">加载请求详情失败</span>
                <Button size="xs" onClick={() => s.drawerReqId && s.openRequest(s.drawerReqId)}>
                  重试
                </Button>
              </>
            ) : (
              <span>正在加载请求详情…</span>
            )}
          </div>
        </div>
      )}
      {r && (
        <>
          <div className="flex items-start gap-3 border-b border-line px-5 pt-4 pb-3">
            <div className="min-w-0 flex-1">
              <DialogTitle className="flex flex-wrap items-center gap-2 text-[15px] font-semibold">
                <span className="font-mono text-[13px]">{r.id}</span>
                <StatusCell r={r} />
                {r.protocol && <Chip mono>{r.protocol.toUpperCase()}</Chip>}
                <span className="font-mono text-[11.5px] font-normal text-fg-3 tabular">
                  {r.status === "streaming" ? "进行中…" : r.latencyMeasured ? ms(r.latency) : "—"}
                </span>
              </DialogTitle>
              <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-fg-2">
                <AppCell r={r} />
                <span className="truncate font-mono text-[11px]">
                  {r.endpoint}
                  {r.path}
                </span>
                <span className="font-mono text-[11px] tabular">
                  {new Date(r.ts).toLocaleDateString("zh-CN")} {clock(r.ts)}
                </span>
              </div>
            </div>
            <Button size="xs" onClick={() => void copySummary()}>
              <Copy className="size-3" /> {copiedSummary ? "已复制" : "复制摘要"}
            </Button>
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
                { value: "exchange", label: "请求/响应" },
                { value: "routing", label: "路由链" },
                { value: "overview", label: "概览" },
                { value: "timing", label: "耗时" },
                { value: "usage", label: "用量/费用" },
                { value: "headers", label: "协议头" },
                { value: "events", label: "事件流" },
              ]}
            />
          </div>
          <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12.5px]">
            {detail?.state === "loading" && (
              <div className="mb-3 rounded-lg bg-black/[0.03] px-3 py-1.5 text-[11.5px] text-fg-3 dark:bg-white/[0.04]">
                正在加载完整请求/响应正文与协议头详情…
              </div>
            )}
            {detail?.state === "failed" && (
              <div className="mb-3 flex items-center justify-between rounded-lg bg-warn-soft px-3 py-1.5 text-[11.5px] text-fg">
                <span>完整详情拉取失败，当前仅展示列表缓存摘要。</span>
                <Button size="xs" variant="ghost" onClick={() => r.id && s.openRequest(r.id)}>
                  重试
                </Button>
              </div>
            )}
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
                            {r.bytes ? bytes(r.bytes) : "—"} ·{" "}
                            {r.status === "streaming" ? "进行中…" : r.latencyMeasured ? ms(r.latency) : "—"}
                          </span>,
                        ],
                        ["出口状态", <span>{r.code ? `HTTP ${r.code}` : r.status === "tunnel" ? "TCP 隧道" : "—"}</span>],
                      ]}
                    />
                    <Note>
                      该连接按「透传 / 绕过」处理：QioQio 只记录连接元数据（主机、字节、时长），不解密也不伪造请求正文。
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
                          "会话追溯",
                          <span className="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                            <Chip tone={formatSessionSourceLabel(r.sessionSource).tone}>
                              {formatSessionSourceLabel(r.sessionSource).label}
                            </Chip>
                            <span>{r.sessionId ?? "—"}</span>
                          </span>,
                        ],
                        [
                          "上游出口 / Epoch",
                          <span className="font-mono text-[11.5px]">
                            {r.upstreamPath ?? "direct"}
                            {r.upstreamEpoch != null ? ` (epoch ${r.upstreamEpoch})` : ""}
                          </span>,
                        ],
                        [
                          "延迟",
                          <span className="tabular">
                            {r.status === "streaming" ? "进行中…" : r.latencyMeasured ? ms(r.latency) : "不可测量"}
                          </span>,
                        ],
                        [
                          "改写",
                          <span>{r.requestModified ? "请求已被改写（model/Provider）" : "未改写 (request_modified=false)"}</span>,
                        ],
                        [
                          "错误",
                          r.error ? (
                            <span className="text-err">
                              {r.errorCategory ? `[${r.errorCategory}] ` : ""}
                              {r.error}
                            </span>
                          ) : (
                            <span className="text-fg-3">无</span>
                          ),
                        ],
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
              <RouteChainTab
                r={r}
                attribution={detail?.applicationAttribution ?? r.applicationAttribution}
                onOpenRule={() => {
                  s.openRequest(null);
                  s.showRule(r.ruleId);
                }}
              />
            )}

            {tab === "timing" && (
              <div className="flex flex-col gap-4">
                <Timeline
                  r={r}
                  firstEventMs={detail?.dev?.firstEventMs}
                />
                <KV
                  rows={[
                    [
                      "总耗时",
                      <span className="font-mono tabular">
                        {r.status === "streaming" ? "进行中" : r.latencyMeasured ? ms(r.latency) : "不可测量"}
                      </span>,
                    ],
                    [
                      "TTFT（首 Token）",
                      <span className="font-mono tabular">{r.ttftMeasured ? ms(r.ttft) : "不可测量"}</span>,
                    ],
                    [
                      "首事件时间",
                      <span className="font-mono tabular">
                        {detail?.dev?.firstEventMs !== undefined ? ms(detail.dev.firstEventMs) : "不可测量"}
                      </span>,
                    ],
                    [
                      "流量字节",
                      <span className="font-mono tabular">
                        {detail?.dev
                          ? `↑ ${bytes(detail.dev.bytesToUpstream)} · ↓ ${bytes(detail.dev.bytesToClient)}`
                          : r.bytes
                            ? bytes(r.bytes)
                            : "不可测量"}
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
                      ["传输", <span className="tabular">{r.bytes ? bytes(r.bytes) : "—"}</span>],
                      ["时长", <span className="tabular">{r.latencyMeasured ? ms(r.latency) : "—"}</span>],
                      ["Token", <span className="text-fg-3">透传请求不解密，无法统计</span>],
                      ["费用", <span className="text-fg-3">Unknown（透传请求不可统计）</span>],
                    ]}
                  />
                ) : (
                  <>
                    <div className="flex flex-wrap items-center gap-2">
                      <Chip tone={r.usageQuality === "estimated" ? "warn" : r.hasUsage ? "ok" : "neutral"}>
                        {r.usageQuality === "estimated"
                          ? "Token 用量为估算值 (usage.quality=estimated)"
                          : r.usageQuality === "upstream"
                            ? "Token 用量为上游上报 (usage.quality=upstream)"
                            : "未上报 usage 数据"}
                      </Chip>
                      <Chip tone={r.costEstimate != null ? "ok" : "neutral"}>
                        费用：{formatCostHonest(r.costEstimate)}
                      </Chip>
                    </div>
                    <div className="grid grid-cols-3 gap-2">
                      <Stat k="输入" v={r.hasUsage ? tokens(r.tokensIn) : "—"} />
                      <Stat k="缓存命中" v={r.hasUsage ? tokens(r.cached) : "—"} />
                      <Stat k="输出" v={r.hasUsage ? tokens(r.tokensOut) : "—"} />
                    </div>
                    <KV
                      rows={[
                        [
                          "真实核算费用",
                          <span className="tabular">
                            {r.costEstimate != null
                              ? formatCostHonest(r.costEstimate)
                              : "Unknown（缺失模型价格表或真实用量）"}
                          </span>,
                        ],
                        ["TTFT", <span className="tabular">{r.ttftMeasured ? ms(r.ttft) : "不可测量"}</span>],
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
  const [copied, setCopied] = React.useState(false);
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
  const copyHeaders = async () => {
    try {
      await navigator.clipboard.writeText(
        JSON.stringify(
          {
            redacted: redact,
            requestHeaders: reqHeaders,
            upstreamRequestHeaders: upHeaders,
            responseHeaders: respHeaders,
          },
          null,
          2,
        ),
      );
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      /* ignore */
    }
  };
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between text-[11.5px] text-fg-3">
        <span>Authorization / API Key / Cookie 自动脱敏：{redact ? "已开启" : "已关闭"}</span>
        <Button size="xs" onClick={() => void copyHeaders()}>
          <Copy className="size-3" /> {copied ? "已复制" : "复制脱敏协议头"}
        </Button>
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

function RouteChainTab({
  r,
  attribution,
  onOpenRule,
}: {
  r: RequestLog;
  attribution?: RequestLog["applicationAttribution"];
  onOpenRule: () => void;
}) {
  const tier = attribution?.tier ?? attribution?.attributionSource ?? "unknown";
  const sessMeta = formatSessionSourceLabel(r.sessionSource);
  const exp = r.routingExplanation;
  return (
    <div className="flex flex-col gap-3">
      {/* 1 & 2. Agent/Process 身份与原始 Endpoint */}
      <div className="rounded-[9px] border border-line p-3">
        <div className="mb-1.5 text-[11.5px] font-semibold text-fg">
          1. 来源身份与原始 Endpoint
        </div>
        <KV
          rows={[
            [
              "来源 Agent / 进程",
              <span className="flex flex-wrap items-center gap-1.5">
                <span className="font-mono text-[11.5px]">{r.processLabel}</span>
                <Chip tone={tier === "verified" ? "ok" : tier === "inferred" ? "info" : "neutral"}>
                  {String(tier)}
                </Chip>
              </span>,
            ],
            [
              "原始 Endpoint",
              <span className="font-mono text-[11px] break-all">
                {r.endpoint}
                {r.path}
                {r.endpointId ? ` (endpointId=${r.endpointId})` : ""}
              </span>,
            ],
            ["请求模型", <span className="font-mono text-[11px]">{r.originalModel ?? "—"}</span>],
          ]}
        />
      </div>

      {/* 3. 规则决策轨迹 */}
      <div className="rounded-[9px] border border-line p-3">
        <div className="mb-1.5 flex items-center justify-between">
          <span className="text-[11.5px] font-semibold text-fg">2. 命中规则与 PolicyEvaluator Trace</span>
          <span className="text-[11px] text-fg-3">命中：{r.ruleName}</span>
        </div>
        <ol className="flex flex-col gap-1">
          {r.trace.map((t, i) => (
            <li
              key={t.ruleId + i}
              className={cn(
                "flex items-center gap-2 rounded-[7px] px-2 py-1 text-[11.5px]",
                t.matched ? "bg-accent-soft" : "",
              )}
            >
              <span className="w-4 text-right font-mono text-[10.5px] text-fg-3">
                {t.ruleId === "-" ? "→" : i + 1}
              </span>
              {t.matched ? (
                <Check className="size-3.5 text-accent" strokeWidth={2.5} />
              ) : (
                <XCircle className="size-3.5 text-fg-3" />
              )}
              <span className={cn("flex-1", t.matched ? "font-medium" : "text-fg-2")}>{t.name}</span>
              <span className="text-[11px] text-fg-3">{t.note}</span>
            </li>
          ))}
        </ol>
      </div>

      {/* 4, 5, 6. 候选排序 / 过滤原因 / Strategy & Intent */}
      {exp && (
        <div className="rounded-[9px] border border-line p-3">
          <div className="mb-1.5 flex flex-wrap items-center gap-1.5">
            <span className="text-[11.5px] font-semibold text-fg">
              3. 候选评分、过滤与 Strategy 排序
            </span>
            {exp.strategy && <Chip tone="info">Strategy: {exp.strategy}</Chip>}
            {exp.intent?.enabled && (
              <Chip tone="violet">
                Intent: {exp.intent.matchedIntentId ?? exp.intent.matchedRule ?? "enabled"}
              </Chip>
            )}
          </div>
          {exp.rankedCandidates.length > 0 && (
            <div className="mb-2 space-y-1">
              {exp.rankedCandidates.map((c) => (
                <div key={c.candidateId} className="font-mono text-[11px] text-fg-2">
                  #{c.rank} {c.providerId ?? c.candidateId}
                  {c.modelId ? `:${c.modelId}` : ""} — {c.scoreSummary}
                </div>
              ))}
            </div>
          )}
          {exp.excludedCandidates.length > 0 && (
            <div className="space-y-1 border-t border-line pt-1.5">
              <div className="text-[11px] text-fg-3">被过滤候选：</div>
              {exp.excludedCandidates.map((ex) => (
                <div key={ex.candidateId} className="font-mono text-[11px] text-warn">
                  ✗ {ex.providerId ?? ex.candidateId}
                  {ex.modelId ? `:${ex.modelId}` : ""} [{ex.reason}]
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* 7. Session Affinity & 来源 */}
      <div className="rounded-[9px] border border-line p-3">
        <div className="mb-1.5 text-[11.5px] font-semibold text-fg">4. Session Affinity 与追溯</div>
        <div className="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
          <Chip tone={sessMeta.tone}>来源: {sessMeta.label}</Chip>
          <span>{r.sessionId ?? "—"}</span>
          {r.affinityInfo && (
            <>
              <Chip>Affinity: {r.affinityInfo.mode}</Chip>
              <Chip>{r.affinityInfo.hit ? "会话命中" : "新建/未复用"}</Chip>
              {r.affinityInfo.pinnedCandidateId && <Chip>{r.affinityInfo.pinnedCandidateId}</Chip>}
              {r.affinityInfo.switched && <Chip tone="warn">已切换</Chip>}
            </>
          )}
        </div>
        {r.affinityInfo?.sessionKeyLimitation && (
          <div className="mt-1 text-[11px] text-warn">
            局限：{r.affinityInfo.sessionKeyLimitation}
          </div>
        )}
      </div>

      {/* 8. Retry / Failover & Middleware */}
      {r.fallback && (
        <div className="flex gap-2 rounded-[9px] bg-warn-soft px-3 py-2 text-[12px]">
          <CornerDownRight className="mt-px size-3.5 shrink-0 text-warn" />
          <span>
            备用 Provider 已触发：{r.fallback.reason}，请求改发 <b>{r.fallback.to}</b>。
          </span>
        </div>
      )}
      {r.retryAttempts && r.retryAttempts.length > 0 && (
        <div className="rounded-[9px] border border-line px-3 py-2 text-[12px]">
          <div className="mb-1.5 text-[11.5px] font-medium text-fg-2">
            5. Failover / 重试轨迹 ({r.retryAttempts.length} 次尝试)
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
            Gateway Middleware 轨迹 ({r.middlewareTrace.length} 项)
          </div>
          <div className="flex flex-col gap-1">
            {r.middlewareTrace.map((m, i) => (
              <div key={`${m.id}-${i}`} className="font-mono text-[11px] text-fg-2">
                {m.id} ({m.kind} · {m.phase}) · {m.status} · {m.durationUs}µs
                {m.modified ? " [modified]" : ""}
                {m.note ? ` — ${m.note}` : ""}
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 9. 最终上游出口与状态 */}
      <div className="rounded-[9px] border border-line p-3">
        <div className="mb-1.5 text-[11.5px] font-semibold text-fg">6. 最终上游出口与状态</div>
        <KV
          rows={[
            ["Provider / 模型", <span className="font-mono text-[11px]">{r.provider} → {r.actualModel ?? "—"}</span>],
            [
              "上游链路 / Epoch",
              <span className="font-mono text-[11px]">
                {r.upstreamPath ?? "direct"}
                {r.upstreamEpoch != null ? ` (epoch ${r.upstreamEpoch})` : ""}
              </span>,
            ],
            [
              "状态",
              <span className="flex items-center gap-1.5">
                <StatusCell r={r} />
                {r.errorCategory && <Chip tone="err">{r.errorCategory}</Chip>}
              </span>,
            ],
          ]}
        />
      </div>

      <Button size="sm" className="self-start" onClick={onOpenRule} disabled={r.ruleId === "-"}>
        在路由规则中打开
      </Button>
    </div>
  );
}

function EventsTab({ r, detail }: { r: RequestLog; detail: RequestDetail | null }) {
  const events: Array<{ at: string; kind: string; detail: string; isError?: boolean }> =
    r.events && r.events.length > 0
      ? r.events.map((ev) => ({
          at: ev.offsetMs === 0 ? "0ms" : `+${ms(ev.offsetMs)}`,
          kind: ev.kind,
          detail: ev.detail,
          isError: ev.kind === "request.failed" || ev.kind.includes("error"),
        }))
      : (() => {
          const fallbackList: Array<{ at: string; kind: string; detail: string; isError?: boolean }> = [
            {
              at: "0ms",
              kind: "request.received",
              detail: `${r.method ?? "REQUEST"} ${r.endpoint}${r.path} · ${r.processLabel}`,
            },
            {
              at: "0ms",
              kind: "route.decided",
              detail: `rule=${r.ruleName} · ${STRATEGY_META[r.action].label} → ${r.provider}`,
            },
          ];
          if (detail?.dev?.firstEventMs !== undefined) {
            fallbackList.push({
              at: `+${ms(detail.dev.firstEventMs)}`,
              kind: "upstream.first_event",
              detail: "收到上游首字节 / SSE 首事件",
            });
          }
          if (r.ttftMeasured) {
            fallbackList.push({
              at: `+${ms(r.ttft)}`,
              kind: "upstream.ttft",
              detail: "首 Token 到达客户端",
            });
          }
          fallbackList.push({
            at: r.latencyMeasured ? `+${ms(r.latency)}` : clock(r.endAt ?? r.ts),
            kind:
              r.status === "error"
                ? "request.failed"
                : r.status === "streaming"
                  ? "stream.active"
                  : "response.completed",
            detail: r.error
              ? r.error
              : r.code
                ? `HTTP ${r.code}`
                : `状态 ${r.status}`,
            isError: r.status === "error",
          });
          return fallbackList;
        })();

  return (
    <ol className="flex flex-col gap-2">
      {events.map((ev, i) => (
        <li
          key={`${ev.kind}-${i}`}
          className={cn(
            "flex items-start gap-3 rounded-lg border px-3 py-2",
            ev.isError ? "border-err/40 bg-err/5" : "border-line",
          )}
        >
          <span className="w-[64px] shrink-0 font-mono text-[11px] text-fg-3 tabular">{ev.at}</span>
          <div className="min-w-0 flex-1">
            <div className={cn("font-mono text-[11.5px] font-medium", ev.isError ? "text-err" : "text-fg")}>
              {ev.kind}
            </div>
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

function Timeline({
  r,
  firstEventMs,
}: {
  r: { ttft: number; ttftMeasured?: boolean; latency: number; latencyMeasured?: boolean; status: string };
  firstEventMs?: number;
}) {
  if (!r.latencyMeasured && r.status !== "streaming") {
    return (
      <div className="rounded-[9px] border border-line px-3 py-2 text-[11.5px] text-fg-3">
        该请求未采集到可测量的耗时数据（Timeline 不可用，绝不伪造阶段耗时）。
      </div>
    );
  }
  const total = Math.max(r.latency, 1);
  const ttftAt = r.ttftMeasured ? r.ttft : 0;
  const steps: { k: string; at: number }[] = [{ k: "接收", at: 0 }];
  if (firstEventMs !== undefined && firstEventMs >= 0) {
    steps.push({ k: "首事件", at: firstEventMs });
  }
  if (r.ttftMeasured) {
    steps.push({ k: "首 Token", at: r.ttft });
  }
  steps.push({ k: r.status === "streaming" ? "当前" : "完成", at: total });

  return (
    <div>
      <div className="mb-2 text-[11px] font-medium text-fg-3">真实耗时分布（仅展示可测量节点）</div>
      <div className="relative h-1.5 rounded-full bg-black/[0.06] dark:bg-white/10">
        {ttftAt > 0 && (
          <div
            className="absolute inset-y-0 left-0 rounded-full bg-accent/35"
            style={{ width: `${Math.min(100, (ttftAt / total) * 100)}%` }}
          />
        )}
        <div
          className="absolute inset-y-0 rounded-full bg-accent"
          style={{ left: `${Math.min(100, (ttftAt / total) * 100)}%`, right: 0 }}
        />
      </div>
      <div className="mt-1.5 flex justify-between text-[10.5px] text-fg-3">
        {steps.map((step) => (
          <span key={step.k} className="flex flex-col items-center">
            <span>{step.k}</span>
            <span className="font-mono tabular">
              {step.at < 10 ? `${Math.round(step.at)}ms` : ms(Math.round(step.at))}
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
  viewMode,
  redact,
}: {
  title: string;
  meta?: React.ReactNode;
  groups: HeaderGroup[];
  body?: string;
  storageMeta?: BodyStorageMeta;
  viewMode: "conversation" | "json";
  redact: boolean;
}) {
  const [copied, setCopied] = React.useState(false);
  const [revealed, setRevealed] = React.useState(false);
  const hasBody = body !== undefined;
  const sanitized = body === undefined ? "" : redactTextSecrets(body, redact);
  const visible = sanitized.length > RENDER_CAP ? sanitized.slice(0, RENDER_CAP) : sanitized;
  const conversation = React.useMemo(
    () => (viewMode === "conversation" && hasBody ? parseConversationPayload(visible) : null),
    [viewMode, hasBody, visible],
  );
  const copy = async () => {
    if (body === undefined) return;
    try {
      await navigator.clipboard.writeText(redactTextSecrets(body, redact));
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
          conversation ? (
            <div className="thin-scroll flex max-h-[420px] flex-col gap-2 overflow-auto p-3">
              {conversation.map((blk, i) => (
                <div
                  key={i}
                  className={cn(
                    "rounded-lg border px-3 py-2 text-[12px]",
                    blk.role === "system"
                      ? "border-line bg-black/[0.02] dark:bg-white/[0.02]"
                      : blk.role === "user"
                        ? "border-accent/30 bg-accent-soft/50"
                        : "border-line bg-raised",
                  )}
                >
                  <div className="mb-1 flex items-center justify-between gap-2 text-[11px] font-medium text-fg-3">
                    <span>
                      {blk.role === "system"
                        ? "系统提示 (System)"
                        : blk.role === "user"
                          ? "用户输入 (User)"
                          : blk.role === "assistant"
                            ? "模型回复 (Assistant)"
                            : blk.role}
                    </span>
                    {blk.meta && <span className="font-mono text-[10.5px]">{blk.meta}</span>}
                  </div>
                  <pre className="font-sans text-[12px] leading-relaxed break-words whitespace-pre-wrap text-fg">
                    {blk.text}
                  </pre>
                </div>
              ))}
            </div>
          ) : (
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
          )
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
  const [scope, setScope] = React.useState<"all" | "req" | "resp">("all");
  const [viewMode, setViewMode] = React.useState<"conversation" | "json">("conversation");

  if (!detail || detail.state === "loading") return <Note>正在加载完整记录…</Note>;
  if (detail.state === "failed") {
    return <Note>完整记录不可用（daemon 重启后内存里的记录会清空）。</Note>;
  }
  if (r.status === "tunnel" || r.action === "passthrough" || r.action === "bypass") {
    return (
      <Note>
        该请求按未解密「透传 / 绕过」处理，QioQio 无法观察请求/响应正文（绝不伪造正文）。
      </Note>
    );
  }
  if (!hasPayload(detail)) {
    return <Note>这条记录没有捕获正文与头部：只保存了元数据。</Note>;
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
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Segmented
          size="sm"
          value={scope}
          onChange={setScope}
          options={[
            { value: "all", label: "全部" },
            { value: "req", label: "请求正文" },
            { value: "resp", label: "响应正文" },
          ]}
        />
        <Segmented
          size="sm"
          value={viewMode}
          onChange={setViewMode}
          options={[
            { value: "conversation", label: "对话视图" },
            { value: "json", label: "JSON 源码" },
          ]}
        />
      </div>
      <div className="flex items-center gap-2 rounded-lg bg-black/[0.03] px-3 py-1.5 text-[11.5px] text-fg-3 dark:bg-white/[0.04]">
        <Lock className="size-3 shrink-0" />
        <span>
          Authorization / API Key / Cookie {redact ? "已默认脱敏" : "当前未启用脱敏"} · 默认折叠正文
        </span>
      </div>
      {rows.length > 0 && <KV rows={rows} />}
      {(scope === "all" || scope === "req") && (
        <Payload
          title="请求正文"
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
          viewMode={viewMode}
          redact={redact}
        />
      )}
      {(scope === "all" || scope === "resp") && (
        <Payload
          title="响应正文"
          meta={`${r.code ? `HTTP ${r.code}` : "—"} · ${chars(detail.responseBody)}`}
          groups={[{ label: "响应头（上游 → QioQio）", headers: redactHeaderPairs(dev?.responseHeaders, redact) }]}
          body={detail.responseBody}
          storageMeta={detail.responseBodyMeta}
          viewMode={viewMode}
          redact={redact}
        />
      )}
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
