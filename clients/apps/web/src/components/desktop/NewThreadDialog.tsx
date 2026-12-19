import type { UseWorkspaceResult } from "@qioqio/client-core";
import { X } from "lucide-react";
import { useState } from "react";
import { BrowseHostDirPanel } from "../shared/BrowseHostDirPanel";

export interface NewThreadDialogProps {
  open: boolean;
  workspace: UseWorkspaceResult;
  onClose: () => void;
}

export function NewThreadDialog({ open, workspace, onClose }: NewThreadDialogProps) {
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

  if (!open) return null;

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void workspace.createThread({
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
    onClose();
  };

  return (
    <div
      className="fixed inset-0 z-50 bg-black/45 flex items-center justify-center p-4"
      onClick={onClose}
    >
      <div
        className="w-full max-w-xl rounded-2xl border border-[var(--qio-line)] bg-[var(--qio-surface)] shadow-xl overflow-hidden max-h-[90dvh] flex flex-col"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between px-4 py-3 border-b border-[var(--qio-line)]">
          <h2 className="text-sm font-semibold text-[var(--qio-text)]">New Remote Thread</h2>
          <button
            type="button"
            onClick={onClose}
            className="p-1 rounded-lg hover:bg-[var(--qio-hover)] text-[var(--qio-secondary)] cursor-pointer"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={handleSubmit} className="overflow-y-auto qio-scrollbar p-4 space-y-3 text-xs">
          <label className="block font-medium text-[var(--qio-secondary)]">
            Existing Project
            <select
              value={projectId}
              disabled={Boolean(workdirOverride)}
              onChange={(e) => setProjectId(e.target.value)}
              className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)] disabled:opacity-50"
            >
              {workspace.projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} ({p.root_path})
                </option>
              ))}
            </select>
          </label>

          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <span className="font-medium text-[var(--qio-secondary)]">
                Or Browse Host Directory {workdirOverride ? `(Selected: ${workdirOverride})` : ""}
              </span>
              {workdirOverride && (
                <button
                  type="button"
                  onClick={() => setWorkdirOverride(null)}
                  className="text-[var(--qio-accent)] underline cursor-pointer"
                >
                  Clear folder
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
              Title (optional)
              <input
                type="text"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                placeholder="Thread title"
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
              />
            </label>
            <label className="block font-medium text-[var(--qio-secondary)]">
              Scenario
              <select
                value={scenario}
                onChange={(e) => setScenario(e.target.value)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
              >
                {(catalog?.scenarios?.length
                  ? catalog.scenarios
                  : [{ id: "minimal", label: "minimal" }]
                ).map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.label}
                  </option>
                ))}
              </select>
            </label>
            <label className="block font-medium text-[var(--qio-secondary)]">
              Work Mode
              <select
                value={workMode}
                onChange={(e) => setWorkMode(e.target.value)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
              >
                {(catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]).map(
                  (m) => (
                    <option key={m} value={m}>
                      {m}
                    </option>
                  )
                )}
              </select>
            </label>
            <label className="block font-medium text-[var(--qio-secondary)]">
              Agent
              <select
                value={agentBackend}
                onChange={(e) => setAgentBackend(e.target.value)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
              >
                {(catalog?.agents?.length
                  ? catalog.agents
                  : [{ id: "native", label: "QioQio", available: true }]
                ).map((a) => (
                  <option key={a.id} value={a.id} disabled={!a.available}>
                    {a.label}
                  </option>
                ))}
              </select>
            </label>
          </div>

          {catalog && catalog.models.length > 0 && (
            <label className="block font-medium text-[var(--qio-secondary)]">
              Model
              <select
                value={modelId}
                onChange={(e) => setModelId(e.target.value)}
                className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
              >
                {catalog.models.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.label}
                  </option>
                ))}
              </select>
            </label>
          )}

          <label className="flex items-center gap-2 text-[var(--qio-text)] cursor-pointer">
            <input
              type="checkbox"
              checked={useGitWorktree}
              onChange={(e) => setUseGitWorktree(e.target.checked)}
            />
            <span>Create isolated Git Worktree for this thread</span>
          </label>

          <label className="block font-medium text-[var(--qio-secondary)]">
            Initial Prompt (optional)
            <textarea
              rows={2}
              value={initialPrompt}
              onChange={(e) => setInitialPrompt(e.target.value)}
              placeholder="Start with a prompt…"
              className="mt-1 w-full rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-xs text-[var(--qio-text)]"
            />
          </label>

          <div className="flex justify-end gap-2 pt-2">
            <button
              type="button"
              onClick={onClose}
              className="px-3 py-1.5 rounded-lg border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-text)] cursor-pointer"
            >
              Cancel
            </button>
            <button
              type="submit"
              className="px-4 py-1.5 rounded-lg bg-[var(--qio-accent)] text-[var(--qio-on-accent)] font-medium cursor-pointer"
            >
              Create Thread
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
