import * as React from "react";
import { Check, CheckCircle2, CopyCheck, GitCompare, History, RotateCcw } from "lucide-react";
import { useQio } from "@/store/useQio";
import { computeLineDiff, isResolutionValid, resolutionForConflict } from "@/lib/capabilities/selectors";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { EmptyState, SectionCard } from "@/components/ui/Primitives";

export function ConflictsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [selectedLeft, setSelectedLeft] = React.useState<Record<string, string>>({});
  const [selectedRight, setSelectedRight] = React.useState<Record<string, string>>({});
  const [showDismissed, setShowDismissed] = React.useState(false);

  const visibleSimilar = React.useMemo(
    () =>
      snap.similarCandidates.filter(
        (c) => showDismissed || !snap.governance.dismissedSimilarIds.includes(c.id),
      ),
    [snap.similarCandidates, snap.governance.dismissedSimilarIds, showDismissed],
  );

  return (
    <div className="flex flex-col gap-4">
      {/* 1. Same-name content conflicts */}
      <SectionCard
        title={`同名不同内容版本冲突（${snap.conflicts.length}）`}
        subtitle="按标准化名称归组；选定规范版本（Canonical）或显式保留多个版本，均不改写外部源文件"
      >
        {snap.conflicts.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={<CheckCircle2 className="size-5 text-ok" />}
              title="无版本冲突"
              description="当前各来源的同名 Skill 内容完全一致或尚未发现同名变体。"
            />
          </div>
        ) : (
          <div className="divide-y divide-line">
            {snap.conflicts.map((conflict) => {
              const res = resolutionForConflict(conflict.conflictKey, snap.governance.resolutions);
              const resValid = isResolutionValid(res, conflict);
              const leftId = selectedLeft[conflict.conflictKey] ?? conflict.variants[0]?.skillId;
              const rightId =
                selectedRight[conflict.conflictKey] ??
                conflict.variants[1]?.skillId ??
                conflict.variants[0]?.skillId;
              const leftVar = conflict.variants.find((v) => v.skillId === leftId) ?? conflict.variants[0];
              const rightVar =
                conflict.variants.find((v) => v.skillId === rightId) ??
                conflict.variants[1] ??
                conflict.variants[0];
              const diffLines =
                leftVar && rightVar ? computeLineDiff(leftVar.content, rightVar.content) : [];

              return (
                <div key={conflict.conflictKey} className="space-y-3 p-4 text-[12px]">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <GitCompare className="size-4 text-warn" />
                      <span className="text-[13.5px] font-semibold text-fg">{conflict.name}</span>
                      <Chip>{conflict.variants.length} 个变体</Chip>
                      {res && resValid ? (
                        <Chip tone="ok">
                          已处理：
                          {res.strategy === "canonical"
                            ? `规范版本 ${res.canonicalSkillId}`
                            : "保留多个版本"}
                        </Chip>
                      ) : res && !resValid ? (
                        <Chip tone="warn">
                          {res.staleReason || "原裁决已失效（来源内容已变化）"}
                        </Chip>
                      ) : (
                        <Chip tone="warn">待处理</Chip>
                      )}
                    </div>
                    <Button
                      size="xs"
                      onClick={() =>
                        void s.resolveCapabilityConflict(conflict.conflictKey, "keep_multiple")
                      }
                    >
                      保留多版本共存
                    </Button>
                  </div>

                  {/* Variant cards & canonical selection */}
                  <div className="grid gap-2 md:grid-cols-2">
                    {conflict.variants.map((v) => {
                      const isCanonical =
                        resValid &&
                        res?.strategy === "canonical" &&
                        res.canonicalSkillId === v.skillId;
                      return (
                        <div
                          key={v.skillId}
                          className={cn(
                            "flex items-start justify-between gap-2 rounded-lg border px-3 py-2",
                            isCanonical ? "border-ok bg-ok-soft/40" : "border-line bg-surface",
                          )}
                        >
                          <div className="min-w-0">
                            <div className="flex flex-wrap items-center gap-1.5">
                              <Chip tone="info">{v.sourceLabel}</Chip>
                              <Chip mono>v{v.version}</Chip>
                              {isCanonical && <Chip tone="ok">当前规范版本</Chip>}
                            </div>
                            <div className="mt-1 truncate font-mono text-[10.5px] text-fg-3">
                              {v.filePath}
                            </div>
                            <div className="font-mono text-[10.5px] text-fg-3">
                              hash: {v.contentHash.slice(0, 12)}
                            </div>
                          </div>
                          <Button
                            size="xs"
                            variant={isCanonical ? "primary" : "default"}
                            onClick={() =>
                              void s.resolveCapabilityConflict(
                                conflict.conflictKey,
                                "canonical",
                                v.skillId,
                              )
                            }
                          >
                            {isCanonical ? <Check className="size-3" /> : null}
                            {isCanonical ? "已选定" : "设为规范"}
                          </Button>
                        </div>
                      );
                    })}
                  </div>

                  {/* Content Diff Viewer */}
                  {leftVar && rightVar && conflict.variants.length >= 2 && (
                    <div className="rounded-lg border border-line bg-black/[0.02] p-3 dark:bg-white/[0.02]">
                      <div className="mb-2 flex flex-wrap items-center gap-2 text-[11.5px]">
                        <span className="font-medium text-fg-2">内容差异对比：</span>
                        <Select
                          ariaLabel="左侧对比版本"
                          value={leftVar.skillId}
                          onChange={(v) =>
                            setSelectedLeft((prev) => ({ ...prev, [conflict.conflictKey]: v }))
                          }
                          options={conflict.variants.map((v) => ({
                            value: v.skillId,
                            label: `${v.sourceLabel} (v${v.version})`,
                          }))}
                          className="w-[175px]"
                        />
                        <span className="text-fg-3">vs</span>
                        <Select
                          ariaLabel="右侧对比版本"
                          value={rightVar.skillId}
                          onChange={(v) =>
                            setSelectedRight((prev) => ({ ...prev, [conflict.conflictKey]: v }))
                          }
                          options={conflict.variants.map((v) => ({
                            value: v.skillId,
                            label: `${v.sourceLabel} (v${v.version})`,
                          }))}
                          className="w-[175px]"
                        />
                      </div>
                      <pre className="thin-scroll max-h-60 overflow-auto rounded border border-line bg-raised p-2 font-mono text-[11px] leading-snug">
                        {diffLines.map((dl, idx) => (
                          <div
                            key={idx}
                            className={cn(
                              "px-1.5 whitespace-pre-wrap",
                              dl.kind === "add" && "bg-ok-soft text-ok",
                              dl.kind === "remove" && "bg-err-soft text-err",
                            )}
                          >
                            {dl.kind === "add" ? "+ " : dl.kind === "remove" ? "- " : "  "}
                            {dl.line}
                          </div>
                        ))}
                      </pre>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      {/* 1b. Cross-source MCP Server & Tool conflicts */}
      {((snap.mcpConflicts?.length ?? 0) > 0 || (snap.toolConflicts?.length ?? 0) > 0) && (
        <div className="grid gap-4 lg:grid-cols-2">
          <SectionCard
            title={`MCP Server 跨来源重叠（${snap.mcpConflicts?.length ?? 0}）`}
            subtitle="不同来源声明了同名或同目标 MCP Server"
          >
            {(snap.mcpConflicts?.length ?? 0) === 0 ? (
              <div className="p-4 text-[12px] text-fg-3">暂无 MCP Server 命名或目标重叠。</div>
            ) : (
              <div className="divide-y divide-line">
                {snap.mcpConflicts!.map((mc) => (
                  <div key={mc.conflictKey} className="px-4 py-2.5 text-[12px]">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-medium text-fg">{mc.name}</span>
                      <Chip tone={mc.sameTarget ? "ok" : "warn"}>
                        {mc.sameTarget ? "同目标定义" : "定义不一致"}
                      </Chip>
                      {mc.sources.map((src) => (
                        <Chip key={src}>{src}</Chip>
                      ))}
                    </div>
                    <div className="mt-1 font-mono text-[10.5px] text-fg-3">
                      {mc.serverIds.join(", ")}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </SectionCard>

          <SectionCard
            title={`Tool 跨来源同名冲突（${snap.toolConflicts?.length ?? 0}）`}
            subtitle="存在同名工具时，MCP 服务与网关会自动使用唯一 Tool ID 消除歧义"
          >
            {(snap.toolConflicts?.length ?? 0) === 0 ? (
              <div className="p-4 text-[12px] text-fg-3">暂无同名 Tool 冲突。</div>
            ) : (
              <div className="divide-y divide-line">
                {snap.toolConflicts!.map((tc) => (
                  <div key={tc.toolName} className="px-4 py-2.5 text-[12px]">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-mono font-medium text-fg">{tc.toolName}</span>
                      {tc.sources.map((src) => (
                        <Chip key={src} tone="warn">
                          {src}
                        </Chip>
                      ))}
                    </div>
                    <div className="mt-1 font-mono text-[10.5px] text-fg-3">
                      {tc.toolIds.join(", ")}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </SectionCard>
        </div>
      )}

      {/* 2. Exact duplicates auto-merged */}
      <SectionCard
        title={`完全重复能力自动归并（${snap.exactDuplicates.length} 组）`}
        subtitle="SHA-256 哈希一致（例如 ~/.claude/skills 软链接至 ~/.agents/skills）时自动去重并保留单一主条目"
      >
        {snap.exactDuplicates.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">暂无完全重复的跨来源能力组。</div>
        ) : (
          <div className="divide-y divide-line">
            {snap.exactDuplicates.map((dup) => (
              <div key={`${dup.normalizedName}-${dup.contentHash}`} className="px-4 py-3 text-[12px]">
                <div className="flex flex-wrap items-center gap-2">
                  <CopyCheck className="size-3.5 text-ok" />
                  <span className="font-medium text-fg">{dup.normalizedName}</span>
                  <Chip tone="ok">已归并 {dup.skillIds.length} 份副本</Chip>
                  {dup.sources.map((src) => (
                    <Chip key={src}>{src}</Chip>
                  ))}
                  <Chip mono>sha256:{dup.contentHash.slice(0, 10)}</Chip>
                </div>
                <div className="mt-1 space-y-0.5 pl-5 font-mono text-[10.5px] text-fg-3">
                  {dup.filePaths.map((fp) => (
                    <div key={fp} className="truncate">
                      {fp}
                    </div>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </SectionCard>

      {/* 3. Similar candidates */}
      <SectionCard
        title={`相似能力候选项（${visibleSimilar.length}）`}
        subtitle="基于名称与描述关键词 Jaccard 相似度发现的潜在近义能力，供人工评估归并"
        action={
          snap.governance.dismissedSimilarIds.length > 0 ? (
            <Button size="xs" variant="ghost" onClick={() => setShowDismissed((v) => !v)}>
              {showDismissed
                ? "隐藏已忽略项"
                : `显示已忽略 (${snap.governance.dismissedSimilarIds.length})`}
            </Button>
          ) : undefined
        }
      >
        {visibleSimilar.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">暂无待评估的相似能力候选项。</div>
        ) : (
          <div className="divide-y divide-line">
            {visibleSimilar.map((cand) => {
              const dismissed = snap.governance.dismissedSimilarIds.includes(cand.id);
              return (
                <div
                  key={cand.id}
                  className={cn(
                    "flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-[12px]",
                    dismissed && "opacity-60",
                  )}
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <Chip tone="info">{Math.round(cand.similarity * 100)}% 相似</Chip>
                    <span className="font-medium">{cand.skillAName}</span>
                    <Chip>{cand.skillASource}</Chip>
                    <span className="text-fg-3">↔</span>
                    <span className="font-medium">{cand.skillBName}</span>
                    <Chip>{cand.skillBSource}</Chip>
                  </div>
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={() => void s.dismissSimilarCandidate(cand.id, !dismissed)}
                  >
                    {dismissed ? <RotateCcw className="size-3" /> : null}
                    {dismissed ? "恢复显示" : "忽略候选项"}
                  </Button>
                </div>
              );
            })}
          </div>
        )}
      </SectionCard>

      {/* 4. Resolution History */}
      <SectionCard
        title={`冲突处理历史（${snap.governance.resolutions.length}）`}
        subtitle="持久化存储于 <home>/config/capabilities.json"
      >
        {snap.governance.resolutions.length === 0 ? (
          <div className="p-4 text-[12px] text-fg-3">尚无冲突裁决记录。</div>
        ) : (
          <div className="divide-y divide-line">
            {snap.governance.resolutions.map((rec) => (
              <div
                key={rec.conflictKey}
                className="flex flex-wrap items-center gap-2 px-4 py-2.5 text-[12px]"
              >
                <History className="size-3.5 text-fg-3" />
                <span className="font-medium text-fg">{rec.conflictKey}</span>
                <Chip tone={rec.stale ? "warn" : "ok"}>{rec.strategy}</Chip>
                {rec.stale && <Chip tone="warn">已失效</Chip>}
                {rec.canonicalSkillId && <Chip mono>{rec.canonicalSkillId}</Chip>}
                {(rec.staleReason || rec.note) && (
                  <span className="text-fg-3">{rec.staleReason || rec.note}</span>
                )}
                <span className="ml-auto font-mono text-[11px] text-fg-3 tabular">
                  {clock(rec.resolvedAt)}
                </span>
              </div>
            ))}
          </div>
        )}
      </SectionCard>
    </div>
  );
}
