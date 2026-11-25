import * as React from "react";
import { useQio } from "@/store/useQio";
import { Sheet } from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Chip, Input, Segmented, Select, Switch } from "@/components/ui/controls";
import { ACCESS_LABEL, agentAccess } from "@/lib/routing";
import { api } from "@/lib/api/client";
import { hasTauriRuntime, pickAgentPathFromHost } from "@/lib/api/bridge";
import type {
  AgentTemplateRecord,
  ObservedSiteCandidate,
  PathInspectResult,
  WebProtocolCapability,
} from "@/lib/api/schema";
import { DisclosureSection } from "@/components/ui/Primitives";
import { AgentIcon } from "./AgentIcon";

const FALLBACK_TEMPLATES: AgentTemplateRecord[] = [
  {
    id: "claude",
    name: "Claude Code",
    kind: "cli",
    description: "Anthropic Claude Code CLI",
    defaultPath: "/opt/homebrew/bin/claude",
    alreadyRegistered: false,
  },
  {
    id: "codex",
    name: "Codex CLI",
    kind: "cli",
    description: "OpenAI Codex CLI",
    defaultPath: "/opt/homebrew/bin/codex",
    alreadyRegistered: false,
  },
  {
    id: "pi",
    name: "Pi CLI",
    kind: "cli",
    description: "Pi Coding CLI",
    defaultPath: "~/.bun/bin/pi",
    alreadyRegistered: false,
  },
  {
    id: "cursor",
    name: "Cursor",
    kind: "app",
    description: "Cursor Desktop IDE",
    defaultPath: "/Applications/Cursor.app",
    bundleId: "com.todesktop.230313mzl4w4u92",
    alreadyRegistered: false,
  },
  {
    id: "deepseek-web",
    name: "DeepSeek Web",
    kind: "web",
    description: "DeepSeek 网页版",
    siteUrl: "https://chat.deepseek.com",
    siteDomains: ["chat.deepseek.com", "api.deepseek.com"],
    siteAdapterId: "deepseek_web",
    protocolCapability: "site_adapter_enhanced",
    alreadyRegistered: false,
  },
  {
    id: "doubao-web",
    name: "豆包 Web",
    kind: "web",
    description: "豆包网页版",
    siteUrl: "https://www.doubao.com",
    siteDomains: ["www.doubao.com", "doubao.com", "ark.cn-beijing.volces.com"],
    siteAdapterId: "doubao_web",
    protocolCapability: "registration_only",
    alreadyRegistered: false,
  },
  {
    id: "chatgpt-web",
    name: "ChatGPT Web",
    kind: "web",
    description: "ChatGPT 网页版",
    siteUrl: "https://chatgpt.com",
    siteDomains: ["chatgpt.com", "chat.openai.com", "ab.chatgpt.com"],
    siteAdapterId: "chatgpt_web",
    protocolCapability: "registration_only",
    alreadyRegistered: false,
  },
  {
    id: "claude-web",
    name: "Claude Web",
    kind: "web",
    description: "Claude 网页版",
    siteUrl: "https://claude.ai",
    siteDomains: ["claude.ai"],
    siteAdapterId: "claude_web",
    protocolCapability: "registration_only",
    alreadyRegistered: false,
  },
  {
    id: "gemini-web",
    name: "Gemini Web",
    kind: "web",
    description: "Gemini 网页版",
    siteUrl: "https://gemini.google.com",
    siteDomains: ["gemini.google.com", "aistudio.google.com"],
    siteAdapterId: "gemini_web",
    protocolCapability: "registration_only",
    alreadyRegistered: false,
  },
];

function webCapBadge(cap?: WebProtocolCapability): string {
  if (cap === "site_adapter_enhanced") return "协议增强";
  if (cap === "observed_traffic_only") return "流量观察";
  return "仅站点注册";
}

export function AddAgentDialog() {
  const s = useQio();
  const [kind, setKind] = React.useState<"cli" | "app" | "web">("cli");
  const [name, setName] = React.useState("");
  const [path, setPath] = React.useState("");
  const [bundleId, setBundleId] = React.useState("");
  const [siteUrl, setSiteUrl] = React.useState("");
  const [siteDomains, setSiteDomains] = React.useState<string[]>([]);
  const [faviconUrl, setFaviconUrl] = React.useState<string | undefined>(undefined);
  const [siteAdapterId, setSiteAdapterId] = React.useState<string | undefined>(undefined);
  const [protocolCapability, setProtocolCapability] = React.useState<
    WebProtocolCapability | undefined
  >(undefined);
  const [templateId, setTemplateId] = React.useState<string | undefined>(undefined);
  const [templates, setTemplates] = React.useState<AgentTemplateRecord[]>(FALLBACK_TEMPLATES);
  const [observedSites, setObservedSites] = React.useState<ObservedSiteCandidate[]>([]);
  const [inspect, setInspect] = React.useState<PathInspectResult | null>(null);
  const [picking, setPicking] = React.useState(false);
  const [touched, setTouched] = React.useState(false);
  const [advOpen, setAdvOpen] = React.useState(false);

  React.useEffect(() => {
    if (!s.addAgentOpen) return;
    setName("");
    setPath("");
    setBundleId("");
    setSiteUrl("");
    setSiteDomains([]);
    setFaviconUrl(undefined);
    setSiteAdapterId(undefined);
    setProtocolCapability(undefined);
    setTemplateId(undefined);
    setInspect(null);
    setTouched(false);
    setAdvOpen(false);
    if (s.connection === "open") {
      let alive = true;
      void api
        .agentTemplates()
        .then((res) => {
          if (alive && Array.isArray(res.templates) && res.templates.length > 0) {
            setTemplates(res.templates);
          }
        })
        .catch(() => undefined);
      void api
        .observedSites()
        .then((res) => {
          if (alive && Array.isArray(res.sites)) {
            setObservedSites(
              res.sites.map((site) => ({
                ...site,
                siteDomains: Array.isArray(site.siteDomains) ? site.siteDomains : [],
                browsers: Array.isArray(site.browsers) ? site.browsers : [],
              })),
            );
          }
        })
        .catch(() => undefined);
      return () => {
        alive = false;
      };
    }
  }, [s.addAgentOpen, s.connection]);

  const runInspectPath = React.useCallback(
    async (raw: string, preferKind?: "cli" | "app") => {
      const trimmed = raw.trim();
      if (!trimmed || s.connection !== "open") {
        setInspect(null);
        return;
      }
      try {
        const res = await api.inspectAgentPath(trimmed);
        setInspect(res);
        if (res.kind === "app" || res.kind === "cli") {
          setKind(res.kind);
        } else if (preferKind) {
          setKind(preferKind);
        }
        if (res.name && !name.trim()) setName(res.name);
        if (res.bundleId && !bundleId.trim()) setBundleId(res.bundleId);
      } catch {
        setInspect(null);
      }
    },
    [s.connection, name, bundleId],
  );

  const pickFromMacOS = async () => {
    if (kind === "web") return;
    setPicking(true);
    try {
      const picked = await pickAgentPathFromHost(kind);
      if (picked.error) {
        s.toast({ tone: "info", title: "文件选择提示", detail: picked.error });
        return;
      }
      if (picked.cancelled || !picked.path) return;
      setPath(picked.path);
      if (picked.kind === "app" || picked.kind === "cli") setKind(picked.kind);
      if (picked.name && !name.trim()) setName(picked.name);
      if (picked.bundleId) setBundleId(picked.bundleId);
      await runInspectPath(picked.path, picked.kind);
    } finally {
      setPicking(false);
    }
  };

  const normalizedSiteUrl = siteUrl.trim();
  const valid =
    kind === "web"
      ? normalizedSiteUrl.length > 0
      : name.trim().length > 0 && path.trim().length > 0;

  const submit = () => {
    setTouched(true);
    if (!valid) return;
    if (kind === "web") {
      const fallbackHost = normalizedSiteUrl
        .replace(/^https?:\/\//i, "")
        .split(/[/?#]/)[0];
      s.addAgent({
        kind: "web",
        name: name.trim() || fallbackHost,
        path: normalizedSiteUrl,
        siteUrl: normalizedSiteUrl,
        siteDomains,
        faviconUrl,
        siteAdapterId,
        protocolCapability,
        mitmAuthorized: false,
        capabilityPolicy: "inherit",
        templateId,
      });
      return;
    }
    s.addAgent({
      name: name.trim(),
      kind,
      path: inspect?.normalizedPath || path.trim(),
      bundleId: bundleId.trim() || inspect?.bundleId || undefined,
      match:
        bundleId.trim() || inspect?.bundleId
          ? `Bundle ID = ${bundleId.trim() || inspect?.bundleId}`
          : `可执行文件 = ${path.split("/").pop()}`,
    });
  };

  const activeTemplates = templates.filter((t) =>
    kind === "web" ? t.kind === "web" : t.kind === "cli" || t.kind === "app",
  );
  const localDiscovered = s.agents.filter(
    (a) => a.kind === kind && a.discovery !== "manual" && a.kind !== "web",
  );

  return (
    <Sheet
      open={s.addAgentOpen}
      onOpenChange={s.setAddAgent}
      title="添加 Agent"
      footer={
        <>
          <Button size="md" onClick={() => s.setAddAgent(false)}>
            取消
          </Button>
          <Button size="md" variant="primary" disabled={!valid} onClick={submit}>
            {kind === "web" ? "添加 Web Agent" : "添加"}
          </Button>
        </>
      }
    >
      <form
        className="grid grid-cols-[90px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <label className="text-right text-fg-2">类型</label>
        <Segmented
          className="justify-self-start"
          value={kind}
          onChange={(v) => {
            setKind(v as typeof kind);
            setTouched(false);
          }}
          options={[
            { value: "cli", label: "CLI 工具" },
            { value: "app", label: "桌面应用" },
            { value: "web", label: "Web 网站" },
          ]}
        />

        {kind === "web" ? (
          <>
            <span className="self-start pt-1 text-right text-fg-2">常用站点</span>
            <div className="flex flex-wrap gap-1.5">
              {activeTemplates.map((tpl) => (
                <Button
                  key={tpl.id}
                  size="xs"
                  type="button"
                  variant={templateId === tpl.id ? "primary" : undefined}
                  onClick={() => {
                    setTemplateId(tpl.id);
                    setName(tpl.name);
                    setSiteUrl(tpl.siteUrl ?? "");
                    setSiteDomains(tpl.siteDomains ?? []);
                    setFaviconUrl(tpl.faviconUrl);
                    setSiteAdapterId(tpl.siteAdapterId);
                    setProtocolCapability(tpl.protocolCapability);
                    setTouched(true);
                  }}
                >
                  {tpl.name}
                </Button>
              ))}
            </div>

            {observedSites.length > 0 && (
              <>
                <span className="self-start pt-1 text-right text-fg-2">最近访问</span>
                <div className="flex flex-wrap gap-1.5">
                  {observedSites.slice(0, 6).map((site) => (
                    <Button
                      key={site.canonicalHost}
                      size="xs"
                      type="button"
                      onClick={() => {
                        setTemplateId(undefined);
                        setName(site.name);
                        setSiteUrl(site.siteUrl);
                        setSiteDomains(site.siteDomains ?? []);
                        setFaviconUrl(site.faviconUrl);
                        setSiteAdapterId(site.siteAdapterId);
                        setProtocolCapability(site.protocolCapability);
                        setTouched(true);
                      }}
                    >
                      <span>{site.name}</span>
                      {site.alreadyRegistered && <span className="ml-1 text-[10px] opacity-70">已添加</span>}
                    </Button>
                  ))}
                </div>
              </>
            )}

            <label className="text-right text-fg-2" htmlFor="ag-site-url">
              网站 URL
            </label>
            <div>
              <Input
                id="ag-site-url"
                autoFocus
                value={siteUrl}
                onChange={(e) => {
                  setSiteUrl(e.target.value);
                  setTemplateId(undefined);
                  setSiteAdapterId(undefined);
                  setProtocolCapability(undefined);
                  setTouched(true);
                }}
                placeholder="https://chat.deepseek.com"
                className="h-7 w-full font-mono"
              />
              {touched && !normalizedSiteUrl && (
                <p className="mt-0.5 text-[11px] text-err">请输入网站 URL</p>
              )}
            </div>

            <label className="text-right text-fg-2" htmlFor="ag-web-name">
              名称
            </label>
            <Input
              id="ag-web-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="留空自动识别"
              className="h-7 w-full"
            />

            {siteDomains.length > 0 && (
              <>
                <span className="text-right text-fg-2">关联域名</span>
                <div className="flex flex-wrap items-center gap-1.5 text-[11.5px] text-fg-2">
                  <span className="font-mono">{siteDomains.join("、")}</span>
                  {protocolCapability && (
                    <span className="text-fg-3">({webCapBadge(protocolCapability)})</span>
                  )}
                </div>
              </>
            )}

            <span />
            <p className="text-[11px] leading-snug text-fg-3">
              添加网站后默认仅做记录，如需解析请求内容请在详情中开启授权。
            </p>
          </>
        ) : (
          <>
            <span className="self-start pt-1 text-right text-fg-2">模板 / 本机</span>
            <div className="flex flex-wrap gap-1.5">
              {activeTemplates.map((tpl) => (
                <Button
                  key={tpl.id}
                  size="xs"
                  type="button"
                  onClick={() => {
                    const tplKind = tpl.kind === "app" ? "app" : "cli";
                    setKind(tplKind);
                    setName(tpl.name);
                    setPath(tpl.defaultPath ?? "");
                    setBundleId(tpl.bundleId ?? "");
                    if (tpl.defaultPath) void runInspectPath(tpl.defaultPath, tplKind);
                  }}
                >
                  {tpl.name}
                  {tpl.alreadyRegistered ? " ✓" : ""}
                </Button>
              ))}
              {localDiscovered.slice(0, 4).map((ag) => (
                <Button
                  key={ag.id}
                  size="xs"
                  type="button"
                  onClick={() => {
                    setName(ag.name);
                    setPath(ag.path);
                    setBundleId(ag.bundleId ?? "");
                    void runInspectPath(ag.path, kind);
                  }}
                >
                  {ag.name}
                </Button>
              ))}
            </div>

            <label className="text-right text-fg-2" htmlFor="ag-path">
              {kind === "cli" ? "可执行文件" : "应用路径"}
            </label>
            <div className="flex flex-col gap-1">
              <div className="flex gap-1.5">
                <Input
                  id="ag-path"
                  value={path}
                  onChange={(e) => {
                    setPath(e.target.value);
                    setTouched(true);
                  }}
                  onBlur={() => void runInspectPath(path, kind)}
                  placeholder={kind === "cli" ? "/opt/homebrew/bin/claude" : "/Applications/Cursor.app"}
                  className="h-7 flex-1 font-mono"
                />
                <Button
                  size="sm"
                  type="button"
                  disabled={picking}
                  onClick={() => void pickFromMacOS()}
                  title={hasTauriRuntime() ? "选择文件" : undefined}
                >
                  {picking ? "选择中…" : "选择…"}
                </Button>
              </div>
              {touched && !path.trim() && (
                <p className="text-[11px] text-err">请填写路径</p>
              )}
              {inspect && (!inspect.exists || inspect.alreadyRegistered) && (
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  {!inspect.exists && <Chip tone="warn">未找到文件</Chip>}
                  {inspect.alreadyRegistered && (
                    <Chip tone="warn">已存在同身份 Agent（保存将复用）</Chip>
                  )}
                </div>
              )}
            </div>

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
                placeholder="Agent 显示名称"
                className="h-7 w-full"
              />
              {touched && !name.trim() && (
                <p className="mt-0.5 text-[11px] text-err">请输入名称</p>
              )}
            </div>

            {kind === "app" && (
              <div className="col-span-2 pt-1">
                <DisclosureSection
                  variant="plain"
                  title="高级选项"
                  open={advOpen}
                  onToggle={() => setAdvOpen((v) => !v)}
                >
                  <div className="grid grid-cols-[78px_1fr] items-center gap-3 pt-1">
                    <label className="text-right text-fg-2" htmlFor="ag-bundle">
                      Bundle ID
                    </label>
                    <Input
                      id="ag-bundle"
                      value={bundleId}
                      onChange={(e) => setBundleId(e.target.value)}
                      placeholder="自动识别或选填"
                      className="h-7 font-mono"
                    />
                  </div>
                </DisclosureSection>
              </div>
            )}
          </>
        )}
      </form>
    </Sheet>
  );
}

export function EditAgentDialog() {
  const s = useQio();
  const a = s.agents.find((x) => x.id === s.editAgentId);
  const [name, setName] = React.useState("");
  const [capPolicy, setCapPolicy] = React.useState("inherit");
  const [metaOpen, setMetaOpen] = React.useState(false);
  React.useEffect(() => {
    setName(a?.name ?? "");
    setCapPolicy(a?.capabilityPolicy ?? "inherit");
    setMetaOpen(false);
  }, [a?.id, a?.name, a?.capabilityPolicy]);
  if (!a)
    return (
      <Sheet open={false} onOpenChange={() => s.setEditAgent(null)}>
        {null}
      </Sheet>
    );
  const canRemove = a.discovery === "manual" || a.kind === "web" || a.configSource === "manual";
  return (
    <Sheet
      open={!!a}
      onOpenChange={(v) => !v && s.setEditAgent(null)}
      title={`编辑 ${a.name}`}
      footer={
        <>
          {canRemove && (
            <Button
              size="md"
              className="mr-auto text-err"
              onClick={() => {
                if (window.confirm(`确认移除 Agent「${a.name}」？`)) {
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
              s.updateAgent(a.id, {
                name: name.trim() || a.name,
                capabilityPolicy: capPolicy,
              });
              s.setEditAgent(null);
            }}
          >
            保存
          </Button>
        </>
      }
    >
      <div className="grid grid-cols-[90px_1fr] items-center gap-x-3 gap-y-3 px-5 py-3 text-[12.5px]">
        <span />
        <AgentIcon agent={a} size={40} />
        <label className="text-right text-fg-2">名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">能力策略</label>
        <Select
          value={capPolicy}
          onChange={setCapPolicy}
          options={[
            { value: "inherit", label: "继承全局" },
            { value: "enabled", label: "允许" },
            { value: "disabled", label: "禁用" },
          ]}
        />
        <label className="text-right text-fg-2">置顶</label>
        <Switch checked={a.pinned} onChange={() => s.togglePin(a.id)} size="sm" label="置顶" />
        <label className="text-right text-fg-2">在列表显示</label>
        <Switch
          checked={!a.hiddenFromDock}
          onChange={(v) => s.setHidden(a.id, !v)}
          size="sm"
          label="在列表显示"
        />
        <div className="col-span-2 pt-1">
          <DisclosureSection
            variant="plain"
            title="技术详情"
            open={metaOpen}
            onToggle={() => setMetaOpen((v) => !v)}
          >
            <dl className="grid grid-cols-[78px_1fr] gap-x-3 gap-y-2 pt-1 text-[12px]">
              <dt className="text-right text-fg-3">{a.kind === "web" ? "站点入口" : "路径"}</dt>
              <dd className="truncate font-mono text-[11px] text-fg-2">{a.siteUrl ?? a.path}</dd>
              <dt className="text-right text-fg-3">识别方式</dt>
              <dd className="text-fg-2">{a.attributionMethod}</dd>
              <dt className="text-right text-fg-3">接入方式</dt>
              <dd className="text-fg-2">{ACCESS_LABEL[agentAccess(a, s.settings)]}</dd>
            </dl>
          </DisclosureSection>
        </div>
      </div>
    </Sheet>
  );
}
