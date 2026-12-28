use std::collections::BTreeSet;
use std::path::Path;

use qioqio_core::ReasoningEffort;
use qioqio_profiles::{ProfileConfig, UserAuxConfig};

use crate::auth::scanner::{ScannerEnv, scan_host_credentials};
use crate::auth::store::{load_credentials, resolve_external_ref};
use crate::auth::{AuthKind, BUILTIN_PROVIDERS, canonical_provider_name, mask_secret};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::palette::{PaletteAction, PaletteItem, PaletteMode, PaletteSection};
use crate::interactive::rewind::RewindTurnNode;
use crate::interactive::session_ops::SessionSummary;
use crate::interactive::settings::{
    KvCacheImpact, SETTINGS_CATALOG, SettingScope, SettingsSection, current_setting_value,
    effort_label,
};
use crate::interactive::slash::SLASH_COMMANDS;

fn slash_zh_keywords(name: &str) -> (&'static str, Vec<&'static str>) {
    match name {
        "/rewind" => ("时间机器回退 / 撤销", vec!["回退", "撤销", "时间机器", "rewind", "undo"]),
        "/hud" => ("多 Agent 态势 HUD 开关", vec!["态势", "泳道", "hud", "swarm"]),
        "/new" => ("开启新会话", vec!["新会话", "新建", "new"]),
        "/resume" => ("恢复历史会话", vec!["恢复", "历史会话", "resume"]),
        "/copy" => ("复制代码块或回复 (OSC 52)", vec!["复制", "剪贴板", "copy", "osc52"]),
        "/settings" | "/config" => ("设置与热插拔控制台", vec!["设置", "配置", "热插拔", "settings", "config"]),
        "/plugins" => ("插件开关 (M01-M12)", vec!["插件", "模块", "plugins", "m01", "m12"]),
        "/model" => ("切换模型与推理档位", vec!["模型", "model", "effort"]),
        "/provider" => ("切换模型厂商", vec!["厂商", "提供商", "provider"]),
        "/effort" => ("设置推理深度", vec!["推理", "思考", "effort"]),
        "/lang" => ("切换中英文语言", vec!["语言", "中文", "英文", "language"]),
        "/doctor" => ("环境与沙箱诊断自检", vec!["诊断", "体检", "自检", "doctor"]),
        "/status" => ("查看会话与配置状态", vec!["状态", "status"]),
        "/context" => ("上下文窗口与 Token 分布透视", vec!["上下文", "预算", "分布", "token", "context", "window"]),
        "/setup" => ("新手引导与凭据配置", vec!["向导", "初始化", "setup"]),
        "/login" => ("登录与保存 API Key", vec!["登录", "密钥", "login"]),
        "/logout" => ("注销并移除凭据", vec!["注销", "退出登录", "logout"]),
        "/distill" => ("技能蒸馏 SKILL.md", vec!["蒸馏", "技能", "distill"]),
        "/compact" => ("上下文压缩", vec!["压缩", "compact"]),
        "/tree" => ("事件树谱系", vec!["事件树", "分支", "tree"]),
        "/bb" => ("查看状态黑板", vec!["黑板", "blackboard"]),
        "/bb write" => ("写入状态黑板", vec!["黑板", "写入", "blackboard"]),
        "/history" => ("全文检索历史对话 (FTS5)", vec!["历史", "检索", "搜索", "history", "fts5"]),
        "/seed" => ("导入鉴权流量种子 (.har / curl)", vec!["鉴权", "种子", "抓包", "seed", "har", "curl"]),
        "/plan" => ("切换只读规划模式 (Plan Mode)", vec!["规划", "只读", "方案", "plan"]),
        "/approve" => ("批准规划方案并放开写执行", vec!["批准", "放行", "approve", "plan"]),
        "/focus" => ("切换 Swarm HUD 观察视角", vec!["聚焦", "视角", "泳道", "focus", "hud"]),
        "/kill" => ("中止卡死的子代理分支", vec!["中止", "终止", "杀掉", "kill", "agent"]),
        "/team" => ("切换多 Agent 编队预设", vec!["编队", "团队", "预设", "team", "squad", "wolfpack"]),
        "/retest" => ("重新触发验证复测", vec!["复测", "重测", "验证", "retest", "verify"]),
        "/graph" => ("查看多 Agent 执行拓扑图", vec!["拓扑", "图谱", "graph", "swarm"]),
        "/detach" => ("分离会话至后台复用器运行", vec!["分离", "后台", "复用器", "detach", "mux", "tmux"]),
        "/mode" => ("切换交互模式 (Normal / Plan / 场景)", vec!["模式", "场景", "只读", "mode", "plan", "scenario"]),
        "/undo" => ("撤销 Turn-0.5 自动装配场景", vec!["撤销", "恢复", "undo", "turn05"]),
        "/curate" => ("馆长巡检：归档失效 / 合并冗余技能", vec!["馆长", "巡检", "腐败", "归档", "curate", "archive", "rot"]),
        "/goal" => ("查看 / 更新粘性主目标", vec!["目标", "粘性", "goal", "sticky", "drift"]),
        "/schedule" => ("管理定时 / 周期调度任务 (Schedule)", vec!["定时", "定时器", "计划", "排程", "schedule", "cron", "timer", "interval"]),
        "/quit" | "/exit" => ("退出会话", vec!["退出", "关闭", "quit", "exit"]),
        _ => ("斜杠命令", vec![]),
    }
}

pub fn build_command_palette_items(
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    for spec in SLASH_COMMANDS {
        let (zh_lbl, extra_kw) = slash_zh_keywords(spec.name);
        let mut keywords: Vec<String> = extra_kw.into_iter().map(str::to_owned).collect();
        keywords.push(spec.usage.to_owned());
        let action = match spec.name {
            "/settings" | "/config" => PaletteAction::OpenMode(PaletteMode::SettingsConsole),
            "/plugins" => PaletteAction::OpenMode(PaletteMode::PluginsConsole),
            "/model" => PaletteAction::OpenMode(PaletteMode::ModelPicker),
            "/provider" => PaletteAction::OpenMode(PaletteMode::ProviderPicker),
            "/effort" => PaletteAction::OpenMode(PaletteMode::EffortPicker),
            "/rewind" => PaletteAction::OpenMode(PaletteMode::RewindTimeline),
            "/history" => PaletteAction::OpenMode(PaletteMode::HistorySearch),
            "/lang" | "/team" | "/mode" | "/hud" | "/plan" | "/focus" | "/kill" | "/login"
            | "/logout" => PaletteAction::Custom(format!("open_picker:{}", spec.name)),
            "/resume" => PaletteAction::SubmitCommand("/resume".to_owned()),
            _ => {
                let cmd = if spec.usage.contains('<') {
                    format!("{} ", spec.name)
                } else {
                    spec.name.to_owned()
                };
                PaletteAction::SubmitCommand(cmd)
            }
        };
        items.push(PaletteItem {
            id: format!("cmd:{}", spec.name),
            section: PaletteSection::Commands,
            slash_alias: Some(spec.name.to_owned()),
            label_en: spec.name.to_owned(),
            label_zh: format!("{} · {zh_lbl}", spec.name),
            desc_en: tr(Locale::EnUs, spec.desc_key).to_owned(),
            desc_zh: tr(Locale::ZhCn, spec.desc_key).to_owned(),
            keywords,
            value_display: None,
            kv_impact: None,
            durability: None,
            scope: None,
            action,
        });
    }

    for meta in SETTINGS_CATALOG {
        let is_quick = meta.section == SettingsSection::Plugins
            || matches!(
                meta.id,
                "language" | "sandbox_backend" | "network_mode" | "bell_on_idle" | "hud_enabled"
                    | "hitl_enabled" | "self_heal" | "self_heal_interval_secs"
            );
        if !is_quick {
            continue;
        }
        let short_slash = meta
            .aliases
            .first()
            .filter(|a| a.starts_with('m') && a.len() == 3)
            .map(|a| format!("/{a}"));
        let cur_val = current_setting_value(meta.id, profile, user_aux, locale);
        let mut keywords: Vec<String> = meta.aliases.iter().map(|s| (*s).to_owned()).collect();
        if meta.id == "language" {
            keywords.extend(["中文".to_owned(), "英文".to_owned(), "chinese".to_owned(), "english".to_owned()]);
        }
        items.push(PaletteItem {
            id: format!("quick:{}", meta.id),
            section: match meta.section {
                SettingsSection::General => PaletteSection::General,
                SettingsSection::Plugins => PaletteSection::Plugins,
                SettingsSection::InfraAndRoles => PaletteSection::InfraAndRoles,
            },
            slash_alias: short_slash,
            label_en: meta.title_en.to_owned(),
            label_zh: meta.title_zh.to_owned(),
            desc_en: meta.desc_en.to_owned(),
            desc_zh: meta.desc_zh.to_owned(),
            keywords,
            value_display: Some(cur_val),
            kv_impact: Some(meta.kv_impact),
            durability: meta.durability,
            scope: Some(scope),
            action: PaletteAction::ToggleSetting {
                key: meta.id.to_owned(),
            },
        });
    }

    for (slash, role, exec, lbl_en, lbl_zh) in [
        ("/pi", "worker", "acp:pi_agent", "Worker -> acp:pi_agent (Pi ACP)", "Worker 执行器 -> acp:pi_agent (Pi)"),
        ("/claude-acp", "worker", "acp:claude_code", "Worker -> acp:claude_code", "Worker 执行器 -> acp:claude_code"),
        ("/codex-acp", "worker", "acp:codex", "Worker -> acp:codex (Codex ACP)", "Worker 执行器 -> acp:codex (Codex)"),
        ("/antigravity-acp", "worker", "acp:antigravity", "Worker -> acp:antigravity (Antigravity ACP)", "Worker 执行器 -> acp:antigravity (Antigravity)"),
        ("/zcode-acp", "worker", "acp:zcode", "Worker -> acp:zcode (ZCode ACP)", "Worker 执行器 -> acp:zcode (ZCode)"),
        ("/codebuddy-acp", "worker", "acp:codebuddy", "Worker -> acp:codebuddy (CodeBuddy ACP)", "Worker 执行器 -> acp:codebuddy (CodeBuddy)"),
        ("/native", "worker", "native", "Worker -> native", "Worker 执行器 -> native 原生"),
    ] {
        items.push(PaletteItem {
            id: format!("exec:{role}:{exec}"),
            section: PaletteSection::InfraAndRoles,
            slash_alias: Some(slash.to_owned()),
            label_en: lbl_en.to_owned(),
            label_zh: lbl_zh.to_owned(),
            desc_en: format!("Switch {role} role executor to {exec}"),
            desc_zh: format!("将 {role} 角色执行器切换为 {exec}"),
            keywords: vec![exec.to_owned(), role.to_owned(), slash.to_owned(), "acp".to_owned()],
            value_display: Some(exec.to_owned()),
            kv_impact: Some(KvCacheImpact::Live),
            durability: None,
            scope: Some(scope),
            action: PaletteAction::SwitchRoleExecutor {
                role: role.to_owned(),
                executor: exec.to_owned(),
            },
        });
    }

    for (preset, desc_en, desc_zh) in [
        ("dev-squad", "Switch team preset to dev-squad (architect, worker, reviewer)", "切换编队预设为 dev-squad（architect / worker / reviewer）"),
        ("audit-wolfpack", "Switch team preset to audit-wolfpack (coordinator, auditor, verifier)", "切换编队预设为 audit-wolfpack（coordinator / auditor / verifier）"),
        ("ctf-strike", "Switch team preset to ctf-strike (recon, exploiter, reporter)", "切换编队预设为 ctf-strike（recon / exploiter / reporter）"),
    ] {
        items.push(PaletteItem {
            id: format!("team:{preset}"),
            section: PaletteSection::InfraAndRoles,
            slash_alias: Some(format!("/team {preset}")),
            label_en: format!("Team: {preset}"),
            label_zh: format!("编队预设: {preset}"),
            desc_en: desc_en.to_owned(),
            desc_zh: desc_zh.to_owned(),
            keywords: vec!["/team".to_owned(), preset.to_owned(), "编队".to_owned()],
            value_display: None,
            kv_impact: Some(KvCacheImpact::Live),
            durability: None,
            scope: None,
            action: PaletteAction::SwitchTeam {
                preset: preset.to_owned(),
            },
        });
    }
    items.push(PaletteItem {
        id: "focus:main".to_owned(),
        section: PaletteSection::InfraAndRoles,
        slash_alias: Some("/focus main".to_owned()),
        label_en: "Focus HUD: main".to_owned(),
        label_zh: "切换 HUD 视角: main".to_owned(),
        desc_en: "Reset Swarm HUD view to main coordinator aggregate stream".to_owned(),
        desc_zh: "将 Swarm HUD 观察视角恢复为主控汇总流 (main)".to_owned(),
        keywords: vec!["/focus".to_owned(), "main".to_owned(), "hud".to_owned(), "聚焦".to_owned()],
        value_display: None,
        kv_impact: Some(KvCacheImpact::Live),
        durability: None,
        scope: None,
        action: PaletteAction::FocusAgent {
            target: "main".to_owned(),
        },
    });

    for model in [
        "claude-sonnet-4-5",
        "claude-opus-4-1",
        "gpt-5-codex",
        "gpt-5.2-codex",
        "deepseek-chat",
        "gemini-2.5-pro",
        "llama3.2",
    ] {
        items.push(PaletteItem {
            id: format!("model:{model}"),
            section: PaletteSection::Models,
            slash_alias: None,
            label_en: format!("Model: {model}"),
            label_zh: format!("切换模型: {model}"),
            desc_en: format!("Switch session model to {model}"),
            desc_zh: format!("将当前会话模型切换为 {model}"),
            keywords: vec![model.to_owned(), "model".to_owned(), "模型".to_owned()],
            value_display: (profile.model.default_model == model).then(|| "active".to_owned()),
            kv_impact: Some(KvCacheImpact::Live),
            durability: None,
            scope: Some(SettingScope::Session),
            action: PaletteAction::SelectModel {
                model: model.to_owned(),
                provider: None,
                import_from_agent: false,
                available: true,
            },
        });
    }

    items
}

pub fn build_settings_palette_items(
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Vec<PaletteItem> {
    SETTINGS_CATALOG
        .iter()
        .map(|meta| {
            let val = current_setting_value(meta.id, profile, user_aux, locale);
            PaletteItem {
                id: meta.id.to_owned(),
                section: match meta.section {
                    SettingsSection::General => PaletteSection::General,
                    SettingsSection::Plugins => PaletteSection::Plugins,
                    SettingsSection::InfraAndRoles => PaletteSection::InfraAndRoles,
                },
                slash_alias: meta.aliases.first().map(|a| format!("/{a}")),
                label_en: meta.title_en.to_owned(),
                label_zh: meta.title_zh.to_owned(),
                desc_en: meta.desc_en.to_owned(),
                desc_zh: meta.desc_zh.to_owned(),
                keywords: meta.aliases.iter().map(|s| (*s).to_owned()).collect(),
                value_display: Some(val),
                kv_impact: Some(meta.kv_impact),
                durability: meta.durability,
                scope: Some(scope),
                action: PaletteAction::ToggleSetting {
                    key: meta.id.to_owned(),
                },
            }
        })
        .collect()
}

pub fn build_plugins_palette_items(
    profile: &ProfileConfig,
    scope: SettingScope,
    locale: Locale,
) -> Vec<PaletteItem> {
    let empty_aux = UserAuxConfig::default();
    SETTINGS_CATALOG
        .iter()
        .filter(|m| m.section == SettingsSection::Plugins)
        .map(|meta| {
            let val = current_setting_value(meta.id, profile, &empty_aux, locale);
            let disp = match val.as_str() {
                "true" => "ON".to_owned(),
                "false" => "OFF".to_owned(),
                other => other.to_owned(),
            };
            PaletteItem {
                id: meta.id.to_owned(),
                section: PaletteSection::Plugins,
                slash_alias: meta.aliases.first().map(|a| format!("/{a}")),
                label_en: meta.title_en.to_owned(),
                label_zh: meta.title_zh.to_owned(),
                desc_en: meta.desc_en.to_owned(),
                desc_zh: meta.desc_zh.to_owned(),
                keywords: meta.aliases.iter().map(|s| (*s).to_owned()).collect(),
                value_display: Some(disp),
                kv_impact: Some(meta.kv_impact),
                durability: meta.durability,
                scope: Some(scope),
                action: PaletteAction::ToggleSetting {
                    key: meta.id.to_owned(),
                },
            }
        })
        .collect()
}

pub fn build_model_picker_items(
    recent_models: &[String],
    active_model: &str,
    extra_models: &[&str],
) -> Vec<PaletteItem> {
    let mut seen = BTreeSet::new();
    let mut ordered: Vec<(String, &'static str)> = Vec::new();
    for m in recent_models {
        let t = m.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            ordered.push((t.to_owned(), "recent"));
        }
    }
    if !active_model.trim().is_empty() && seen.insert(active_model.trim().to_owned()) {
        ordered.push((active_model.trim().to_owned(), "active"));
    }
    for m in extra_models {
        let t = m.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            ordered.push((t.to_owned(), "preset"));
        }
    }
    for m in [
        "claude-sonnet-4-5",
        "claude-opus-4-1",
        "gpt-5-codex",
        "gpt-5.2-codex",
        "deepseek-chat",
        "deepseek-reasoner",
        "gemini-2.5-pro",
        "llama3.2",
    ] {
        if seen.insert(m.to_owned()) {
            ordered.push((m.to_owned(), "preset"));
        }
    }

    ordered
        .into_iter()
        .map(|(model, tag)| {
            let badge = if model == active_model {
                format!("{tag} *")
            } else {
                tag.to_owned()
            };
            PaletteItem {
                id: model.clone(),
                section: PaletteSection::Models,
                slash_alias: None,
                label_en: model.clone(),
                label_zh: model.clone(),
                desc_en: format!("Enter: session-only | Ctrl+S: save default ({tag})"),
                desc_zh: format!("Enter 仅本会话 | Ctrl+S 设为全局默认 ({tag})"),
                keywords: vec![model.clone(), tag.to_owned()],
                value_display: Some(badge),
                kv_impact: Some(KvCacheImpact::Live),
                durability: None,
                scope: None,
                action: PaletteAction::SelectModel {
                    model,
                    provider: None,
                    import_from_agent: false,
                    available: true,
                },
            }
        })
        .collect()
}

pub fn build_provider_picker_items(
    profile: &ProfileConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
) -> Vec<PaletteItem> {
    let creds = load_credentials(qioqio_home).unwrap_or_default();
    let report = scan_host_credentials(env);
    let active = canonical_provider_name(&profile.model.provider);

    let mut providers: BTreeSet<String> = BUILTIN_PROVIDERS.iter().map(|s| (*s).to_owned()).collect();
    providers.extend(creds.providers.keys().cloned());
    for c in &report.credentials {
        providers.insert(c.provider.clone());
    }

    providers
        .into_iter()
        .map(|prov| {
            let mut sources = Vec::new();
            let mut ready = false;
            if let Some(e) = creds.providers.get(&prov) {
                if let Some(ext) = &e.external_ref {
                    if let Ok(res) = resolve_external_ref(ext, &prov, env) {
                        ready = true;
                        sources.push(format!("{} [external_ref]", mask_secret(&res.api_key)));
                    }
                } else if let Some(k) = e.api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                    ready = true;
                    sources.push(format!("{} [credentials.toml]", mask_secret(k)));
                }
            }
            for c in report.credentials.iter().filter(|c| c.provider == prov) {
                if c.secret.is_some() {
                    ready = true;
                }
                sources.push(format!("{} [{}]", c.masked(), c.source.display_label()));
            }
            let is_oauth = report
                .credentials
                .iter()
                .any(|c| c.provider == prov && c.auth_kind == AuthKind::OAuthSubscription);
            let badge = if ready || (prov == "ollama" && active == "ollama") {
                "✓ ready"
            } else if is_oauth {
                "✓ ACP/OAuth"
            } else {
                "✗ missing"
            };
            let src_txt = if sources.is_empty() {
                "no credential configured".to_owned()
            } else {
                sources.join(" | ")
            };
            let star = if prov == active { " *" } else { "" };
            PaletteItem {
                id: prov.clone(),
                section: PaletteSection::Providers,
                slash_alias: Some(format!("/provider {prov}")),
                label_en: format!("{prov}{star}"),
                label_zh: format!("{prov}{star}"),
                desc_en: src_txt.clone(),
                desc_zh: src_txt,
                keywords: vec![prov.clone(), badge.to_owned()],
                value_display: Some(badge.to_owned()),
                kv_impact: Some(KvCacheImpact::ResetPrefix),
                durability: None,
                scope: None,
                action: PaletteAction::SelectProvider { provider: prov },
            }
        })
        .collect()
}

pub fn build_effort_picker_items(current: ReasoningEffort) -> Vec<PaletteItem> {
    [
        (ReasoningEffort::Low, "Fast responses, minimal thinking", "快速响应，轻量思考"),
        (ReasoningEffort::Medium, "Balanced reasoning & speed", "平衡推理深度与响应速度"),
        (ReasoningEffort::High, "Deep analysis & multi-step verification", "深度分析与多步推演"),
        (ReasoningEffort::Max, "Maximum reasoning budget", "最高推理深度上限"),
    ]
    .into_iter()
    .map(|(eff, desc_en, desc_zh)| {
        let lbl = effort_label(eff);
        PaletteItem {
            id: lbl.to_owned(),
            section: PaletteSection::Effort,
            slash_alias: Some(format!("/effort {lbl}")),
            label_en: lbl.to_owned(),
            label_zh: lbl.to_owned(),
            desc_en: desc_en.to_owned(),
            desc_zh: desc_zh.to_owned(),
            keywords: vec![lbl.to_owned()],
            value_display: (eff == current).then(|| "active *".to_owned()),
            kv_impact: Some(KvCacheImpact::Live),
            durability: None,
            scope: None,
            action: PaletteAction::SelectEffort { effort: eff },
        }
    })
    .collect()
}

pub fn build_file_picker_items(files: Vec<String>) -> Vec<PaletteItem> {
    files
        .into_iter()
        .map(|rel| PaletteItem {
            id: rel.clone(),
            section: PaletteSection::Files,
            slash_alias: None,
            label_en: rel.clone(),
            label_zh: rel.clone(),
            desc_en: format!("Attach @{rel} to prompt context"),
            desc_zh: format!("将 @{rel} 附加入本轮上下文"),
            keywords: vec![rel.clone()],
            value_display: None,
            kv_impact: None,
            durability: None,
            scope: None,
            action: PaletteAction::Custom(format!("@file:{rel}")),
        })
        .collect()
}

pub fn build_session_picker_items(sessions: &[SessionSummary]) -> Vec<PaletteItem> {
    sessions
        .iter()
        .map(|s| {
            let badge = if s.is_current {
                format!("{} steps · current", s.step_count)
            } else {
                format!("{} steps", s.step_count)
            };
            PaletteItem {
                id: s.id.clone(),
                section: PaletteSection::Sessions,
                slash_alias: None,
                label_en: format!("{} — {}", s.id, s.first_prompt),
                label_zh: format!("{} — {}", s.id, s.first_prompt),
                desc_en: format!("{} | {} | {}", s.timestamp, badge, s.first_prompt),
                desc_zh: format!("{} | {} | {}", s.timestamp, badge, s.first_prompt),
                keywords: vec![s.id.clone(), s.first_prompt.clone(), s.timestamp.clone()],
                value_display: Some(badge),
                kv_impact: None,
                durability: None,
                scope: None,
                action: PaletteAction::SubmitCommand(format!("/resume {}", s.dir.display())),
            }
        })
        .collect()
}

pub fn build_rewind_timeline_items(nodes: &[RewindTurnNode]) -> Vec<PaletteItem> {
    nodes
        .iter()
        .map(|n| {
            let snap = if n.snapshot_id.is_some() { "snap" } else { "mem" };
            PaletteItem {
                id: n.target_event_id.as_str().to_owned(),
                section: PaletteSection::Timeline,
                slash_alias: Some(format!("turn {}", n.turn_index)),
                label_en: format!("Turn {} [{}]: {}", n.turn_index, n.timestamp, n.prompt_preview),
                label_zh: format!("第 {} 轮 [{}]: {}", n.turn_index, n.timestamp, n.prompt_preview),
                desc_en: format!(
                    "steps={} | files={} | id={} | Enter to choose rewind mode",
                    n.step_count, n.changed_files_count, n.target_event_id
                ),
                desc_zh: format!(
                    "步数={} | 变更文件={} | id={} | 回车选择回退模式",
                    n.step_count, n.changed_files_count, n.target_event_id
                ),
                keywords: vec![
                    n.prompt_preview.clone(),
                    n.target_event_id.as_str().to_owned(),
                    format!("turn {}", n.turn_index),
                ],
                value_display: Some(format!("steps:{} files:{} {snap}", n.step_count, n.changed_files_count)),
                kv_impact: None,
                durability: None,
                scope: None,
                action: PaletteAction::Custom(format!("rewind_target:{}", n.target_event_id)),
            }
        })
        .collect()
}

pub fn build_rewind_mode_items(
    target_event_id: &str,
    locale: Locale,
    shared_workspace_hazard: bool,
) -> Vec<PaletteItem> {
    // Mode 2 under a shared multi-session workdir discards other sessions' uncommitted
    // file changes; the label warns and the command pre-arms --force for an explicit opt-in.
    let (mode2_desc_en, mode2_desc_zh, mode2_action) = if shared_workspace_hazard {
        (
            format!("WARNING: shared workdir (>1 session); whole-tree restore discards other sessions' file changes. Rollback .head to {target_event_id}"),
            format!("警告：共享工作区（多会话）；整树恢复会丢弃其他会话的文件改动。.head 回退至 {target_event_id}"),
            format!("/rewind {target_event_id} --mode 2 --force"),
        )
    } else {
        (
            format!("Restore workspace snapshot & rollback .head to {target_event_id} ({})", locale.code()),
            format!("恢复工作区快照并将 .head 回退至 {target_event_id}"),
            format!("/rewind {target_event_id} --mode 2"),
        )
    };
    vec![
        PaletteItem {
            id: "mode_1".to_owned(),
            section: PaletteSection::Timeline,
            slash_alias: Some("[1]".to_owned()),
            label_en: tr(Locale::EnUs, TextKey::RewindMode1Label).to_owned(),
            label_zh: tr(Locale::ZhCn, TextKey::RewindMode1Label).to_owned(),
            desc_en: format!("Rollback .head to {target_event_id} without touching workspace files"),
            desc_zh: format!("仅将 .head 回退至 {target_event_id}，保留磁盘工作区修改"),
            keywords: vec!["1".to_owned(), "memory".to_owned()],
            value_display: Some("Mode 1".to_owned()),
            kv_impact: None,
            durability: None,
            scope: None,
            action: PaletteAction::SubmitCommand(format!("/rewind {target_event_id} --mode 1")),
        },
        PaletteItem {
            id: "mode_2".to_owned(),
            section: PaletteSection::Timeline,
            slash_alias: Some("[2]".to_owned()),
            label_en: tr(Locale::EnUs, TextKey::RewindMode2Label).to_owned(),
            label_zh: tr(Locale::ZhCn, TextKey::RewindMode2Label).to_owned(),
            desc_en: mode2_desc_en,
            desc_zh: mode2_desc_zh,
            keywords: vec!["2".to_owned(), "workspace".to_owned(), "snapshot".to_owned()],
            value_display: Some("Mode 2".to_owned()),
            kv_impact: None,
            durability: None,
            scope: None,
            action: PaletteAction::SubmitCommand(mode2_action),
        },
    ]
}
