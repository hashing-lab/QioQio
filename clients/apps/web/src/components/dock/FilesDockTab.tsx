import type { UseThreadDockResult } from "@qioqio/client-core";
import { ArrowLeft, AtSign, Check, CircleAlert, Copy, FileText, ChevronUp, Folder, Maximize2, Minimize2, Plus, RefreshCw, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { MarkdownRenderer } from "../../dom-widgets/MarkdownRenderer";
import { useClipboardFeedback } from "../../dom-widgets/useClipboardFeedback";
import { ShikiCodeBlock } from "../../dom-widgets/ShikiCodeBlock";
import { FileTypeIcon } from "../ui/FileTypeIcon";
import { ShellIcon } from "../ui/ShellIcon";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface FilesDockTabProps {
  listingActive?: boolean;
  dock: UseThreadDockResult;
  restoredTabs?: FileTabSnapshot;
  onRememberTabs?: (snapshot: FileTabSnapshot) => void;
  fileExpanded?: boolean;
  onFileExpandedChange?: (expanded: boolean) => void;
  onReferenceFile?: (relativePath: string) => void;
}

function formatBytes(n: number | undefined): string {
  if (!n) return "";
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${n} B`;
}

type OpenFile = NonNullable<UseThreadDockResult["openFile"]>;

interface FileTab {
  file: OpenFile;
  source: boolean;
  sourceScroll: { left: number };
}

export interface FileTabSnapshot {
  openTabs: FileTab[];
  selectedPath: string | null;
}

// Match Desktop's right dock: keep short names unless another open file shares the suffix.
function filePreviewLabel(path: string, tabs: FileTab[]): string {
  const parts = path.split("/");
  let suffix = parts.pop() || path;
  while (parts.length && tabs.some(({ file }) =>
    file.rel_path !== path && (file.rel_path === suffix || file.rel_path.endsWith("/" + suffix)),
  )) {
    suffix = parts.pop() + "/" + suffix;
  }
  return suffix;
}

function revealFileTab(strip: HTMLDivElement | null, tab: HTMLDivElement | null) {
  if (!strip || !tab) return;
  const viewport = strip.getBoundingClientRect();
  const bounds = tab.getBoundingClientRect();
  // Reveal the whole tab without scrolling the surrounding inspector.
  if (bounds.left < viewport.left) strip.scrollLeft -= viewport.left - bounds.left;
  else if (bounds.right > viewport.right) strip.scrollLeft += bounds.right - viewport.right;
}

function FilePreview({
  file, onBack, source, onSourceChange, sourceScroll,
}: { file: OpenFile; onBack: (keyboard: boolean) => void; source: boolean; onSourceChange: (source: boolean) => void; sourceScroll: FileTab["sourceScroll"] }) {
  const { t } = useUiPrefs();
  const markdown = /\.(md|markdown|mdown)$/i.test(file.rel_path)
    || /^(md|markdown|mdown)$/i.test(file.language ?? "");

  const { feedback, copy } = useClipboardFeedback();
  const copyResult = feedback?.result;
  const copyLabel = copyResult === "failed"
    ? t("Retry copying preview source", "重试复制预览源码")
    : t("Copy preview source", "复制预览源码");

  const sourceLanguage = markdown ? "markdown" : file.language?.trim() || (/\.html?$/i.test(file.rel_path) ? "html" : "text");

  return (
    <div className="@container/preview min-w-0 space-y-2.5 text-[var(--qio-font-xs)]">
      <div className="flex flex-wrap items-center justify-between gap-x-1 gap-y-1 pb-2 border-b border-[var(--qio-line-subtle)]">
        <button
          type="button"
          title={t("Back", "返回")}
          onClick={(event) => onBack(
            event.detail === 0 && document.activeElement === event.currentTarget,
          )}
          className="h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer shrink-0"
        >
          <ArrowLeft className="w-3.5 h-3.5" />
          <span className="sr-only @min-[15rem]/preview:not-sr-only">{t("Back", "返回")}</span>
        </button>
        {markdown ? (
          <div
            role="group"
            aria-label={t("Markdown view", "Markdown 显示方式")}
            className="inline-flex min-w-0 shrink-0 items-center gap-0.5"
          >
            {[{ selected: !source, label: t("Preview", "预览"), isSource: false },
              { selected: source, label: t("Source", "源码"), isSource: true }].map(({ selected, label, isSource }) => (
              <button
                key={isSource ? "source" : "preview"}
                type="button"
                aria-pressed={selected}
                onClick={() => onSourceChange(isSource)}
                className={`px-2.5 py-1 rounded-[var(--qio-radius-sm)] text-xs transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer ${selected ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium" : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"}`}
              >
                {label}
              </button>
            ))}
            {!source && (
              <>
                <button
                  type="button"
                  aria-label={copyLabel}
                  title={copyLabel}
                  onClick={() => void copy("markdown-preview", file.content)}
                  className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                >
                  {copyResult === "copied"
                    ? <Check aria-hidden="true" className="size-3.5" />
                    : copyResult === "failed"
                      ? <CircleAlert aria-hidden="true" className="size-3.5" />
                      : <Copy aria-hidden="true" className="size-3.5" />}
                </button>
                <span role="status" className="sr-only">
                  {copyResult === "copied"
                    ? t("Preview source copied.", "已复制预览源码。")
                    : copyResult === "failed" ? t("Copy failed. Try again.", "复制失败，请重试。") : ""}
                </span>
              </>
            )}
          </div>
        ) : (
          <span title={file.rel_path} className="min-w-0 truncate font-mono text-[length:var(--qio-font-micro)] text-[var(--qio-secondary)]">
            {sourceLanguage}
          </span>
        )}
      </div>

      {file.truncated && (
        <div className="rounded-[var(--qio-radius-md)] bg-[var(--qio-warning-soft)] text-[var(--qio-warning)] px-2.5 py-1.5 text-[11px]">
          {t(
            "File preview truncated to 128 KB.",
            "文件内容较大，预览已截断为前 128 KB。"
          )}
        </div>
      )}

      {markdown && !source ? (
        <MarkdownRenderer markdown={file.content} interactiveLinks={false} className="min-w-0 px-1 [&_blockquote]:[overflow-wrap:anywhere]" />
      ) : (
        <ShikiCodeBlock
          code={file.content}
          language={sourceLanguage}
          horizontalScroll={sourceScroll}
          viewportMaxHeight="max(6rem, calc(100dvh - 16rem))"
        />
      )}
    </div>
  );
}

export function FilesDockTab({ dock, listingActive = false, restoredTabs, onRememberTabs, fileExpanded, onFileExpandedChange, onReferenceFile }: FilesDockTabProps) {
  const { t } = useUiPrefs();

  const [openTabs, setOpenTabs] = useState<FileTab[]>(() =>
    restoredTabs?.openTabs ?? (dock.openFile ? [{ file: dock.openFile, source: false, sourceScroll: { left: 0 } }] : []),
  );
  const [selectedPath, setSelectedPath] = useState<string | null>(() =>
    restoredTabs ? restoredTabs.selectedPath : dock.openFile?.rel_path ?? null,
  );
  // Undefined follows a pre-opened file. Once the user acts, a delayed response
  // may add its tab, but must not steal selection from a later action.
  const desiredPath = useRef<string | null | undefined>(restoredTabs?.selectedPath);
  const activeTab = openTabs.find(({ file }) => file.rel_path === selectedPath);
  const expandLabel = fileExpanded ? t("Return to split view", "返回分栏") : t("Open preview in main area", "在主区展开预览");
  const canExpand = Boolean(activeTab && /\.(?:md|markdown|mdown|txt|text|log|html?)$/i.test(activeTab.file.rel_path));
  useLayoutEffect(() => {
    if (fileExpanded && !canExpand) onFileExpandedChange?.(false);
  }, [fileExpanded, canExpand, onFileExpandedChange]);

  const keyboardOpenPath = useRef<string | null>(null);
  const tabStrip = useRef<HTMLDivElement>(null);
  const selectedTab = useRef<HTMLDivElement>(null);
  const refreshFiles = useRef<HTMLButtonElement>(null);
  const restoreKeyboardFocus = useRef(false);
  useLayoutEffect(() => {
    if (!restoreKeyboardFocus.current) return;
    restoreKeyboardFocus.current = false;
    // Removing a focused preview or close button drops focus to the document. Do not
    // override focus if another control acquired it during the update.
    if (document.activeElement !== document.body) return;
    const target = selectedPath === null
      ? refreshFiles.current
      : selectedTab.current?.querySelector<HTMLButtonElement>("button[aria-pressed]");
    target?.focus({ preventScroll: true });
    revealFileTab(tabStrip.current, selectedTab.current);
  }, [openTabs, selectedPath]);
  useLayoutEffect(() => {
    const strip = tabStrip.current;
    const tab = selectedTab.current;
    if (!strip || !tab) return;
    const revealSelected = () => revealFileTab(strip, tab);
    revealSelected();
    const observer = new ResizeObserver(revealSelected);
    observer.observe(strip);
    return () => observer.disconnect();
  }, [selectedPath]);

  useEffect(() => {
    const file = dock.openFile;
    if (!file) return;
    setOpenTabs((tabs) => {
      const previous = tabs.find((item) => item.file.rel_path === file.rel_path);
      if (!previous) return [...tabs, { file, source: false, sourceScroll: { left: 0 } }];
      if (previous.file === file) return tabs;
      return tabs.map((item) => item === previous ? { ...item, file } : item);
    });
    if (desiredPath.current === undefined || desiredPath.current === file.rel_path) {
      if (keyboardOpenPath.current === file.rel_path) {
        keyboardOpenPath.current = null;
        restoreKeyboardFocus.current = true;
      }
      setSelectedPath(file.rel_path);
    }
  }, [dock.openFile]);

  useLayoutEffect(() => {
    onRememberTabs?.({ openTabs, selectedPath });
  }, [onRememberTabs, openTabs, selectedPath]);

  const readAttempt = useRef(0);
  const [readError, setReadError] = useState<"unsent" | "unknown" | "list-unsent" | "list-unknown" | null>(null);
  useLayoutEffect(() => {
    setReadError(null);
    return () => { readAttempt.current++; };
  }, [dock.currentDir]);

  function clearReadError() {
    readAttempt.current++;
    setReadError(null);
  }

  async function requestListing(dir: string | null) {
    clearReadError();
    const attempt = readAttempt.current;
    try {
      const sent = await dock.listFiles(dir);
      if (sent === false && attempt === readAttempt.current) setReadError("list-unsent");
    } catch {
      if (attempt === readAttempt.current) setReadError("list-unknown");
    }
  }

  useEffect(() => {
    if (listingActive) void requestListing(dock.currentDir || null);
    // Refresh on activation, not when a listing response updates the directory.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [listingActive]);

  function chooseFile(path: string, keyboard = false) {
    clearReadError();
    desiredPath.current = path;
    keyboardOpenPath.current = null;
    if (openTabs.some(({ file }) => file.rel_path === path)) {
      restoreKeyboardFocus.current = keyboard && selectedPath !== path;
      setSelectedPath(path);
    } else {
      keyboardOpenPath.current = keyboard ? path : null;
      const attempt = readAttempt.current;
      const report = (reason: "unsent" | "unknown") => {
        if (attempt === readAttempt.current && desiredPath.current === path) setReadError(reason);
      };
      void Promise.resolve(dock.readFile(path)).then(sent => {
        if (sent === false) report("unsent");
      }, () => report("unknown"));
    }
  }

  function browseFiles(keyboard = false) {
    clearReadError();
    keyboardOpenPath.current = null;
    restoreKeyboardFocus.current = keyboard;
    desiredPath.current = null;
    setSelectedPath(null);
    if (dock.openFile) dock.closeFile();
  }

  function closeTab(path: string, keyboard = false) {
    const index = openTabs.findIndex(({ file }) => file.rel_path === path);
    if (index < 0) return;
    const remaining = openTabs.filter(({ file }) => file.rel_path !== path);
    setOpenTabs(remaining);
    restoreKeyboardFocus.current = keyboard;
    if (selectedPath === path) {
      const next = remaining[Math.min(index, remaining.length - 1)]?.file.rel_path ?? null;
      desiredPath.current = next;
      setSelectedPath(next);
    }
    if (dock.openFile?.rel_path === path) dock.closeFile();
  }

  const parentDir = dock.currentDir
    ? dock.currentDir.includes("/")
      ? dock.currentDir.slice(0, dock.currentDir.lastIndexOf("/"))
      : ""
    : null;

  return (
    <div className="min-w-0 space-y-2 text-[var(--qio-font-xs)]">
      {openTabs.length > 0 && (
        <div className="sticky top-0 z-10 flex min-w-0 items-center gap-1 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] pb-1">
          <div ref={tabStrip} role="group" aria-label={t("Open files", "已打开文件")} className="flex min-w-0 flex-1 gap-1 overflow-x-auto qio-scrollbar">
            {openTabs.map(({ file }) => {
              const path = file.rel_path;
              const active = path === selectedPath;
              const name = filePreviewLabel(path, openTabs);
              return (
                <div key={path} ref={active ? selectedTab : undefined} className={`inline-flex max-w-44 shrink-0 items-center gap-0.5 rounded-[var(--qio-radius-sm)] ${active ? "bg-[var(--qio-selection)] text-[var(--qio-text)]" : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)]"}`}
                  onMouseDown={(event) => {
                    if (event.button === 1) event.preventDefault();
                  }}
                  onAuxClick={(event) => {
                    if (event.button === 1) {
                      event.preventDefault();
                      closeTab(path);
                    }
                  }}
                >
                  <button
                    type="button"
                    aria-label={path}
                    aria-pressed={active}
                    title={path}
                    onClick={() => chooseFile(path)}
                    className="inline-flex min-w-0 items-center gap-1.5 rounded-[var(--qio-radius-sm)] py-1 pl-2 pr-0.5 [@media(pointer:coarse)]:min-h-11 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                  >
                    <ShellIcon icon={FileText} className="text-[var(--qio-secondary)]" />
                    <span className="truncate">{name}</span>
                  </button>
                  <button
                    type="button"
                    aria-label={t(`Close ${path}`, `关闭 ${path}`)}
                    onClick={(event) => closeTab(
                      path,
                      event.detail === 0 && document.activeElement === event.currentTarget,
                    )}
                    className="mr-0.5 inline-flex h-5 w-5 shrink-0 [@media(pointer:coarse)]:size-11 [@media(pointer:coarse)]:m-0 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[color-mix(in_srgb,var(--qio-text)_18%,transparent)] hover:text-[var(--qio-text)] active:bg-[color-mix(in_srgb,var(--qio-text)_25%,transparent)] focus-visible:bg-[color-mix(in_srgb,var(--qio-text)_18%,transparent)] focus-visible:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </div>
              );
            })}
          </div>
          <button
            type="button"
            aria-label={t("Browse files", "浏览文件")}
            title={t("Browse files", "浏览文件")}
            onClick={() => browseFiles()}
            className="inline-flex h-6 w-6 shrink-0 [@media(pointer:coarse)]:size-11 active:bg-[var(--qio-action-hover)] items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
          {activeTab && onReferenceFile && (
            <button
              type="button"
              aria-label={t("Reference file in draft", "在草稿中引用文件")}
              title={t("Reference file in draft", "在草稿中引用文件")}
              onClick={() => onReferenceFile(activeTab.file.rel_path)}
              className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            >
              <AtSign aria-hidden="true" className="size-3.5" />
            </button>
          )}
          {canExpand && onFileExpandedChange && (
            <button
              type="button"
              aria-expanded={Boolean(fileExpanded)}
              aria-label={expandLabel}
              title={expandLabel}
              onClick={() => onFileExpandedChange(!fileExpanded)}
              className="inline-flex h-7 shrink-0 items-center gap-1 rounded-[var(--qio-radius-sm)] px-1.5 text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            >
              {fileExpanded ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
              {fileExpanded ? t("Split", "返回分栏") : t("Expand", "展开")}
            </button>
          )}
        </div>
      )}
      {activeTab ? (
        <FilePreview
          key={activeTab.file.rel_path}
          file={activeTab.file}
          onBack={browseFiles}
          source={activeTab.source}
          sourceScroll={activeTab.sourceScroll}
          onSourceChange={(source) =>
            setOpenTabs((tabs) => tabs.map((tab) =>
              tab.file.rel_path === activeTab.file.rel_path ? { ...tab, source } : tab,
            ))
          }
        />
      ) : (
        <div aria-label={t("File browser", "文件浏览")} role="group" className="space-y-2">
          <div className="flex items-center justify-between gap-2 px-1">
            <div className="flex items-center gap-1 min-w-0 font-mono text-[11px] text-[var(--qio-secondary)]">
              {parentDir !== null && (
                <button
                  type="button"
                  onClick={() => { void requestListing(parentDir || null); }}
                  title={t("Parent directory", "上一级目录")}
                  aria-label={t("Parent directory", "上一级目录")}
                  className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center hover:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer shrink-0"
                >
                  <ChevronUp className="w-3.5 h-3.5" />
                </button>
              )}
              <span title={`/${dock.currentDir || ""}`} className="truncate">/{dock.currentDir || ""}</span>
            </div>
            <button
              type="button"
              onClick={() => { void requestListing(dock.currentDir || null); }}
              ref={refreshFiles}
              aria-label={t("Refresh files", "刷新文件列表")}
              className="w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer shrink-0"
            >
              <RefreshCw className="w-3.5 h-3.5" />
            </button>
          </div>

          {readError && <p role="alert" className="px-1 text-[var(--qio-danger)] [overflow-wrap:anywhere]">
            {readError === "list-unsent" ? t("Could not send the directory listing request.", "未能发送目录列表请求。")
              : readError === "list-unknown" ? t("Could not confirm the directory listing request.", "无法确认目录列表请求状态。")
              : readError === "unsent" ? t("Could not send the file request.", "未能发送文件读取请求。") : t("Could not confirm the file request.", "无法确认文件读取请求状态。")}
          </p>}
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
                  onClick={(event) => {
                    if (entry.is_dir) {
                      keyboardOpenPath.current = null;
                      desiredPath.current = null;
                      void requestListing(entry.rel_path);
                    } else {
                      chooseFile(entry.rel_path, event.detail === 0 && document.activeElement === event.currentTarget);
                    }
                  }}
                  className="w-full px-2.5 py-1.5 rounded-[var(--qio-radius-md)] hover:bg-[var(--qio-hover)] flex items-center justify-between gap-2 text-left cursor-pointer transition-colors"
                >
                  <span className="inline-flex items-center gap-2 min-w-0">
                    {entry.is_dir ? (
                      <Folder className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                    ) : (
                      <FileTypeIcon path={entry.rel_path} />
                    )}
                    <span title={entry.name} className="font-mono text-[var(--qio-text)] truncate">{entry.name}</span>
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
      )}
    </div>
  );
}
