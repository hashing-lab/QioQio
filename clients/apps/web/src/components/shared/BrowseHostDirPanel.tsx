import type { HostDirListing } from "@qioqio/protocol";
import { ArrowUp, Check, Folder, GitBranch, RefreshCw } from "lucide-react";

export interface BrowseHostDirPanelProps {
  allowedRoots?: string[];
  listing: HostDirListing | null;
  loading: boolean;
  error: string | null;
  selectedPath: string | null;
  onBrowse: (path?: string | null) => void;
  onSelectPath: (path: string) => void;
}

export function BrowseHostDirPanel({
  allowedRoots = [],
  listing,
  loading,
  error,
  selectedPath,
  onBrowse,
  onSelectPath,
}: BrowseHostDirPanelProps) {
  return (
    <div className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-surface)] overflow-hidden">
      <div className="flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)]">
        <div className="min-w-0 flex items-center gap-1.5">
          {listing?.parent_path !== undefined && listing?.parent_path !== null && (
            <button
              type="button"
              onClick={() => onBrowse(listing.parent_path)}
              className="min-h-[34px] min-w-[34px] inline-flex items-center justify-center rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
              aria-label="Up directory"
            >
              <ArrowUp className="w-4 h-4" />
            </button>
          )}
          <span className="font-mono text-xs text-[var(--qio-text)] truncate">
            {listing ? listing.current_path || "Authorized Roots" : "Host Directories"}
          </span>
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          {listing?.current_path && (
            <button
              type="button"
              onClick={() => onSelectPath(listing.current_path)}
              className={`min-h-[32px] px-2.5 py-1 rounded-lg text-xs font-medium inline-flex items-center gap-1 cursor-pointer ${
                selectedPath === listing.current_path
                  ? "bg-[var(--qio-success)] text-white"
                  : "bg-[var(--qio-accent)] text-[var(--qio-on-accent)]"
              }`}
            >
              <Check className="w-3.5 h-3.5" />
              <span>{selectedPath === listing.current_path ? "Selected" : "Use Folder"}</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => onBrowse(listing?.current_path || null)}
            className="min-h-[32px] min-w-[32px] inline-flex items-center justify-center rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] cursor-pointer"
            aria-label="Refresh directory"
          >
            <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      {allowedRoots.length > 0 && (
        <div className="flex items-center gap-1.5 px-3 py-1.5 border-b border-[var(--qio-line)] overflow-x-auto qio-scrollbar">
          {allowedRoots.map((root) => (
            <button
              key={root}
              type="button"
              onClick={() => onBrowse(root)}
              className="shrink-0 px-2 py-1 rounded-md border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono text-[11px] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] cursor-pointer"
            >
              {root}
            </button>
          ))}
        </div>
      )}

      {error && (
        <div className="px-3 py-2 text-xs text-[var(--qio-danger)] bg-[var(--qio-danger-soft)]">
          {error}
        </div>
      )}

      <div className="max-h-52 overflow-y-auto qio-scrollbar divide-y divide-[var(--qio-line)]">
        {!listing && !loading && (
          <button
            type="button"
            onClick={() => onBrowse(null)}
            className="w-full px-3 py-3 text-left text-xs text-[var(--qio-accent)] font-medium hover:bg-[var(--qio-hover)] cursor-pointer"
          >
            Load Host Directories…
          </button>
        )}
        {listing && listing.entries.length === 0 && (
          <div className="px-3 py-3 text-xs text-[var(--qio-muted)]">No subdirectories found.</div>
        )}
        {listing?.entries.map((entry) => (
          <div
            key={entry.path}
            className="flex items-center justify-between gap-2 px-3 py-2 hover:bg-[var(--qio-hover)]"
          >
            <button
              type="button"
              onClick={() => onBrowse(entry.path)}
              className="flex-1 min-w-0 flex items-center gap-2 text-left text-xs text-[var(--qio-text)] cursor-pointer min-h-[32px]"
            >
              <Folder className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
              <span className="truncate font-mono">{entry.name}</span>
              {entry.is_git_repo && (
                <span className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded bg-[var(--qio-selection)] text-[10px] text-[var(--qio-accent)] shrink-0">
                  <GitBranch className="w-3 h-3" />
                  <span>git</span>
                </span>
              )}
            </button>
            <button
              type="button"
              onClick={() => onSelectPath(entry.path)}
              className={`shrink-0 px-2.5 py-1 rounded-md text-[11px] font-medium border cursor-pointer ${
                selectedPath === entry.path
                  ? "border-[var(--qio-success)] bg-[var(--qio-success)] text-white"
                  : "border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)]"
              }`}
            >
              {selectedPath === entry.path ? "Selected" : "Select"}
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}
