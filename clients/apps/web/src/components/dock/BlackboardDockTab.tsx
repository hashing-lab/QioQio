import type { UseThreadDockResult } from "@qioqio/client-core";
import { Layers, RefreshCw, Search } from "lucide-react";
import { useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface BlackboardDockTabProps {
  dock: UseThreadDockResult;
}

export function BlackboardDockTab({ dock }: BlackboardDockTabProps) {
  const { t } = useUiPrefs();
  const searchInput = useRef<HTMLInputElement>(null);
  const [filter, setFilter] = useState("");
  const q = filter.trim().toLowerCase();
  const entries = q
    ? dock.blackboard.filter(
        (e) =>
          e.key.toLowerCase().includes(q) ||
          (e.preview ?? "").toLowerCase().includes(q) ||
          (e.owner ?? "").toLowerCase().includes(q)
      )
    : dock.blackboard;

  const noMatches = entries.length === 0 && dock.blackboard.length > 0;
  const EmptyIcon = noMatches ? Search : Layers;

  return (
    <div className="space-y-2.5 text-[var(--qio-font-xs)]">
      <div className="flex items-center gap-1.5">
        <input
          ref={searchInput}
          type="search"
          aria-label={t("Filter blackboard entries", "筛选黑板记录")}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          placeholder={t("Filter blackboard keys…", "搜索黑板键或内容…")}
          className="min-w-0 flex-1 h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
        />
        <button
          type="button"
          onClick={() => void dock.refreshBlackboard()}
          aria-label={t("Refresh blackboard", "刷新黑板")}
          className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer shrink-0"
        >
          <RefreshCw className="w-3.5 h-3.5" />
        </button>
      </div>

      {entries.length === 0 ? (
        <div className="py-10 text-center space-y-1.5 text-[var(--qio-muted)]">
          <EmptyIcon aria-hidden="true" className="w-5 h-5 mx-auto opacity-60" />
          <div role="status">{noMatches
            ? t("No matching entries.", "没有匹配的黑板记录。")
            : t("No blackboard entries yet.", "当前会话暂无状态黑板记录。")}</div>
          {noMatches && (
            <button type="button"
              onClick={() => { setFilter(""); searchInput.current?.focus(); }}
              className="h-7 px-2 rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            >{t("Clear filter", "清除筛选")}</button>
          )}
        </div>
      ) : (
        <div className="space-y-2">
          {entries.map((entry) => (
            <div
              key={entry.key}
              className="rounded-[var(--qio-radius-lg)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] p-2.5 space-y-1"
            >
              <div className="flex items-center justify-between gap-2 font-mono">
                <span className="font-semibold text-[var(--qio-accent)] truncate">{entry.key}</span>
                <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] text-[10px] text-[var(--qio-secondary)] shrink-0">
                  {entry.kind || "note"}
                </span>
              </div>
              <div className="[overflow-wrap:anywhere] text-[10.5px] font-mono text-[var(--qio-muted)]">
                {entry.owner || "agent"} · {entry.status || "active"}
              </div>
              {entry.preview && (
                <pre className="mt-1 whitespace-pre-wrap break-words font-mono text-[11px] text-[var(--qio-text)] max-h-40 overflow-y-auto qio-scrollbar">
                  {entry.preview}
                </pre>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
