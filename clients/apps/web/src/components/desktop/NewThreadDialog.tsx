import type { UseWorkspaceResult } from "@qioqio/client-core";
import { X } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { BrowseHostDirPanel } from "../shared/BrowseHostDirPanel";
import { FloatingSelect } from "../ui/FloatingMenu";

export interface NewThreadDialogProps {
  open: boolean;
  workspace: UseWorkspaceResult;
  onClose: () => void;
}

export function NewThreadDialog({ open, workspace, onClose }: NewThreadDialogProps) {
  const { t } = useUiPrefs();
  const catalog = workspace.catalog;
  const [projectId, setProjectId] = useState(workspace.projects[0]?.id ?? "");
  const [workdirOverride, setWorkdirOverride] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [scenario, setScenario] = useState(catalog?.default_scenario ?? "minimal");
  const [workMode, setWorkMode] = useState("act");
  const [modelId, setModelId] = useState(catalog?.models[0]?.id ?? "");
  const [agentBackend, setAgentBackend] = useState(catalog?.agents[0]?.id ?? "native");
  const [useGitWorktree, setUseGitWorktree] = useState(false);
  const [initialPrompt, setInitialPrompt] = useState("");

  const attempt = useRef<symbol | null>(null);
  const [pending, setPending] = useState(false);
  const [sendError, setSendError] = useState(false);
  useLayoutEffect(() => {
    setPending(false);
    setSendError(false);
    return () => { attempt.current = null; };
  }, [open]);

  if (!open) return null;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (attempt.current) return;
    const token = Symbol();
    attempt.current = token;
    setPending(true);
    setSendError(false);
    let sent = false;
    try {
      sent = await workspace.createThread({
        project_id: workdirOverride ? null : projectId || workspace.projects[0]?.id || null,
        workdir_override: workdirOverride,
        title: title.trim() || null,
        scenario: scenario || "minimal",
        work_mode: workMode || "act",
        model_id: modelId || null,
        agent_backend: agentBackend || null,
        use_git_worktree: useGitWorktree,
        initial_prompt: initialPrompt.trim() || null,
      });
    } catch {
      // Sending can fail before the transport accepts the request.
    }
    if (attempt.current !== token) return;
    attempt.current = null;
    setPending(false);
    if (!sent) {
      setSendError(true);
      return;
    }
    onClose();
  };

  const projectOptions = workspace.projects.map((p) => ({
    value: p.id,
    label: p.name,
    meta: p.root_path,
  }));
  const scenarioOptions = (
    catalog?.scenarios?.length ? catalog.scenarios : [{ id: "minimal", label: "Minimal" }]
  ).map((s) => ({ value: s.id, label: s.label }));
  const modeOptions = (catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]).map(
    (m) => ({ value: m, label: m })
  );
  const agentOptions = (
    catalog?.agents?.length
      ? catalog.agents.filter((a) => a.available)
      : [{ id: "native", label: "QioQio", available: true }]
  ).map((a) => ({ value: a.id, label: a.label }));
  const modelOptions = (catalog?.models ?? []).map((m) => ({
    value: m.id,
    label: m.label,
    meta: m.provider,
  }));

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ background: "var(--qio-scrim)" }}
      onClick={onClose}
    >
      <div
        role="dialog"
        aria-label={t("New Thread", "新建对话")}
        className="w-full max-w-xl rounded-[16px] border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-[var(--qio-shadow-modal)] overflow-hidden max-h-[90dvh] flex flex-col qio-pop-in"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between px-5 py-3.5 border-b border-[var(--qio-line-subtle)]">
          <h2 className="text-[length:var(--qio-font-sm)] font-semibold text-[var(--qio-text)]">
            {t("New Thread", "新建对话")}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("Close", "关闭")}
            className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center hover:bg-[var(--qio-action-hover)] text-[var(--qio-secondary)] cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <form
          onSubmit={handleSubmit}
          className="overflow-y-auto qio-scrollbar p-5 space-y-3.5 text-[length:var(--qio-font-xs)]"
        >
          {projectOptions.length > 0 && (
            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">
                {t("Workspace Project", "所属项目")}
              </div>
              <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1.5 py-1">
                <FloatingSelect
                  ariaLabel={t("Workspace Project", "所属项目")}
                  disabled={Boolean(workdirOverride)}
                  value={projectId || projectOptions[0]!.value}
                  options={projectOptions}
                  fitVertical
                  placement="bottom"
                  maxLabelWidthClass="max-w-[360px]"
                  onChange={setProjectId}
                />
              </div>
            </div>
          )}

          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <span className="font-medium text-[var(--qio-secondary)]">
                {t("Or Browse Host Directory", "或浏览宿主机目录")}
                {workdirOverride ? ` (${workdirOverride})` : ""}
              </span>
              {workdirOverride && (
                <button
                  type="button"
                  onClick={() => setWorkdirOverride(null)}
                  className="text-[var(--qio-accent)] underline cursor-pointer"
                >
                  {t("Clear folder", "清除目录")}
                </button>
              )}
            </div>
            <BrowseHostDirPanel
              allowedRoots={workspace.allowedRoots}
              listing={workspace.dirListing}
              loading={workspace.dirLoading}
              error={workspace.dirError}
              selectedPath={workdirOverride}
              onBrowse={(path) => void workspace.browseHostDir(path)}
              onSelectPath={(path) => setWorkdirOverride(path)}
            />
          </div>

          <div className="grid grid-cols-2 gap-3">
            <label className="block font-medium text-[var(--qio-secondary)]">
              {t("Title (optional)", "标题（可选）")}
              <input
                type="text"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                placeholder={t("Thread title", "对话标题")}
                className="mt-1 w-full rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-1.5 text-[length:var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)]"
              />
            </label>
            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">{t("Scenario", "场景")}</div>
              <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1.5 py-0.5">
                <FloatingSelect
                  ariaLabel={t("Scenario", "场景")}
                  value={scenario}
                  options={scenarioOptions}
                  fitVertical
                  placement="bottom"
                  onChange={setScenario}
                />
              </div>
            </div>
            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">
                {t("Work Mode", "执行挡位")}
              </div>
              <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1.5 py-0.5">
                <FloatingSelect
                  ariaLabel={t("Work Mode", "执行挡位")}
                  value={workMode}
                  options={modeOptions}
                  fitVertical
                  placement="bottom"
                  mono
                  onChange={setWorkMode}
                />
              </div>
            </div>
            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">{t("Agent", "智能体")}</div>
              <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1.5 py-0.5">
                <FloatingSelect
                  ariaLabel={t("Agent", "智能体")}
                  value={agentBackend}
                  options={agentOptions}
                  fitVertical
                  placement="bottom"
                  onChange={setAgentBackend}
                />
              </div>
            </div>
          </div>

          {modelOptions.length > 0 && (
            <div className="space-y-1">
              <div className="font-medium text-[var(--qio-secondary)]">{t("Model", "模型")}</div>
              <div className="rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-1.5 py-0.5">
                <FloatingSelect
                  ariaLabel={t("Model", "模型")}
                  value={modelId}
                  options={modelOptions}
                  placement="top"
                  maxLabelWidthClass="max-w-[360px]"
                  onChange={setModelId}
                />
              </div>
            </div>
          )}

          <label className="inline-flex items-center gap-2 text-[var(--qio-text)] cursor-pointer select-none">
            <input
              type="checkbox"
              checked={useGitWorktree}
              onChange={(e) => setUseGitWorktree(e.target.checked)}
              className="accent-[var(--qio-accent)]"
            />
            <span>{t("Create isolated Git Worktree", "使用独立 Git Worktree 隔离分支")}</span>
          </label>

          <label className="block font-medium text-[var(--qio-secondary)]">
            {t("Initial Prompt (optional)", "首条消息（可选）")}
            <textarea
              rows={2}
              value={initialPrompt}
              onChange={(e) => setInitialPrompt(e.target.value)}
              placeholder={t("Start immediately with a prompt…", "输入后创建即发送…")}
              className="mt-1 w-full rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-[length:var(--qio-font-xs)] text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-focus)] resize-none"
            />
          </label>

          {sendError && <p role="alert" className="min-w-0 [overflow-wrap:anywhere] text-[var(--qio-danger)]">{t("Could not send the request. Check the connection and try again.", "请求未能发送。请检查连接后重试。")}</p>}
          <div className="flex justify-end gap-2 pt-2 border-t border-[var(--qio-line-subtle)]">
            <button
              type="button"
              onClick={onClose}
              className="h-8 px-3 rounded-[var(--qio-radius-md)] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-text)] hover:bg-[var(--qio-hover)] cursor-pointer"
            >
              {t("Cancel", "取消")}
            </button>
            <button
              type="submit"
              disabled={pending}
              className="h-8 px-4 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium hover:opacity-90 cursor-pointer disabled:cursor-wait disabled:opacity-50"
            >
              {t("Create Thread", "创建对话")}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
