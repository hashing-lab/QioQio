import * as React from "react";
import { FolderOpen } from "lucide-react";
import { useQio } from "@/store/useQio";
import { Sheet } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { ACCESS_LABEL, agentAccess } from "@/lib/routing";
import { AgentIcon } from "./AgentIcon";

export function AddAgentDialog() {
  const s = useQio();
  const [name, setName] = React.useState("");
  const [kind, setKind] = React.useState<"app" | "cli">("cli");
  const [path, setPath] = React.useState("");
  const [matchBy, setMatchBy] = React.useState("exe");
  const [matchVal, setMatchVal] = React.useState("");
  React.useEffect(() => {
    if (s.addAgentOpen) {
      setName("");
      setPath("");
      setMatchVal("");
    }
  }, [s.addAgentOpen]);
  const valid = name.trim().length > 0 && path.trim().length > 0;
  const submit = () =>
    valid &&
    s.addAgent({
      name: name.trim(),
      kind,
      path: path.trim(),
      match: `${matchBy === "bundle" ? "Bundle ID" : matchBy === "exe" ? "可执行文件" : "参数包含"} = ${matchVal || path.split("/").pop()}`,
    });
  return (
    <Sheet
      open={s.addAgentOpen}
      onOpenChange={s.setAddAgent}
      title="添加自定义 Agent"
      description="用于识别和单独设置策略。不添加也没关系：所有经过 Gateway 的请求都会按规则处理。"
      footer={
        <>
          <Button size="md" onClick={() => s.setAddAgent(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!valid} onClick={submit}>
            添加
          </Button>
        </>
      }
    >
      <form
        className="grid grid-cols-[84px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <label className="text-right text-fg-2">类型</label>
        <Segmented
          className="justify-self-start"
          value={kind}
          onChange={setKind}
          options={[
            { value: "cli", label: "CLI 工具" },
            { value: "app", label: "桌面应用" },
          ]}
        />
        <label className="text-right text-fg-2" htmlFor="ag-name">
          名称
        </label>
        <Input
          id="ag-name"
          autoFocus
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="例如 我的评测脚本"
          className="h-7"
        />
        <label className="text-right text-fg-2" htmlFor="ag-path">
          {kind === "cli" ? "可执行文件" : "应用路径"}
        </label>
        <div className="flex gap-2">
          <Input
            id="ag-path"
            value={path}
            onChange={(e) => setPath(e.target.value)}
            placeholder={kind === "cli" ? "/usr/local/bin/…" : "/Applications/….app"}
            className="h-7 flex-1 font-mono"
          />
          <Button
            size="md"
            type="button"
            onClick={() =>
              setPath(kind === "cli" ? "~/projects/eval/run_agent.py" : "/Applications/Raycast.app")
            }
          >
            <FolderOpen className="size-3.5" /> 选择…
          </Button>
        </div>
        <label className="text-right text-fg-2">识别规则</label>
        <div className="flex gap-2">
          <Select
            value={matchBy}
            onChange={setMatchBy}
            options={[
              { value: "exe", label: "可执行文件名" },
              { value: "bundle", label: "Bundle ID" },
              { value: "args", label: "进程参数包含" },
            ]}
            size="md"
            className="w-[140px]"
          />
          <Input
            value={matchVal}
            onChange={(e) => setMatchVal(e.target.value)}
            placeholder={path ? path.split("/").pop() : "自动"}
            className="h-7 flex-1 font-mono"
          />
        </div>
        <span />
        <p className="text-[11.5px] leading-snug text-fg-3">
          {kind === "cli"
            ? "CLI 通过 Shell 集成注入代理环境变量接入，可单独「绕过 Gateway」。"
            : "应用通过系统代理接入；系统代理不支持按应用绕过。"}
        </p>
      </form>
    </Sheet>
  );
}

export function EditAgentDialog() {
  const s = useQio();
  const a = s.agents.find((x) => x.id === s.editAgentId);
  const [name, setName] = React.useState("");
  React.useEffect(() => setName(a?.name ?? ""), [a?.id]);
  if (!a)
    return (
      <Sheet open={false} onOpenChange={() => s.setEditAgent(null)}>
        {null}
      </Sheet>
    );
  return (
    <Sheet
      open={!!a}
      onOpenChange={(v) => !v && s.setEditAgent(null)}
      title={`编辑 ${a.name}`}
      footer={
        <>
          {a.discovery === "manual" && (
            <Button
              size="md"
              className="mr-auto text-err"
              onClick={() => {
                s.removeAgent(a.id);
                s.setEditAgent(null);
              }}
            >
              移除 Agent
            </Button>
          )}
          <Button size="md" onClick={() => s.setEditAgent(null)}>
            取消
          </Button>
          <Button
            size="md"
            variant="primary"
            onClick={() => {
              s.updateAgent(a.id, { name: name.trim() || a.name });
              s.setEditAgent(null);
              s.toast({ tone: "ok", title: "已保存 Agent" });
            }}
          >
            保存
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[84px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <span />
        <AgentIcon agent={a} size={40} />
        <label className="text-right text-fg-2">显示名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">路径</label>
        <span className="truncate font-mono text-[11.5px] text-fg-2">{a.path}</span>
        <label className="text-right text-fg-2">识别</label>
        <span className="text-fg-2">{a.attributionMethod}</span>
        <label className="text-right text-fg-2">接入方式</label>
        <span className="text-fg-2">{ACCESS_LABEL[agentAccess(a, s.settings)]}</span>
        <label className="text-right text-fg-2">置顶</label>
        <Switch checked={a.pinned} onChange={() => s.togglePin(a.id)} size="sm" label="置顶" />
        <label className="text-right text-fg-2">显示在 Dock</label>
        <Switch
          checked={!a.hiddenFromDock}
          onChange={(v) => s.setHidden(a.id, !v)}
          size="sm"
          label="显示在 Dock"
        />
      </div>
    </Sheet>
  );
}
