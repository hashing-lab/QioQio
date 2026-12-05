import * as React from "react";
import { Puzzle, ShieldCheck } from "lucide-react";
import { api } from "@/lib/api/client";
import { hasTauriRuntime } from "@/lib/api/bridge";
import { useQio } from "@/store/useQio";
import { Button } from "@/components/ui/button";
import { Sheet } from "@/components/ui/dialog";

type DeepLinkPayload = {
  pairId: string;
  rawUrl?: string;
};

type PairSession = Awaited<ReturnType<typeof api.listExtensionPairPending>>["sessions"][number];

function shortId(id: string): string {
  if (id.length <= 16) return id;
  return `${id.slice(0, 8)}…${id.slice(-6)}`;
}

/**
 * 监听 `qioqio://extension/login?pairId=...` 私有协议唤起事件并呈现一键授权弹窗。
 */
export function ExtensionLoginDialog() {
  const s = useQio();
  const [open, setOpen] = React.useState(false);
  const [targetPairId, setTargetPairId] = React.useState<string | null>(null);
  const [session, setSession] = React.useState<PairSession | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [submitting, setSubmitting] = React.useState<"approve" | "reject" | null>(null);
  const [error, setError] = React.useState<string | null>(null);

  const openWithPairId = React.useCallback(async (pairId: string | null) => {
    setError(null);
    setTargetPairId(pairId);
    setOpen(true);
    setLoading(true);
    try {
      const { sessions } = await api.listExtensionPairPending();
      const matched = pairId
        ? sessions.find((item) => item.pairId === pairId) ?? sessions[0] ?? null
        : sessions[0] ?? null;
      setSession(matched);
      if (!matched) {
        setError("该登录请求已失效或已完成处理，请在浏览器扩展中重新点击「一键从桌面端登录」。");
      }
    } catch (err) {
      setSession(null);
      setError(err instanceof Error ? err.message : "读取待授权请求失败");
    } finally {
      setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    const onManualOpen = (ev: Event) => {
      const detail = (ev as CustomEvent<{ pairId?: string }>).detail;
      void openWithPairId(detail?.pairId ?? null);
    };
    const onPairResolved = (ev: Event) => {
      const detail = (ev as CustomEvent<{ pairId?: string }>).detail;
      if (!detail?.pairId || detail.pairId === (session?.pairId ?? targetPairId)) {
        setOpen(false);
        setSession(null);
      }
    };
    window.addEventListener("qioqio:extension-pair-open", onManualOpen);
    window.addEventListener("qioqio:extension-pair-resolved", onPairResolved);
    return () => {
      window.removeEventListener("qioqio:extension-pair-open", onManualOpen);
      window.removeEventListener("qioqio:extension-pair-resolved", onPairResolved);
    };
  }, [openWithPairId, session?.pairId, targetPairId]);

  React.useEffect(() => {
    if (!hasTauriRuntime()) return;
    let unlisten: (() => void) | undefined;
    let cancelled = false;

    void (async () => {
      try {
        const [{ invoke }, { listen }] = await Promise.all([
          import("@tauri-apps/api/core"),
          import("@tauri-apps/api/event"),
        ]);
        if (cancelled) return;

        const pending = await invoke<DeepLinkPayload | null>("take_pending_extension_login");
        if (!cancelled && pending?.pairId) {
          void openWithPairId(pending.pairId);
        }

        const off = await listen<DeepLinkPayload>("qioqio://extension-login", (event) => {
          if (event.payload?.pairId) {
            void openWithPairId(event.payload.pairId);
          }
        });
        if (cancelled) {
          off();
        } else {
          unlisten = off;
        }
      } catch {
        // Ignore in non-Tauri preview
      }
    })();

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [openWithPairId]);

  const effectivePairId = session?.pairId ?? targetPairId;
  const remainingSecs = session
    ? Math.max(0, Math.ceil((session.expiresAt - s.now) / 1000))
    : 0;

  const handleDecision = async (kind: "approve" | "reject") => {
    if (!effectivePairId) return;
    setSubmitting(kind);
    setError(null);
    try {
      if (kind === "approve") {
        await api.approveExtensionPair(effectivePairId);
        s.toast({
          tone: "ok",
          title: "已授权浏览器扩展登录",
          detail: "浏览器侧边栏将在 1–2 秒内自动完成连接",
        });
      } else {
        await api.rejectExtensionPair(effectivePairId);
        s.toast({ tone: "info", title: "已拒绝该浏览器扩展登录请求" });
      }
      setOpen(false);
      setSession(null);
      setTargetPairId(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "操作失败，请重试");
    } finally {
      setSubmitting(null);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={(next) => {
        if (!submitting) setOpen(next);
      }}
      title={
        <span className="flex items-center gap-2">
          <Puzzle className="size-4 text-accent-fg" />
          <span>授权浏览器扩展登录</span>
        </span>
      }
      description="浏览器扩展正通过 qioqio:// 请求接入本机能力中心，确认后将自动完成登录，无需复制口令。"
      footer={
        <>
          <Button
            variant="ghost"
            disabled={submitting !== null}
            onClick={() => {
              if (session) {
                void handleDecision("reject");
              } else {
                setOpen(false);
              }
            }}
          >
            {session ? "拒绝" : "关闭"}
          </Button>
          {session && (
            <Button
              variant="primary"
              disabled={submitting !== null || loading}
              onClick={() => void handleDecision("approve")}
            >
              <ShieldCheck className="size-3.5" />
              {submitting === "approve" ? "正在授权…" : "一键授权登录"}
            </Button>
          )}
        </>
      }
    >
      <div className="flex flex-col gap-3 px-5 py-3 text-[12.5px]">
        {loading && <div className="text-fg-2">正在核对来自本机浏览器的登录请求…</div>}

        {session && (
          <div className="rounded-lg border border-line bg-sunken/50 p-3.5">
            <dl className="grid grid-cols-[84px_1fr] gap-x-3 gap-y-1.5 text-[12px]">
              <dt className="text-fg-3">扩展名称</dt>
              <dd className="font-medium text-fg">
                {session.extensionName || "QioQio 能力协作侧栏"}
              </dd>
              <dt className="text-fg-3">扩展标识</dt>
              <dd className="font-mono text-[11.5px] text-fg-2">
                {shortId(session.extensionId)}
              </dd>
              {session.browserHint && (
                <>
                  <dt className="text-fg-3">来源浏览器</dt>
                  <dd className="text-fg-2">{session.browserHint}</dd>
                </>
              )}
              <dt className="text-fg-3">授权范围</dt>
              <dd className="text-fg-2">调用本地 Tools / Skills（仍受策略与审批约束）</dd>
              <dt className="text-fg-3">有效期</dt>
              <dd className="text-fg-2">
                {remainingSecs > 0 ? `${remainingSecs} 秒内有效` : "即将过期"}
              </dd>
            </dl>
          </div>
        )}

        {error && (
          <div className="rounded-lg border border-err/30 bg-err-soft px-3 py-2 text-[12px] text-err">
            {error}
          </div>
        )}
      </div>
    </Sheet>
  );
}
