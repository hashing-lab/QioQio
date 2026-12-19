import type { UseThreadDockResult } from "@qioqio/client-core";
import { ArrowLeft, ChevronUp, FileCode2, Folder, RefreshCw } from "lucide-react";
import { ShikiCodeBlock } from "../../dom-widgets/ShikiCodeBlock";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface FilesDockTabProps {
  dock: UseThreadDockResult;
}

function formatBytes(n: number | undefined): string {
  if (!n) return "";
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${n} B`;
}

export function FilesDockTab({ dock }: FilesDockTabProps) {
  const { t } = useUiPrefs();

  if (dock.openFile) {
    return (
      <div className="space-y-2.5 text-[var(--qio-font-xs)]">
        <div className="flex items-center justify-between gap-2 pb-2 border-b border-[var(--qio-line-subtle)]">
          <button
            type="button"
            onClick={dock.closeFile}
            className="h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer shrink-0"
          >
            <ArrowLeft className="w-3.5 h-3.5" />
            <span>{t("Back", "返回")}</span>
          </button>
          <span className="font-mono text-[11px] text-[var(--qio-text)] truncate flex-1 text-right">
            {dock.openFile.rel_path}
          </span>
        </div>

        {dock.openFile.truncated && (
          <div className="rounded-[var(--qio-radius-md)] bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] px-2.5 py-1.5 text-[11px]">
            {t(
              "File preview truncated to 128 KB.",
              "文件内容较大，预览已截断为前 128 KB。"
            )}
          </div>
        )}

        <ShikiCodeBlock
          code={dock.openFile.content}
          language={dock.openFile.language || "text"}
        />
      </div>
    );
  }

  const parentDir = dock.currentDir
    ? dock.currentDir.includes("/")
      ? dock.currentDir.slice(0, dock.currentDir.lastIndexOf("/"))
      : ""
    : null;

  return (
    <div className="space-y-2 text-[var(--qio-font-xs)]">
      <div className="flex items-center justify-between gap-2 px-1">
        <div className="flex items-center gap-1 min-w-0 font-mono text-[11px] text-[var(--qio-secondary)]">
          {parentDir !== null && (
            <button
              type="button"
              onClick={() => void dock.listFiles(parentDir || null)}
              title={t("Parent directory", "上一级目录")}
              className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center hover:bg-[var(--qio-action-hover)] cursor-pointer shrink-0"
            >
              <ChevronUp className="w-3.5 h-3.5" />
            </button>
          )}
          <span className="truncate">/{dock.currentDir || ""}</span>
        </div>
        <button
          type="button"
          onClick={() => void dock.listFiles(dock.currentDir || null)}
          aria-label={t("Refresh files", "刷新文件列表")}
          className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer shrink-0"
        >
          <RefreshCw className="w-3.5 h-3.5" />
        </button>
      </div>

      {dock.files.length === 0 ? (
        <div className="py-10 text-center text-[var(--qio-muted)]">
          {t("No files listed (or non-local workspace).", "暂无可浏览的工作区文件。")}
        </div>
      ) : (
        <div className="space-y-0.5">
          {dock.files.map((entry) => (
            <button
              key={entry.rel_path}
              type="button"
              onClick={() =>
                entry.is_dir
                  ? void dock.listFiles(entry.rel_path)
                  : void dock.readFile(entry.rel_path)
              }
              className="w-full px-2.5 py-1.5 rounded-[var(--qio-radius-md)] hover:bg-[var(--qio-hover)] flex items-center justify-between gap-2 text-left cursor-pointer transition-colors"
            >
              <span className="inline-flex items-center gap-2 min-w-0">
                {entry.is_dir ? (
                  <Folder className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                ) : (
                  <FileCode2 className="w-3.5 h-3.5 text-[var(--qio-muted)] shrink-0" />
                )}
                <span className="font-mono text-[var(--qio-text)] truncate">{entry.name}</span>
              </span>
              {!entry.is_dir && (
                <span className="font-mono text-[10.5px] text-[var(--qio-muted)] shrink-0">
                  {formatBytes(entry.size_bytes)}
                </span>
              )}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
