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
    description: "字节豆包网页版（仅支持站点注册）",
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
    description: "OpenAI ChatGPT 网页版（仅支持站点注册）",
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
    description: "Anthropic Claude 网页版（仅支持站点注册）",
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
    description: "Google Gemini 网页版（仅支持站点注册）",
    siteUrl: "https://gemini.google.com",
    siteDomains: ["gemini.google.com", "aistudio.google.com"],
    siteAdapterId: "gemini_web",
    protocolCapability: "registration_only",
    alreadyRegistered: false,
  },
];

function webCapBadge(cap?: WebProtocolCapability): string {
  if (cap === "site_adapter_enhanced") return "协议适配（非 PoW 路径）";
  if (cap === "observed_traffic_only") return "流量观测";
  return "仅注册";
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
      description={
        kind === "web"
          ? "按稳定网站身份统一管理 AI Web 应用。默认继承全局策略，绝不因注册而自动放开全域名 MITM。"
          : "选择本机已发现客户端、桌面 .app、或手动指定真实路径，自动识别并避免重复创建。"
      }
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
        <label className="text-right text-fg-2">Agent 类型</label>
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
            <span className="self-start pt-1 text-right text-fg-2">内置网站模板</span>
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
                  <span>{tpl.name}</span>
                  <span className="ml-1 text-[10px] opacity-75">
                    ({webCapBadge(tpl.protocolCapability)})
                  </span>
                </Button>
              ))}
            </div>

            {observedSites.length > 0 && (
              <>
                <span className="self-start pt-1 text-right text-fg-2">已观察流量</span>
                <div className="flex flex-wrap gap-1.5">
                  {observedSites.slice(0, 8).map((site) => (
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
                      <span className="ml-1 text-[10px] opacity-70">
                        {site.requests} 次
                        {(site.browsers ?? []).length ? ` · ${(site.browsers ?? []).join("/")}` : ""}
                        {site.alreadyRegistered ? " · 已添加" : ""}
                      </span>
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
                placeholder="https://chat.deepseek.com 或任意自定义 AI 网站 URL"
                className="h-7 w-full font-mono"
              />
              {touched && !normalizedSiteUrl && (
                <p className="mt-0.5 text-[11px] text-err">请输入 AI 网站 URL 或从模板中选择</p>
              )}
            </div>

            <label className="text-right text-fg-2" htmlFor="ag-web-name">
              显示名称
            </label>
            <Input
              id="ag-web-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="留空则自动识别站点名称或域名"
              className="h-7 w-full"
            />

            {siteDomains.length > 0 && (
              <>
                <span className="text-right text-fg-2">关联域名</span>
                <div className="flex flex-wrap items-center gap-1">
                  {siteDomains.map((d) => (
                    <Chip key={d}>{d}</Chip>
                  ))}
                  {protocolCapability && (
                    <Chip tone={protocolCapability === "site_adapter_enhanced" ? "ok" : "neutral"}>
                      {webCapBadge(protocolCapability)}
                    </Chip>
                  )}
                </div>
              </>
            )}

            <span />
            <p className="text-[11.5px] leading-snug text-fg-3">
              Web Agent 仅按网站身份归因（同网站跨浏览器自动归为一类，同浏览器不同网站分开统计）。默认继承全局路由与 Capability 策略，不会自动开启 MITM 或强制填写底层 API Endpoint。
            </p>
          </>
        ) : (
          <>
            <span className="self-start pt-1 text-right text-fg-2">模板与本机发现</span>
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
                  本机：{ag.name}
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
                  placeholder={
                    kind === "cli" ? "/opt/homebrew/bin/claude 或 ~/..." : "/Applications/Cursor.app"
                  }
                  className="h-7 flex-1 font-mono"
                />
                <Button
                  size="sm"
                  type="button"
                  disabled={picking}
                  onClick={() => void pickFromMacOS()}
                  title={hasTauriRuntime() ? "使用 macOS 文件选择器" : "预览模式下可手动输入路径"}
                >
                  {picking ? "选择中…" : "选择文件…"}
                </Button>
              </div>
              {touched && !path.trim() && (
                <p className="text-[11px] text-err">请填写真实可执行文件路径或 .app 路径</p>
              )}
              {inspect && (
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <Chip tone={inspect.exists ? "ok" : "warn"}>
                    {inspect.exists ? "路径存在" : "未找到文件"}
                  </Chip>
                  {inspect.adapterId && <Chip tone="info">Adapter: {inspect.adapterId}</Chip>}
                  {inspect.alreadyRegistered && (
                    <Chip tone="warn">已存在同身份 Agent（提交将自动复用）</Chip>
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
                placeholder="例如 我的评测脚本"
                className="h-7 w-full"
              />
              {touched && !name.trim() && (
                <p className="mt-0.5 text-[11px] text-err">请输入显示名称</p>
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
                  placeholder="自动识别或选填，例如 com.example.desktop"
                  className="h-7 font-mono"
                />
              </>
            )}

            <span />
            <p className="text-[11.5px] leading-snug text-fg-3">
              {kind === "cli"
                ? "CLI 可通过 Shell 集成或 Console Launch 接入以获得 Authoritative 身份，默认继承全局策略。"
                : "桌面应用默认通过系统代理接入；自动提取 Info.plist Bundle ID 并与已发现应用去重。"}
            </p>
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
  React.useEffect(() => {
    setName(a?.name ?? "");
    setCapPolicy(a?.capabilityPolicy ?? "inherit");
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
        <label className="text-right text-fg-2">显示名称</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className="h-7" />
        <label className="text-right text-fg-2">{a.kind === "web" ? "站点入口" : "路径"}</label>
        <span className="truncate font-mono text-[11.5px] text-fg-2">{a.siteUrl ?? a.path}</span>
        <label className="text-right text-fg-2">识别</label>
        <span className="text-fg-2">{a.attributionMethod}</span>
        <label className="text-right text-fg-2">接入方式</label>
        <span className="text-fg-2">{ACCESS_LABEL[agentAccess(a, s.settings)]}</span>
        <label className="text-right text-fg-2">能力策略</label>
        <Select
          value={capPolicy}
          onChange={setCapPolicy}
          options={[
            { value: "inherit", label: "继承全局 Capability 策略" },
            { value: "enabled", label: "启用 QioQio 能力增强" },
            { value: "disabled", label: "禁用 QioQio 能力增强" },
          ]}
        />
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
