import * as React from "react";
import { ArrowUpCircle, ChevronRight, Download, Link2, Lock, Plus, RefreshCw, Sparkles, Trash2, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { effectiveSkillState } from "@/lib/capabilities/selectors";
import { isCapabilityUpdateDismissed } from "@/core/dismissedNotices";
import type { CapabilityUpdateItem, DiscoveredSkillRecord, LoadedSkillResult } from "@/lib/capabilities/types";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer, Sheet } from "@/components/ui/dialog";
import { DisclosureSection, EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";

function provenanceLabel(p: string): string {
  switch (p) {
    case "qioqio_source":
      return "已绑定上游";
    case "skill_lock":
      return "安装来源记录";
    case "git_remote":
      return "Git 仓库";
    case "frontmatter":
      return "文档声明";
    case "curated_catalog":
      return "内置数据源";
    default:
      return "未关联";
  }
}

export function SkillsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [sourceFilter, setSourceFilter] = React.useState("all");
  const [statusFilter, setStatusFilter] = React.useState<
    "all" | "enabled" | "disabled" | "conflict"
  >("all");
  const [inspectSkill, setInspectSkill] = React.useState<DiscoveredSkillRecord | null>(null);
  const [loadedPreview, setLoadedPreview] = React.useState<LoadedSkillResult | null>(null);
  const [selectedRefPath, setSelectedRefPath] = React.useState("");
  const [loadingSkill, setLoadingSkill] = React.useState(false);
  const [createOpen, setCreateOpen] = React.useState(false);
  const [metaOpen, setMetaOpen] = React.useState(false);
  const [bindOpen, setBindOpen] = React.useState(false);
  const [bindRepo, setBindRepo] = React.useState("");
  const [bindPath, setBindPath] = React.useState("");
  const [bindRawUrl, setBindRawUrl] = React.useState("");
  const [updatesOpen, setUpdatesOpen] = React.useState(false);
  const bodyScrollRef = React.useRef<HTMLDivElement>(null);

  const skillById = React.useMemo(() => {
    const map = new Map<string, DiscoveredSkillRecord>();
    for (const sk of snap.skills) map.set(sk.id, sk);
    return map;
  }, [snap.skills]);

  const skillUpdatesById = React.useMemo(() => {
    const map = new Map<string, CapabilityUpdateItem>();
    for (const it of s.capabilityUpdates?.items ?? []) {
      if (it.targetKind === "skill") map.set(it.targetId, it);
    }
    return map;
  }, [s.capabilityUpdates]);

  const allAvailableSkillUpdates = React.useMemo(
    () =>
      (s.capabilityUpdates?.items ?? []).filter(
        (it) => it.targetKind === "skill" && it.status === "update_available",
      ),
    [s.capabilityUpdates],
  );

  const availableUpdates = React.useMemo(
    () =>
      allAvailableSkillUpdates.filter(
        (it) => !isCapabilityUpdateDismissed(s.dismissedNotices, it),
      ),
    [allAvailableSkillUpdates, s.dismissedNotices],
  );
  const managedUpdatableItems = React.useMemo(
    () => availableUpdates.filter((it) => it.managedByQioqio),
    [availableUpdates],
  );
  const managedUpdatableCount = managedUpdatableItems.length;
  const hasDismissedManaged = React.useMemo(
    () =>
      allAvailableSkillUpdates.some(
        (it) => it.managedByQioqio && isCapabilityUpdateDismissed(s.dismissedNotices, it),
      ),
    [allAvailableSkillUpdates, s.dismissedNotices],
  );

  React.useEffect(() => {
    if (availableUpdates.length === 0) {
      setUpdatesOpen(false);
    }
  }, [availableUpdates.length]);

  React.useEffect(() => {
    setLoadedPreview(null);
    setSelectedRefPath("");
    setMetaOpen(false);
    setBindOpen(false);
    if (bodyScrollRef.current) bodyScrollRef.current.scrollTop = 0;
    if (inspectSkill) {
      const upd = skillUpdatesById.get(inspectSkill.id);
      setBindRepo(upd?.upstreamRepo ?? "");
      setBindPath(upd?.upstreamPath ?? "");
      setBindRawUrl(upd?.rawUrl ?? "");
    }
  }, [inspectSkill?.id]);

  React.useEffect(() => {
    if (!s.focusCapabilityAgent) return;
    if (snap.sources.some((src) => src.id === s.focusCapabilityAgent)) {
      setSourceFilter(s.focusCapabilityAgent);
      s.setFocusCapabilityAgent(null);
    }
  }, [s.focusCapabilityAgent, snap.sources, s]);

  const enriched = React.useMemo(() => {
    const q = query.trim().toLowerCase();
    return snap.skills
      .map((skill) => ({
        skill,
        eff: effectiveSkillState(skill, snap.exactDuplicates, snap.conflicts, snap.governance),
        upd: skillUpdatesById.get(skill.id),
      }))
      .filter(({ skill, eff }) => {
        if (eff.canonicalStatus === "duplicate_suppressed" && statusFilter !== "conflict") {
          return false;
        }
        if (sourceFilter !== "all" && skill.source !== sourceFilter) return false;
        if (statusFilter === "enabled" && !eff.enabled) return false;
        if (statusFilter === "disabled" && eff.canonicalStatus !== "disabled") return false;
        if (
          statusFilter === "conflict" &&
          eff.canonicalStatus !== "conflict_unresolved" &&
          eff.canonicalStatus !== "conflict_suppressed" &&
          eff.canonicalStatus !== "canonical"
        ) {
          return false;
        }
        if (!q) return true;
        return `${skill.name} ${skill.description} ${skill.filePath} ${skill.sourceLabel}`
          .toLowerCase()
          .includes(q);
      });
  }, [snap, query, sourceFilter, statusFilter, skillUpdatesById]);

  const inspectUpd = inspectSkill ? skillUpdatesById.get(inspectSkill.id) : undefined;
  const inspectIsManagedDir =
    inspectSkill !== null &&
    inspectSkill.source === "qioqio" &&
    !inspectSkill.readOnly &&
    !inspectSkill.filePath.startsWith("plugin://");

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-start justify-between gap-2.5">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <SearchInput
            value={query}
            onChange={setQuery}
            placeholder="搜索 Skill"
            className="min-w-[140px] max-w-[220px] flex-1"
          />
          <Select
            ariaLabel="按来源筛选 Skills"
            value={sourceFilter}
            onChange={setSourceFilter}
            options={[
              { value: "all", label: "全部来源" },
              ...snap.sources.map((src) => ({
                value: src.id,
                label: src.label,
              })),
            ]}
            className="w-[130px]"
          />
          <Select
            ariaLabel="按状态筛选 Skills"
            value={statusFilter}
            onChange={(v) => setStatusFilter(v as typeof statusFilter)}
            options={[
              { value: "all", label: "全部状态" },
              { value: "enabled", label: "已启用" },
              { value: "disabled", label: "已禁用" },
              { value: "conflict", label: "版本冲突" },
            ]}
            className="w-[115px]"
          />
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button
            size="sm"
            disabled={s.capabilityUpdatesChecking}
            onClick={() => void s.checkCapabilityUpdates()}
          >
            <RefreshCw className={cn("size-3", s.capabilityUpdatesChecking && "animate-spin")} />
            {s.capabilityUpdatesChecking ? "检查中…" : "检查更新"}
          </Button>
          <Button size="sm" variant="primary" onClick={() => setCreateOpen(true)}>
            <Plus className="size-3" /> 新建 Skill
          </Button>
        </div>
      </div>

      {availableUpdates.length > 0 && (
        <div className="overflow-hidden rounded-xl border border-accent/25 bg-accent-soft/50">
          <div className="flex items-center justify-between gap-3 px-4 py-2.5">
            <button
              type="button"
              onClick={() => setUpdatesOpen((v) => !v)}
              className="flex min-w-0 flex-1 items-center gap-2 text-left text-[12.5px] font-medium text-fg"
            >
              <ChevronRight
                className={cn(
                  "size-3.5 shrink-0 text-fg-3 transition-transform",
                  updatesOpen && "rotate-90",
                )}
              />
              <span className="truncate">
                {`发现 ${availableUpdates.length} 个 Skill 有可用更新`}
              </span>
            </button>
            <div className="flex shrink-0 items-center gap-1.5">
              {managedUpdatableCount > 0 && (
                <Button
                  size="xs"
                  variant="tinted"
                  disabled={s.capabilityUpdatesChecking}
                  onClick={() => {
                    if (!hasDismissedManaged) {
                      void s.applyAllCapabilityUpdates();
                      return;
                    }
                    void (async () => {
                      for (const it of managedUpdatableItems) {
                        await s.applyCapabilityUpdate("skill", it.targetId);
                      }
                    })();
                  }}
                >
                  <ArrowUpCircle className="size-3" /> 一键更新托管项（{managedUpdatableCount}）
                </Button>
              )}
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  setUpdatesOpen(false);
                  s.dismissCapabilityUpdates(availableUpdates);
                }}
              >
                忽略
              </Button>
              <Button size="xs" variant="ghost" onClick={() => setUpdatesOpen((v) => !v)}>
                {updatesOpen ? "收起" : "查看"}
              </Button>
            </div>
          </div>
          {updatesOpen && (
            <div className="divide-y divide-line border-t border-line bg-raised">
              {availableUpdates.map((it) => {
                const targetSkill = skillById.get(it.targetId);
                const updating = Boolean(s.capabilityUpdatingIds[`skill:${it.targetId}`]);
                return (
                  <div
                    key={it.targetId}
                    className="flex items-center justify-between gap-3 px-4 py-2.5 text-[12px]"
                  >
                    <button
                      type="button"
                      onClick={() => {
                        if (targetSkill) setInspectSkill(targetSkill);
                      }}
                      className="min-w-0 flex-1 text-left"
                    >
                      <div className="flex items-center gap-2">
                        <span className="truncate text-[12.5px] font-medium text-fg">
                          {it.name}
                        </span>
                        {targetSkill && (
                          <span className="shrink-0 text-[11px] text-fg-3">
                            {targetSkill.sourceLabel}
                          </span>
                        )}
                        {it.readOnly && (
                          <span className="inline-flex shrink-0 items-center gap-0.5 text-[11px] text-fg-3">
                            <Lock className="size-2.5" /> 只读
                          </span>
                        )}
                      </div>
                      <div className="truncate text-[11px] text-fg-3">
                        {`v${it.localVersion || "?"} → ${it.remoteVersion ?? "新版本"}`}
                        {it.sourceLabel ? ` · ${it.sourceLabel}` : ""}
                      </div>
                    </button>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="tinted"
                        disabled={updating}
                        title={
                          it.managedByQioqio
                            ? "更新至上游最新版本"
                            : "外部目录只读，将在 QioQio 中安装最新副本"
                        }
                        onClick={() => void s.applyCapabilityUpdate("skill", it.targetId)}
                      >
                        <ArrowUpCircle className="size-3" />
                        {updating ? "更新中…" : it.managedByQioqio ? "更新" : "安装新版"}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => s.dismissCapabilityUpdates([it])}
                      >
                        忽略
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      <SectionCard>
        {enriched.length === 0 ? (
          <div className="p-4">
            <EmptyState
              compact
              icon={<Sparkles className="size-4" />}
              title="暂无 Skill"
              action={
                query || sourceFilter !== "all" || statusFilter !== "all" ? (
                  <Button
                    size="sm"
                    onClick={() => {
                      setQuery("");
                      setSourceFilter("all");
                      setStatusFilter("all");
                    }}
                  >
                    清除筛选
                  </Button>
                ) : undefined
              }
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {enriched.map(({ skill, eff, upd }) => {
              const localToggle = snap.governance.skillEnabled[skill.id] !== false;
              const updating = Boolean(s.capabilityUpdatingIds[`skill:${skill.id}`]);
              const hasActiveUpdate =
                upd?.status === "update_available" &&
                !isCapabilityUpdateDismissed(s.dismissedNotices, upd);
              const conflictStatus =
                eff.canonicalStatus === "conflict_unresolved"
                  ? "unresolved"
                  : eff.canonicalStatus === "conflict_suppressed"
                    ? "suppressed"
                    : eff.canonicalStatus === "canonical"
                      ? "canonical"
                      : null;
              return (
                <div
                  key={skill.id}
                  onClick={() => setInspectSkill(skill)}
                  className="flex cursor-default items-center justify-between gap-3 px-3.5 py-2 text-[12px] hover:bg-hover"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-[13px] font-medium text-fg">{skill.name}</span>
                      <span className="shrink-0 text-[11.5px] text-fg-3">{skill.sourceLabel}</span>
                      {skill.readOnly && (
                        <span
                          className="inline-flex items-center gap-0.5 text-[11px] text-fg-3"
                          title="外部目录只读"
                        >
                          <Lock className="size-2.5" /> 只读
                        </span>
                      )}
                      {hasActiveUpdate && <Chip tone="info">有更新</Chip>}
                      {conflictStatus === "unresolved" && <Chip tone="warn">版本冲突</Chip>}
                      {conflictStatus === "suppressed" && (
                        <span className="text-[11px] text-fg-3">已被选定版本替代</span>
                      )}
                    </div>
                    {skill.description && (
                      <p className="mt-0.5 line-clamp-1 text-[11.5px] text-fg-2">
                        {skill.description}
                      </p>
                    )}
                    {(skill.blockedReason || eff.reason) && (
                      <div className="mt-0.5 text-[11px] text-warn">
                        {skill.blockedReason || eff.reason}
                      </div>
                    )}
                  </div>
                  <div className="flex shrink-0 items-center gap-2" onClick={(e) => e.stopPropagation()}>
                    {hasActiveUpdate && upd && (
                      <>
                        <Button
                          size="xs"
                          variant="tinted"
                          disabled={updating}
                          title={
                            upd.managedByQioqio
                              ? "更新至上游最新版本"
                              : "外部目录只读，将在 QioQio 中安装最新副本"
                          }
                          onClick={() => void s.applyCapabilityUpdate("skill", skill.id)}
                        >
                          <ArrowUpCircle className="size-3" />
                          {updating ? "更新中…" : upd.managedByQioqio ? "更新" : "安装新版"}
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => s.dismissCapabilityUpdates([upd])}
                        >
                          忽略
                        </Button>
                      </>
                    )}
                    {conflictStatus === "unresolved" && (
                      <Button size="xs" onClick={() => s.setCapabilitiesTab("conflicts")}>
                        处理冲突
                      </Button>
                    )}
                    {skill.source === "qioqio" &&
                      !skill.readOnly &&
                      !skill.filePath.startsWith("plugin://") && (
                        <Button
                          size="xs"
                          variant="ghost"
                          className="text-err"
                          onClick={() => {
                            const slug =
                              skill.packageRoot
                                ?.split(/[/\\]/)
                                .filter(Boolean)
                                .pop() ?? skill.normalizedName;
                            if (window.confirm(`确认删除 Skill「${skill.name}」？`)) {
                              void s.deleteQioqioSkill(slug);
                            }
                          }}
                          aria-label={`删除 ${skill.name}`}
                        >
                          <Trash2 className="size-3" />
                        </Button>
                      )}
                    <Button size="xs" variant="ghost" onClick={() => setInspectSkill(skill)}>
                      详情
                    </Button>
                    <Switch
                      size="sm"
                      checked={localToggle && eff.enabled}
                      onChange={(v) => void s.toggleSkillEnabled(skill.id, v)}
                      label={`在 QioQio 中启用 ${skill.name}`}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      <Drawer
        open={Boolean(inspectSkill)}
        onOpenChange={(v) => !v && setInspectSkill(null)}
        label="Skill 详情"
        width={450}
      >
        {inspectSkill && (
          <div className="flex h-full min-h-0 flex-col">
            <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2.5">
              <div className="min-w-0 flex-1">
                <DialogTitle className="truncate text-[14px] font-semibold">
                  {inspectSkill.name}
                </DialogTitle>
                <div className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px] text-fg-3">
                  <span>{inspectSkill.sourceLabel}</span>
                  <span>·</span>
                  <span>v{inspectSkill.version}</span>
                  {inspectSkill.readOnly && (
                    <>
                      <span>·</span>
                      <span>外部只读</span>
                    </>
                  )}
                </div>
              </div>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div
              ref={bodyScrollRef}
              className="thin-scroll min-h-0 flex-1 space-y-3 overflow-y-auto px-4 py-3 text-[11.5px]"
            >
              {inspectSkill.description && (
                <p className="text-[12px] text-fg-2">{inspectSkill.description}</p>
              )}

              {!inspectSkill.filePath.startsWith("plugin://") && (
                <div className="space-y-1.5 rounded-lg border border-line bg-surface p-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium text-fg">上游与版本</span>
                      <span className="text-[11px] text-fg-3">
                        {inspectUpd ? provenanceLabel(inspectUpd.provenance) : "未关联"}
                      </span>
                      {inspectUpd?.status === "update_available" && (
                        <>
                          {isCapabilityUpdateDismissed(s.dismissedNotices, inspectUpd) ? (
                            <>
                              <Chip tone="neutral">已忽略此版本</Chip>
                              <Button
                                size="xs"
                                variant="ghost"
                                onClick={() => s.restoreCapabilityUpdates([inspectUpd])}
                              >
                                恢复提醒
                              </Button>
                            </>
                          ) : (
                            <Chip tone="info">
                              可更新{inspectUpd.remoteVersion ? ` (${inspectUpd.remoteVersion})` : ""}
                            </Chip>
                          )}
                        </>
                      )}
                      {inspectUpd?.status === "up_to_date" && (
                        <Chip tone="ok">已是最新</Chip>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5">
                      {inspectIsManagedDir && (
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => setBindOpen((v) => !v)}
                        >
                          <Link2 className="size-3" /> 关联上游
                        </Button>
                      )}
                      <Button
                        size="xs"
                        disabled={s.capabilityUpdatesChecking}
                        onClick={() =>
                          void s.checkCapabilityUpdates({
                            targetKind: "skill",
                            targetId: inspectSkill.id,
                          })
                        }
                      >
                        <RefreshCw
                          className={cn("size-3", s.capabilityUpdatesChecking && "animate-spin")}
                        />
                        检查
                      </Button>
                      {inspectUpd?.status === "update_available" && (
                        <Button
                          size="xs"
                          variant="primary"
                          disabled={Boolean(s.capabilityUpdatingIds[`skill:${inspectSkill.id}`])}
                          onClick={() => void s.applyCapabilityUpdate("skill", inspectSkill.id)}
                        >
                          <ArrowUpCircle className="size-3" />
                          {inspectIsManagedDir ? "立即更新" : "安装新版到 QioQio"}
                        </Button>
                      )}
                    </div>
                  </div>
                  {(inspectUpd?.upstreamRepo || inspectUpd?.upstreamUrl || inspectUpd?.error) && (
                    <div className="space-y-0.5 text-[11px] text-fg-2">
                      {inspectUpd.sourceLabel && (
                        <div>来源：{inspectUpd.sourceLabel}</div>
                      )}
                      {inspectUpd.upstreamRepo && (
                        <div className="font-mono">
                          {inspectUpd.upstreamRepo}
                          {inspectUpd.upstreamPath ? ` · ${inspectUpd.upstreamPath}` : ""}
                        </div>
                      )}
                      {inspectUpd.error && (
                        <div className="text-err">检查失败：{inspectUpd.error}</div>
                      )}
                    </div>
                  )}
                  {bindOpen && inspectIsManagedDir && (
                    <div className="space-y-2 border-t border-line pt-2.5 text-[11.5px]">
                      <div className="grid grid-cols-[72px_1fr] items-center gap-2">
                        <span className="text-fg-3">GitHub 仓库</span>
                        <Input
                          value={bindRepo}
                          onChange={(e) => setBindRepo(e.target.value)}
                          placeholder="owner/repo"
                          className="h-7 font-mono"
                        />
                        <span className="text-fg-3">文件路径</span>
                        <Input
                          value={bindPath}
                          onChange={(e) => setBindPath(e.target.value)}
                          placeholder="如 skills/my-skill/SKILL.md"
                          className="h-7 font-mono"
                        />
                        <span className="text-fg-3">或 Raw URL</span>
                        <Input
                          value={bindRawUrl}
                          onChange={(e) => setBindRawUrl(e.target.value)}
                          placeholder="https://..."
                          className="h-7 font-mono"
                        />
                      </div>
                      <div className="flex justify-end gap-1.5">
                        <Button size="xs" onClick={() => setBindOpen(false)}>
                          取消
                        </Button>
                        <Button
                          size="xs"
                          variant="primary"
                          onClick={async () => {
                            const ok = await s.bindSkillUpstream({
                              skillId: inspectSkill.id,
                              repo: bindRepo.trim() || undefined,
                              skillPath: bindPath.trim() || undefined,
                              rawUrl: bindRawUrl.trim() || undefined,
                            });
                            if (ok) setBindOpen(false);
                          }}
                        >
                          保存关联
                        </Button>
                      </div>
                    </div>
                  )}
                </div>
              )}

              {((inspectSkill.references?.length ?? 0) > 0 ||
                (inspectSkill.resources?.length ?? 0) > 0 ||
                (inspectSkill.scripts?.length ?? 0) > 0) && (
                <div className="space-y-1.5 rounded-lg border border-line bg-surface p-2.5 text-[11.5px]">
                  {(inspectSkill.references?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-fg-3">References:</span>
                      <span className="font-mono text-fg-2">
                        {inspectSkill.references!.join(", ")}
                      </span>
                    </div>
                  )}
                  {(inspectSkill.resources?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-fg-3">Resources:</span>
                      <span className="font-mono text-fg-2">
                        {inspectSkill.resources!.join(", ")}
                      </span>
                    </div>
                  )}
                  {(inspectSkill.scripts?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-warn">Scripts（默认不可执行）:</span>
                      <span className="font-mono text-fg-2">
                        {inspectSkill.scripts!.join(", ")}
                      </span>
                    </div>
                  )}
                </div>
              )}

              <div className="space-y-1.5 rounded-lg border border-line bg-surface p-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="font-medium text-fg">按需加载预览</span>
                  <Button
                    size="xs"
                    variant="primary"
                    disabled={loadingSkill}
                    onClick={async () => {
                      setLoadingSkill(true);
                      try {
                        const res = await s.loadSkillLive({
                          skillId: inspectSkill.id,
                          referencePath: selectedRefPath || undefined,
                        });
                        if (res) setLoadedPreview(res);
                      } finally {
                        setLoadingSkill(false);
                      }
                    }}
                  >
                    <Download className="size-3" /> {loadingSkill ? "加载中…" : "加载内容"}
                  </Button>
                </div>
                {(inspectSkill.references?.length ?? 0) > 0 && (
                  <Select
                    ariaLabel="选择参考文档"
                    value={selectedRefPath}
                    onChange={setSelectedRefPath}
                    options={[
                      { value: "", label: "仅加载 SKILL.md 主体" },
                      ...inspectSkill.references!.map((r) => ({ value: r, label: r })),
                    ]}
                    className="w-full"
                  />
                )}
                {loadedPreview && (
                  <div className="space-y-1.5 rounded border border-line bg-raised p-2 text-[11.5px]">
                    <div className="flex flex-wrap items-center gap-2 text-fg-2">
                      <span>{loadedPreview.fromCache ? "命中缓存" : "磁盘读取"}</span>
                      {loadedPreview.referencePath && (
                        <span className="font-mono">{loadedPreview.referencePath}</span>
                      )}
                    </div>
                    {loadedPreview.historicalContextNotice && (
                      <div className="text-[11px] text-fg-3">
                        {loadedPreview.historicalContextNotice}
                      </div>
                    )}
                    {loadedPreview.referenceContent !== undefined && (
                      <pre className="thin-scroll max-h-40 overflow-auto rounded border border-line bg-black/[0.025] p-2 font-mono text-[11px] whitespace-pre-wrap dark:bg-white/[0.03]">
                        {loadedPreview.referenceContent}
                      </pre>
                    )}
                  </div>
                )}
              </div>

              {inspectSkill.truncated && (
                <div className="rounded-lg bg-warn-soft px-3 py-1.5 text-[11.5px] text-warn">
                  文件较长，预览已按上限截断展示。
                </div>
              )}
              <div>
                <div className="mb-1 text-[11px] font-semibold text-fg-3">SKILL.md</div>
                <pre className="thin-scroll max-h-[45vh] overflow-auto rounded-lg border border-line bg-black/[0.025] p-2.5 font-mono text-[11px] leading-snug break-words whitespace-pre-wrap text-fg dark:bg-white/[0.03]">
                  {inspectSkill.content || "（文件内容为空）"}
                </pre>
              </div>

              <DisclosureSection
                variant="plain"
                title="文件与技术信息"
                open={metaOpen}
                onToggle={() => setMetaOpen((v) => !v)}
              >
                <dl className="space-y-1 pt-1 font-mono text-[11px] text-fg-2">
                  <div className="break-all">路径：{inspectSkill.filePath}</div>
                  {inspectSkill.packageRoot && (
                    <div className="break-all">包目录：{inspectSkill.packageRoot}</div>
                  )}
                  {inspectSkill.canonicalPath !== inspectSkill.filePath && (
                    <div className="break-all">真实目标：{inspectSkill.canonicalPath}</div>
                  )}
                  <div>内容指纹：{inspectSkill.contentHash}</div>
                  {inspectSkill.packageHash && <div>包指纹：{inspectSkill.packageHash}</div>}
                  <div>更新时间：{clock(inspectSkill.updatedAt, false)}</div>
                </dl>
              </DisclosureSection>
            </div>
          </div>
        )}
      </Drawer>

      <QioqioSkillSheet open={createOpen} onOpenChange={setCreateOpen} />
    </div>
  );
}

function QioqioSkillSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (v: boolean) => void;
}) {
  const s = useQio();
  const [slug, setSlug] = React.useState("");
  const [name, setName] = React.useState("");
  const [description, setDescription] = React.useState("");
  const [version, setVersion] = React.useState("1.0.0");
  const [body, setBody] = React.useState("# My Skill\n\nDescribe step-by-step instructions here.\n");
  const [refPath, setRefPath] = React.useState("");
  const [refBody, setRefBody] = React.useState("");
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (!open) return;
    setSlug("");
    setName("");
    setDescription("");
    setVersion("1.0.0");
    setBody("# My Skill\n\nDescribe step-by-step instructions here.\n");
    setRefPath("");
    setRefBody("");
  }, [open]);

  const submit = async () => {
    if (!slug.trim() || !name.trim() || !body.trim()) return;
    setSaving(true);
    try {
      const ok = await s.saveQioqioSkill({
        slug: slug.trim(),
        name: name.trim(),
        description: description.trim(),
        version: version.trim() || "1.0.0",
        body,
        ...(refPath.trim() && refBody.trim() ? { references: { [refPath.trim()]: refBody } } : {}),
      });
      if (ok) onOpenChange(false);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Sheet
      open={open}
      onOpenChange={onOpenChange}
      title="新建 Skill"
      footer={
        <>
          <Button size="md" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            disabled={saving || !slug.trim() || !name.trim() || !body.trim()}
            onClick={() => void submit()}
          >
            {saving ? "保存中…" : "保存"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[96px_1fr] items-start gap-x-3 gap-y-2.5 px-5 py-3 text-[12px]">
        <label className="pt-1.5 text-right text-fg-2">标识</label>
        <Input
          value={slug}
          onChange={(e) => setSlug(e.target.value)}
          placeholder="如 api-checklist"
          className="h-7 font-mono"
        />
        <label className="pt-1.5 text-right text-fg-2">名称</label>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="如 API Checklist"
          className="h-7"
        />
        <label className="pt-1.5 text-right text-fg-2">简介</label>
        <Input
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder="一句话描述适用场景"
          className="h-7"
        />
        <label className="pt-1.5 text-right text-fg-2">版本</label>
        <Input
          value={version}
          onChange={(e) => setVersion(e.target.value)}
          className="h-7 w-32 font-mono"
        />
        <label className="pt-1.5 text-right text-fg-2">SKILL.md</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={body}
          onChange={(e) => setBody(e.target.value)}
          rows={6}
          className="w-full rounded-md border border-line bg-surface px-2.5 py-1.5 font-mono text-[11.5px] text-fg focus:border-accent focus:outline-none"
        />
        <label className="pt-1.5 text-right text-fg-2">参考文档</label>
        <Input
          value={refPath}
          onChange={(e) => setRefPath(e.target.value)}
          placeholder="可选，如 references/guide.md"
          className="h-7 font-mono"
        />
        {refPath.trim() && (
          <>
            <label className="pt-1.5 text-right text-fg-2">参考内容</label>
            <textarea
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              value={refBody}
              onChange={(e) => setRefBody(e.target.value)}
              rows={3}
              className="w-full rounded-md border border-line bg-surface px-2.5 py-1.5 font-mono text-[11.5px] text-fg focus:border-accent focus:outline-none"
            />
          </>
        )}
      </div>
    </Sheet>
  );
}
