import type { RemoteDiffFile, RemoteDiffLine } from "@qioqio/protocol";
import { Check, CircleAlert, Columns2, Copy, Rows2 } from "lucide-react";
import { useState } from "react";
import { FileTypeIcon } from "../components/ui/FileTypeIcon";
import { useClipboardFeedback } from "./useClipboardFeedback";

export interface DiffViewerProps {
  files: RemoteDiffFile[];
  defaultViewMode?: "unified" | "side-by-side";
  allowSideBySide?: boolean;
  compact?: boolean;
}

interface SideBySideRow {
  left: RemoteDiffLine | null;
  right: RemoteDiffLine | null;
}

function buildSideBySideRows(lines: RemoteDiffLine[]): SideBySideRow[] {
  const rows: SideBySideRow[] = [];
  let i = 0;
  while (i < lines.length) {
    const cur = lines[i]!;
    if (cur.kind === "del") {
      const dels: RemoteDiffLine[] = [];
      const adds: RemoteDiffLine[] = [];
      while (i < lines.length && lines[i]!.kind === "del") {
        dels.push(lines[i]!);
        i += 1;
      }
      while (i < lines.length && lines[i]!.kind === "add") {
        adds.push(lines[i]!);
        i += 1;
      }
      const maxLen = Math.max(dels.length, adds.length);
      for (let k = 0; k < maxLen; k += 1) {
        rows.push({ left: dels[k] ?? null, right: adds[k] ?? null });
      }
      continue;
    }
    if (cur.kind === "add") {
      rows.push({ left: null, right: cur });
      i += 1;
      continue;
    }
    rows.push({ left: cur, right: cur });
    i += 1;
  }
  return rows;
}

function formatFileDiffText(file: RemoteDiffFile): string {
  const out: string[] = [`--- a/${file.path}`, `+++ b/${file.path}`];
  for (const hunk of file.hunks) {
    out.push(hunk.header);
    for (const line of hunk.lines) {
      const prefix = line.kind === "add" ? "+" : line.kind === "del" ? "-" : " ";
      out.push(`${prefix}${line.content}`);
    }
  }
  return out.join("\n");
}

function lineBgClass(kind: string): string {
  if (kind === "add") return "bg-[var(--qio-success)]/12 text-[var(--qio-success)]";
  if (kind === "del") return "bg-[var(--qio-danger-soft)] text-[var(--qio-danger)]";
  return "text-[var(--qio-text)]";
}

const fileStatuses: Record<string, { badge: string; label: string; color: string }> = {
  added: { badge: "A", label: "Added", color: "text-[var(--qio-success)]" },
  modified: { badge: "M", label: "Modified", color: "text-[var(--qio-warning)]" },
  deleted: { badge: "D", label: "Deleted", color: "text-[var(--qio-danger)]" },
  renamed: { badge: "R", label: "Renamed", color: "text-[var(--qio-accent)]" },
};

export function DiffViewer({
  files,
  defaultViewMode = "unified",
  allowSideBySide = true,
  compact = false,
}: DiffViewerProps) {
  const [viewMode, setViewMode] = useState<"unified" | "side-by-side">(
    allowSideBySide ? defaultViewMode : "unified"
  );
  const { feedback, copy } = useClipboardFeedback();

  if (files.length === 0) {
    return (
      <div className="rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] p-4 text-sm text-[var(--qio-muted)] text-center">
        No modified files in this thread.
      </div>
    );
  }

  const activeMode = allowSideBySide ? viewMode : "unified";

  return (
    <div className="flex min-w-0 flex-col gap-3">
      {allowSideBySide && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <span className="text-xs font-medium text-[var(--qio-secondary)]">
            {files.length} changed {files.length === 1 ? "file" : "files"}
          </span>
          <div role="group" aria-label="Diff layout" className="inline-flex rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-sunken)] p-0.5 text-xs">
            <button
              type="button"
              aria-pressed={activeMode === "unified"}
              onClick={() => setViewMode("unified")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-[var(--qio-radius-sm)] cursor-pointer transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${
                activeMode === "unified"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"
              }`}
            >
              <Rows2 className="w-3.5 h-3.5" />
              <span>Unified</span>
            </button>
            <button
              type="button"
              aria-pressed={activeMode === "side-by-side"}
              onClick={() => setViewMode("side-by-side")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-[var(--qio-radius-sm)] cursor-pointer transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${
                activeMode === "side-by-side"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"
              }`}
            >
              <Columns2 className="w-3.5 h-3.5" />
              <span>Side-by-Side</span>
            </button>
          </div>
        </div>
      )}

      {files.map((file) => {
        const result = feedback?.key === file.id ? feedback.result : undefined;
        const status = Object.hasOwn(fileStatuses, file.status) ? fileStatuses[file.status] : undefined;
        return (
          <div
            key={file.id}
            className="@container/diff rounded-[var(--qio-radius-lg)] border border-[var(--qio-line)] bg-[var(--qio-surface)] overflow-hidden"
          >
            <div className="flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)]">
              <div className="flex min-w-0 flex-1 items-center gap-1.5">
                {status && (
                  <span title={status.label} className={`shrink-0 font-mono text-[11px] font-semibold ${status.color}`}>
                    <span aria-hidden="true">{status.badge}</span>
                    <span className="sr-only">{status.label}</span>
                  </span>
                )}
                <FileTypeIcon path={file.path} />
                <span title={file.path} className="min-w-0 flex-1 truncate font-mono text-xs font-medium text-[var(--qio-text)]">
                  {file.path}
                </span>
                <span className="flex shrink-0 items-center gap-1 whitespace-nowrap font-mono text-[11px]">
                  <span className="text-[var(--qio-success)]">+{file.added}</span>
                  <span className="text-[var(--qio-danger)]">-{file.removed}</span>
                </span>
              </div>
              <button
                type="button"
                onClick={() => void copy(file.id, formatFileDiffText(file))}
                className="shrink-0 inline-flex items-center gap-1 px-2 py-1 rounded-[var(--qio-radius-sm)] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] hover:bg-[var(--qio-hover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                title={result === "failed" ? "Retry copying diff" : "Copy diff"}
                aria-label={`${result === "failed" ? "Retry copying" : "Copy"} diff for ${file.path}`}
              >
                {result === "copied" ? (
                  <Check className="w-3.5 h-3.5 text-[var(--qio-success)]" />
                ) : result === "failed" ? (
                  <CircleAlert className="w-3.5 h-3.5 text-[var(--qio-danger)]" />
                ) : (
                  <Copy className="w-3.5 h-3.5" />
                )}
                <span className="hidden @[18rem]/diff:inline">{result === "copied" ? "Copied" : result === "failed" ? "Retry" : "Copy"}</span>
              </button>
              <span role="status" className="sr-only">
                {result === "copied" ? "Diff copied." : result === "failed" ? "Copy failed. Try again." : ""}
              </span>
            </div>

            <div
              role="region"
              aria-label={`Diff for ${file.path}`}
              tabIndex={0}
              className={`min-w-0 overflow-x-auto qio-scrollbar font-mono focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${compact ? "text-[11px]" : "text-xs"}`}
            >
              {file.hunks.map((hunk, hIdx) => (
                <div key={hIdx} className="border-b last:border-b-0 border-[var(--qio-line)]">
                  <div title={hunk.header} className="truncate px-3 py-1 bg-[var(--qio-selection)]/60 text-[var(--qio-secondary)] text-[11px]">
                    {hunk.header}
                  </div>
                  {activeMode === "unified" ? (
                    <table className="w-full table-fixed border-collapse [&_td]:align-top">
                      <tbody>
                        {hunk.lines.map((line, lIdx) => {
                          const prefix =
                            line.kind === "add" ? "+" : line.kind === "del" ? "-" : " ";
                          return (
                            <tr key={lIdx} className={lineBgClass(line.kind)}>
                              <td className="select-none w-9 px-1.5 text-right text-[var(--qio-muted)] opacity-75">
                                {line.old_line ?? ""}
                              </td>
                              <td className="select-none w-9 px-1.5 text-right text-[var(--qio-muted)] opacity-75 border-r border-[var(--qio-line)]/60">
                                {line.new_line ?? ""}
                              </td>
                              <td className="select-none w-4 pl-2 text-center font-semibold">
                                {prefix}
                              </td>
                              <td className="pr-3 py-0.5 whitespace-pre-wrap [overflow-wrap:anywhere]">{line.content}</td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  ) : (
                    <table className="w-full table-fixed border-collapse [&_td]:align-top">
                      <tbody>
                        {buildSideBySideRows(hunk.lines).map((row, rIdx) => (
                          <tr key={rIdx}>
                            <td className="w-9 px-1.5 text-right select-none text-[var(--qio-muted)] bg-[var(--qio-sunken)]/50">
                              {row.left?.old_line ?? ""}
                            </td>
                            <td
                              className={`px-2 py-0.5 whitespace-pre-wrap [overflow-wrap:anywhere] border-r border-[var(--qio-line)] ${
                                row.left ? lineBgClass(row.left.kind) : "bg-[var(--qio-sunken)]/30"
                              }`}
                            >
                              {row.left ? row.left.content : ""}
                            </td>
                            <td className="w-9 px-1.5 text-right select-none text-[var(--qio-muted)] bg-[var(--qio-sunken)]/50">
                              {row.right?.new_line ?? ""}
                            </td>
                            <td
                              className={`px-2 py-0.5 whitespace-pre-wrap [overflow-wrap:anywhere] ${
                                row.right ? lineBgClass(row.right.kind) : "bg-[var(--qio-sunken)]/30"
                              }`}
                            >
                              {row.right ? row.right.content : ""}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  )}
                </div>
              ))}
            </div>
          </div>
        );
      })}
    </div>
  );
}
