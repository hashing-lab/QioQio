import { ago, clock } from "@/lib/format";
import { useQio } from "@/store/useQio";
import { AgentIcon, QioLogo } from "@/components/agents/AgentIcon";
import { Button } from "@/components/ui/button";
import { SectionCard } from "@/components/ui/Primitives";
import { StatusIndicator } from "@/components/ui/StatusIndicator";

export function AgentSourcesView() {
  const s = useQio();
  const snap = s.capabilities;

  const scanLabel = (st: string) => {
    switch (st) {
      case "ok":
        return "正常";
      case "empty":
        return "目录为空";
      case "error":
        return "读取失败";
      default:
        return "未发现";
    }
  };

  return (
    <div className="grid gap-3 md:grid-cols-2">
      {snap.sources.map((src) => (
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
          action={
            <StatusIndicator
              tone={src.detected ? "emerald" : "zinc"}
              label={src.detected ? "已发现" : "未发现"}
            />
          }
        >
          <div className="flex flex-col gap-2.5 p-4 text-[12px]">
            <dl className="grid grid-cols-[68px_1fr] gap-x-2 gap-y-1 text-[11.5px]">
              <dt className="text-fg-3">属性</dt>
              <dd className="text-fg-2">{src.readOnly ? "外部配置只读" : "QioQio 托管"}</dd>
              <dt className="text-fg-3">扫描状态</dt>
              <dd
                className={
                  src.skillScanStatus === "error" || src.mcpScanStatus === "error"
                    ? "text-err"
                    : "text-fg-2"
                }
              >
                Skills {scanLabel(src.skillScanStatus)} · MCP {scanLabel(src.mcpScanStatus)}
              </dd>
              {src.binaryPath && (
                <>
                  <dt className="text-fg-3">可执行文件</dt>
                  <dd className="truncate font-mono text-[11px] text-fg-2">{src.binaryPath}</dd>
                </>
              )}
              <dt className="text-fg-3">配置目录</dt>
              <dd className="truncate font-mono text-[11px] text-fg-2">
                {src.configDir ?? "内置目录"}
              </dd>
              <dt className="text-fg-3">最近扫描</dt>
              <dd className="text-fg-3">
                {clock(src.lastScannedAt)} ({ago(src.lastScannedAt, s.now)})
              </dd>
            </dl>

            {src.notes && <p className="text-[11.5px] text-warn">{src.notes}</p>}

            <div className="flex flex-wrap items-center gap-3 border-t border-line pt-2.5 text-[11.5px] text-fg-2">
              <span>Skills {src.skillCount}</span>
              <span>MCP {src.mcpCount}</span>
              <span>Plugins {src.pluginCount}</span>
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
      ))}
    </div>
  );
}
