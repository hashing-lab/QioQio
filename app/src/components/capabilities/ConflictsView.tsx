import * as React from "react";
import { Check, CheckCircle2, Eye, EyeOff, GitCompare, History, Pencil, RotateCcw } from "lucide-react";
import { useQio } from "@/store/useQio";
import {
  computeLineDiff,
  isNamedConflictDismissed,
  isResolutionValid,
  resolutionForConflict,
} from "@/lib/capabilities/selectors";
import type { ConflictGroup, ConflictResolutionRecord } from "@/lib/capabilities/types";
import { clock } from "@/lib/format";
import { cn } from "@/lib/cn";
import { Button } from "@/components/ui/button";
import { Chip, Select } from "@/components/ui/controls";
import { DisclosureSection, EmptyState, SectionCard } from "@/components/ui/Primitives";

export function ConflictsView() {
  const s = useQio();
  const snap = s.capabilities;
  const [selectedLeft, setSelectedLeft] = React.useState<Record<string, string>>({});
  const [selectedRight, setSelectedRight] = React.useState<Record<string, string>>({});
  const [expandedResolved, setExpandedResolved] = React.useState<Record<string, boolean>>({});
  const [showDismissed, setShowDismissed] = React.useState(false);
  const [dupOpen, setDupOpen] = React.useState(false);
  const [simOpen, setSimOpen] = React.useState(false);
  const [histOpen, setHistOpen] = React.useState(false);

  const { pendingConflicts, resolvedConflicts, dismissedConflicts } = React.useMemo(() => {
    const pending: ConflictGroup[] = [];
    const resolved: ConflictGroup[] = [];
    const dismissed: ConflictGroup[] = [];
    for (const conflict of snap.conflicts) {
      const res = resolutionForConflict(conflict.conflictKey, snap.governance.resolutions);
      if (res?.strategy === "dismissed" || res?.strategy === "ignored") {
        dismissed.push(conflict);
      } else if (res && isResolutionValid(res, conflict)) {
        resolved.push(conflict);
      } else {
        pending.push(conflict);
      }
    }
    return {
      pendingConflicts: pending,
      resolvedConflicts: resolved,
      dismissedConflicts: dismissed,
    };
  }, [snap.conflicts, snap.governance.resolutions]);

  const allMcpConflicts = snap.mcpConflicts ?? [];
  const allToolConflicts = snap.toolConflicts ?? [];
  const visibleMcpConflicts = React.useMemo(
    () =>
      allMcpConflicts.filter(
        (mc) => showDismissed || !isNamedConflictDismissed(snap.governance, `mcp:${mc.conflictKey}`),
      ),
    [allMcpConflicts, snap.governance, showDismissed],
  );
  const visibleToolConflicts = React.useMemo(
    () =>
      allToolConflicts.filter(
        (tc) => showDismissed || !isNamedConflictDismissed(snap.governance, `tool:${tc.toolName}`),
      ),
    [allToolConflicts, snap.governance, showDismissed],
  );
  const dismissedNamedCount =
    allMcpConflicts.length -
    allMcpConflicts.filter(
      (mc) => !isNamedConflictDismissed(snap.governance, `mcp:${mc.conflictKey}`),
    ).length +
    (allToolConflicts.length -
      allToolConflicts.filter(
        (tc) => !isNamedConflictDismissed(snap.governance, `tool:${tc.toolName}`),
      ).length);

  const visibleSimilar = React.useMemo(
    () =>
      snap.similarCandidates.filter(
        (c) => showDismissed || !snap.governance.dismissedSimilarIds.includes(c.id),
      ),
    [snap.similarCandidates, snap.governance.dismissedSimilarIds, showDismissed],
  );

  const totalDismissed =
    dismissedConflicts.length + dismissedNamedCount + snap.governance.dismissedSimilarIds.length;
  const hasMcpOrToolConflicts =
    visibleMcpConflicts.length > 0 ||
    visibleToolConflicts.length > 0 ||
    (showDismissed && (allMcpConflicts.length > 0 || allToolConflicts.length > 0));

  const chooseResolution = async (
    conflictKey: string,
    strategy: "canonical" | "keep_multiple" | "dismissed",
    canonicalSkillId?: string,
  ) => {
    setExpandedResolved((prev) => ({ ...prev, [conflictKey]: false }));
    await s.resolveCapabilityConflict(conflictKey, strategy, canonicalSkillId);
  };

  const renderConflictEditor = (
    conflict: ConflictGroup,
    res: ConflictResolutionRecord | undefined,
    resValid: boolean,
  ) => {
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
      <div className="space-y-3">
        <div className="grid gap-2 md:grid-cols-2">
          {conflict.variants.map((v) => {
            const isCanonical =
              resValid && res?.strategy === "canonical" && res.canonicalSkillId === v.skillId;
            return (
              <div
                key={v.skillId}
                className={cn(
                  "flex items-start justify-between gap-2 rounded-lg border px-3 py-2",
                  isCanonical ? "border-ok bg-ok-soft/40" : "border-line bg-surface",
                )}
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium text-fg">{v.sourceLabel}</span>
                    <span className="font-mono text-[11px] text-fg-3">v{v.version}</span>
                    {isCanonical && <Chip tone="ok">当前使用</Chip>}
                  </div>
                  <div className="mt-1 truncate font-mono text-[10.5px] text-fg-3">
                    {v.filePath}
                  </div>
                </div>
                <Button
                  size="xs"
                  variant={isCanonical ? "primary" : "default"}
                  onClick={() => void chooseResolution(conflict.conflictKey, "canonical", v.skillId)}
                >
                  {isCanonical ? <Check className="size-3" /> : null}
                  {isCanonical ? "已使用" : "使用它"}
                </Button>
              </div>
            );
          })}
        </div>

        {leftVar && rightVar && conflict.variants.length >= 2 && (
          <div className="rounded-lg border border-line bg-black/[0.02] p-3 dark:bg-white/[0.02]">
            <div className="mb-2 flex flex-wrap items-center gap-2 text-[11.5px]">
              <span className="font-medium text-fg-2">内容对比：</span>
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
                className="w-[170px]"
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
                className="w-[170px]"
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
  };

  return (
    <div className="flex flex-col gap-3">
      {totalDismissed > 0 && (
        <div className="flex justify-end">
          <Button size="xs" variant="ghost" onClick={() => setShowDismissed((v) => !v)}>
            {showDismissed ? <EyeOff className="size-3" /> : <Eye className="size-3" />}
            {showDismissed ? "隐藏已忽略" : `显示已忽略 (${totalDismissed})`}
          </Button>
        </div>
      )}

      {pendingConflicts.length === 0 ? (
        <EmptyState
          compact
          icon={<CheckCircle2 className="size-4 text-ok" />}
          title="暂无待处理冲突"
        />
      ) : (
        <SectionCard
          title={`待处理冲突（${pendingConflicts.length}）`}
          action={
            <Button
              size="xs"
              variant="ghost"
              onClick={() =>
                void s.dismissAllCapabilityConflicts(pendingConflicts.map((c) => c.conflictKey))
              }
            >
              全部忽略
            </Button>
          }
        >
          <div className="divide-y divide-line">
            {pendingConflicts.map((conflict) => {
              const res = resolutionForConflict(conflict.conflictKey, snap.governance.resolutions);
              const resValid = isResolutionValid(res, conflict);
              return (
                <div key={conflict.conflictKey} className="space-y-3 p-4 text-[12px]">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <GitCompare className="size-4 text-warn" />
                      <span className="text-[13.5px] font-semibold text-fg">{conflict.name}</span>
                      <span className="text-[11.5px] text-fg-3">
                        {conflict.variants.length} 个版本
                      </span>
                      {res && !resValid ? (
                        <Chip tone="warn">{res.staleReason || "配置已失效"}</Chip>
                      ) : (
                        <Chip tone="warn">待处理</Chip>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5">
                      <Button
                        size="xs"
                        onClick={() => void chooseResolution(conflict.conflictKey, "keep_multiple")}
                      >
                        保留多个版本
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => void chooseResolution(conflict.conflictKey, "dismissed")}
                      >
                        忽略
                      </Button>
                    </div>
                  </div>
                  {renderConflictEditor(conflict, res, resValid)}
                </div>
              );
            })}
          </div>
        </SectionCard>
      )}

      {resolvedConflicts.length > 0 && (
        <SectionCard title={`已处理冲突（${resolvedConflicts.length}）`}>
          <div className="divide-y divide-line">
            {resolvedConflicts.map((conflict) => {
              const res = resolutionForConflict(conflict.conflictKey, snap.governance.resolutions);
              const resValid = isResolutionValid(res, conflict);
              const isExpanded = Boolean(expandedResolved[conflict.conflictKey]);
              const chosen =
                res?.strategy === "canonical"
                  ? conflict.variants.find((v) => v.skillId === res.canonicalSkillId)
                  : undefined;

              return (
                <div key={conflict.conflictKey} className="space-y-3 px-4 py-3 text-[12px]">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex min-w-0 flex-wrap items-center gap-2">
                      <CheckCircle2 className="size-4 shrink-0 text-ok" />
                      <span className="text-[13px] font-semibold text-fg">{conflict.name}</span>
                      {chosen ? (
                        <>
                          <Chip tone="ok">
                            当前使用：{chosen.sourceLabel} (v{chosen.version})
                          </Chip>
                          <span className="text-[11px] text-fg-3">
                            其余版本仅在 QioQio 中停用，不改动原文件
                          </span>
                        </>
                      ) : (
                        <Chip tone="ok">已保留全部 {conflict.variants.length} 个版本</Chip>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() =>
                          setExpandedResolved((prev) => ({
                            ...prev,
                            [conflict.conflictKey]: !isExpanded,
                          }))
                        }
                      >
                        <Pencil className="size-3" />
                        {isExpanded ? "收起" : "修改"}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => void s.restoreCapabilityConflict(conflict.conflictKey)}
                      >
                        <RotateCcw className="size-3" /> 重置
                      </Button>
                    </div>
                  </div>
                  {isExpanded && (
                    <div className="border-t border-line pt-3">
                      <div className="mb-2.5 flex flex-wrap justify-end gap-1.5">
                        <Button
                          size="xs"
                          onClick={() => void chooseResolution(conflict.conflictKey, "keep_multiple")}
                        >
                          保留多个版本
                        </Button>
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() => void chooseResolution(conflict.conflictKey, "dismissed")}
                        >
                          忽略
                        </Button>
                      </div>
                      {renderConflictEditor(conflict, res, resValid)}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </SectionCard>
      )}

      {showDismissed && dismissedConflicts.length > 0 && (
        <SectionCard title={`已忽略冲突（${dismissedConflicts.length}）`}>
          <div className="divide-y divide-line">
            {dismissedConflicts.map((conflict) => (
              <div
                key={conflict.conflictKey}
                className="flex items-center justify-between gap-2 px-4 py-2.5 text-[12px] opacity-70"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-medium text-fg">{conflict.name}</span>
                  <span className="text-[11px] text-fg-3">{conflict.variants.length} 个版本</span>
                  <Chip>已忽略</Chip>
                </div>
                <Button
                  size="xs"
                  variant="ghost"
                  onClick={() => void s.restoreCapabilityConflict(conflict.conflictKey)}
                >
                  <RotateCcw className="size-3" /> 恢复
                </Button>
              </div>
            ))}
          </div>
        </SectionCard>
      )}

      {hasMcpOrToolConflicts && (
        <div className="grid gap-3 lg:grid-cols-2">
          {visibleMcpConflicts.length > 0 && (
            <SectionCard title={`MCP 服务重名（${visibleMcpConflicts.length}）`}>
              <div className="divide-y divide-line">
                {visibleMcpConflicts.map((mc) => {
                  const key = `mcp:${mc.conflictKey}`;
                  const dismissed = isNamedConflictDismissed(snap.governance, key);
                  return (
                    <div
                      key={mc.conflictKey}
                      className={cn(
                        "flex items-center justify-between gap-2 px-4 py-2.5 text-[12px]",
                        dismissed && "opacity-60",
                      )}
                    >
                      <div className="flex min-w-0 flex-wrap items-center gap-2">
                        <span className="font-medium text-fg">{mc.name}</span>
                        <Chip tone={mc.sameTarget ? "ok" : "warn"}>
                          {mc.sameTarget ? "同目标" : "配置不同"}
                        </Chip>
                        <span className="truncate text-[11px] text-fg-3">
                          {mc.sources.join("、")}
                        </span>
                      </div>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => void s.dismissNamedConflict(key, !dismissed)}
                      >
                        {dismissed ? <RotateCcw className="size-3" /> : null}
                        {dismissed ? "恢复" : "忽略"}
                      </Button>
                    </div>
                  );
                })}
              </div>
            </SectionCard>
          )}
          {visibleToolConflicts.length > 0 && (
            <SectionCard title={`Tool 重名（${visibleToolConflicts.length}）`}>
              <div className="divide-y divide-line">
                {visibleToolConflicts.map((tc) => {
                  const key = `tool:${tc.toolName}`;
                  const dismissed = isNamedConflictDismissed(snap.governance, key);
                  return (
                    <div
                      key={tc.toolName}
                      className={cn(
                        "flex items-center justify-between gap-2 px-4 py-2.5 text-[12px]",
                        dismissed && "opacity-60",
                      )}
                    >
                      <div className="flex min-w-0 flex-wrap items-center gap-2">
                        <span className="font-mono font-medium text-fg">{tc.toolName}</span>
                        <span className="truncate text-[11px] text-warn">
                          {tc.sources.join("、")}
                        </span>
                      </div>
                      <Button
                        size="xs"
                        variant="ghost"
                        onClick={() => void s.dismissNamedConflict(key, !dismissed)}
                      >
                        {dismissed ? <RotateCcw className="size-3" /> : null}
                        {dismissed ? "恢复" : "忽略"}
                      </Button>
                    </div>
                  );
                })}
              </div>
            </SectionCard>
          )}
        </div>
      )}

      <DisclosureSection
        title="重复项"
        badge={<Chip>{snap.exactDuplicates.length}</Chip>}
        open={dupOpen}
        onToggle={() => setDupOpen((v) => !v)}
      >
        {snap.exactDuplicates.length === 0 ? (
          <div className="text-[12px] text-fg-3">暂无完全重复条目。</div>
        ) : (
          <div className="divide-y divide-line">
            {snap.exactDuplicates.map((dup) => (
              <div key={`${dup.normalizedName}-${dup.contentHash}`} className="py-2.5 text-[12px]">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-medium text-fg">{dup.normalizedName}</span>
                  <span className="text-[11px] text-ok">已归并 {dup.skillIds.length} 份</span>
                  <span className="text-[11px] text-fg-3">{dup.sources.join("、")}</span>
                </div>
                <div className="mt-1 space-y-0.5 font-mono text-[10.5px] text-fg-3">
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
      </DisclosureSection>

      <DisclosureSection
        title="近似候选"
        badge={<Chip>{visibleSimilar.length}</Chip>}
        open={simOpen}
        onToggle={() => setSimOpen((v) => !v)}
      >
        <div className="space-y-2">
          {visibleSimilar.length === 0 ? (
            <div className="text-[12px] text-fg-3">暂无相似候选。</div>
          ) : (
            <div className="divide-y divide-line">
              {visibleSimilar.map((cand) => {
                const dismissed = snap.governance.dismissedSimilarIds.includes(cand.id);
                return (
                  <div
                    key={cand.id}
                    className={cn(
                      "flex flex-wrap items-center justify-between gap-2 py-2.5 text-[12px]",
                      dismissed && "opacity-60",
                    )}
                  >
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium text-fg">{cand.skillAName}</span>
                      <span className="text-[11px] text-fg-3">({cand.skillASource})</span>
                      <span className="text-fg-3">↔</span>
                      <span className="font-medium text-fg">{cand.skillBName}</span>
                      <span className="text-[11px] text-fg-3">({cand.skillBSource})</span>
                      <span className="text-[11px] text-fg-3">
                        · {Math.round(cand.similarity * 100)}% 相似
                      </span>
                    </div>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => void s.dismissSimilarCandidate(cand.id, !dismissed)}
                    >
                      {dismissed ? <RotateCcw className="size-3" /> : null}
                      {dismissed ? "恢复" : "忽略"}
                    </Button>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </DisclosureSection>

      <DisclosureSection
        title="处理历史"
        badge={<Chip>{snap.governance.resolutions.length}</Chip>}
        open={histOpen}
        onToggle={() => setHistOpen((v) => !v)}
      >
        {snap.governance.resolutions.length === 0 ? (
          <div className="text-[12px] text-fg-3">暂无处理记录。</div>
        ) : (
          <div className="divide-y divide-line">
            {snap.governance.resolutions.map((rec) => (
              <div
                key={rec.conflictKey}
                className="flex flex-wrap items-center gap-2 py-2 text-[12px]"
              >
                <History className="size-3.5 text-fg-3" />
                <span className="font-medium text-fg">{rec.conflictKey}</span>
                <span className="text-[11.5px] text-fg-2">
                  {rec.strategy === "canonical"
                    ? "已选定版本"
                    : rec.strategy === "keep_multiple"
                      ? "保留多版本"
                      : rec.strategy === "dismissed" || rec.strategy === "ignored"
                        ? "已忽略"
                        : rec.strategy}
                </span>
                {rec.stale && <Chip tone="warn">已失效</Chip>}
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
      </DisclosureSection>
    </div>
  );
}
