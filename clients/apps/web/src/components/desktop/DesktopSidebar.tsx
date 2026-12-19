import type { RemoteThreadSummary } from "@qioqio/protocol";
import { AlertCircle, FolderGit2, Plus, Search, ShieldAlert } from "lucide-react";
import { useMemo, useState } from "react";

export interface DesktopSidebarProps {
  threads: RemoteThreadSummary[];
  activeThreadId: string | null;
  canInteract: boolean;
  onSelectThread: (threadId: string) => void;
  onOpenNewThread: () => void;
}

export function DesktopSidebar({
  threads,
  activeThreadId,
  canInteract,
  onSelectThread,
  onOpenNewThread,
}: DesktopSidebarProps) {
  const [query, setQuery] = useState("");
  const [onlyPending, setOnlyPending] = useState(false);

  const grouped = useMemo(() => {
    const q = query.trim().toLowerCase();
    const filtered = threads.filter((t) => {
      if (onlyPending && t.pending_approval_count === 0) return false;
      if (!q) return true;
      return (
        t.title.toLowerCase().includes(q) ||
        t.project_name.toLowerCase().includes(q) ||
        t.model_id.toLowerCase().includes(q)
      );
    });
    const map = new Map<string, RemoteThreadSummary[]>();
    for (const t of filtered) {
      const key = t.project_name || "Default";
      const list = map.get(key) ?? [];
      list.push(t);
      map.set(key, list);
    }
    return Array.from(map.entries());
  }, [onlyPending, query, threads]);

  const totalPending = threads.reduce((acc, t) => acc + t.pending_approval_count, 0);

  return (
    <aside className="w-[268px] shrink-0 border-r border-[var(--qio-line)] bg-[var(--qio-sunken)]/55 flex flex-col min-h-0">
      <div className="p-3 space-y-2 border-b border-[var(--qio-line)]">
        <button
          type="button"
          disabled={!canInteract}
          onClick={onOpenNewThread}
          className="w-full min-h-[36px] rounded-xl bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-xs font-medium px-3 py-1.5 inline-flex items-center justify-center gap-1.5 hover:opacity-90 disabled:opacity-45 cursor-pointer"
        >
          <Plus className="w-4 h-4" />
          <span>New Thread</span>
        </button>

        <div className="relative">
          <Search className="w-3.5 h-3.5 text-[var(--qio-muted)] absolute left-2.5 top-2.5" />
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter threads…"
            className="w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] pl-8 pr-2.5 py-1.5 text-xs text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
          />
        </div>

        <button
          type="button"
          onClick={() => setOnlyPending((p) => !p)}
          className={`w-full flex items-center justify-between px-2.5 py-1.5 rounded-lg border text-xs cursor-pointer transition-colors ${
            onlyPending
              ? "border-[var(--qio-warning)] bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] font-medium"
              : "border-[var(--qio-line)] bg-[var(--qio-surface)] text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)]"
          }`}
        >
          <span className="inline-flex items-center gap-1.5">
            <ShieldAlert className="w-3.5 h-3.5" />
            <span>Pending Approvals</span>
          </span>
          <span className="font-mono text-[11px]">{totalPending}</span>
        </button>
      </div>

      <div className="flex-1 overflow-y-auto qio-scrollbar p-2 space-y-3">
        {grouped.length === 0 ? (
          <div className="px-2 py-6 text-center text-xs text-[var(--qio-muted)]">
            No matching threads.
          </div>
        ) : (
          grouped.map(([projectName, items]) => (
            <div key={projectName} className="space-y-1">
              <div className="px-2 py-0.5 text-[11px] font-semibold uppercase tracking-wider text-[var(--qio-muted)] flex items-center gap-1.5">
                <FolderGit2 className="w-3 h-3 shrink-0" />
                <span className="truncate">{projectName}</span>
              </div>
              {items.map((thread) => {
                const active = thread.id === activeThreadId;
                return (
                  <button
                    key={thread.id}
                    type="button"
                    onClick={() => onSelectThread(thread.id)}
                    className={`w-full text-left rounded-xl px-2.5 py-2 transition-colors cursor-pointer space-y-1 ${
                      active
                        ? "bg-[var(--qio-selection)] text-[var(--qio-text)]"
                        : "hover:bg-[var(--qio-hover)] text-[var(--qio-text)]"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-medium truncate">
                        {thread.title || "Untitled thread"}
                      </span>
                      {thread.pending_approval_count > 0 && (
                        <span className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] text-[10px] font-mono shrink-0">
                          <AlertCircle className="w-2.5 h-2.5" />
                          {thread.pending_approval_count}
                        </span>
                      )}
                    </div>
                    <div className="flex items-center justify-between gap-2 text-[10px] text-[var(--qio-muted)] font-mono">
                      <span className="truncate">
                        {thread.work_mode} · {thread.scenario ?? "minimal"}
                      </span>
                      {thread.is_streaming ? (
                        <span className="text-[var(--qio-accent)] font-sans">live</span>
                      ) : (
                        <span className="shrink-0">{thread.updated_at}</span>
                      )}
                    </div>
                  </button>
                );
              })}
            </div>
          ))
        )}
      </div>
    </aside>
  );
}
