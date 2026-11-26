import { ArrowRight, CornerDownRight, ShieldOff } from "lucide-react";
import type { RequestLog } from "@/data/types";
import { useQio } from "@/store/useQio";
import { getAgent } from "@/store/selectors";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { Chip, Spinner, Tip, type Tone } from "@/components/ui/controls";
import { cn } from "@/lib/cn";
import { modelName } from "@/lib/routing";

const ATTR_WARN_LABEL: Record<
  NonNullable<RequestLog["applicationAttribution"]>["attributionSource"],
  { label: string; tone: Tone }
> = {
  authoritative: { label: "冲突", tone: "warn" },
  manual_binding: { label: "冲突", tone: "warn" },
  unique_fingerprint: { label: "冲突", tone: "warn" },
  shared_fingerprint: { label: "多应用碰撞", tone: "warn" },
  unknown: { label: "归因未知", tone: "neutral" },
};

export function AppCell({ r }: { r: RequestLog }) {
  const agents = useQio((s) => s.agents);
  const attr = r.applicationAttribution;
  const effectiveKey =
    attr && attr.appName && attr.appName !== "unknown" ? attr.appName : r.app;
  const a = getAgent({ agents }, effectiveKey);
  const displayName =
    attr && attr.appName && attr.appName !== "unknown"
      ? (a && a.kind !== "unknown" ? a.name : attr.appName)
      : attr?.attributionSource === "shared_fingerprint" && (attr.candidateApps?.length ?? 0) > 0
        ? `未知 (${attr.candidateApps!.join("/")})`
        : a?.kind === "unknown"
          ? `未知 · ${r.processLabel.split(" · ")[0]}`
          : (a?.name ?? r.app);
  const warnBadge =
    attr &&
    (attr.conflict ||
      attr.attributionSource === "shared_fingerprint" ||
      attr.attributionSource === "unknown")
      ? ATTR_WARN_LABEL[attr.attributionSource]
      : null;
  return (
    <span
      className="flex min-w-0 items-center gap-1.5"
      title={attr?.explanation ?? undefined}
    >
      {a && <AgentIcon agent={a} size={16} className={a.kind === "unknown" ? "text-fg-2" : ""} />}
      <span className="truncate">{displayName}</span>
      {warnBadge && (
        <Chip tone={attr?.conflict ? "warn" : warnBadge.tone} className="shrink-0 px-1 py-0 text-[10px]">
          {warnBadge.label}
        </Chip>
      )}
    </span>
  );
}

export function ModelCell({
  id,
  muted,
  highlight,
}: {
  id: string | null;
  muted?: boolean;
  highlight?: boolean;
}) {
  const models = useQio((s) => s.models);
  if (!id) return <span className="text-fg-3">—</span>;
  return (
    <Tip content={modelName(id, models)}>
      <span
        className={cn(
          "truncate font-mono text-[11px]",
          muted && "text-fg-2",
          highlight && "font-semibold text-accent-fg",
        )}
      >
        {id}
      </span>
    </Tip>
  );
}

export function ModelFlow({ r }: { r: RequestLog }) {
  if (r.action === "passthrough") return <span className="text-fg-3">— 透传</span>;
  const orig = r.originalModel?.trim() || null;
  const actual = r.actualModel?.trim() || null;
  const rewritten = Boolean(orig && actual && orig !== actual);
  if (!rewritten) {
    return <ModelCell id={actual ?? orig} />;
  }
  return (
    <span className="flex min-w-0 items-center gap-1">
      <ModelCell id={orig} muted />
      <ArrowRight className="size-3 shrink-0 text-accent" />
      <ModelCell id={actual} highlight />
    </span>
  );
}

export function ProviderCell({ r }: { r: RequestLog }) {
  const providers = useQio((s) => s.providers);
  const p = providers.find((x) => x.id === r.provider);
  return (
    <span className="flex min-w-0 items-center gap-1">
      {r.fallback && (
        <Tip content={`备用 Provider：${r.fallback.reason}，已切换到 ${r.fallback.to}`}>
          <CornerDownRight className="size-3 shrink-0 text-warn" />
        </Tip>
      )}
      {r.action === "passthrough" && <ShieldOff className="size-3 shrink-0 text-fg-3" />}
      <span className={cn("truncate", !p && "font-mono text-[11px] text-fg-2")}>
        {p?.name ?? r.provider}
      </span>
    </span>
  );
}

export function StatusCell({ r }: { r: RequestLog }) {
  if (r.status === "streaming")
    return (
      <span className="flex items-center gap-1.5 text-accent-fg">
        <Spinner className="size-2.5" />
        {r.action === "passthrough" ? "隧道中" : "流式中"}
      </span>
    );
  if (r.status === "tunnel") return <Chip tone="violet">透传</Chip>;
  if (r.status === "error")
    return (
      <Tip content={r.error ?? ""}>
        <span>
          <Chip tone="err">{r.code ?? "错误"}</Chip>
        </span>
      </Tip>
    );
  return (
    <span className="flex items-center gap-1.5 text-fg-2">
      <span className="size-[6px] rounded-full bg-ok" />
      {r.code ?? 200}
    </span>
  );
}
