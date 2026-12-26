import { shellIconFocus } from "../ui/ShellIcon";
import type { UseSchedulesAndSettingsResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  ArrowLeft,
  Bot,
  Check,
  Cpu,
  Globe,
  Monitor,
  Palette,
  Puzzle,
  RefreshCw,
  Search,
  Server,
  X,
} from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { useUiPrefs, WEB_THEME_OPTIONS } from "../../hooks/useThemeAndLocale";
import {
  ExtensionsSettingsSection,
  ModelsSettingsSection,
  ModulesSettingsSection,
  SystemDevicesSection,
} from "./SettingsSections";

export type WebSettingsTab = "preferences" | "models" | "extensions" | "modules" | "system";

export interface SettingsViewProps {
  role: DeviceRole | null;
  currentDeviceId: string | null;
  state: UseSchedulesAndSettingsResult;
  compact?: boolean;
  onBack: () => void;
  onCycleLayout: () => void;
}

export function SettingsView({
  role,
  currentDeviceId,
  state,
  compact = false,
  onBack,
  onCycleLayout,
}: SettingsViewProps) {
  const { theme, setTheme, locale, toggleLocale, t } = useUiPrefs();
  const [tab, setTab] = useState<WebSettingsTab>("preferences");
  const [navQuery, setNavQuery] = useState("");
  const brandSelected = theme !== "light" && theme !== "night";
  const brandMode = theme === "light" ? "cream" : theme === "night" ? "midnight" : theme;
  const families = [
    ...WEB_THEME_OPTIONS.filter(opt => opt.id === "light" || opt.id === "night"),
    { id: brandMode, labelEn: "QioQio", labelZh: "QioQio", swatch: WEB_THEME_OPTIONS.find(opt => opt.id === "system")?.swatch },
  ];
  const themeLabelId = useId();
  const navSearch = useRef<HTMLInputElement>(null);

  function clearNavSearch() {
    setNavQuery("");
    navSearch.current?.focus({ preventScroll: true });
  }

  const isAdmin = role === "admin";

  useEffect(() => {
    void state.refreshSettings();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const navItems: Array<{ id: WebSettingsTab; label: string; icon: typeof Palette }> = [
    { id: "preferences", label: compact ? t("Preferences", "偏好设置") : t("General", "通用"), icon: Palette },
    { id: "models", label: t("Models", "模型"), icon: Cpu },
    { id: "extensions", label: t("Extensions", "扩展"), icon: Bot },
    { id: "modules", label: t("Modules", "模块"), icon: Puzzle },
    { id: "system", label: t("System", "系统与设备"), icon: Server },
  ];

  const sectionKeywords: Record<WebSettingsTab, string> = {
    preferences: "general preferences appearance theme language layout 通用 偏好设置 外观 主题 语言 布局",
    models: "models providers 模型 供应商",
    extensions: "extensions integrations agents skills 扩展 集成 智能体 技能",
    modules: "modules plugins 模块 插件",
    system: "system runtime devices environment 系统 运行 设备 环境 自检",
  };
  const search = navQuery.trim().toLowerCase();
  const filteredNav = search
    ? navItems.filter((i) => `${i.label.toLowerCase()} ${sectionKeywords[i.id]}`.includes(search))
    : navItems;
  const navGroups: Array<{ id: string; label: string; tabs: WebSettingsTab[] }> = [
    { id: "preferences", label: t("Preferences", "偏好"), tabs: ["preferences"] },
    { id: "capabilities", label: t("Capabilities", "能力"), tabs: ["models", "extensions", "modules"] },
    { id: "runtime", label: t("Runtime", "运行"), tabs: ["system"] },
  ];

  const preferenceControl = `flex h-8 min-w-0 items-center gap-2 rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-2.5 text-left hover:bg-[var(--qio-hover)] cursor-pointer ${shellIconFocus}`;

  return (
    <div className="flex-1 min-h-0 flex flex-col sm:flex-row bg-[var(--qio-canvas)] text-[var(--qio-text)] overflow-hidden">
      {/* Reused 264px Left Sidebar on Desktop, compact header strip on Mobile */}
      {!compact ? (
        <aside className="w-full max-h-[48dvh] shrink-0 border-b border-[var(--qio-line-subtle)] sm:w-[264px] sm:max-h-none sm:border-b-0 sm:border-r bg-[var(--qio-sidebar)] flex flex-col min-h-0 select-none">
          <div className="h-12 shrink-0 px-3 flex items-center gap-2">
            <button
              type="button"
              onClick={onBack}
              className={`min-h-[34px] min-w-[84px] px-2.5 rounded-[var(--qio-radius-md)] inline-flex items-center gap-1.5 text-[length:var(--qio-font-sm)] font-medium text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)] cursor-pointer transition-colors ${shellIconFocus}`}
            >
              <ArrowLeft className="w-4 h-4" />
              <span>{t("Back", "返回对话")}</span>
            </button>
          </div>
          <div className="shrink-0 px-3 pb-2">
            <div className="h-8 px-2 rounded-[var(--qio-radius-md)] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] flex items-center gap-1.5 focus-within:border-[var(--qio-focus)]">
              <Search className="w-3.5 h-3.5 text-[var(--qio-muted)] shrink-0" />
              <input
                ref={navSearch}
                type="search"
                aria-label={t("Search settings", "搜索设置项")}
                value={navQuery}
                onChange={(e) => setNavQuery(e.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Escape" && navQuery && !event.nativeEvent.isComposing && event.keyCode !== 229) {
                    event.preventDefault();
                    event.stopPropagation();
                    clearNavSearch();
                  }
                }}
                placeholder={t("Search settings…", "搜索设置项…")}
                className="min-w-0 flex-1 bg-transparent text-[length:var(--qio-font-xs)] text-[var(--qio-text)] placeholder:text-[var(--qio-muted)] focus:outline-none [&::-webkit-search-cancel-button]:hidden"
              />
              {navQuery && (
                <button
                  type="button"
                  aria-label={t("Clear search", "清除搜索")}
                  onClick={clearNavSearch}
                  className="h-6 w-6 shrink-0 rounded-[var(--qio-radius-sm)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] hover:text-[var(--qio-text)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
            </div>
          </div>
          <nav aria-label={t("Settings sections", "设置分类")} className="min-h-0 flex-1 overflow-y-auto qio-scrollbar px-2 py-1 space-y-0.5">
            {filteredNav.length === 0 && (
              <p role="status" className="px-2.5 py-2 text-[length:var(--qio-font-xs)] text-[var(--qio-secondary)]">
                {t("No matching settings.", "没有匹配的设置项")}
              </p>
            )}
            {navGroups.map((group) => {
              const items = filteredNav.filter((item) => group.tabs.includes(item.id));
              if (!items.length) return null;
              return (
                <section key={group.id} aria-label={group.label} className="space-y-0.5 pb-1.5">
                  <h2 className="px-2.5 pb-0.5 pt-1 text-[length:var(--qio-font-micro)] font-medium text-[var(--qio-muted)]">
                    {group.label}
                  </h2>
                  {items.map((item) => {
                    const Icon = item.icon;
                    const active = tab === item.id;
                    return (
                      <button
                        key={item.id}
                        type="button"
                        onClick={() => setTab(item.id)}
                        aria-current={active ? "page" : undefined}
                        className={`w-full h-8 px-2.5 rounded-[var(--qio-radius-md)] flex items-center gap-2 text-[length:var(--qio-font-sm)] transition-colors cursor-pointer focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${
                          active
                            ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium"
                            : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)] hover:text-[var(--qio-text)]"
                        }`}
                      >
                        <span aria-hidden="true" className={`h-3.5 w-[3px] shrink-0 rounded-full ${active ? "bg-[var(--qio-accent)]" : "bg-transparent"}`} />
                        <Icon aria-hidden="true" className={`w-4 h-4 shrink-0 ${active ? "text-[var(--qio-accent)]" : "text-[var(--qio-muted)]"}`} />
                        <span className="truncate">{item.label}</span>
                      </button>
                    );
                  })}
                </section>
              );
            })}
          </nav>
        </aside>
      ) : (
        <div className="shrink-0 border-b border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2 space-y-2">
          <div className="flex items-center justify-between">
            <button
              type="button"
              onClick={onBack}
              className="h-8 px-2 rounded-lg inline-flex items-center gap-1 text-xs text-[var(--qio-secondary)] cursor-pointer"
            >
              <ArrowLeft className="w-4 h-4" />
              <span>{t("Back", "返回")}</span>
            </button>
            <span className="text-sm font-semibold">{t("Settings", "设置")}</span>
            <button
              type="button"
              onClick={() => void state.refreshSettings()}
              aria-label={t("Refresh settings", "刷新配置")}
              className="size-8 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] cursor-pointer"
            >
              <RefreshCw className="w-4 h-4" />
            </button>
          </div>
          <nav aria-label={t("Settings sections", "设置分类")} className="flex items-center gap-1 overflow-x-auto qio-scrollbar pb-0.5">
            {navItems.map((item) => (
              <button
                key={item.id}
                type="button"
                onClick={() => setTab(item.id)}
                onFocus={(event) => {
                  const button = event.currentTarget;
                  const strip = button.parentElement;
                  if (!strip || !button.matches(":focus-visible")) return;
                  const bounds = strip.getBoundingClientRect();
                  const itemBounds = button.getBoundingClientRect();
                  const delta = itemBounds.left < bounds.left
                    ? itemBounds.left - bounds.left
                    : Math.max(0, itemBounds.right - bounds.right);
                  if (Math.abs(delta) > 0.5) strip.scrollLeft += delta;
                }}
                aria-current={tab === item.id ? "page" : undefined}
                className={`shrink-0 h-8 px-3 rounded-[var(--qio-radius-md)] text-xs cursor-pointer focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${
                  tab === item.id
                    ? "bg-[var(--qio-selection)] text-[var(--qio-text)] font-medium"
                    : "text-[var(--qio-secondary)]"
                }`}
              >
                {item.label}
              </button>
            ))}
          </nav>
        </div>
      )}

      {/* Main Content */}
      <main className="flex-1 min-w-0 min-h-0 flex flex-col">
        {!compact && (
          <header className="h-12 shrink-0 px-6 border-b border-[var(--qio-line-subtle)] flex items-center justify-between">
            <h1 className="text-[length:var(--qio-font-sm)] font-semibold text-[var(--qio-text)]">
              {navItems.find((n) => n.id === tab)?.label}
            </h1>
            <button
              type="button"
              onClick={() => void state.refreshSettings()}
              title={t("Refresh settings", "刷新配置")}
              className="w-7 h-7 rounded-[var(--qio-radius-md)] inline-flex items-center justify-center text-[var(--qio-secondary)] hover:bg-[var(--qio-action-hover)] cursor-pointer"
            >
              <RefreshCw className="w-3.5 h-3.5" />
            </button>
          </header>
        )}

        <div key={tab} className={`flex-1 min-h-0 overflow-y-auto qio-scrollbar ${compact ? "p-4 sm:p-6" : "px-6 py-6 min-[1050px]:px-10"}`}>
          <div className={compact ? "max-w-[740px] mx-auto" : "max-w-[940px] mx-auto"}>
            {tab === "preferences" && (
              <div className="w-full max-w-[640px] space-y-4 text-[length:var(--qio-font-xs)]">
                <section className="@container space-y-2">
                  <div id={themeLabelId} className="text-[length:var(--qio-font-sm)] font-semibold text-[var(--qio-text)]">
                    {t("Brand Theme", "主题配色")}
                  </div>
                  <div role="group" aria-labelledby={themeLabelId} className={compact ? "grid grid-cols-2 gap-2 sm:grid-cols-3" : "grid grid-cols-1 gap-2 @[18.5rem]:grid-cols-2 @[28rem]:grid-cols-3"}>
                    {families.map((opt) => (
                      <button
                        key={opt.labelEn}
                        type="button"
                        aria-pressed={theme === opt.id}
                        onClick={() => setTheme(opt.id)}
                        className={`min-w-0 overflow-hidden rounded-[var(--qio-radius-lg)] border px-2.5 py-2 text-left flex items-center gap-2 transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--qio-focus)] ${
                          theme === opt.id
                            ? "border-[var(--qio-line-subtle)] bg-[var(--qio-selection)] ring-1 ring-inset ring-[color-mix(in_srgb,var(--qio-accent)_32%,transparent)] font-medium"
                            : "border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] hover:bg-[var(--qio-hover)]"
                        }`}
                      >
                        <span
                          className="size-5 shrink-0 overflow-hidden rounded-full border border-[var(--qio-line)]"
                          style={{ background: opt.swatch }}
                        />
                        <span className="min-w-0 flex-1 break-words">{t(opt.labelEn, opt.labelZh)}</span>
                        <span aria-hidden="true" className="inline-flex h-4 w-4 shrink-0 text-[var(--qio-accent)]">
                          {theme === opt.id && <Check className="h-4 w-4" />}
                        </span>
                      </button>
                    ))}
                  </div>
                  {brandSelected && (
                    <div role="group" aria-label={t("Brand appearance", "品牌外观")} className="inline-flex max-w-full flex-wrap gap-1 rounded-[var(--qio-radius-md)] bg-[var(--qio-sunken)] p-1">
                      {([
                        ["cream", t("Cream", "暖白")],
                        ["midnight", t("Midnight", "午夜")],
                        ["system", t("Follow System", "跟随系统")],
                      ] as const).map(([mode, label]) => (
                        <button key={mode} type="button" aria-pressed={theme === mode} onClick={() => setTheme(mode)}
                          className={`rounded-[var(--qio-radius-md)] px-2 py-1 cursor-pointer ${shellIconFocus} ${theme === mode
                            ? "bg-[var(--qio-surface)] text-[var(--qio-text)] font-medium"
                            : "text-[var(--qio-secondary)] hover:bg-[var(--qio-hover)]"}`}>
                          {label}
                        </button>
                      ))}
                    </div>
                  )}
                </section>

                <section aria-label={t("Interface", "界面")} className="grid w-full max-w-[28rem] grid-cols-[minmax(0,1fr)_minmax(0,10rem)] items-center gap-x-3 gap-y-2 border-t border-[var(--qio-line-subtle)] pt-3">
                  <span className="font-medium text-[var(--qio-text)]">{t("Language", "语言")}</span>
                  <button
                    type="button"
                    onClick={toggleLocale}
                    aria-label={locale === "zh-CN" ? "切换语言至 English" : "Switch language to 简体中文"}
                    className={preferenceControl}
                  >
                    <Globe aria-hidden="true" className="size-3.5 shrink-0 text-[var(--qio-secondary)]" />
                    <span className="min-w-0 truncate">{locale === "zh-CN" ? "简体中文" : "English"}</span>
                  </button>
                  <span className="font-medium text-[var(--qio-text)]">{t("Layout", "布局")}</span>
                  <button
                    type="button"
                    onClick={onCycleLayout}
                    aria-label={t("Toggle Desktop / Mobile View", "切换桌面 / 移动视图")}
                    className={preferenceControl}
                  >
                    <Monitor aria-hidden="true" className="size-3.5 shrink-0 text-[var(--qio-secondary)]" />
                    <span className="min-w-0 truncate">{t("Switch view", "切换视图")}</span>
                  </button>
                </section>
              </div>
            )}
            {tab === "models" && <ModelsSettingsSection state={state} />}
            {tab === "extensions" && <ExtensionsSettingsSection state={state} />}
            {tab === "modules" && <ModulesSettingsSection state={state} isAdmin={isAdmin} />}
            {tab === "system" && (
              <SystemDevicesSection
                state={state}
                isAdmin={isAdmin}
                currentDeviceId={currentDeviceId}
              />
            )}
          </div>
        </div>
      </main>
    </div>
  );
}
