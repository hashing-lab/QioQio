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
  X,
} from "lucide-react";
import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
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
  const isAdmin = role === "admin";
  const { session } = terminal;

  useEffect(() => {
    if (!open || !isAdmin || !threadId) return;
    if (session.status === "closed" && !session.error) {
      void terminal.open(compact ? 72 : 108, compact ? 20 : 26);
    }
  }, [open, isAdmin, threadId, session.status, session.error, compact, terminal]);

  useEffect(() => {
    const el = viewportRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [session.output, open]);

  const spans = useMemo(() => parseAnsiSpans(session.output), [session.output]);

  if (!open) return null;

  const handleKeyCapture = (e: KeyboardEvent<HTMLDivElement>) => {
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
      ? "h-[380px]"
      : "h-[236px]";

  const content = (
    <section
      aria-label={t("Host Terminal", "宿主机终端")}
      className={`flex flex-col border-t border-[var(--qio-line)] bg-[#111419] text-[#E8ECF2] shrink-0 ${heightClass}`}
    >
      <div className="h-9 shrink-0 px-3 border-b border-white/10 flex items-center justify-between gap-2 bg-[#161A21]">
        <div className="flex items-center gap-2 min-w-0">
          <TerminalIcon className="w-3.5 h-3.5 text-[#78B4E5] shrink-0" />
          <span className="text-[12px] font-semibold tracking-tight shrink-0">
            {t("Host Terminal", "宿主机终端")}
          </span>
          {session.shell && (
            <span className="px-1.5 py-0.5 rounded bg-white/10 font-mono text-[10.5px] text-[#9BC7EC] shrink-0">
              {session.shell}
            </span>
          )}
          {session.cwd && (
            <span className="font-mono text-[11px] text-white/55 truncate" title={session.cwd}>
              {session.cwd}
            </span>
          )}
          <span className="hidden sm:inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-emerald-500/15 text-emerald-300 font-mono text-[10px] shrink-0">
            <Lock className="w-2.5 h-2.5" />
            Admin · Redacted
          </span>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {isAdmin && session.status !== "open" && session.status !== "opening" && threadId && (
            <button
              type="button"
              onClick={() => void terminal.open(compact ? 72 : 108, compact ? 20 : 26)}
              className="h-6 px-2 rounded bg-[#326DA0] hover:bg-[#3B7DB5] text-white text-[11px] inline-flex items-center gap-1 cursor-pointer"
            >
              <Play className="w-3 h-3" />
              <span>{t("Start", "启动")}</span>
            </button>
          )}
          {isAdmin && session.status === "open" && (
            <button
              type="button"
              onClick={() => void terminal.close()}
              title={t("Terminate shell", "终止终端进程")}
              aria-label={t("Terminate shell", "终止终端进程")}
              className="h-6 px-2 rounded bg-rose-500/15 hover:bg-rose-500/25 text-rose-300 text-[11px] inline-flex items-center gap-1 cursor-pointer"
            >
              <Power className="w-3 h-3" />
              <span className="hidden sm:inline">{t("Kill", "终止")}</span>
            </button>
          )}
          <button
            type="button"
            onClick={terminal.clear}
            title={t("Clear output", "清空输出")}
            aria-label={t("Clear output", "清空输出")}
            className="w-6 h-6 rounded hover:bg-white/10 text-white/70 inline-flex items-center justify-center cursor-pointer"
          >
            <Eraser className="w-3.5 h-3.5" />
          </button>
          {!compact && (
            <button
              type="button"
              onClick={() => setExpanded((e) => !e)}
              title={expanded ? t("Compact height", "收起高度") : t("Expand height", "展开高度")}
              aria-label={expanded ? t("Compact height", "收起高度") : t("Expand height", "展开高度")}
              className="w-6 h-6 rounded hover:bg-white/10 text-white/70 inline-flex items-center justify-center cursor-pointer"
            >
              {expanded ? <Minimize2 className="w-3.5 h-3.5" /> : <Maximize2 className="w-3.5 h-3.5" />}
            </button>
          )}
          <button
            type="button"
            onClick={onClose}
            title={t("Hide Terminal", "隐藏终端")}
            aria-label={t("Hide Terminal", "隐藏终端")}
            className="w-6 h-6 rounded hover:bg-white/10 text-white/70 inline-flex items-center justify-center cursor-pointer"
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      {!isAdmin ? (
        <div className="flex-1 flex flex-col items-center justify-center p-5 text-center gap-2">
          <ShieldAlert className="w-6 h-6 text-amber-400" />
          <div className="text-[13px] font-medium text-white">
            {t("Host Terminal requires Admin device role", "宿主机终端仅限 Admin 角色设备使用")}
          </div>
          <p className="text-[11.5px] text-white/60 max-w-md">
            {t(
              `Current paired role is "${role ?? "viewer"}". Promote this device to Admin in QioQio Desktop or Settings -> Devices to open a controlled workspace shell.`,
              `当前设备角色为「${role ?? "viewer"}」。请在 QioQio 桌面端或「设置 → 已配对设备」中提升为 Admin 角色后启用。`
            )}
          </p>
        </div>
      ) : !threadId ? (
        <div className="flex-1 flex items-center justify-center text-[12px] text-white/55">
          {t("Select a thread to open a shell in its workspace.", "选择一个会话以在其工作目录打开终端。")}
        </div>
      ) : (
        <>
          <div
            ref={viewportRef}
            tabIndex={0}
            onKeyDown={handleKeyCapture}
            className="flex-1 overflow-y-auto px-3 py-2 font-mono text-[12px] leading-[1.45] whitespace-pre-wrap break-all outline-none focus:ring-1 focus:ring-[#78B4E5]/40 select-text"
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

          <div className="shrink-0 px-2.5 py-1.5 border-t border-white/10 bg-[#161A21] flex flex-wrap items-center gap-1.5">
            <div className="flex items-center gap-1 overflow-x-auto">
              {QUICK_KEYS.map((k) => (
                <button
                  key={k.label}
                  type="button"
                  disabled={session.status !== "open"}
                  onClick={() => void terminal.sendInput(k.seq)}
                  className="min-h-[28px] px-2 rounded bg-white/10 hover:bg-white/15 disabled:opacity-40 font-mono text-[11px] text-white/90 cursor-pointer shrink-0"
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
                className="flex-1 h-7 px-2.5 rounded bg-black/40 border border-white/15 text-[12px] font-mono text-white placeholder:text-white/40 focus:outline-none focus:border-[#78B4E5]"
              />
              <button
                type="submit"
                disabled={session.status !== "open"}
                aria-label={t("Send line", "发送命令")}
                className="h-7 px-2.5 rounded bg-[#326DA0] hover:bg-[#3B7DB5] disabled:opacity-40 text-white inline-flex items-center justify-center cursor-pointer"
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
        <div className="rounded-t-2xl overflow-hidden shadow-2xl pb-[env(safe-area-inset-bottom)] bg-[#161A21]">
          {content}
        </div>
      </div>
    );
  }
  return content;
}
