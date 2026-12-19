import type { RemoteDiffFile, RemoteDiffLine } from "@qioqio/protocol";
import { Check, Columns2, Copy, Rows2 } from "lucide-react";
import { useState } from "react";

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

export function DiffViewer({
  files,
  defaultViewMode = "unified",
  allowSideBySide = true,
  compact = false,
}: DiffViewerProps) {
  const [viewMode, setViewMode] = useState<"unified" | "side-by-side">(
    allowSideBySide ? defaultViewMode : "unified"
  );
  const [copiedId, setCopiedId] = useState<string | null>(null);

  if (files.length === 0) {
    return (
      <div className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-surface)] p-4 text-sm text-[var(--qio-muted)] text-center">
        No modified files in this thread.
      </div>
    );
  }

  const copyFile = async (file: RemoteDiffFile) => {
    try {
      await navigator.clipboard?.writeText(formatFileDiffText(file));
      setCopiedId(file.id);
      setTimeout(() => setCopiedId((cur) => (cur === file.id ? null : cur)), 1500);
    } catch {
      // Ignore clipboard failures.
    }
  };

  const activeMode = allowSideBySide ? viewMode : "unified";

  return (
    <div className="flex flex-col gap-3">
      {allowSideBySide && (
        <div className="flex items-center justify-between gap-2">
          <span className="text-xs font-medium text-[var(--qio-secondary)]">
            {files.length} changed {files.length === 1 ? "file" : "files"}
          </span>
          <div className="inline-flex rounded-lg border border-[var(--qio-line)] bg-[var(--qio-sunken)] p-0.5 text-xs">
            <button
              type="button"
              onClick={() => setViewMode("unified")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md cursor-pointer transition-colors ${
                activeMode === "unified"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)]"
              }`}
            >
              <Rows2 className="w-3.5 h-3.5" />
              <span>Unified</span>
            </button>
            <button
              type="button"
              onClick={() => setViewMode("side-by-side")}
              className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md cursor-pointer transition-colors ${
                activeMode === "side-by-side"
                  ? "bg-[var(--qio-raised)] text-[var(--qio-text)] font-medium shadow-xs"
                  : "text-[var(--qio-secondary)]"
              }`}
            >
              <Columns2 className="w-3.5 h-3.5" />
              <span>Side-by-Side</span>
            </button>
          </div>
        </div>
      )}

      {files.map((file) => (
        <div
          key={file.id}
          className="rounded-xl border border-[var(--qio-line)] bg-[var(--qio-surface)] overflow-hidden"
        >
          <div className="flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--qio-line)] bg-[var(--qio-sunken)]">
            <div className="min-w-0 flex items-center gap-2">
              <span className="font-mono text-xs font-medium text-[var(--qio-text)] truncate">
                {file.path}
              </span>
              <span className="text-[11px] font-mono text-[var(--qio-success)]">+{file.added}</span>
              <span className="text-[11px] font-mono text-[var(--qio-danger)]">-{file.removed}</span>
            </div>
            <button
              type="button"
              onClick={() => void copyFile(file)}
              className="shrink-0 inline-flex items-center gap-1 px-2 py-1 rounded-md border border-[var(--qio-line)] bg-[var(--qio-raised)] text-xs text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
              aria-label={`Copy diff for ${file.path}`}
            >
              {copiedId === file.id ? (
                <Check className="w-3.5 h-3.5 text-[var(--qio-success)]" />
              ) : (
                <Copy className="w-3.5 h-3.5" />
              )}
              <span>{copiedId === file.id ? "Copied" : "Copy"}</span>
            </button>
          </div>

          <div className={`overflow-x-auto qio-scrollbar font-mono ${compact ? "text-[11px]" : "text-xs"}`}>
            {file.hunks.map((hunk, hIdx) => (
              <div key={hIdx} className="border-b last:border-b-0 border-[var(--qio-line)]">
                <div className="px-3 py-1 bg-[var(--qio-selection)]/60 text-[var(--qio-secondary)] text-[11px]">
                  {hunk.header}
                </div>
                {activeMode === "unified" ? (
                  <table className="w-full border-collapse">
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
                            <td className="pr-3 py-0.5 whitespace-pre">{line.content}</td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                ) : (
                  <table className="w-full border-collapse table-fixed">
                    <tbody>
                      {buildSideBySideRows(hunk.lines).map((row, rIdx) => (
                        <tr key={rIdx}>
                          <td className="w-9 px-1.5 text-right select-none text-[var(--qio-muted)] bg-[var(--qio-sunken)]/50">
                            {row.left?.old_line ?? ""}
                          </td>
                          <td
                            className={`w-1/2 px-2 py-0.5 whitespace-pre overflow-x-auto border-r border-[var(--qio-line)] ${
                              row.left ? lineBgClass(row.left.kind) : "bg-[var(--qio-sunken)]/30"
                            }`}
                          >
                            {row.left ? row.left.content : ""}
                          </td>
                          <td className="w-9 px-1.5 text-right select-none text-[var(--qio-muted)] bg-[var(--qio-sunken)]/50">
                            {row.right?.new_line ?? ""}
                          </td>
                          <td
                            className={`w-1/2 px-2 py-0.5 whitespace-pre overflow-x-auto ${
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
      ))}
    </div>
  );
}
