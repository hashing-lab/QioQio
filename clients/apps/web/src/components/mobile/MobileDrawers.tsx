import type {
  UseActiveThreadResult,
  UseComposerResult,
  UseThreadDockResult,
  UseWorkspaceResult,
} from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import { FileText, RotateCcw, Sparkles } from "lucide-react";
import { useEffect, useState } from "react";
import { Drawer } from "vaul";
import { DEFAULT_SLASH_COMMANDS } from "../../adapters/createBrowserClient";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";
import { ThreadDockPanel } from "../dock/ThreadDockPanel";
import type { MobileQuickDrawerKind } from "./MobileComposerDock";

export {
  MobileNewThreadDrawer,
  MobileSessionsDrawer,
  type MobileNewThreadDrawerProps,
  type MobileSessionsDrawerProps,
} from "./MobileSessionsDrawers";

export interface MobileDiffsDrawerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  activeThread: UseActiveThreadResult;
  dock: UseThreadDockResult;
  role: DeviceRole | null;
}

export function MobileDiffsDrawer({
  open,
  onOpenChange,
  activeThread,
  dock,
  role,
}: MobileDiffsDrawerProps) {
  const { t } = useUiPrefs();
  return (
    <Drawer.Root open={open} onOpenChange={onOpenChange}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] h-[86dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2 shrink-0" />
          <Drawer.Title className="sr-only">
            {t("Workspace Dock", "工作区检视面板")}
          </Drawer.Title>
          <div className="flex-1 min-h-0">
            <ThreadDockPanel
              snapshot={activeThread.snapshot}
              dock={dock}
              role={role}
              compact
            />
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}

export interface MobileQuickActionDrawerProps {
  kind: MobileQuickDrawerKind | null;
  onClose: () => void;
  threadId: string;
  workspace: UseWorkspaceResult;
  activeThread: UseActiveThreadResult;
  composer: UseComposerResult;
}

export function MobileQuickActionDrawer({
  kind,
  onClose,
  threadId,
  workspace,
  activeThread,
  composer,
}: MobileQuickActionDrawerProps) {
  const { t } = useUiPrefs();
  const [query, setQuery] = useState("");
  const [revertFiles, setRevertFiles] = useState(false);
  const catalog = workspace.catalog;

  useEffect(() => {
    if (kind === "mention" && threadId) {
      void workspace.searchWorkspaceEntries(threadId, query, "all", 40);
    }
  }, [kind, query, threadId, workspace]);

  const userMessages = (activeThread.snapshot?.timeline ?? []).filter(
    (item): item is Extract<typeof item, { kind: "user_message" }> =>
      item.kind === "user_message"
  );

  return (
    <Drawer.Root open={kind !== null} onOpenChange={(o) => !o && onClose()}>
      <Drawer.Portal>
        <Drawer.Overlay className="fixed inset-0 z-40 bg-black/45" />
        <Drawer.Content className="fixed bottom-0 left-0 right-0 z-50 rounded-t-2xl border-t border-[var(--qio-line)] bg-[var(--qio-surface)] max-h-[75dvh] flex flex-col">
          <div className="mx-auto w-10 h-1 rounded-full bg-[var(--qio-line)] my-2.5 shrink-0" />
          <div className="px-4 pb-2 border-b border-[var(--qio-line)]">
            <Drawer.Title className="text-sm font-semibold text-[var(--qio-text)] capitalize">
              {kind === "mention"
                ? t("Insert @File or @Skill", "引用文件或技能")
                : kind === "slash"
                  ? t("Slash Commands", "斜杠命令")
                  : kind === "effort"
                    ? t("Reasoning Effort", "推理强度")
                    : kind ?? ""}
            </Drawer.Title>
          </div>
          <div className="flex-1 overflow-y-auto qio-scrollbar p-3 space-y-2 text-xs">
            {kind === "mention" && (
              <>
                <input
                  type="search"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={t("Search workspace files & skills…", "搜索工作区文件或技能…")}
                  className="w-full min-h-[40px] rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 text-xs"
                />
                {workspace.searchEntries.map((entry) => (
                  <button
                    key={`${entry.kind}:${entry.name}`}
                    type="button"
                    onClick={() => {
                      composer.addChip({
                        kind: entry.kind,
                        label: entry.name,
                        detail: entry.description ?? "",
                      });
                      composer.setText(
                        `${composer.text}${composer.text && !composer.text.endsWith(" ") ? " " : ""}@${entry.name} `
                      );
                      onClose();
                    }}
                    className="w-full flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-left cursor-pointer"
                  >
                    <span className="inline-flex items-center gap-2 min-w-0">
                      {entry.kind === "skill" ? (
                        <Sparkles className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
                      ) : (
                        <FileText className="w-4 h-4 text-[var(--qio-secondary)] shrink-0" />
                      )}
                      <span className="font-mono truncate">{entry.name}</span>
                    </span>
                    <span className="text-[10px] text-[var(--qio-muted)]">{entry.source}</span>
                  </button>
                ))}
              </>
            )}

            {kind === "slash" &&
              DEFAULT_SLASH_COMMANDS.map((cmd) => (
                <button
                  key={cmd.name}
                  type="button"
                  onClick={() => {
                    composer.setText(`/${cmd.name} ${composer.text}`);
                    onClose();
                  }}
                  className="w-full flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] text-left cursor-pointer"
                >
                  <span className="font-mono font-semibold text-[var(--qio-accent)]">
                    /{cmd.name}
                  </span>
                  <span className="text-[var(--qio-secondary)] truncate">{cmd.description}</span>
                </button>
              ))}

            {kind === "scenario" &&
              (catalog?.scenarios?.length
                ? catalog.scenarios
                : [{ id: "minimal", label: "minimal", description: "Minimal default scenario" }]
              ).map((s) => (
                <button
                  key={s.id}
                  type="button"
                  onClick={() => {
                    void activeThread.setThreadConfig({ scenario: s.id });
                    onClose();
                  }}
                  className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer"
                >
                  <div className="font-medium text-[var(--qio-text)]">{s.label}</div>
                  {s.description && (
                    <div className="text-[var(--qio-secondary)] mt-0.5">{s.description}</div>
                  )}
                </button>
              ))}

            {kind === "mode" &&
              (catalog?.work_modes?.length ? catalog.work_modes : ["act", "plan", "auto"]).map(
                (m) => (
                  <button
                    key={m}
                    type="button"
                    onClick={() => {
                      void activeThread.setThreadConfig({ work_mode: m });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-3 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono font-medium cursor-pointer"
                  >
                    {m}
                  </button>
                )
              )}

            {kind === "effort" &&
              (catalog?.reasoning_efforts?.length
                ? catalog.reasoning_efforts
                : ["low", "medium", "high", "max"]
              ).map((ef) => (
                <button
                  key={ef}
                  type="button"
                  onClick={() => {
                    void activeThread.setThreadConfig({ reasoning_effort: ef });
                    onClose();
                  }}
                  className="w-full text-left px-3 py-3 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] font-mono font-medium capitalize cursor-pointer"
                >
                  {ef}
                </button>
              ))}

            {kind === "model" && (
              <div className="space-y-3">
                <div className="font-medium text-[var(--qio-secondary)]">{t("Models", "模型")}</div>
                {(catalog?.models ?? []).map((m) => (
                  <button
                    key={m.id}
                    type="button"
                    onClick={() => {
                      void activeThread.setThreadConfig({ model_id: m.id });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer flex items-center justify-between gap-2"
                  >
                    <span className="truncate">{m.label}</span>
                    {m.provider && (
                      <span className="text-[10.5px] font-mono text-[var(--qio-muted)]">
                        {m.provider}
                      </span>
                    )}
                  </button>
                ))}
                <div className="font-medium text-[var(--qio-secondary)] pt-1">
                  {t("Agents", "代理运行时")}
                </div>
                {(catalog?.agents ?? []).map((a) => (
                  <button
                    key={a.id}
                    type="button"
                    disabled={!a.available}
                    onClick={() => {
                      void activeThread.setThreadConfig({ agent_backend: a.id });
                      onClose();
                    }}
                    className="w-full text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] disabled:opacity-45 cursor-pointer"
                  >
                    {a.label} {!a.available ? t("(unavailable)", "（未安装）") : ""}
                  </button>
                ))}
              </div>
            )}

            {kind === "rewind" && (
              <div className="space-y-2">
                <label className="flex items-center gap-2 text-xs text-[var(--qio-text)]">
                  <input
                    type="checkbox"
                    checked={revertFiles}
                    onChange={(e) => setRevertFiles(e.target.checked)}
                  />
                  <span>{t("Also revert git files to checkpoint", "同时回退 Git 工作区文件")}</span>
                </label>
                {userMessages.length === 0 ? (
                  <div className="text-[var(--qio-muted)] py-4 text-center">
                    {t("No user messages to rewind to.", "暂无可回退的历史消息。")}
                  </div>
                ) : (
                  userMessages.map((msg) => (
                    <button
                      key={msg.id}
                      type="button"
                      onClick={() => {
                        void activeThread.rewindThread(msg.id, revertFiles);
                        onClose();
                      }}
                      className="w-full flex items-center gap-2 text-left px-3 py-2.5 rounded-xl border border-[var(--qio-line)] bg-[var(--qio-raised)] cursor-pointer"
                    >
                      <RotateCcw className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                      <span className="truncate">{msg.text}</span>
                    </button>
                  ))
                )}
              </div>
            )}
          </div>
        </Drawer.Content>
      </Drawer.Portal>
    </Drawer.Root>
  );
}
