import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  Check,
  CheckCircle2,
  Circle,
  Flag,
  PlayCircle,
  Plus,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { useId, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export interface TasksDockTabProps {
  dock: UseThreadDockResult;
  role: DeviceRole | null;
}

type QuickAddTarget = "task" | "milestone";

function QuickAddField({id, label, value, setValue, confirmLabel, onConfirm, onDismiss}: {
  id: string; label: string; value: string; setValue: (value: string) => void;
  confirmLabel: string; onConfirm: () => void; onDismiss: () => void;
}) {
  const composing = useRef(false);
  return (
    <div id={id} className="flex min-w-0 items-center gap-1.5">
      <input autoFocus type="text" aria-label={label} placeholder={label} value={value}
        onChange={(event) => setValue(event.target.value)}
        onCompositionStart={() => { composing.current = true; }}
        onCompositionEnd={() => { composing.current = false; }}
        onKeyDown={(event) => {
          if (composing.current || event.nativeEvent.isComposing || event.keyCode === 229) return;
          if (event.key !== "Enter" && event.key !== "Escape") return;
          event.stopPropagation();
          event.preventDefault();
          if (event.key === "Escape") onDismiss();
          else onConfirm();
        }}
        className="min-w-0 flex-1 h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
      />
      <button type="button" disabled={!value.trim()} onClick={onConfirm} aria-label={confirmLabel} title={confirmLabel}
        className="h-7 px-2 shrink-0 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] disabled:opacity-40 cursor-pointer inline-flex items-center">
        <Check aria-hidden="true" className="w-3.5 h-3.5" />
      </button>
    </div>
  );
}

export function TasksDockTab({ dock, role }: TasksDockTabProps) {
  const { t } = useUiPrefs();
  const [newTask, setNewTask] = useState("");
  const [newMilestone, setNewMilestone] = useState("");
  const [target, setTarget] = useState<QuickAddTarget | null>(null);
  const groupId = useId();
  const taskTrigger = useRef<HTMLButtonElement>(null);
  const milestoneTrigger = useRef<HTMLButtonElement>(null);
  function dismiss(kind: QuickAddTarget) {
    setTarget(null);
    (kind === "task" ? taskTrigger : milestoneTrigger).current?.focus({preventScroll: true});
  }
  function addTrigger(kind: QuickAddTarget, label: string) {
    return <button type="button" ref={kind === "task" ? taskTrigger : milestoneTrigger}
      aria-label={label} title={label} aria-expanded={target === kind}
      aria-controls={target === kind ? `${groupId}-${kind}` : undefined}
      onClick={() => setTarget((current) => current === kind ? null : kind)}
      className="shrink-0 w-6 h-6 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] aria-expanded:bg-[var(--qio-selection)] cursor-pointer">
      <Plus aria-hidden="true" className="w-3.5 h-3.5" />
    </button>;
  }
  const canInteract = role === "operator" || role === "admin";
  const completedCount = dock.tasks.filter((x) => x.status === "completed").length;

  const submitTask = () => {
    const trimmed = newTask.trim();
    if (!trimmed || !canInteract) return;
    void dock.mutateTask("add_task", { title: trimmed });
    setNewTask("");
    dismiss("task");
  };

  const submitMilestone = () => {
    const trimmed = newMilestone.trim();
    if (!trimmed || !canInteract) return;
    void dock.mutateTask("add_milestone", { title: trimmed });
    setNewMilestone("");
    dismiss("milestone");
  };

  return (
    <div className="space-y-4 text-[length:var(--qio-font-xs)]">
      {/* Tasks Section */}
      <section className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-1.5">
          <span className="font-semibold text-[var(--qio-text)]">
            {t("Tasks", "任务清单")} ({completedCount}/{dock.tasks.length})
          </span>
          <div className="flex items-center gap-1">
            {canInteract && addTrigger("task", t("Add task", "添加任务"))}
            {canInteract && completedCount > 0 && (
              <button
                type="button"
                onClick={() => void dock.mutateTask("clear_completed_tasks")}
                className="h-6 px-2 rounded text-[11px] text-[var(--qio-muted)] hover:text-[var(--qio-danger)] cursor-pointer"
              >
                {t("Clear Done", "清理已完成")}
              </button>
            )}
            <button
              type="button"
              onClick={() => void dock.refreshTasks()}
              aria-label={t("Refresh tasks", "刷新任务")}
              className="w-6 h-6 rounded inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
            >
              <RefreshCw className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        {canInteract && target === "task" && (
          <QuickAddField id={`${groupId}-task`} label={t("Add task step…", "新增任务步骤…")}
            value={newTask} setValue={setNewTask} onConfirm={submitTask} onDismiss={() => dismiss("task")}
            confirmLabel={t("Confirm task", "确认添加任务")} />
        )}

        {dock.tasks.length === 0 ? (
          <div className="py-4 text-center text-[var(--qio-muted)]">
            {t("No tasks in this thread yet.", "当前会话暂无任务步骤。")}
          </div>
        ) : (
          <div className="space-y-1">
            {dock.tasks.map((task) => {
              const done = task.status === "completed";
              const inProg = task.status === "in_progress";
              return (
                <div
                  key={task.id}
                  className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] px-2.5 py-1.5 flex items-start justify-between gap-2"
                >
                  <button
                    type="button"
                    disabled={!canInteract}
                    onClick={() => void dock.mutateTask("toggle_task", { itemId: task.id })}
                    className="flex-1 min-w-0 text-left flex items-start gap-2 cursor-pointer disabled:cursor-default"
                  >
                    {done ? (
                      <CheckCircle2 className="w-3.5 h-3.5 mt-0.5 text-[var(--qio-success)] shrink-0" />
                    ) : inProg ? (
                      <PlayCircle className="w-3.5 h-3.5 mt-0.5 text-[var(--qio-accent)] shrink-0" />
                    ) : (
                      <Circle className="w-3.5 h-3.5 mt-0.5 text-[var(--qio-muted)] shrink-0" />
                    )}
                    <span
                      className={
                        done ? "line-through text-[var(--qio-muted)]" : "text-[var(--qio-text)]"
                      }
                    >
                      {task.title}
                    </span>
                  </button>
                  {canInteract && (
                    <div className="flex items-center gap-0.5 shrink-0">
                      {!done && !inProg && (
                        <button
                          type="button"
                          onClick={() => void dock.mutateTask("promote_task", { itemId: task.id })}
                          title={t("Set as current", "设为进行中")}
                          className="w-5 h-5 rounded inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-accent)] cursor-pointer"
                        >
                          <PlayCircle className="w-3 h-3" />
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => void dock.mutateTask("remove_task", { itemId: task.id })}
                        title={t("Remove task", "删除任务")}
                        className="w-5 h-5 rounded inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-danger)] cursor-pointer"
                      >
                        <Trash2 className="w-3 h-3" />
                      </button>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {/* Milestones Section */}
      <section className="pt-3 border-t border-[var(--qio-line-subtle)] space-y-2">
        <div className="font-semibold text-[var(--qio-text)] flex items-center gap-1.5">
          <Flag className="w-3.5 h-3.5 text-[var(--qio-accent)]" />
          <span>
            {t("Milestones", "里程碑")} ({dock.milestones.length})
          </span>
          {canInteract && <span className="ml-auto">{addTrigger("milestone", t("Add milestone", "添加里程碑"))}</span>}
        </div>

        {canInteract && target === "milestone" && (
          <QuickAddField id={`${groupId}-milestone`} label={t("Add milestone…", "新增里程碑…")}
            value={newMilestone} setValue={setNewMilestone} onConfirm={submitMilestone} onDismiss={() => dismiss("milestone")}
            confirmLabel={t("Confirm milestone", "确认添加里程碑")} />
        )}

        <div className="space-y-1">
          {dock.milestones.map((ms) => (
            <div
              key={ms.id}
              className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-raised)] px-2.5 py-1.5 flex items-center justify-between gap-2"
            >
              <button
                type="button"
                disabled={!canInteract}
                onClick={() => void dock.mutateTask("cycle_milestone", { itemId: ms.id })}
                className="flex-1 min-w-0 text-left flex items-center gap-2 cursor-pointer disabled:cursor-default"
              >
                <span
                  className={`px-1.5 py-0.5 rounded text-[10px] font-mono shrink-0 ${
                    ms.status === "reached"
                      ? "bg-[var(--qio-success-soft)] text-[var(--qio-success)]"
                      : ms.status === "active"
                        ? "bg-[var(--qio-accent-soft)] text-[var(--qio-accent)]"
                        : "bg-[var(--qio-sunken)] text-[var(--qio-muted)]"
                  }`}
                >
                  {ms.status}
                </span>
                <span className="truncate text-[var(--qio-text)]">{ms.title}</span>
              </button>
              {canInteract && (
                <button
                  type="button"
                  onClick={() => void dock.mutateTask("remove_milestone", { itemId: ms.id })}
                  title={t("Remove milestone", "删除里程碑")}
                  className="w-5 h-5 rounded inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-danger)] cursor-pointer shrink-0"
                >
                  <Trash2 className="w-3 h-3" />
                </button>
              )}
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
