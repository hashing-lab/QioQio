import { ArrowRight, Bot, Lock, RefreshCw } from "lucide-react";
import { useQio } from "@/store/useQio";
import { ago, clock } from "@/lib/format";
import { AgentIcon, QioLogo } from "@/components/agents/AgentIcon";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/controls";
import { SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function AgentSourcesView() {
  const s = useQio();
  const snap = s.capabilities;

  const scanLabel = (st: string) => {
    switch (st) {
      case "ok":
        return { label: "扫描成功", tone: "ok" as const };
      case "empty":
        return { label: "目录为空", tone: "neutral" as const };
      case "error":
        return { label: "读取失败", tone: "err" as const };
      default:
        return { label: "未发现", tone: "neutral" as const };
    }
  };

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-line bg-surface px-4 py-3 text-[12px]">
        <div>
          <div className="font-medium text-fg">
            本机 Agent 能力发现源（Claude Code / Pi / Codex / QioQio）
          </div>
          <div className="mt-0.5 text-fg-3">
            即使从 macOS launchd GUI 启动（精简 PATH），扫描器仍会查找 `/opt/homebrew/bin`、`~/.bun/bin`、`~/.cargo/bin` 与用户家目录配置。
          </div>
        </div>
        <div className="flex items-center gap-2">
          <Button
            size="sm"
            variant="primary"
            disabled={s.capabilitiesScanning}
            onClick={() => void s.scanCapabilities()}
          >
            <RefreshCw className={`size-3 ${s.capabilitiesScanning ? "animate-spin" : ""}`} />{" "}
            手动重新扫描
          </Button>
          <Button size="sm" onClick={() => s.setPage("agents")}>
            前往 Agents <ArrowRight className="size-3" />
          </Button>
        </div>
      </div>

      <div className="grid gap-3 md:grid-cols-2">
        {snap.sources.map((src) => {
          const skMeta = scanLabel(src.skillScanStatus);
          const mcpMeta = scanLabel(src.mcpScanStatus);
          return (
            <SectionCard
              key={src.id}
              title={
                <>
                  {src.id === "qioqio" ? (
                    <QioLogo size={20} className="rounded" />
                  ) : (
                    <AgentIcon agent={{ id: src.id, name: src.label, kind: "cli" }} size={20} />
                  )}
                  <span className="truncate">{src.label}</span>
                </>
              }
              subtitle={src.configDir ?? "QioQio 内置能力目录"}
              action={
                <StatusIndicator
                  tone={src.detected ? "emerald" : "zinc"}
                  label={src.detected ? "已发现" : "未发现"}
                />
              }
            >
              <div className="flex flex-col gap-2.5 p-4 text-[12px]">
                <div className="flex flex-wrap items-center gap-1.5">
                  {src.readOnly ? (
                    <Chip>
                      <Lock className="mr-1 inline size-2.5" /> 外部配置只读
                    </Chip>
                  ) : (
                    <Chip tone="ok">可写托管宿主</Chip>
                  )}
                  <Chip tone={skMeta.tone}>Skills 扫描: {skMeta.label}</Chip>
                  <Chip tone={mcpMeta.tone}>MCP 扫描: {mcpMeta.label}</Chip>
                </div>

                <div className="space-y-1 rounded-lg border border-line bg-black/[0.02] px-3 py-2 font-mono text-[11px] text-fg-2 dark:bg-white/[0.03]">
                  <div className="truncate">
                    <Bot className="mr-1.5 inline size-3 text-fg-3" />
                    二进制：{src.binaryPath ?? "未发现可执行文件"}
                  </div>
                  <div className="truncate">配置目录：{src.configDir ?? "—"}</div>
                  <div>
                    扫描时间：{clock(src.lastScannedAt)} ({ago(src.lastScannedAt, s.now)})
                  </div>
                </div>

                {src.notes && <p className="text-[11.5px] text-fg-3">{src.notes}</p>}

                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <Chip>Skills {src.skillCount}</Chip>
                  <Chip>MCP {src.mcpCount}</Chip>
                  <Chip>Plugins {src.pluginCount}</Chip>
                  <div className="ml-auto flex items-center gap-1.5">
                    <Button
                      size="xs"
                      onClick={() => {
                        s.setFocusCapabilityAgent(src.id);
                        s.setCapabilitiesTab("skills");
                      }}
                    >
                      查看 Skills
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => s.setCapabilitiesTab("mcp")}
                    >
                      查看 MCP
                    </Button>
                  </div>
                </div>
              </div>
            </SectionCard>
          );
        })}
      </div>
    </div>
  );
}
