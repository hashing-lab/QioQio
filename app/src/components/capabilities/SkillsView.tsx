import * as React from "react";
import { Download, Eye, Lock, Plus, Sparkles, Trash2, X } from "lucide-react";
import { useQio } from "@/store/useQio";
import { effectiveSkillState, stageLabel, stageTone } from "@/lib/capabilities/selectors";
import type { DiscoveredSkillRecord, LoadedSkillResult } from "@/lib/capabilities/types";
import { clock } from "@/lib/format";
import { Button } from "@/components/ui/button";
import { Chip, Input, Select, Switch } from "@/components/ui/controls";
import { DialogClose, DialogTitle, Drawer, Sheet } from "@/components/ui/dialog";
import { EmptyState, SearchInput, SectionCard } from "@/components/ui/Primitives";

export function SkillsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [query, setQuery] = React.useState("");
  const [sourceFilter, setSourceFilter] = React.useState("all");
  const [statusFilter, setStatusFilter] = React.useState<
    "all" | "enabled" | "disabled" | "conflict" | "duplicate"
  >("all");
  const [inspectSkill, setInspectSkill] = React.useState<DiscoveredSkillRecord | null>(null);
  const [loadedPreview, setLoadedPreview] = React.useState<LoadedSkillResult | null>(null);
  const [selectedRefPath, setSelectedRefPath] = React.useState("");
  const [loadingSkill, setLoadingSkill] = React.useState(false);
  const [createOpen, setCreateOpen] = React.useState(false);

  React.useEffect(() => {
    setLoadedPreview(null);
    setSelectedRefPath("");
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
      }))
      .filter(({ skill, eff }) => {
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
        if (statusFilter === "duplicate" && eff.canonicalStatus !== "duplicate_suppressed") {
          return false;
        }
        if (!q) return true;
        return `${skill.name} ${skill.description} ${skill.filePath} ${skill.sourceLabel}`
          .toLowerCase()
          .includes(q);
      });
  }, [snap, query, sourceFilter, statusFilter]);

  const statusBadge = (st: ReturnType<typeof effectiveSkillState>["canonicalStatus"]) => {
    switch (st) {
      case "canonical":
        return <Chip tone="ok">规范版本</Chip>;
      case "conflict_unresolved":
        return <Chip tone="warn">同名冲突</Chip>;
      case "conflict_suppressed":
        return <Chip>已被规范版本替代</Chip>;
      case "duplicate_suppressed":
        return <Chip>完全重复已归并</Chip>;
      case "disabled":
        return <Chip tone="neutral">已禁用</Chip>;
      default:
        return <Chip tone="ok">生效中</Chip>;
    }
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder="搜索 Skill 名称、描述或文件路径…"
          className="w-[240px]"
        />
        <Select
          ariaLabel="按来源筛选 Skills"
          value={sourceFilter}
          onChange={setSourceFilter}
          options={[
            { value: "all", label: `全部来源 · ${snap.skills.length}` },
            ...snap.sources.map((src) => ({
              value: src.id,
              label: `${src.label} (${src.skillCount})`,
            })),
          ]}
          className="w-[170px]"
        />
        <Select
          ariaLabel="按治理状态筛选 Skills"
          value={statusFilter}
          onChange={(v) => setStatusFilter(v as typeof statusFilter)}
          options={[
            { value: "all", label: "全部状态" },
            { value: "enabled", label: "当前生效" },
            { value: "disabled", label: "已禁用" },
            { value: "conflict", label: "同名冲突 / 已裁决" },
            { value: "duplicate", label: "重复归并项" },
          ]}
          className="w-[155px]"
        />
        <div className="ml-auto flex items-center gap-2">
          <span className="text-[11.5px] text-fg-3 tabular">
            显示 {enriched.length} / {snap.skills.length} · 默认策略：{snap.governance.policies.global.defaultSkillPolicy}
          </span>
          <Button size="sm" variant="primary" onClick={() => setCreateOpen(true)}>
            <Plus className="size-3" /> 新建 QioQio Skill
          </Button>
        </div>
      </div>

      <SectionCard
        title="Skills 目录与跨 Agent 来源"
        subtitle="外部 Agent（Claude Code / Pi / Codex）Skills 仅作只读扫描与内容预览；QioQio 开关不影响原始文件"
      >
        {enriched.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<Sparkles className="size-5" />}
              title="没有符合条件的 Skill"
              description="可切换来源筛选或点击「重新扫描」扫描本机 Agent Skills 目录。"
              action={
                (query || sourceFilter !== "all" || statusFilter !== "all") ? (
                  <Button
                    size="sm"
                    onClick={() => {
                      setQuery("");
                      setSourceFilter("all");
                      setStatusFilter("all");
                    }}
                  >
                    重置筛选
                  </Button>
                ) : undefined
              }
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {enriched.map(({ skill, eff }) => {
              const localToggle = snap.governance.skillEnabled[skill.id] !== false;
              return (
                <div
                  key={skill.id}
                  className="flex flex-wrap items-start justify-between gap-3 px-4 py-3 text-[12px]"
                >
                  <div className="min-w-[260px] flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-[13px] font-semibold text-fg">{skill.name}</span>
                      <Chip tone="info">{skill.sourceLabel}</Chip>
                      <Chip mono>v{skill.version}</Chip>
                      {skill.stage && (
                        <Chip tone={stageTone(skill.stage)}>{stageLabel(skill.stage)}</Chip>
                      )}
                      {skill.readOnly && (
                        <Chip>
                          <Lock className="mr-1 inline size-2.5" /> 外部只读
                        </Chip>
                      )}
                      {skill.hasScripts && <Chip tone="warn">含只读脚本（不可自动执行）</Chip>}
                      {(skill.references?.length ?? 0) > 0 && (
                        <Chip>Refs {skill.references!.length}</Chip>
                      )}
                      {statusBadge(eff.canonicalStatus)}
                    </div>
                    <p className="mt-1 line-clamp-2 text-[11.5px] text-fg-2">
                      {skill.description || "无描述"}
                    </p>
                    <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[10.5px] text-fg-3">
                      <span className="truncate max-w-[480px]" title={skill.filePath}>
                        {skill.filePath}
                      </span>
                      <span>sha256:{skill.contentHash.slice(0, 10)}</span>
                      {(skill.blockedReason || eff.reason) && (
                        <span className="font-sans text-fg-2">
                          · {skill.blockedReason || eff.reason}
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {eff.canonicalStatus === "conflict_unresolved" && (
                      <Button
                        size="xs"
                        onClick={() => s.setCapabilitiesTab("conflicts")}
                      >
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
                            if (window.confirm(`确认删除 QioQio Skill「${skill.name}」(${slug})？`)) {
                              void s.deleteQioqioSkill(slug);
                            }
                          }}
                          aria-label={`删除 ${skill.name}`}
                        >
                          <Trash2 className="size-3" />
                        </Button>
                      )}
                    <Button size="xs" onClick={() => setInspectSkill(skill)}>
                      <Eye className="size-3" /> 详情与按需加载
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
        label="Skill 内容详情（只读）"
        width={560}
      >
        {inspectSkill && (
          <div className="flex h-full flex-col">
            <div className="flex items-center gap-2 border-b border-line px-5 py-3.5">
              <div className="min-w-0 flex-1">
                <DialogTitle className="truncate text-[15px] font-semibold">
                  {inspectSkill.name}
                </DialogTitle>
                <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px] text-fg-3">
                  <Chip tone="info">{inspectSkill.sourceLabel}</Chip>
                  <Chip mono>v{inspectSkill.version}</Chip>
                  {inspectSkill.readOnly && <Chip>只读源文件（严禁回写）</Chip>}
                </div>
              </div>
              <DialogClose
                aria-label="关闭"
                className="flex size-6 items-center justify-center rounded-[6px] text-fg-2 hover:bg-hover"
              >
                <X className="size-4" />
              </DialogClose>
            </div>
            <div className="thin-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[12px]">
              <div className="mb-3 space-y-1 rounded-lg border border-line bg-surface p-3 font-mono text-[11px] text-fg-2">
                <div className="break-all">路径：{inspectSkill.filePath}</div>
                {inspectSkill.packageRoot && (
                  <div className="break-all">包根目录：{inspectSkill.packageRoot}</div>
                )}
                {inspectSkill.canonicalPath !== inspectSkill.filePath && (
                  <div className="break-all">真实目标：{inspectSkill.canonicalPath}</div>
                )}
                <div>Hash：{inspectSkill.contentHash}</div>
                {inspectSkill.packageHash && <div>Package Hash：{inspectSkill.packageHash}</div>}
                <div>更新时间：{clock(inspectSkill.updatedAt, false)}</div>
              </div>
              {((inspectSkill.references?.length ?? 0) > 0 ||
                (inspectSkill.resources?.length ?? 0) > 0 ||
                (inspectSkill.scripts?.length ?? 0) > 0) && (
                <div className="mb-3 space-y-1.5 rounded-lg border border-line bg-surface p-3 text-[11.5px]">
                  <div className="font-semibold text-fg">Skill 包资产清单</div>
                  {(inspectSkill.references?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1">
                      <span className="text-fg-3">References:</span>
                      {inspectSkill.references!.map((r) => (
                        <Chip key={r} mono>
                          {r}
                        </Chip>
                      ))}
                    </div>
                  )}
                  {(inspectSkill.resources?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1">
                      <span className="text-fg-3">Resources:</span>
                      {inspectSkill.resources!.map((r) => (
                        <Chip key={r} mono>
                          {r}
                        </Chip>
                      ))}
                    </div>
                  )}
                  {(inspectSkill.scripts?.length ?? 0) > 0 && (
                    <div className="flex flex-wrap items-center gap-1">
                      <span className="text-warn">Scripts (scriptsExecutable: false):</span>
                      {inspectSkill.scripts!.map((sc) => (
                        <Chip key={sc} mono tone="warn">
                          {sc}
                        </Chip>
                      ))}
                    </div>
                  )}
                </div>
              )}
              <div className="mb-3 space-y-2 rounded-lg border border-line bg-surface p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="font-semibold text-fg">SkillRuntime 实时按需加载</span>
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
                    <Download className="size-3" /> {loadingSkill ? "加载中…" : "测试按需加载"}
                  </Button>
                </div>
                {(inspectSkill.references?.length ?? 0) > 0 && (
                  <Select
                    ariaLabel="附带加载参考文档"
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
                  <div className="space-y-1.5 rounded border border-line bg-raised p-2.5 text-[11px]">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Chip tone="ok">{loadedPreview.fromCache ? "命中缓存" : "磁盘读取"}</Chip>
                      <Chip tone="warn">
                        scriptsExecutable: {String(loadedPreview.scriptsExecutable)}
                      </Chip>
                      {loadedPreview.referencePath && (
                        <Chip mono>{loadedPreview.referencePath}</Chip>
                      )}
                    </div>
                    <div className="text-fg-3">{loadedPreview.historicalContextNotice}</div>
                    {loadedPreview.referenceContent !== undefined && (
                      <pre className="thin-scroll max-h-40 overflow-auto rounded border border-line bg-black/[0.025] p-2 font-mono text-[11px] whitespace-pre-wrap dark:bg-white/[0.03]">
                        {loadedPreview.referenceContent}
                      </pre>
                    )}
                  </div>
                )}
              </div>
              {inspectSkill.truncated && (
                <div className="mb-2 rounded-lg bg-warn-soft px-3 py-1.5 text-[11.5px] text-warn">
                  文件较长，预览内容已按上限截断展示（磁盘源文件完整无改动）。
                </div>
              )}
              <pre className="thin-scroll overflow-x-auto rounded-lg border border-line bg-black/[0.025] p-3 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap text-fg dark:bg-white/[0.03]">
                {inspectSkill.content || "（文件内容为空）"}
              </pre>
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
      title="新建 QioQio 自有 Skill"
      description="仅写入 QioQio 自有目录 (<home>/skills/<slug>/)，绝不修改 Claude Code / Codex / Pi 目录。"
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
            {saving ? "保存中…" : "保存 Skill"}
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[100px_1fr] items-start gap-x-3 gap-y-2.5 px-5 py-3 text-[12px]">
        <label className="pt-1.5 text-right text-fg-2">目录 Slug</label>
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
        <label className="pt-1.5 text-right text-fg-2">SKILL.md 正文</label>
        <textarea
          autoCapitalize="none"
          autoCorrect="off"
          spellCheck={false}
          value={body}
          onChange={(e) => setBody(e.target.value)}
          rows={6}
          className="w-full rounded-md border border-line bg-surface px-2.5 py-1.5 font-mono text-[11.5px] text-fg focus:border-accent focus:outline-none"
        />
        <label className="pt-1.5 text-right text-fg-2">参考文件路径</label>
        <Input
          value={refPath}
          onChange={(e) => setRefPath(e.target.value)}
          placeholder="可选，如 references/guide.md"
          className="h-7 font-mono"
        />
        {refPath.trim() && (
          <>
            <label className="pt-1.5 text-right text-fg-2">参考文件内容</label>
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
