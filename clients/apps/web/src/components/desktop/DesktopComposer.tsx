import {
  type UseActiveThreadResult,
  type UseComposerResult,
  type UseWorkspaceResult,
} from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  ArrowUp,
  Bot,
  CheckSquare,
  Compass,
  FolderGit2,
  Gauge,
  GitBranch,
  Plus,
  RotateCcw,
  Shield,
  Sparkles,
  Square,
} from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { DEFAULT_SLASH_COMMANDS } from "../../adapters/createBrowserClient";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import {
  type ComposerCandidate,
  ContextChipsRow,
  getComposerCandidates,
  PastePillsRow,
  TriggerPopover,
} from "../shared/ComposerPillsAndPopovers";
import { ContextRingPopover } from "../shared/ContextRingPopover";
import { ModelPickerPopover } from "../shared/ModelPickerPopover";
import { QueueTray } from "../shared/QueueTray";
import { FloatingSelect } from "../ui/FloatingMenu";

export interface DesktopComposerProps {
  threadId: string;
  role: DeviceRole | null;
  activeThread: UseActiveThreadResult;
  workspace: UseWorkspaceResult;
  composer: UseComposerResult;
  centered?: boolean;
  inputRef?: { current: HTMLTextAreaElement | null };
  onOpenRewind?: () => void;
}

function normalizeAgentValue(agentBackend: string | undefined): string {
  const lower = (agentBackend ?? "").trim().toLowerCase();
  if (!lower || lower === "qioqio" || lower === "native") return "native";
  if (lower.includes("claude")) return "claude_code";
  if (lower.includes("codex")) return "codex";
  if (lower.includes("antigravity")) return "antigravity";
  if (lower.includes("zcode")) return "zcode";
  if (lower === "pi" || lower === "pi_agent") return "pi_agent";
  return lower;
}

export function DesktopComposer({
  threadId,
  role,
  activeThread,
  workspace,
  composer,
  centered = false,
  inputRef,
  onOpenRewind,
}: DesktopComposerProps) {
  const { t } = useUiPrefs();
  const [showShortcutHints, setShowShortcutHints] = useState(false);
  useEffect(() => {
    const update = (event: KeyboardEvent) => setShowShortcutHints(event.metaKey || event.ctrlKey);
    const clear = () => setShowShortcutHints(false);
    window.addEventListener("keydown", update);
    window.addEventListener("keyup", update);
    window.addEventListener("blur", clear);
    return () => {
      window.removeEventListener("keydown", update);
      window.removeEventListener("keyup", update);
      window.removeEventListener("blur", clear);
    };
  }, []);

  const ownInputRef = useRef<HTMLTextAreaElement>(null);
  const textareaRef = inputRef ?? ownInputRef;
  const canInteract = role === "operator" || role === "admin";
  const summary = activeThread.snapshot?.thread;
  const catalog = workspace.catalog;
  const queuedMessages = activeThread.snapshot?.queued_messages ?? [];
  const nextSuggestion = activeThread.snapshot?.next_suggestion ?? null;

  useEffect(() => {
    if (composer.trigger?.kind === "mention") {
      void workspace.searchWorkspaceEntries(threadId, composer.trigger.query, "all", 30);
    }
  }, [composer.trigger?.kind, composer.trigger?.query, threadId, workspace]);

  const userMessages = (activeThread.snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "user_message" }> =>
      item.kind === "user_message"
  );

  const listId = useId();
  const [dismissed, setDismissed] = useState<string>();
  const [highlighted, setHighlighted] = useState<{ context: string; key: string }>();
  const acceptedEnter = useRef(false);
  const composing = useRef(false);
  const trigger = composer.trigger;
  const context = trigger
    ? JSON.stringify([threadId, composer.text, trigger.kind, trigger.startOffset, trigger.endOffset])
    : "";
  const openTrigger = canInteract && context !== dismissed ? trigger : null;
  const candidates = openTrigger
    ? getComposerCandidates(openTrigger, workspace.searchEntries, DEFAULT_SLASH_COMMANDS)
    : [];
  const highlightIndex = highlighted?.context === context
    ? candidates.findIndex((candidate) => candidate.key === highlighted.key)
    : -1;
  const activeIndex = candidates.length ? Math.max(0, highlightIndex) : -1;

  const chooseCandidate = (candidate: ComposerCandidate) => {
    setDismissed(context);
    if (candidate.kind === "slash") {
      composer.applySlashCommand(candidate.command.name);
    } else {
      const { entry } = candidate;
      composer.applyMention(entry.name);
      composer.addChip({ kind: entry.kind, label: entry.name, detail: entry.description ?? "" });
    }
    textareaRef.current?.focus();
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    // The input method owns arrow, Enter and Escape while a marked string is active.
    if (composing.current || e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "Enter") {
      if (e.repeat && acceptedEnter.current) {
        e.preventDefault();
        return;
      }
      acceptedEnter.current = false;
    }
    if (openTrigger && !e.shiftKey && !e.altKey && !e.ctrlKey && !e.metaKey) {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setDismissed(context);
        return;
      }
      const selected = candidates[activeIndex];
      if (selected && e.key === "Enter") {
        e.preventDefault();
        acceptedEnter.current = true;
        chooseCandidate(selected);
        return;
      }
      if (selected && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
        e.preventDefault();
        const next = (activeIndex + (e.key === "ArrowDown" ? 1 : -1) + candidates.length) % candidates.length;
        const nextCandidate = candidates[next];
        if (nextCandidate) {
          setHighlighted({ context, key: nextCandidate.key });
          document.getElementById(`${listId}-${next}`)?.scrollIntoView?.({ block: "nearest" });
        }
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      if (canInteract) {
        void composer.submit();
      }
      return;
    }
    // Modified arrows belong to native text selection and navigation.
    if (e.shiftKey || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === "ArrowUp" && e.currentTarget.selectionStart === 0 && !composer.trigger) {
      e.preventDefault();
      composer.navigateHistory("up");
    } else if (
      e.key === "ArrowDown" &&
      e.currentTarget.selectionStart === composer.text.length &&
      !composer.trigger
    ) {
      e.preventDefault();
      composer.navigateHistory("down");
    }
  };

  const pendingCaret = useRef<number | undefined>(undefined);
  useLayoutEffect(() => {
    const caret = pendingCaret.current;
    if (caret === undefined) return;
    pendingCaret.current = undefined;
    const input = textareaRef.current;
    input?.focus();
    input?.setSelectionRange(caret, caret);
  }, [composer.text]);

  function openWorkspaceReference() {
    const input = textareaRef.current;
    if (!input || !canInteract || composing.current) return;
    if (openTrigger?.kind === "mention") {
      input.focus();
      return;
    }
    const at = input.selectionEnd ?? composer.text.length;
    const before = composer.text.slice(0, at);
    const after = composer.text.slice(at);
    const reference = before && !/\s$/.test(before) ? " @" : "@";
    const caret = before.length + reference.length;
    const separator = after && !/^\s/.test(after) ? " " : "";
    pendingCaret.current = caret;
    setDismissed(undefined);
    setHighlighted(undefined);
    composer.setText(before + reference + separator + after, caret);
  }

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    // A detached paste pill cannot preserve a selection inside existing text.
    if (e.currentTarget.value.length > 0) return;
    const pasted = e.clipboardData.getData("text/plain");
    if (!pasted) return;
    const outcome = composer.handlePaste(
      pasted,
      e.currentTarget.selectionStart ?? undefined,
      e.currentTarget.selectionEnd ?? undefined
    );
    if (outcome.folded) {
      e.preventDefault();
    }
  };

  const workModes = catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"];
  const scenarioOptions = (
    catalog?.scenarios?.length ? catalog.scenarios : [{ id: "minimal", label: "Minimal" }]
  ).map((s) => ({ value: s.id, label: s.label }));
  const modeOptions = workModes.map((m) => ({
    value: m,
    label: m === "act" ? "Act" : m === "plan" ? "Plan" : m === "auto" ? "Auto" : m,
  }));
  const agentOptions = (catalog?.agents ?? [])
    .filter((a) => a.available)
    .map((a) => ({ value: a.id, label: a.label }));
  const effortOptions = (
    catalog?.reasoning_efforts?.length
      ? catalog.reasoning_efforts
      : ["low", "medium", "high", "max"]
  ).map((e) => ({
    value: e,
    label: e.charAt(0).toUpperCase() + e.slice(1),
  }));

  const hasText =
    composer.text.trim().length > 0 || composer.pills.length > 0 || composer.chips.length > 0;
  const activeBranch = summary?.worktree_branch || summary?.project_branch || "";
  const isWorktree = summary?.workspace_strategy === "worktree";

  return (
    <div className={centered ? "w-full px-4" : "w-full px-4 pb-4 pt-1 sm:px-8"}>
      <div className="relative mx-auto w-full max-w-[var(--qio-chat-max-width)]">
        {nextSuggestion && canInteract && !summary?.is_streaming && (
          <div className="mb-2 flex justify-end">
            <button
              type="button"
              onClick={() => {
                composer.setText(nextSuggestion);
                textareaRef.current?.focus();
              }}
              className="max-w-full rounded-full border border-[var(--qio-line)] bg-[var(--qio-surface)] hover:bg-[var(--qio-hover)] px-3 py-1 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)] inline-flex items-center gap-1.5 shadow-[var(--qio-shadow-card)] cursor-pointer transition-colors"
            >
              <Sparkles className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
              <span className="truncate">{nextSuggestion}</span>
            </button>
          </div>
        )}

        <QueueTray
          messages={queuedMessages}
          canInteract={canInteract}
          onAction={(action, msgId) => void activeThread.manageQueue(action, msgId)}
        />

        {openTrigger && (
          <TriggerPopover
            kind={openTrigger.kind}
            listId={listId}
            candidates={candidates}
            activeIndex={activeIndex}
            onChoose={chooseCandidate}
            label={openTrigger.kind === "mention" ? t("Files & Skills", "文件和技能") : t("Slash Commands", "斜杠命令")}
            emptyMessage={openTrigger.kind === "mention" ? t("No matching entries", "没有匹配的条目") : t("No matching commands", "没有匹配的命令")}
          />
        )}

        {summary && (summary.project_name || activeBranch || (summary.task_total ?? 0) > 0) && (
          <div data-composer-workspace className="mb-1 flex min-w-0 items-center justify-between gap-2 px-2 py-0.5 text-[length:var(--qio-font-xs)] text-[var(--qio-muted)]">
            <div className="flex min-w-0 items-center gap-2">
              {summary.project_name && (
                <span title={summary.project_name} className="inline-flex min-w-0 items-center gap-1.5">
                  <FolderGit2 className="w-3.5 h-3.5 text-[var(--qio-muted)] shrink-0" />
                  <span className="truncate">{summary.project_name}</span>
                </span>
              )}
              <span
                className={`shrink-0 text-[length:var(--qio-font-xs)] ${
                  isWorktree
                    ? "text-[var(--qio-accent)]"
                    : "text-[var(--qio-muted)]"
                }`}
              >
                {isWorktree ? t("Worktree", "独立分支") : t("Local", "本地")}
              </span>
              {activeBranch && (
                <span title={activeBranch} className="inline-flex min-w-0 items-center gap-1 font-mono">
                  <GitBranch className="w-3 h-3 shrink-0" />
                  <span className="truncate max-w-[160px]">{activeBranch}</span>
                </span>
              )}
            </div>
            {(summary.task_total ?? 0) > 0 && (
              <span className="inline-flex items-center gap-1 font-mono text-[var(--qio-secondary)] shrink-0">
                <CheckSquare className="w-3 h-3 text-[var(--qio-accent)]" />
                <span>
                  {summary.task_done ?? 0}/{summary.task_total}
                </span>
              </span>
            )}
          </div>
        )}

        <div data-composer-surface className="rounded-[var(--qio-radius-composer)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] transition-colors hover:border-[var(--qio-line)] focus-within:border-[var(--qio-focus)]">
          <div className="flex min-w-0 flex-col gap-1.5 px-3.5 pb-2.5 pt-3 sm:px-4">
            {(composer.chips.length > 0 || composer.pills.length > 0) && (
              <div data-composer-references className="flex max-h-[min(8rem,28dvh)] min-w-0 flex-col gap-1.5 overflow-y-auto overscroll-y-contain qio-scrollbar [&>*]:shrink-0">
                <ContextChipsRow
                  chips={composer.chips}
                  insideScrollRegion
                  onRemoveChip={(chipId, restoreFocus) => {
                    composer.removeChip(chipId);
                    if (restoreFocus) textareaRef.current?.focus({ preventScroll: true });
                  }}
                />
                <PastePillsRow pills={composer.pills} onRemovePill={(id, restoreFocus) => {
                composer.removePill(id);
                if (restoreFocus) textareaRef.current?.focus({ preventScroll: true });
              }} />
              </div>
            )}
            <textarea
              ref={textareaRef}
              rows={centered ? 2 : 1}
              aria-label={t("Message", "消息")}
              disabled={!canInteract}
              value={composer.text}
              aria-controls={openTrigger ? listId : undefined}
              aria-activedescendant={activeIndex >= 0 ? `${listId}-${activeIndex}` : undefined}
              onChange={(e) => {
                setDismissed(undefined);
                setHighlighted(undefined);
                composer.setText(e.target.value, e.target.selectionStart ?? undefined);
              }}
              onSelect={(e) => composer.updateCursor(e.currentTarget.selectionStart ?? 0)}
              onCompositionStart={() => { composing.current = true; }}
              onCompositionEnd={() => { composing.current = false; }}
              onKeyDown={handleKeyDown}
              onPaste={handlePaste}
              placeholder={
                canInteract
                  ? showShortcutHints
                    ? t("Enter to send · Shift+Enter for a new line", "Enter 发送 · Shift+Enter 换行")
                    : t("Message QioQio…", "给 QioQio 发消息…")
                  : t("Read-only viewer role cannot send prompts", "只读查看者角色无法发送消息")
              }
              className={`block w-full min-w-0 resize-none bg-transparent text-[length:var(--qio-font-body)] leading-relaxed text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none [field-sizing:content] max-h-[min(13rem,30dvh)] overflow-y-auto overscroll-y-contain qio-scrollbar ${centered ? "min-h-[2lh]" : "min-h-[1lh] [@media(min-height:480px)]:min-h-[2lh]"}`}
            />

            <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-2 gap-y-1">
              <div className="flex min-w-0 flex-wrap items-center gap-0.5 sm:gap-1">
                <button
                  type="button"
                  aria-label={t("Reference a workspace file or skill", "引用工作区文件或技能")}
                  title={t("Reference a workspace file or skill", "引用工作区文件或技能")}
                  disabled={!canInteract}
                  onMouseDown={(event) => { if (event.button === 0) event.preventDefault(); }}
                  onClick={openWorkspaceReference}
                  className="inline-flex size-[var(--qio-control-compact-h)] shrink-0 items-center justify-center rounded-[var(--qio-radius-md)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] disabled:opacity-45 cursor-pointer"
                >
                  <Plus className="size-4" />
                </button>
                {agentOptions.length > 1 && (
                  <FloatingSelect
                    ariaLabel={t("Agent Runtime", "代理运行时")}
                    compactOnNarrow
                    maxLabelWidthClass="max-w-[48px] min-[360px]:max-w-[62px] sm:max-w-[140px]"
                    disabled={!canInteract}
                    value={normalizeAgentValue(summary?.agent_backend)}
                    options={agentOptions}
                    leading={<Bot className="w-3.5 h-3.5" />}
                    onChange={(v) => void activeThread.setThreadConfig({ agent_backend: v })}
                  />
                )}

                <FloatingSelect
                  ariaLabel={t("Scenario", "场景")}
                  compactOnNarrow
                  maxLabelWidthClass="max-w-[48px] min-[360px]:max-w-[62px] sm:max-w-[140px]"
                  disabled={!canInteract}
                  value={summary?.scenario ?? catalog?.default_scenario ?? "minimal"}
                  options={scenarioOptions}
                  leading={<Compass className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ scenario: v })}
                />

                <FloatingSelect
                  ariaLabel={t("Work Mode", "执行挡位")}
                  compactOnNarrow
                  disabled={!canInteract}
                  value={summary?.work_mode ?? "act"}
                  options={modeOptions}
                  leading={<Shield className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ work_mode: v })}
                />
              </div>

              <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-1">
                <ModelPickerPopover
                  models={catalog?.models ?? []}
                  value={summary?.model_id ?? ""}
                  disabled={!canInteract}
                  onChange={(v) => void activeThread.setThreadConfig({ model_id: v })}
                />

                <FloatingSelect
                  ariaLabel={t("Reasoning Effort", "推理强度")}
                  compactOnNarrow
                  disabled={!canInteract}
                  value={summary?.reasoning_effort ?? "high"}
                  options={effortOptions}
                  leading={<Gauge className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ reasoning_effort: v })}
                />

                <ContextRingPopover
                  summary={summary}
                  canInteract={canInteract}
                  onCompact={() => void activeThread.compactThread()}
                />

                {userMessages.length > 0 && canInteract && (
                  <button
                    type="button"
                    onClick={() =>
                      onOpenRewind
                        ? onOpenRewind()
                        : void activeThread.rewindThread(
                            userMessages[userMessages.length - 1]!.id,
                            false
                          )
                    }
                    title={t("Time-Machine Rewind", "时间机器回退")}
                    aria-label={t("Rewind", "回退")}
                    className="h-[var(--qio-control-compact-h)] px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] transition-colors cursor-pointer"
                  >
                    <RotateCcw className="w-3.5 h-3.5" />
                  </button>
                )}

                {summary?.is_streaming && canInteract && (
                  <button
                    type="button"
                    onClick={() => void activeThread.cancelTurn()}
                    aria-label={t("Stop turn", "停止生成")}
                    title={t("Stop generation", "停止生成")}
                    className="size-[var(--qio-control-default-h)] shrink-0 rounded-[var(--qio-radius-md)] text-[var(--qio-text)] inline-flex items-center justify-center hover:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                  >
                    <Square aria-hidden="true" className="size-[15px]" />
                  </button>
                )}
                <button
                  type="button"
                  disabled={!canInteract || !hasText}
                  onClick={() => void composer.submit()}
                  aria-label={t("Send message", "发送消息")}
                  title={showShortcutHints ? t("Send (Enter)", "发送 (Enter)") : t("Send message", "发送消息")}
                  className="size-[var(--qio-control-default-h)] shrink-0 rounded-full bg-[var(--qio-accent)] text-[var(--qio-on-accent)] inline-flex items-center justify-center enabled:hover:opacity-90 enabled:active:opacity-80 focus-visible:outline-2 focus-visible:outline-[var(--qio-focus)] focus-visible:outline-offset-2 disabled:bg-[var(--qio-sunken)] disabled:text-[var(--qio-muted)] disabled:cursor-default transition-[background-color,color,opacity] cursor-pointer"
                >
                  <ArrowUp aria-hidden="true" className="w-4 h-4 stroke-[2.25]" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
