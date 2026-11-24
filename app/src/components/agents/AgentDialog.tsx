import * as React from "react";
import { useQio } from "@/store/useQio";
import { Sheet } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { ACCESS_LABEL, agentAccess } from "@/lib/routing";
import { AgentIcon } from "./AgentIcon";

const AGENT_TEMPLATES: {
  label: string;
  kind: "app" | "cli";
  name: string;
  path: string;
  matchBy: "exe" | "bundle" | "args";
  matchVal: string;
  bundleId?: string;
}[] = [
  { label: "Claude Code", kind: "cli", name: "Claude Code", path: "/opt/homebrew/bin/claude", matchBy: "exe", matchVal: "claude" },
  { label: "Pi CLI", kind: "cli", name: "Pi", path: "~/.bun/bin/pi", matchBy: "exe", matchVal: "pi" },
  { label: "Codex CLI", kind: "cli", name: "Codex", path: "/opt/homebrew/bin/codex", matchBy: "exe", matchVal: "codex" },
  { label: "Cursor", kind: "app", name: "Cursor", path: "/Applications/Cursor.app", matchBy: "bundle", matchVal: "com.todesktop.230313mzl4w4u92", bundleId: "com.todesktop.230313mzl4w4u92" },
];

export function AddAgentDialog() {
  const s = useQio();
  const [name, setName] = React.useState("");
  const [kind, setKind] = React.useState<"app" | "cli">("cli");
  const [path, setPath] = React.useState("");
  const [matchBy, setMatchBy] = React.useState("exe");
  const [matchVal, setMatchVal] = React.useState("");
  const [bundleId, setBundleId] = React.useState("");
  const [touched, setTouched] = React.useState(false);

  React.useEffect(() => {
    if (s.addAgentOpen) {
      setName("");
      setPath("");
      setMatchVal("");
      setBundleId("");
      setTouched(false);
    }
  }, [s.addAgentOpen]);

  const valid = name.trim().length > 0 && path.trim().length > 0;
  const submit = () => {
    setTouched(true);
    if (!valid) return;
    const effectiveBundle =
      bundleId.trim() || (matchBy === "bundle" ? matchVal.trim() : "") || undefined;
    s.addAgent({
      name: name.trim(),
      kind,
      path: path.trim(),
      bundleId: effectiveBundle,
      match: `${matchBy === "bundle" ? "Bundle ID" : matchBy === "exe" ? "可执行文件" : "参数包含"} = ${matchVal.trim() || path.split("/").pop()}`,
    });
  };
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
        <span className="text-right text-fg-2">常见模板</span>
        <div className="flex flex-wrap gap-1.5">
          {AGENT_TEMPLATES.map((tpl) => (
            <Button
              key={tpl.label}
              size="xs"
              type="button"
              onClick={() => {
                setKind(tpl.kind);
                setName(tpl.name);
                setPath(tpl.path);
                setMatchBy(tpl.matchBy);
                setMatchVal(tpl.matchVal);
                setBundleId(tpl.bundleId ?? "");
              }}
            >
              {tpl.label}
            </Button>
          ))}
        </div>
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
        <div>
          <Input
            id="ag-name"
            autoFocus
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              setTouched(true);
            }}
            placeholder="例如 我的评测脚本"
            className="h-7 w-full"
          />
          {touched && !name.trim() && (
            <p className="mt-0.5 text-[11px] text-err">请输入显示名称</p>
          )}
        </div>
        <label className="text-right text-fg-2" htmlFor="ag-path">
          {kind === "cli" ? "可执行文件" : "应用路径"}
        </label>
        <div>
          <Input
            id="ag-path"
            value={path}
            onChange={(e) => {
              setPath(e.target.value);
              setTouched(true);
            }}
            placeholder={kind === "cli" ? "/opt/homebrew/bin/claude 或 ~/..." : "/Applications/Cursor.app"}
            className="h-7 w-full font-mono"
          />
          {touched && !path.trim() && (
            <p className="mt-0.5 text-[11px] text-err">请填写真实可执行文件路径或 .app 路径</p>
          )}
        </div>
        {kind === "app" && (
          <>
            <label className="text-right text-fg-2" htmlFor="ag-bundle">
              Bundle ID
            </label>
            <Input
              id="ag-bundle"
              value={bundleId}
              onChange={(e) => setBundleId(e.target.value)}
              placeholder="可选，例如 com.example.desktop"
              className="h-7 font-mono"
            />
          </>
        )}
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
                if (window.confirm(`确认移除自定义 Agent「${a.name}」？`)) {
                  s.removeAgent(a.id);
                  s.setEditAgent(null);
                }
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
