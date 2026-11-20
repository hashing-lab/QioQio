import { ArrowRight, CornerDownRight, ShieldOff } from "lucide-react";
import type { RequestLog } from "@/data/types";
import { useQio } from "@/store/useQio";
import { getAgent } from "@/store/selectors";
import { AgentIcon } from "@/components/agents/AgentIcon";
import { Chip, Spinner, Tip } from "@/components/ui/controls";
import { cn } from "@/lib/cn";
import { modelName } from "@/lib/routing";

export function AppCell({ r }: { r: RequestLog }) {
  const agents = useQio((s) => s.agents);
  const a = getAgent({ agents }, r.app);
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      {a && <AgentIcon agent={a} size={16} className={a.kind === "unknown" ? "text-fg-2" : ""} />}
      <span className="truncate">
        {a?.kind === "unknown" ? `未知 · ${r.processLabel.split(" · ")[0]}` : (a?.name ?? r.app)}
      </span>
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
  if (!id) return <span className="text-fg-3">— 未解析</span>;
  return (
    <Tip content={modelName(id, models)}>
      <span
        className={cn(
          "truncate font-mono text-[11.5px]",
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
  if (r.action === "passthrough") return <span className="text-fg-3">— 未解析（透传）</span>;
  const rewritten = r.originalModel !== r.actualModel;
  return (
    <span className="flex min-w-0 items-center gap-1">
      <ModelCell id={r.originalModel} muted={rewritten} />
      {rewritten && (
        <>
          <ArrowRight className="size-3 shrink-0 text-accent" />
          <ModelCell id={r.actualModel} highlight />
        </>
      )}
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
