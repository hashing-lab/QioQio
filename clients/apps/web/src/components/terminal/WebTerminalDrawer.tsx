import type { UseRemoteTerminalResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  CornerDownLeft,
  Eraser,
  Lock,
  Maximize2,
  Minimize2,
  Play,
  Power,
  ShieldAlert,
  Terminal as TerminalIcon,
  ChevronDown,
} from "lucide-react";
import { type KeyboardEvent, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { parseAnsiSpans } from "./ansiParser";

export interface WebTerminalDrawerProps {
  open: boolean;
  role: DeviceRole | null;
  threadId: string | null;
  terminal: UseRemoteTerminalResult;
  compact?: boolean;
  onClose: () => void;
}

const QUICK_KEYS: Array<{ label: string; seq: string }> = [
  { label: "Ctrl+C", seq: "\x03" },
  { label: "Tab", seq: "\t" },
  { label: "Esc", seq: "\x1b" },
  { label: "↑", seq: "\x1b[A" },
  { label: "↓", seq: "\x1b[B" },
  { label: "Ctrl+D", seq: "\x04" },
];

export function WebTerminalDrawer({
  open,
  role,
  threadId,
  terminal,
  compact = false,
  onClose,
}: WebTerminalDrawerProps) {
  const { t } = useUiPrefs();
  const [expanded, setExpanded] = useState(false);
  const [cmdDraft, setCmdDraft] = useState("");
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const lastViewport = useRef<{ max: number; height: number } | null>(null);
  const isAdmin = role === "admin";
  const { session } = terminal;
  const openFailure = session.status === "closed" && session.errorCode === "terminal_open_failed" && !!session.error;
  const workspaceUnavailable = openFailure &&
    session.error?.includes("local workspace directory for thread ") &&
    session.error.endsWith(" is unavailable");

  useEffect(() => {
    if (!open || !isAdmin || !threadId) return;
    if (session.status === "closed" && !session.error) {
      void terminal.open(compact ? 72 : 108, compact ? 20 : 26);
    }
  }, [open, isAdmin, threadId, session.status, session.error, compact, terminal]);

  useLayoutEffect(() => {
    lastViewport.current = null;
  }, [open, threadId]);

  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const previous = lastViewport.current;
    if (previous === null || Math.min(previous.max, previous.height - el.clientHeight) - el.scrollTop <= 2) {
      el.scrollTop = el.scrollHeight;
    }
    lastViewport.current = { max: Math.max(0, el.scrollHeight - el.clientHeight), height: el.scrollHeight };
  }, [session.output, open, threadId, expanded, compact]);

  const spans = useMemo(() => parseAnsiSpans(session.output), [session.output]);

  if (!open) return null;

  const handleKeyCapture = (e: KeyboardEvent<HTMLDivElement>) => {
    // Keep native backward focus traversal without triggering DesktopShell's work-mode shortcut.
    if (e.shiftKey && e.key === "Tab") {
      e.stopPropagation();
      return;
    }
    if (!isAdmin || session.status !== "open") return;
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "c" && window.getSelection()?.toString()) {
      return; // Let user copy selected text cleanly.
    }
    let seq: string | null = null;
    if (e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1) {
      const code = e.key.toUpperCase().charCodeAt(0) - 64;
      if (code >= 1 && code <= 26) seq = String.fromCharCode(code);
    } else if (e.key === "Enter") seq = "\r";
    else if (e.key === "Backspace") seq = "\x7f";
    else if (e.key === "Tab") seq = "\t";
    else if (e.key === "Escape") seq = "\x1b";
    else if (e.key === "ArrowUp") seq = "\x1b[A";
    else if (e.key === "ArrowDown") seq = "\x1b[B";
    else if (e.key === "ArrowRight") seq = "\x1b[C";
    else if (e.key === "ArrowLeft") seq = "\x1b[D";
    else if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1) seq = e.key;

    if (seq !== null) {
      e.preventDefault();
      void terminal.sendInput(seq);
    }
  };

  const submitDraft = () => {
    if (!isAdmin || session.status !== "open") return;
    const line = cmdDraft;
    setCmdDraft("");
    void terminal.sendInput(`${line}\r`);
  };

  const heightClass = compact
    ? "h-[64dvh] max-h-[520px]"
    : expanded
      ? "h-[380px] max-h-[calc(100dvh-12rem)]"
      : "h-[236px] max-h-[calc(100dvh-12rem)]";

  const focusClass = "focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[var(--qio-focus)]";
  const iconButtonClass = `shrink-0 inline-flex items-center justify-center rounded-[var(--qio-radius-md)] text-[var(--qio-muted)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] active:bg-[var(--qio-selection)] cursor-pointer ${compact ? "size-11" : "size-7 pointer-coarse:size-11"} ${focusClass}`;

  const content = (
    <section
      aria-label={t("Host Terminal", "宿主机终端")}
      className={`flex flex-col border-t border-[var(--qio-line)] bg-[var(--qio-canvas)] text-[var(--qio-text)] shrink-0 ${heightClass}`}
    >
      <div className="min-h-10 shrink-0 px-2 py-1 border-b border-[var(--qio-line-subtle)] flex items-center justify-between gap-2 bg-[var(--qio-surface)]">
        <div className="flex items-center gap-2 min-w-0">
          <div
            title={session.cwd || undefined}
            className="flex h-7 min-w-0 items-center gap-1.5 rounded-[var(--qio-radius-sm)] bg-[var(--qio-selection)] px-2 text-[var(--qio-text)]"
          >
            <TerminalIcon className="size-3.5 text-[var(--qio-muted)] shrink-0" />
            <span className="truncate text-xs font-medium tracking-tight">
              {t("Host Terminal", "宿主机终端")}
            </span>
          </div>
          {session.shell && (
            <span
              title={session.shell}
              className="hidden max-w-[min(12rem,28vw)] truncate font-mono text-[11px] text-[var(--qio-muted)] sm:block"
            >
              {session.shell}
            </span>
          )}
          <span className="hidden lg:inline-flex items-center gap-1 text-[var(--qio-muted)] text-[10px] shrink-0">
            <Lock className="w-2.5 h-2.5" />
            Admin · Redacted
          </span>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {isAdmin && session.status !== "open" && session.status !== "opening" && threadId && (
            <button
              type="button"
              onClick={() => void terminal.open(compact ? 72 : 108, compact ? 20 : 26)}
              className={`h-7 px-2 rounded-md bg-[var(--qio-accent-soft)] text-[var(--qio-text)] hover:bg-[var(--qio-hover)] text-xs inline-flex items-center gap-1 cursor-pointer ${focusClass}`}
            >
              <Play className="w-3 h-3" />
              <span>{openFailure ? t("Retry", "重试") : t("Start", "启动")}</span>
            </button>
          )}
          {isAdmin && session.status === "open" && (
            <button
              type="button"
              onClick={() => void terminal.close()}
              title={t("Terminate shell", "终止终端进程")}
              aria-label={t("Terminate shell", "终止终端进程")}
              className={`${iconButtonClass} sm:w-auto sm:px-2 sm:gap-1 text-xs hover:text-[var(--qio-danger)]`}
            >
              <Power className="w-3 h-3" />
              <span className="hidden sm:inline">{t("Kill", "终止")}</span>
            </button>
          )}
          <button
            type="button"
            onClick={terminal.clear}
            disabled={!session.output}
            title={t("Clear output", "清空输出")}
            aria-label={t("Clear output", "清空输出")}
            className={`${iconButtonClass} disabled:pointer-events-none disabled:opacity-40`}
          >
            <Eraser className="w-3.5 h-3.5" />
          </button>
          {!compact && (
            <button
              type="button"
              onClick={() => setExpanded((e) => !e)}
              title={expanded ? t("Compact height", "收起高度") : t("Expand height", "展开高度")}
              aria-label={t("Expanded terminal height", "终端展开高度")}
              aria-pressed={expanded}
              className={`${iconButtonClass} aria-pressed:bg-[var(--qio-selection)] aria-pressed:text-[var(--qio-text)]`}
            >
              {expanded ? <Minimize2 className="w-3.5 h-3.5" /> : <Maximize2 className="w-3.5 h-3.5" />}
            </button>
          )}
          <button
            type="button"
            onClick={onClose}
            title={t("Hide Terminal", "隐藏终端")}
            aria-label={t("Hide Terminal", "隐藏终端")}
            className={iconButtonClass}
          >
            <ChevronDown aria-hidden="true" className="size-3.5" />
          </button>
        </div>
      </div>

      {!isAdmin ? (
        <div className="flex-1 flex flex-col items-center justify-center p-5 text-center gap-2">
          <ShieldAlert className="w-6 h-6 text-[var(--qio-warning)]" />
          <div className="text-[13px] font-medium">
            {t("Host Terminal requires Admin device role", "宿主机终端仅限 Admin 角色设备使用")}
          </div>
          <p className="text-xs text-[var(--qio-muted)] max-w-md">
            {t(
              `Current paired role is "${role ?? "viewer"}". Promote this device to Admin in QioQio Desktop or Settings -> Devices to open a controlled workspace shell.`,
              `当前设备角色为「${role ?? "viewer"}」。请在 QioQio 桌面端或「设置 → 已配对设备」中提升为 Admin 角色后启用。`
            )}
          </p>
        </div>
      ) : !threadId ? (
        <div className="flex-1 flex items-center justify-center px-5 text-center text-xs text-[var(--qio-muted)]">
          {t("Select a thread to open a shell in its workspace.", "选择一个会话以在其工作目录打开终端。")}
        </div>
      ) : openFailure ? (
        <div className="min-h-0 flex-1 overflow-y-auto p-4 text-sm">
          <div role="alert">
            <p className="font-medium">{workspaceUnavailable
              ? t("Workspace folder unavailable", "工作区目录不可用")
              : t("Terminal could not start", "终端未能启动")}</p>
            <p className="mt-1 text-xs text-[var(--qio-muted)]">{workspaceUnavailable
              ? t("Check the workspace folder on the host, or switch to a conversation with an available workspace. Then retry.", "请在宿主机检查工作区目录，或切换到工作区可用的会话，再重试。")
              : t("Retry. If the issue persists, check the diagnostic details.", "请重试。如果问题仍在，请查看诊断详情。")}</p>
          </div>
          <details className="mt-2 text-xs text-[var(--qio-muted)]">
            <summary className="cursor-pointer">{t("Diagnostic details", "诊断详情")}</summary>
            <p className="mt-1 break-all">[{session.errorCode}] {session.error}</p>
          </details>
        </div>
      ) : (
        <>
          <div
            ref={viewportRef}
            onScroll={({ currentTarget: el }) => {
              lastViewport.current = { max: Math.max(0, el.scrollHeight - el.clientHeight), height: el.scrollHeight };
            }}
            role="group"
            aria-label={t("Terminal output", "终端输出")}
            aria-description={t("Press Shift+Tab to return to terminal controls.", "按 Shift+Tab 返回终端控件。")}
            tabIndex={0}
            onKeyDown={handleKeyCapture}
            className="min-h-0 flex-1 overflow-y-auto bg-[#111419] text-[#E8ECF2] px-3 py-2 font-mono text-[12px] leading-[1.45] whitespace-pre-wrap break-all outline-none focus:ring-1 focus:ring-[#78B4E5]/40 select-text"
          >
            {session.status === "opening" && !session.output && (
              <span className="text-white/50">{t("Spawning workspace PTY…", "正在工作目录启动受控终端…")}</span>
            )}
            {spans.map((span, idx) => (
              <span
                key={idx}
                style={{
                  color: span.color,
                  fontWeight: span.bold ? 600 : undefined,
                  opacity: span.dim ? 0.65 : undefined,
                }}
              >
                {span.text}
              </span>
            ))}
            {session.status === "exited" && (
              <div className="mt-2 text-[11px] text-amber-300/90">
                [shell exited{session.exitCode !== null ? ` (${session.exitCode})` : ""}{session.exitReason ? ` · ${session.exitReason}` : ""}]
              </div>
            )}
            {session.error && (
              <div className="mt-2 text-[11px] text-rose-400">[{session.error}]</div>
            )}
          </div>

          <div className="shrink-0 px-2.5 py-1.5 border-t border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] flex flex-wrap items-center gap-1.5">
            <div className="flex max-w-full items-center gap-1 overflow-x-auto">
              {QUICK_KEYS.map((k) => (
                <button
                  key={k.label}
                  type="button"
                  disabled={session.status !== "open"}
                  onClick={() => void terminal.sendInput(k.seq)}
                  className={`min-h-7 px-2 rounded-md border border-[var(--qio-line-subtle)] hover:bg-[var(--qio-hover)] disabled:opacity-40 font-mono text-[11px] text-[var(--qio-text)] cursor-pointer shrink-0 ${focusClass}`}
                >
                  {k.label}
                </button>
              ))}
            </div>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                submitDraft();
              }}
              className="flex-1 min-w-[160px] flex items-center gap-1"
            >
              <input
                type="text"
                value={cmdDraft}
                disabled={session.status !== "open"}
                onChange={(e) => setCmdDraft(e.target.value)}
                placeholder={t("Type command and press Enter…", "输入命令并回车发送…")}
                className="min-w-0 flex-1 h-7 px-2.5 rounded-md bg-[var(--qio-canvas)] border border-[var(--qio-line)] text-xs font-mono placeholder:text-[var(--qio-muted)] focus:outline-none focus:border-[var(--qio-accent)]"
              />
              <button
                type="submit"
                disabled={session.status !== "open"}
                aria-label={t("Send line", "发送命令")}
                className={`h-7 px-2.5 rounded-md bg-[var(--qio-accent-soft)] hover:bg-[var(--qio-hover)] disabled:opacity-40 inline-flex items-center justify-center cursor-pointer ${focusClass}`}
              >
                <CornerDownLeft className="w-3.5 h-3.5" />
              </button>
            </form>
          </div>
        </>
      )}
    </section>
  );

  if (compact) {
    return (
      <div className="fixed inset-0 z-50 flex flex-col justify-end bg-black/50 backdrop-blur-[1px]">
        <div className="flex-1" onClick={onClose} />
        <div className="rounded-t-2xl overflow-hidden shadow-2xl pb-[env(safe-area-inset-bottom)] bg-[var(--qio-surface)]">
          {content}
        </div>
      </div>
    );
  }
  return content;
}
