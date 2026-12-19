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
  RotateCcw,
  Shield,
  Sparkles,
  Square,
} from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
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
  onOpenRewind,
}: DesktopComposerProps) {
  const { t } = useUiPrefs();
  const textareaRef = useRef<HTMLTextAreaElement>(null);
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

  const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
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
    <div className={centered ? "w-full max-w-[740px] mx-auto px-4" : "px-4 sm:px-8 pb-4 pt-1"}>
      <div className={centered ? "relative" : "max-w-[780px] mx-auto relative"}>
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

        <PastePillsRow pills={composer.pills} onRemovePill={composer.removePill} />
        <ContextChipsRow chips={composer.chips} onRemoveChip={composer.removeChip} />

        <div className="rounded-[16px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] overflow-hidden focus-within:border-[var(--qio-focus)] transition-colors">
          {/* Top Workspace Shelf */}
          {summary && (summary.project_name || activeBranch || (summary.task_total ?? 0) > 0) && (
            <div className="px-3.5 py-1.5 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-raised)]/55 flex items-center justify-between gap-2 text-[var(--qio-font-micro)] text-[var(--qio-secondary)] flex-wrap">
              <div className="flex items-center gap-2 min-w-0">
                {summary.project_name && (
                  <span className="inline-flex items-center gap-1 font-medium text-[var(--qio-text)] truncate">
                    <FolderGit2 className="w-3.5 h-3.5 text-[var(--qio-muted)] shrink-0" />
                    <span className="truncate">{summary.project_name}</span>
                  </span>
                )}
                <span
                  className={`px-1.5 py-0.5 rounded text-[10.5px] font-mono ${
                    isWorktree
                      ? "bg-[var(--qio-accent-soft)] text-[var(--qio-accent)]"
                      : "bg-[var(--qio-sunken)] text-[var(--qio-secondary)]"
                  }`}
                >
                  {isWorktree ? t("Worktree", "独立分支") : t("Local", "本地")}
                </span>
                {activeBranch && (
                  <span className="inline-flex items-center gap-1 font-mono text-[var(--qio-muted)] truncate">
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

          <div className="px-3.5 pt-3 pb-2.5">
            <textarea
              ref={textareaRef}
              rows={centered ? 3 : 2}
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
                  ? t(
                      "Message QioQio… (Enter sends, Shift+Enter newline, @ file/skill, / command)",
                      "给 QioQio 发消息…（Enter 发送，Shift+Enter 换行，@ 引用文件/技能，/ 斜杠命令）"
                    )
                  : t("Read-only viewer role cannot send prompts", "只读查看者角色无法发送消息")
              }
              className="w-full resize-none bg-transparent text-[var(--qio-font-body)] leading-relaxed text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none max-h-52 qio-scrollbar"
            />

            <div className="flex items-center justify-between gap-2 pt-2 mt-1 border-t border-[var(--qio-line-subtle)] flex-wrap">
              <div className="flex items-center gap-0.5 flex-wrap">
                {agentOptions.length > 1 && (
                  <FloatingSelect
                    ariaLabel={t("Agent Runtime", "代理运行时")}
                    disabled={!canInteract}
                    value={normalizeAgentValue(summary?.agent_backend)}
                    options={agentOptions}
                    leading={<Bot className="w-3.5 h-3.5" />}
                    onChange={(v) => void activeThread.setThreadConfig({ agent_backend: v })}
                  />
                )}

                <ModelPickerPopover
                  models={catalog?.models ?? []}
                  value={summary?.model_id ?? ""}
                  disabled={!canInteract}
                  onChange={(v) => void activeThread.setThreadConfig({ model_id: v })}
                />

                <FloatingSelect
                  ariaLabel={t("Reasoning Effort", "推理强度")}
                  disabled={!canInteract}
                  value={summary?.reasoning_effort ?? "high"}
                  options={effortOptions}
                  leading={<Gauge className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ reasoning_effort: v })}
                />

                <FloatingSelect
                  ariaLabel={t("Scenario", "场景")}
                  disabled={!canInteract}
                  value={summary?.scenario ?? catalog?.default_scenario ?? "minimal"}
                  options={scenarioOptions}
                  leading={<Compass className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ scenario: v })}
                />

                <FloatingSelect
                  ariaLabel={t("Work Mode", "执行挡位")}
                  disabled={!canInteract}
                  value={summary?.work_mode ?? "act"}
                  options={modeOptions}
                  leading={<Shield className="w-3.5 h-3.5" />}
                  onChange={(v) => void activeThread.setThreadConfig({ work_mode: v })}
                />
              </div>

              <div className="flex items-center gap-1">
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
                    className="w-8 h-8 rounded-full bg-[var(--qio-danger)] text-white inline-flex items-center justify-center hover:opacity-90 transition-opacity cursor-pointer"
                  >
                    <Square className="w-3.5 h-3.5 fill-current" />
                  </button>
                )}
                <button
                  type="button"
                  disabled={!canInteract || !hasText}
                  onClick={() => void composer.submit()}
                  aria-label={t("Send message", "发送消息")}
                  title={t("Send (Enter)", "发送 (Enter)")}
                  className="w-8 h-8 rounded-full bg-[var(--qio-accent)] text-[var(--qio-on-accent)] inline-flex items-center justify-center hover:opacity-90 disabled:opacity-35 transition-opacity cursor-pointer"
                >
                  <ArrowUp className="w-4 h-4 stroke-[2.25]" />
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
