use std::path::Path;

use crate::auth::canonical_provider_name;
use crate::auth::model_discovery::{DiscoveredModel, ModelSource};
use crate::auth::scanner::{ScannerEnv, scan_host_credentials};
use crate::auth::store::load_credentials;
use crate::i18n::Locale;
use crate::interactive::hud::SwarmHudState;
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::palette::{
    PaletteAction, PaletteItem, PaletteMode, PaletteSection, PaletteState,
};
use crate::interactive::settings::KvCacheImpact;

#[allow(clippy::too_many_arguments)]
fn opt_item(
    id: impl Into<String>,
    cmd: impl Into<String>,
    label_en: impl Into<String>,
    label_zh: impl Into<String>,
    desc_en: impl Into<String>,
    desc_zh: impl Into<String>,
    badge: Option<String>,
    keywords: Vec<String>,
    kv_impact: Option<KvCacheImpact>,
) -> PaletteItem {
    let cmd_str = cmd.into();
    PaletteItem {
        id: id.into(),
        section: PaletteSection::Options,
        slash_alias: Some(cmd_str.clone()),
        label_en: label_en.into(),
        label_zh: label_zh.into(),
        desc_en: desc_en.into(),
        desc_zh: desc_zh.into(),
        keywords,
        value_display: badge,
        kv_impact,
        durability: None,
        scope: None,
        action: PaletteAction::SubmitCommand(cmd_str),
    }
}

pub fn build_lang_picker_items(current_locale: Locale) -> Vec<PaletteItem> {
    vec![
        opt_item(
            "lang:zh",
            "/lang zh",
            "简体中文 (zh-CN)",
            "简体中文 (zh-CN)",
            "Switch UI, palette, HUD, and diagnostics to Simplified Chinese",
            "将界面、调色盘、HUD 与诊断文案切换为简体中文并持久化",
            (current_locale == Locale::ZhCn).then(|| "active *".to_owned()),
            vec!["zh".into(), "zh-cn".into(), "中文".into(), "chinese".into()],
            Some(KvCacheImpact::Live),
        ),
        opt_item(
            "lang:en",
            "/lang en",
            "English (en-US)",
            "English (en-US)",
            "Switch UI, palette, HUD, and diagnostics to English",
            "将界面、调色盘、HUD 与诊断文案切换为英文并持久化",
            (current_locale == Locale::EnUs).then(|| "active *".to_owned()),
            vec!["en".into(), "en-us".into(), "english".into(), "英文".into()],
            Some(KvCacheImpact::Live),
        ),
    ]
}

pub fn build_team_picker_items(current_scenario: &str) -> Vec<PaletteItem> {
    [
        (
            "dev-squad",
            "software-dev",
            "Software engineering squad: architect + worker + reviewer",
            "软件开发特遣队：architect + worker + reviewer",
        ),
        (
            "audit-wolfpack",
            "code-audit",
            "Read-only audit wolfpack: coordinator + auditor + falsification verifier",
            "只读审计狼群：coordinator + auditor + 证伪验证 verifier",
        ),
        (
            "ctf-strike",
            "cyber",
            "Authorized cyber / pentest / CTF strike team: recon + exploiter (auto flag short-circuit)",
            "授权安全/渗透/CTF 突击队：recon + exploiter（捕获旗标即刻验证短路）",
        ),
    ]
    .into_iter()
    .map(|(preset, scenario, desc_en, desc_zh)| {
        let active = current_scenario.eq_ignore_ascii_case(scenario);
        opt_item(
            format!("team:{preset}"),
            format!("/team {preset}"),
            format!("{preset} ({scenario})"),
            format!("{preset} ({scenario})"),
            desc_en,
            desc_zh,
            active.then(|| "active *".to_owned()),
            vec![preset.to_owned(), scenario.to_owned(), "team".to_owned()],
            Some(KvCacheImpact::Live),
        )
    })
    .collect()
}

pub fn build_mode_picker_items(
    current_mode: &InteractionMode,
    current_scenario: &str,
) -> Vec<PaletteItem> {
    [
        (
            "normal",
            "Normal Mode",
            "普通执行模式 (Normal)",
            "Standard read/write execution mode for the active scenario",
            "当前场景的标准读写执行模式",
            matches!(current_mode, InteractionMode::Normal),
        ),
        (
            "plan",
            "Plan Mode (read-only)",
            "只读规划模式 (Plan Mode)",
            "Restrict to read-only inspection and produce core:plan until /approve",
            "限定只读调研并沉淀 core:plan，直至 /approve 解锁写入",
            matches!(current_mode, InteractionMode::PlanMode),
        ),
        (
            "software-dev",
            "Preset: software-dev",
            "场景预设: software-dev (软件开发)",
            "Switch scenario preset to software-dev",
            "将场景切换为 software-dev 软件开发模式",
            matches!(current_mode, InteractionMode::Scenario(s) if s == "software-dev")
                || (matches!(current_mode, InteractionMode::Normal) && current_scenario == "software-dev"),
        ),
        (
            "code-audit",
            "Preset: code-audit (untrusted)",
            "场景预设: code-audit (只读安全审计)",
            "Switch scenario preset to read-only untrusted code-audit",
            "将场景切换为只读不可信 code-audit 审计模式",
            matches!(current_mode, InteractionMode::Scenario(s) if s == "code-audit")
                || (matches!(current_mode, InteractionMode::Normal) && current_scenario == "code-audit"),
        ),
        (
            "cyber",
            "Preset: cyber (untrusted)",
            "场景预设: cyber (授权安全/渗透/CTF)",
            "Switch scenario preset to sandboxed cyber security mode",
            "将场景切换为隔离沙箱 cyber 安全/渗透模式",
            matches!(current_mode, InteractionMode::Scenario(s) if s == "cyber" || s == "pentest-ctf")
                || (matches!(current_mode, InteractionMode::Normal)
                    && matches!(current_scenario, "cyber" | "pentest-ctf")),
        ),
        (
            "general-collab-proposal",
            "Preset: general-collab-proposal",
            "场景预设: general-collab-proposal (多方辩论协作)",
            "Switch scenario preset to group debate proposal",
            "将场景切换为多 Agent 辩论方案模式",
            matches!(current_mode, InteractionMode::Scenario(s) if s == "general-collab-proposal")
                || (matches!(current_mode, InteractionMode::Normal) && current_scenario == "general-collab-proposal"),
        ),
    ]
    .into_iter()
    .map(|(tok, lbl_en, lbl_zh, desc_en, desc_zh, active)| {
        opt_item(
            format!("mode:{tok}"),
            format!("/mode {tok}"),
            lbl_en,
            lbl_zh,
            desc_en,
            desc_zh,
            active.then(|| "active *".to_owned()),
            vec![tok.to_owned(), "mode".to_owned()],
            Some(KvCacheImpact::Live),
        )
    })
    .collect()
}

pub fn build_hud_picker_items(hud_enabled: bool) -> Vec<PaletteItem> {
    [
        ("toggle", "Toggle HUD", "切换 HUD 显隐", None),
        ("on", "Show Swarm HUD (on)", "开启 Swarm HUD 态势栏 (on)", hud_enabled.then(|| "active *".to_owned())),
        ("off", "Hide Swarm HUD (off)", "隐藏 Swarm HUD 态势栏 (off)", (!hud_enabled).then(|| "active *".to_owned())),
        ("status", "Inspect HUD status in transcript", "在对话流中输出当前 HUD 状态快照", None),
    ]
    .into_iter()
    .map(|(arg, lbl_en, lbl_zh, badge)| {
        opt_item(
            format!("hud:{arg}"),
            format!("/hud {arg}"),
            lbl_en,
            lbl_zh,
            format!("Execute /hud {arg}"),
            format!("执行 /hud {arg}"),
            badge,
            vec![arg.to_owned(), "hud".to_owned()],
            Some(KvCacheImpact::Live),
        )
    })
    .collect()
}

pub fn build_plan_picker_items(plan_active: bool) -> Vec<PaletteItem> {
    [
        ("on", "Enable Plan Mode (read-only)", "开启 Plan Mode（只读规划）", plan_active.then(|| "active *".to_owned())),
        ("off", "Disable Plan Mode", "关闭 Plan Mode（恢复执行）", (!plan_active).then(|| "active *".to_owned())),
        ("status", "Show core:plan status", "查看当前 core:plan 状态", None),
    ]
    .into_iter()
    .map(|(arg, lbl_en, lbl_zh, badge)| {
        opt_item(
            format!("plan:{arg}"),
            format!("/plan {arg}"),
            lbl_en,
            lbl_zh,
            format!("Execute /plan {arg}"),
            format!("执行 /plan {arg}"),
            badge,
            vec![arg.to_owned(), "plan".to_owned()],
            Some(KvCacheImpact::Live),
        )
    })
    .collect()
}

pub fn build_focus_picker_items(hud: &SwarmHudState) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    let is_main = hud.focused_lane.is_none();
    items.push(opt_item(
        "focus:main",
        "/focus main",
        "main (coordinator aggregate stream)",
        "main（主控汇总流）",
        "Focus Swarm HUD back onto the main stream",
        "将 Swarm HUD 观察视角切回 main 主流",
        is_main.then(|| "active *".to_owned()),
        vec!["main".into(), "focus".into()],
        Some(KvCacheImpact::Live),
    ));
    for lane in &hud.lanes {
        if lane.role_label.eq_ignore_ascii_case("main") {
            continue;
        }
        let active = hud
            .focused_lane
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(&lane.role_label));
        items.push(opt_item(
            format!("focus:{}", lane.role_label),
            format!("/focus {}", lane.role_label),
            format!("{} ({})", lane.role_label, lane.status),
            format!("{} ({})", lane.role_label, lane.status),
            format!("Focus Swarm HUD stream on {}", lane.role_label),
            format!("将 Swarm HUD 视角聚焦至 {}", lane.role_label),
            active.then(|| "active *".to_owned()),
            vec![lane.role_label.clone(), lane.status.clone(), "focus".into()],
            Some(KvCacheImpact::Live),
        ));
    }
    items
}

pub fn build_kill_picker_items(hud: &SwarmHudState) -> Vec<PaletteItem> {
    let mut items: Vec<PaletteItem> = hud
        .lanes
        .iter()
        .filter(|l| !l.role_label.eq_ignore_ascii_case("main"))
        .map(|lane| {
            opt_item(
                format!("kill:{}", lane.role_label),
                format!("/kill {}", lane.role_label),
                format!("Kill {} ({})", lane.role_label, lane.status),
                format!("中止子代理 {} ({})", lane.role_label, lane.status),
                format!("Send CancellationToken to subagent branch '{}'", lane.role_label),
                format!("向子代理分支 '{}' 发送取消信号", lane.role_label),
                Some(lane.status.clone()),
                vec![lane.role_label.clone(), "kill".into()],
                None,
            )
        })
        .collect();
    if items.is_empty() {
        items.push(opt_item(
            "kill:none",
            "/hud status",
            "No active worker lanes to kill",
            "当前没有可中止的子代理泳道",
            "Run /team or start a multi-agent turn first",
            "请先启动多 Agent 编队或并发子代理轮次",
            None,
            vec!["kill".into()],
            None,
        ));
    }
    items
}

pub fn build_login_picker_items(qioqio_home: &Path, env: &ScannerEnv) -> Vec<PaletteItem> {
    let report = scan_host_credentials(env);
    let stored = load_credentials(qioqio_home).unwrap_or_default();
    let mut items = Vec::new();

    for c in &report.credentials {
        if let Some(secret) = &c.secret {
            let model_info = c
                .models
                .first()
                .or(c.model_hint.as_ref())
                .map(|m| format!(" · model: {m}"))
                .unwrap_or_default();
            let already = stored.providers.contains_key(&canonical_provider_name(&c.provider));
            let badge = if already {
                format!("{} · saved", c.source.display_label())
            } else {
                format!("{} · ready", c.source.display_label())
            };
            items.push(PaletteItem {
                id: format!("login:scan:{}:{}", c.provider, c.source.agent_prefix()),
                section: PaletteSection::Options,
                slash_alias: Some(format!("/login {}", c.provider)),
                label_en: format!("{} [{}] ({})", c.provider, c.masked(), c.source.display_label()),
                label_zh: format!("{} [{}] ({})", c.provider, c.masked(), c.source.display_label()),
                desc_en: format!("Import credential from {}{model_info}", c.source.display_label()),
                desc_zh: format!("一键导入 {} 凭据到 0600 凭据库并切换厂商{model_info}", c.source.display_label()),
                keywords: vec![
                    c.provider.clone(),
                    c.source.display_label().to_owned(),
                    "import".into(),
                    "login".into(),
                ],
                value_display: Some(badge),
                kv_impact: Some(KvCacheImpact::ResetPrefix),
                durability: None,
                scope: None,
                action: PaletteAction::SelectModel {
                    model: c
                        .models
                        .first()
                        .or(c.model_hint.as_ref())
                        .cloned()
                        .unwrap_or_else(|| crate::interactive::onboarding::default_model_for_provider(&c.provider).to_owned()),
                    provider: Some(c.provider.clone()),
                    import_from_agent: true,
                    available: true,
                },
            });
            let _ = secret;
        }
    }

    items.push(opt_item(
        "login:rescan",
        "/login rescan",
        "Rescan local agent credentials (~/.pi, ~/.codex, ~/.claude, ~/.gemini)",
        "重新扫描本机 Agent 凭据 (~/.pi, ~/.codex, ~/.claude, ~/.gemini)",
        "Refresh host credentials and register secret literals into Redactor",
        "重新探测本机凭据并刷新脱敏词典",
        None,
        vec!["rescan".into(), "scan".into()],
        None,
    ));
    items.push(opt_item(
        "login:ollama",
        "/login ollama",
        "Use local Ollama (http://127.0.0.1:11434/v1)",
        "启用本地 Ollama（无需 API Key）",
        "Configure local Ollama endpoint without an API key",
        "配置本地 Ollama 默认端点",
        None,
        vec!["ollama".into(), "local".into()],
        Some(KvCacheImpact::ResetPrefix),
    ));
    items.push(opt_item(
        "login:setup",
        "/setup",
        "Open full /setup wizard (manual key / custom URL)",
        "打开完整 /setup 向导（手输 API Key / 自定义网关）",
        "Launch guided credential & model setup",
        "进入可视化安装向导配置手输 Key 或自定义中转地址",
        None,
        vec!["setup".into(), "manual".into(), "custom".into()],
        Some(KvCacheImpact::ResetPrefix),
    ));
    items
}

pub fn build_logout_picker_items(qioqio_home: &Path) -> Vec<PaletteItem> {
    let creds = load_credentials(qioqio_home).unwrap_or_default();
    let mut items: Vec<PaletteItem> = creds
        .providers
        .iter()
        .map(|(prov, entry)| {
            let src = entry.source.as_deref().unwrap_or("credentials.toml");
            opt_item(
                format!("logout:{prov}"),
                format!("/logout {prov}"),
                format!("Remove {prov} ({src})"),
                format!("注销移除 {prov} ({src})"),
                format!("Delete stored credential for '{prov}' from credentials.toml"),
                format!("从 credentials.toml 中移除 '{prov}' 的已保存凭据"),
                Some(src.to_owned()),
                vec![prov.clone(), "logout".into()],
                Some(KvCacheImpact::ResetPrefix),
            )
        })
        .collect();
    if items.is_empty() {
        items.push(opt_item(
            "logout:empty",
            "/provider",
            "No stored credentials in credentials.toml",
            "credentials.toml 中暂无已保存凭据",
            "Inspect active providers instead",
            "查看当前所有凭据状态",
            None,
            vec!["logout".into()],
            None,
        ));
    }
    items
}

pub fn build_rich_model_picker_items(
    candidates: &[DiscoveredModel],
    active_model: &str,
    active_provider: &str,
    is_fetching_live: bool,
) -> Vec<PaletteItem> {
    let active_prov_canon = canonical_provider_name(active_provider);

    // Group candidates by canonical provider while preserving first-seen provider order.
    let mut provider_order: Vec<String> = Vec::new();
    let mut grouped: std::collections::BTreeMap<String, Vec<&DiscoveredModel>> =
        std::collections::BTreeMap::new();
    for m in candidates {
        let canon = canonical_provider_name(&m.provider);
        if !grouped.contains_key(&canon) {
            provider_order.push(canon.clone());
        }
        grouped.entry(canon).or_default().push(m);
    }

    provider_order.sort_by_key(|prov| {
        let is_active_prov = prov == &active_prov_canon;
        let has_ready = grouped
            .get(prov)
            .is_some_and(|list| list.iter().any(|m| m.has_credential));
        (u8::from(!is_active_prov), u8::from(!has_ready))
    });

    let mut items = Vec::with_capacity(candidates.len());
    for prov in provider_order {
        let Some(mut bucket) = grouped.remove(&prov) else {
            continue;
        };
        bucket.sort_by_key(|m| !m.has_credential);
        for m in bucket {
            let is_active =
                m.model_id == active_model && prov.eq_ignore_ascii_case(&active_prov_canon);
            let src_tag = m.source.short_badge();
            let active_star = if is_active { " *" } else { "" };
            let badge = if m.has_credential {
                format!("{src_tag} ✓{active_star}")
            } else {
                format!("{src_tag} ✗ no key")
            };

            let extra_hint = if is_fetching_live {
                " | scanning live /models..."
            } else {
                ""
            };
            let import_from_agent = matches!(m.source, ModelSource::ExternalAgent(_));
            let desc_en = if !m.has_credential {
                format!(
                    "Unavailable: run /login {} first | Enter still selects session override{}",
                    m.provider, extra_hint
                )
            } else if import_from_agent {
                format!(
                    "Enter: switch & auto-import {} key | Ctrl+S: save default{}",
                    m.provider, extra_hint
                )
            } else {
                format!(
                    "Enter: switch session ({}) | Ctrl+S: save default{}",
                    m.provider, extra_hint
                )
            };
            let desc_zh = if !m.has_credential {
                format!(
                    "当前未配置 {} Key（可先 /login {}）| 回车仍可临时切换",
                    m.provider, m.provider
                )
            } else if import_from_agent {
                format!(
                    "Enter 切换并自动导入 {} 凭据与端点 | Ctrl+S 设为全局默认",
                    m.provider
                )
            } else {
                format!(
                    "Enter 仅本会话 ({}) | Ctrl+S 设为全局默认",
                    m.provider
                )
            };

            items.push(PaletteItem {
                id: format!("{}::{}", m.provider, m.model_id),
                section: PaletteSection::Models,
                slash_alias: None,
                label_en: m.model_id.clone(),
                label_zh: m.model_id.clone(),
                desc_en,
                desc_zh,
                keywords: vec![
                    m.model_id.clone(),
                    m.provider.clone(),
                    prov.clone(),
                    src_tag.to_owned(),
                    m.source_label.clone(),
                ],
                value_display: Some(badge),
                kv_impact: Some(KvCacheImpact::Live),
                durability: None,
                scope: None,
                action: PaletteAction::SelectModel {
                    model: m.model_id.clone(),
                    provider: Some(m.provider.clone()),
                    import_from_agent,
                    available: m.has_credential,
                },
            });
        }
    }
    items
}

pub fn make_option_picker_state(
    title_en: impl Into<String>,
    title_zh: impl Into<String>,
    items: Vec<PaletteItem>,
) -> PaletteState {
    let mut st = PaletteState::with_items(PaletteMode::OptionPicker, items);
    st.title_override = Some((title_en.into(), title_zh.into()));
    st
}
