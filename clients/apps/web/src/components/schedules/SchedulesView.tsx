import type { UseSchedulesAndSettingsResult, UseWorkspaceResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteScheduleItem } from "@qioqio/protocol";
import {
  ArrowLeft,
  CalendarClock,
  CheckCircle2,
  Clock,
  Pause,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  ShieldAlert,
  Trash2,
} from "lucide-react";
import { useEffect, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { FloatingSelect } from "../ui/FloatingMenu";

export interface SchedulesViewProps {
  role: DeviceRole | null;
  state: UseSchedulesAndSettingsResult;
  workspace: UseWorkspaceResult;
  activeThreadId: string | null;
  onBack?: () => void;
}

function runStatusLabel(status: string, t: (en: string, zh: string) => string): string {
  switch (status) {
    case "running": return t("Running", "运行中");
    case "succeeded": return t("Succeeded", "成功");
    case "failed": return t("Failed", "失败");
    case "missed": return t("Missed", "错过");
    case "queued": return t("Queued", "排队中");
    case "idle": return t("Ready", "待运行");
    default: return status;
  }
}

function fmtTs(ms: number | null | undefined, locale: string): string {
  if (!ms) return "—";
  try {
    return new Date(ms).toLocaleString(locale, {
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return String(ms);
  }
}

export function SchedulesView({
  role,
  state,
  workspace,
  activeThreadId,
  onBack,
}: SchedulesViewProps) {
  const { t, locale } = useUiPrefs();
  const isAdmin = role === "admin";

  const [editing, setEditing] = useState(false);
  const [editId, setEditId] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const [triggerKind, setTriggerKind] = useState<"interval" | "cron" | "once">("interval");
  const [triggerExpr, setTriggerExpr] = useState("30m");
  const [workMode, setWorkMode] = useState("act");
  const [enabled, setEnabled] = useState(true);
  const [maxRuns, setMaxRuns] = useState("");
  const [projectId, setProjectId] = useState(workspace.projects[0]?.id ?? "");

  useEffect(() => {
    void state.refreshSchedules();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const showEditor = editing && isAdmin;
  const editorTitle = editId ? t("Edit schedule", "编辑计划") : t("New schedule", "新建计划");

  const runLimit = Number.parseInt(maxRuns.trim(), 10);
  const summary = [
    workMode === "plan" ? t("Plan only", "仅规划") : workMode === "auto" ? t("Auto", "自动") : workMode !== "act" ? workMode : "",
    runLimit > 0 ? t(`${runLimit} ${runLimit === 1 ? "run" : "runs"} max`, `最多 ${runLimit} 次`) : "",
    !editId && !enabled ? t("Paused", "已暂停") : "",
  ].filter(Boolean).join(" · ");

  const openNew = () => {
    setEditId(null);
    setTitle("");
    setPrompt("");
    setTriggerKind("interval");
    setTriggerExpr("30m");
    setWorkMode("act");
    setEnabled(true);
    setMaxRuns("");
    setProjectId(workspace.projects[0]?.id ?? "");
    setEditing(true);
  };

  const openEdit = (item: RemoteScheduleItem) => {
    setEditId(item.id);
    setTitle(item.title);
    setPrompt(item.prompt);
    setTriggerKind(
      item.trigger_kind === "once" || item.trigger_kind === "cron" ? item.trigger_kind : "interval"
    );
    setTriggerExpr(item.trigger_expr);
    setWorkMode(item.work_mode || "act");
    setEnabled(Boolean(item.enabled));
    setMaxRuns(item.max_runs ? String(item.max_runs) : "");
    setProjectId(item.project_id || workspace.projects[0]?.id || "");
    setEditing(true);
  };

  const handleSave = () => {
    if (!isAdmin || !prompt.trim() || !triggerExpr.trim()) return;
    const parsedMax = maxRuns.trim() ? Number.parseInt(maxRuns.trim(), 10) : null;
    void state.upsertSchedule({
      id: editId,
      title: title.trim() || prompt.trim().slice(0, 36),
      prompt: prompt.trim(),
      trigger_kind: triggerKind,
      trigger_expr: triggerExpr.trim(),
      project_id: projectId || null,
      thread_id: activeThreadId,
      work_mode: workMode,
      enabled,
      max_runs: parsedMax && parsedMax > 0 ? parsedMax : null,
    });
    setEditing(false);
  };

  return (
    <div className="qio-schedules-pane flex-1 min-h-0 flex flex-col bg-[var(--qio-canvas)] text-[var(--qio-text)]">
      <header className="h-12 shrink-0 px-4 border-b border-[var(--qio-line-subtle)] flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 min-w-0">
          {(showEditor || onBack) && (
            <button
              type="button"
              onClick={showEditor ? () => setEditing(false) : onBack}
              className="h-7 px-2 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] cursor-pointer"
            >
              <ArrowLeft className="w-3.5 h-3.5" />
              <span>{showEditor ? t("Schedules", "定时计划") : t("Back", "返回")}</span>
            </button>
          )}
          <CalendarClock className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
          <h1 className="text-[var(--qio-font-sm)] font-semibold truncate">
            {showEditor ? editorTitle : t("Scheduled Tasks", "定时计划")}
          </h1>
          {showEditor && editId && <span className="shrink-0 text-[var(--qio-font-xs)] text-[var(--qio-secondary)]">{enabled ? t("Enabled", "已启用") : t("Paused", "已暂停")}</span>}
          {!showEditor && <span className="font-mono text-[11px] text-[var(--qio-muted)]">
            ({state.schedules.length})
          </span>}
        </div>

        {!showEditor && <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => void state.refreshSchedules()}
            aria-label={t("Refresh schedules", "刷新定时计划")}
            className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
          >
            <RefreshCw className="w-3.5 h-3.5" />
          </button>
          {isAdmin && (
            <button
              type="button"
              onClick={openNew}
              className="h-7 px-2.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] text-[var(--qio-font-xs)] font-medium inline-flex items-center gap-1 cursor-pointer"
            >
              <Plus className="w-3.5 h-3.5" />
              <span>{t("New Schedule", "新建计划")}</span>
            </button>
          )}
        </div>}
      </header>

      <div className="flex-1 min-h-0 overflow-y-auto qio-scrollbar p-4 sm:p-6">
        <div className="max-w-[820px] mx-auto space-y-5">
          {!isAdmin && (
            <div className="rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3.5 py-2.5 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] flex items-center gap-2">
              <ShieldAlert className="w-4 h-4 text-[var(--qio-warning)] shrink-0" />
              <span>
                {t(
                  "Read only. Only admin devices can manage schedules.",
                  "只读。仅管理员设备可管理计划。"
                )}
              </span>
            </div>
          )}

          {showEditor && (
            <section aria-label={editorTitle} className="min-w-0 max-w-[760px] space-y-4 text-[var(--qio-font-xs)]">
              <div className="space-y-1">
                <div className="text-[var(--qio-secondary)]">{t("Task", "任务内容")}</div>
                <textarea
                  rows={2}
                  aria-label={t("Task", "任务内容")}
                  value={prompt}
                  onChange={(e) => setPrompt(e.target.value)}
                  placeholder={t("What should run?", "要执行什么？")}
                  className="w-full rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] p-2.5 text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                />

              </div>
              <div className="space-y-1">
                <div className="text-[var(--qio-secondary)]">{t("When to run", "运行时间")}</div>
                <div className="flex items-center gap-1.5">
                  <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1">
                    <FloatingSelect
                      ariaLabel={t("Trigger type", "触发类型")}
                      value={triggerKind}
                      options={[
                        { value: "interval", label: t("Interval", "间隔") },
                        { value: "cron", label: "Cron" },
                        { value: "once", label: t("Once", "一次性") },
                      ]}
                      onChange={(v) => setTriggerKind(v as "interval" | "cron" | "once")}
                    />
                  </div>
                  <input
                    type="text"
                    aria-label={t("When to run", "运行时间")}
                    value={triggerExpr}
                    onChange={(e) => setTriggerExpr(e.target.value)}
                    placeholder={
                      triggerKind === "cron"
                        ? "0 9 * * *"
                        : triggerKind === "once"
                          ? t("Local date/time or +15m", "本地日期时间或 +15m")
                          : "30m / 2h"
                    }
                    className="min-w-0 flex-1 h-8 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                  />
                </div>
              </div>
              <details key={editId ?? "new"} className="group/options border-t border-[var(--qio-line-subtle)] pt-2">
                <summary className="w-fit cursor-pointer rounded-[var(--qio-radius-sm)] text-[var(--qio-secondary)] hover:text-[var(--qio-text)]">
                  {t("More options", "更多选项")}
                  {summary && <span className="ml-2 text-[var(--qio-muted)] group-open/options:hidden">{summary}</span>}
                </summary>
                <div className="mt-3 flex flex-wrap items-center gap-2">
                  <input
                    type="text"
                    aria-label={t("Schedule title", "计划标题")}
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                    placeholder={t("Schedule title", "计划标题")}
                    className="h-8 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
                  />
                  <div className="flex items-center gap-2 flex-wrap">
                    <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1">
                      <FloatingSelect
                        ariaLabel={t("Work mode", "执行模式")}
                        value={workMode}
                        options={[
                          { value: "act", label: "Act" },
                          { value: "plan", label: "Plan" },
                          { value: "auto", label: "Auto" },
                        ]}
                        onChange={setWorkMode}
                      />
                    </div>
                    <input
                      type="number"
                      aria-label={t("Max runs", "最多运行次数")}
                      min={1}
                      value={maxRuns}
                      onChange={(e) => setMaxRuns(e.target.value)}
                      placeholder={t("Max runs (∞)", "最大次数 (不限)")}
                      className="w-32 h-8 px-2 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono"
                    />
                    <label className="inline-flex items-center gap-1.5 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={enabled}
                        onChange={(e) => setEnabled(e.target.checked)}
                      />
                      <span>{t("Enabled", "启用")}</span>
                    </label>
                  </div>
                </div>
              </details>
              <div className="flex items-center justify-end gap-1.5">
                <button
                  type="button"
                  onClick={() => setEditing(false)}
                  className="h-8 px-3 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-surface)] cursor-pointer"
                >
                  {t("Cancel", "取消")}
                </button>
                <button
                  type="button"
                  disabled={!prompt.trim() || !triggerExpr.trim()}
                  onClick={handleSave}
                  className="h-8 px-3.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium disabled:opacity-45 cursor-pointer"
                >
                  {editId ? t("Save", "保存") : t("Create", "创建")}
                </button>
              </div>
            </section>
          )}

          {/* Schedules List */}
          {!showEditor && <section className="space-y-2">
            {state.schedules.length === 0 ? (
              <div className="rounded-[14px] border border-dashed border-[var(--qio-line)] py-12 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
                {t("No scheduled tasks configured yet.", "暂无定时计划。")}
              </div>
            ) : (
              state.schedules.map((sc) => (
                <div
                  key={sc.id}
                  className="rounded-[14px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-card)] p-3.5 space-y-2"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0 space-y-0.5">
                      <div className="flex items-center gap-2 flex-wrap">
                        <span
                          className={`w-2 h-2 rounded-full shrink-0 ${
                            sc.enabled ? "bg-[var(--qio-success)]" : "bg-[var(--qio-muted)]"
                          }`}
                        />
                        <span className="text-[var(--qio-font-sm)] font-semibold text-[var(--qio-text)] truncate">
                          {sc.title}
                        </span>
                        <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] font-mono text-[11px] text-[var(--qio-accent)]">
                          {sc.trigger_kind}: {sc.trigger_expr}
                        </span>
                        <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] font-mono text-[11px] text-[var(--qio-secondary)]">
                          {sc.work_mode || "act"}
                        </span>
                      </div>
                      <p className="text-[var(--qio-font-xs)] text-[var(--qio-secondary)] line-clamp-2">
                        {sc.prompt}
                      </p>
                    </div>

                    {isAdmin && (
                      <div className="flex items-center gap-1 shrink-0">
                        <button
                          type="button"
                          onClick={() => void state.scheduleAction(sc.id, "run_now")}
                          title={t("Run now", "立即运行")}
                          className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-accent)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
                        >
                          <Play className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          onClick={() => void state.scheduleAction(sc.id, "toggle_enabled")}
                          title={sc.enabled ? t("Pause", "暂停") : t("Enable", "启用")}
                          className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
                        >
                          {sc.enabled ? (
                            <Pause className="w-3.5 h-3.5" />
                          ) : (
                            <CheckCircle2 className="w-3.5 h-3.5" />
                          )}
                        </button>
                        <button
                          type="button"
                          onClick={() => openEdit(sc)}
                          title={t("Edit", "编辑")}
                          className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
                        >
                          <Pencil className="w-3.5 h-3.5" />
                        </button>
                        <button
                          type="button"
                          onClick={() => void state.scheduleAction(sc.id, "delete")}
                          title={t("Delete", "删除")}
                          className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-muted)] hover:text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)] cursor-pointer"
                        >
                          <Trash2 className="w-3.5 h-3.5" />
                        </button>
                      </div>
                    )}
                  </div>

                  <div className="flex items-center gap-3 flex-wrap font-mono text-[11px] text-[var(--qio-muted)]">
                    <span>
                      {t("Next", "下次")}: {!sc.enabled ? t("Paused", "已暂停") : sc.next_run_at_ms == null ? t("No upcoming run", "没有下一次运行") : fmtTs(sc.next_run_at_ms, locale)}
                    </span>
                    <span>
                      {t("Runs", "已执行")}: {sc.run_count ?? 0}
                      {sc.max_runs ? `/${sc.max_runs}` : ""}
                    </span>
                    <span>
                      {t("Status", "状态")}: {sc.last_status || "idle"}
                    </span>
                  </div>
                </div>
              ))
            )}
          </section>}

          {/* Recent Run History */}
          {!showEditor && state.recentRuns.length > 0 && (
            <section className="space-y-2 pt-2 border-t border-[var(--qio-line-subtle)]">
              <h2 className="text-[var(--qio-font-xs)] font-semibold text-[var(--qio-secondary)] flex items-center gap-1.5">
                <Clock className="w-3.5 h-3.5" />
                <span>
                  {t("Recent Run History", "最近运行记录")} ({state.recentRuns.length})
                </span>
              </h2>
              <div className="space-y-1.5">
                {state.recentRuns.map((run) => (
                  <div
                    key={run.run_id}
                    className="qio-history-row rounded-[10px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2 flex items-center justify-between gap-2 text-[var(--qio-font-xs)]"
                  >
                    <div className="min-w-0">
                      <div className="font-medium text-[var(--qio-text)] truncate">
                        {run.schedule_title || run.schedule_id}
                      </div>
                      {(run.error || run.summary) && (
                        <div
                          className={`text-[11px] truncate ${
                            run.error ? "text-[var(--qio-danger)]" : "text-[var(--qio-muted)]"
                          }`}
                        >
                          {run.error || run.summary}
                        </div>
                      )}
                    </div>
                    <div className="flex items-center gap-2 shrink-0 font-mono text-[11px]">
                      <span data-run-status={run.status} className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] text-[var(--qio-secondary)]">
                        {runStatusLabel(run.status, t)}
                      </span>
                      <span className="text-[var(--qio-muted)]">{fmtTs(run.started_at_ms, locale)}</span>
                    </div>
                  </div>
                ))}
              </div>
            </section>
          )}
        </div>
      </div>
    </div>
  );
}
