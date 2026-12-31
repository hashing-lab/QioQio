use super::*;
use crate::infra::env_check::is_forbidden_abuse_provider_id;

pub(super) fn ready_native_provider_ids(
    store: &crate::state::DesktopStore,
) -> std::collections::HashSet<&str> {
    let mut ids = std::collections::HashSet::new();
    for prov in &store.live_providers {
        if prov.enabled
            && (prov.key_stored || prov.is_local())
            && !is_forbidden_abuse_provider_id(&prov.id)
            && !is_forbidden_abuse_provider_id(&prov.name)
        {
            ids.insert(prov.id.as_str());
        }
    }
    for sub in &store.live_subscriptions {
        if sub.enabled
            && sub.token_stored
            && !is_forbidden_abuse_provider_id(&sub.id)
            && !is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            ids.insert(sub.id.as_str());
            ids.insert(sub.adapter_id.as_str());
        }
    }
    ids
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerModelOrigin {
    /// Natively advertised by an ACP adapter's live `session/new` `configOptions`.
    LiveAcp(AgentBackend),
    /// Model catalog entry backed by a ready `qioqiod` provider/subscription.
    GatewayCatalog,
    /// Model backed by an active `qioqiod` OAuth subscription.
    GatewaySubscription,
    /// Model discovered/configured on a ready `qioqiod` API-key or local provider.
    GatewayProvider,
    /// Built-in static mock model (Developer Mode only).
    StaticMock,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerModelRow {
    pub id: String,
    pub label: String,
    /// Searchable metadata index (not rendered as a noisy second line).
    pub subtitle: String,
    /// Concise 1-token source tag (e.g. `Codex`, `ZCode`, `Claude`, `Local`).
    pub source_tag: Option<String>,
    /// Rich multi-field technical detail shown strictly on hover tooltip.
    pub tooltip_detail: String,
    pub provider_key: &'static str,
    pub brand: BrandIcon,
    pub origin: PickerModelOrigin,
    pub is_live_acp: bool,
    pub is_mock: bool,
    /// When `Some(agent)`, this model can only run under that external ACP agent and is
    /// disabled under the currently selected agent, with visible switch guidance.
    pub requires_agent_switch: Option<AgentBackend>,
}

impl PickerModelRow {
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.requires_agent_switch.is_some()
    }

    pub(super) fn agent_switch_label(&self, locale: Locale) -> Option<String> {
        self.requires_agent_switch.map(|agent| match locale {
            Locale::ZhCn => format!("需切换到 {}", agent.short_label()),
            Locale::EnUs => format!("Switch to {}", agent.short_label()),
        })
    }
}

/// Produces a crisp model display label by stripping verbose internal account prefixes
/// such as ZCode's `account:bigmodel-individual-coding-plan\GLM-5.3-Flash` -> `GLM-5.3-Flash`.
#[must_use]
pub fn clean_model_display_label(raw_label: &str, raw_id: &str) -> String {
    let base = if raw_label.trim().is_empty() {
        raw_id.trim()
    } else {
        raw_label.trim()
    };
    if let Some((_, tail)) = base.rsplit_once('\\')
        && !tail.trim().is_empty()
    {
        return tail.trim().to_owned();
    }
    base.to_owned()
}

/// Returns the real upstream API provider/channel tag for a Gateway provider (`OpenRouter`,
/// `BigModel`, `DeepSeek`, `OpenCode`, `Anthropic`, `Local`, etc.).
///
/// Crucially, credentials imported from external tools (`zcode-openrouter`, `"OpenRouter (ZCode)"`,
/// `claude-code-settings` pointing at `open.bigmodel.cn`) are labeled by their actual upstream API
/// host/service — NEVER `"ZCode"` — so users never mistake QioQio Gateway API models for ZCode ACP.
pub(super) fn short_provider_tag(
    prov: &crate::infra::http_client::GatewayProviderSummary,
) -> String {
    let url_low = prov.base_url.trim().to_ascii_lowercase();
    let id_low = prov.id.trim().to_ascii_lowercase();
    let name_raw = prov.display_name().trim();
    let name_low = name_raw.to_ascii_lowercase();

    if url_low.contains("openrouter.ai") || id_low.contains("openrouter") || name_low.contains("openrouter") {
        return "OpenRouter".to_owned();
    }
    if url_low.contains("open.bigmodel.cn") || id_low.contains("bigmodel") || id_low.contains("zhipu") {
        return "BigModel".to_owned();
    }
    if url_low.contains("opencode.ai") || id_low.contains("opencode") || name_low.contains("opencode") {
        return "OpenCode".to_owned();
    }
    if url_low.contains("deepseek.com") || id_low.contains("deepseek") || name_low.contains("deepseek") {
        return "DeepSeek".to_owned();
    }
    if url_low.contains("api.anthropic.com") {
        return "Anthropic".to_owned();
    }
    if url_low.contains("api.openai.com") {
        return "OpenAI".to_owned();
    }
    if url_low.contains("generativelanguage.googleapis.com") || id_low.contains("gemini") || id_low.contains("google") {
        return "Gemini".to_owned();
    }
    if url_low.contains("moonshot.cn") || id_low.contains("moonshot") || id_low.contains("kimi") {
        return "Kimi".to_owned();
    }
    if url_low.contains("minimax") || id_low.contains("minimax") {
        return "MiniMax".to_owned();
    }
    if url_low.contains("volces.com") || id_low.contains("volc") || id_low.contains("ark") {
        return "Volcengine".to_owned();
    }
    if prov.is_local()
        || url_low.contains("127.0.0.1")
        || url_low.contains("localhost")
        || id_low.contains("ollama")
        || id_low.contains("lmstudio")
        || id_low.contains("llama")
    {
        return "Local".to_owned();
    }
    if id_low.contains("anthropic") || id_low.contains("claude") {
        return "Anthropic".to_owned();
    }
    if id_low.contains("openai") || id_low.contains("codex") {
        return "OpenAI".to_owned();
    }
    // Strip import-origin parentheticals like "(ZCode)" / "(settings.json)" / "(API Key)"
    // so imported relays display their real upstream name without implying ACP execution.
    let stripped = name_raw
        .split('(')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(name_raw);
    stripped.chars().take(14).collect()
}

/// Returns `true` when `source_tag` already matches the selected vendor rail icon (redundant to
/// repeat on every row); returns `false` for relay/aggregator channels like `OpenRouter` under
/// `zhipu` so the user always sees which API provider actually serves the model.
pub(super) fn source_tag_matches_vendor(vendor_key: &str, tag: &str) -> bool {
    let t = tag.trim().to_ascii_lowercase();
    match vendor_key {
        "claude" => matches!(t.as_str(), "anthropic" | "claude"),
        "openai" => matches!(t.as_str(), "openai" | "codex"),
        "zhipu" => matches!(t.as_str(), "bigmodel" | "zhipu"),
        "deepseek" => t == "deepseek",
        "gemini" => matches!(t.as_str(), "gemini" | "google"),
        "openrouter" => t == "openrouter",
        "moonshot" => matches!(t.as_str(), "kimi" | "moonshot"),
        "minimax" => t == "minimax",
        "local" => matches!(t.as_str(), "local" | "ollama" | "lm studio"),
        _ => false,
    }
}

fn short_subscription_tag(sub: &qioqio_contract::api::SubscriptionAccount) -> String {
    match sub.adapter_id.as_str() {
        "openai_chatgpt" | "openai_siwc" => "Codex".to_owned(),
        "claude_oauth" => "Claude".to_owned(),
        "copilot" => "Copilot".to_owned(),
        _ => sub
            .label
            .split(['/', '('])
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("OAuth")
            .chars()
            .take(12)
            .collect(),
    }
}

fn format_tooltip_detail(
    label: &str,
    raw_id: &str,
    source: &str,
    context: Option<&str>,
    route_note: &str,
    extra: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    let id_t = raw_id.trim();
    let lbl_t = label.trim();
    if !id_t.is_empty() && !id_t.eq_ignore_ascii_case(lbl_t) {
        lines.push(format!("{lbl_t} ({id_t})"));
    } else if !lbl_t.is_empty() {
        lines.push(lbl_t.to_owned());
    }
    let mut meta = Vec::new();
    if !source.trim().is_empty() {
        meta.push(source.trim().to_owned());
    }
    if let Some(ctx) = context.map(str::trim).filter(|v| !v.is_empty()) {
        meta.push(ctx.to_owned());
    }
    if !route_note.trim().is_empty() {
        meta.push(route_note.trim().to_owned());
    }
    if !meta.is_empty() {
        lines.push(meta.join(" · "));
    }
    if let Some(ex) = extra.map(str::trim).filter(|v| !v.is_empty()) {
        lines.push(ex.to_owned());
    }
    lines.join("\n")
}

/// Canonical left-rail filter key for a live or external ACP agent (`"acp:zcode"`, `"acp:claude"`, etc.).
#[must_use]
pub fn acp_rail_key(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::AcpZcode => "acp:zcode",
        AgentBackend::AcpCodeBuddy => "acp:codebuddy",
        AgentBackend::AcpClaudeCode => "acp:claude",
        AgentBackend::AcpCodex => "acp:codex",
        AgentBackend::AcpPi => "acp:pi",
        AgentBackend::AcpAntigravity => "acp:antigravity",
        AgentBackend::Native => "native",
    }
}

/// Parses an `"acp:*"` left-rail filter key back into its `AgentBackend`.
#[must_use]
pub fn parse_acp_rail_key(key: &str) -> Option<AgentBackend> {
    match key {
        "acp:zcode" => Some(AgentBackend::AcpZcode),
        "acp:codebuddy" => Some(AgentBackend::AcpCodeBuddy),
        "acp:claude" => Some(AgentBackend::AcpClaudeCode),
        "acp:codex" => Some(AgentBackend::AcpCodex),
        "acp:pi" => Some(AgentBackend::AcpPi),
        "acp:antigravity" => Some(AgentBackend::AcpAntigravity),
        _ => None,
    }
}

pub(super) fn provider_filter_key(brand: BrandIcon) -> &'static str {
    match brand {
        BrandIcon::Claude | BrandIcon::Anthropic => "claude",
        BrandIcon::OpenAi => "openai",
        BrandIcon::Zhipu => "zhipu",
        BrandIcon::DeepSeek => "deepseek",
        BrandIcon::Gemini | BrandIcon::Antigravity => "gemini",
        BrandIcon::OpenRouter => "openrouter",
        BrandIcon::Moonshot | BrandIcon::Kimi => "moonshot",
        BrandIcon::MiniMax => "minimax",
        BrandIcon::Ollama | BrandIcon::LmStudio => "local",
        _ => "other",
    }
}

fn push_acp_choices_for_backend(
    store_snap: &crate::state::DesktopStore,
    owner_backend: AgentBackend,
    is_direct_active_acp: bool,
    locale: Locale,
    seen: &mut std::collections::HashSet<String>,
    rows: &mut Vec<PickerModelRow>,
) {
    for choice in store_snap.dynamic_acp_models_for_backend(owner_backend) {
        if owner_backend != AgentBackend::AcpAntigravity
            && is_forbidden_abuse_provider_id(&choice.value)
        {
            continue;
        }
        if !seen.insert(choice.value.clone()) {
            continue;
        }
        let hint = choice.group.as_deref().unwrap_or(&choice.value);
        let inferred_brand = BrandIcon::for_provider_or_model(&format!(
            "{} {} {}",
            choice.label, choice.value, hint
        ));
        let brand = if inferred_brand == BrandIcon::QioQio {
            BrandIcon::for_agent_backend(owner_backend)
        } else {
            inferred_brand
        };
        let label = clean_model_display_label(&choice.label, &choice.value);
        let src_name = choice
            .group
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{} ACP", owner_backend.short_label()));
        let route_note = if locale == Locale::ZhCn {
            format!("经由 {} ACP", owner_backend.short_label())
        } else {
            format!("Via {} ACP", owner_backend.short_label())
        };
        let requires_agent_switch = (!is_direct_active_acp).then_some(owner_backend);
        let base_tooltip = format_tooltip_detail(
            &label,
            &choice.value,
            &src_name,
            None,
            &route_note,
            choice.description.as_deref(),
        );
        let tooltip_detail = if let Some(target_agent) = requires_agent_switch {
            let switch_hint = if locale == Locale::ZhCn {
                format!(
                    "需切换到 {} Agent 才能使用此模型",
                    target_agent.short_label()
                )
            } else {
                format!(
                    "Switch to {} agent to use this model",
                    target_agent.short_label()
                )
            };
            format!("{switch_hint}\n{base_tooltip}")
        } else {
            base_tooltip
        };
        let subtitle = format!(
            "{src_name} {} {}",
            choice.value,
            choice.description.as_deref().unwrap_or("")
        );
        rows.push(PickerModelRow {
            id: choice.value.clone(),
            label,
            subtitle,
            source_tag: Some(owner_backend.short_label().to_owned()),
            tooltip_detail,
            // ACP-backed models belong to their owning ACP agent rail key (`acp:*`),
            // never polluting upper vendor buckets (e.g. ZCode's qwen/doubao under Zhipu).
            provider_key: acp_rail_key(owner_backend),
            brand,
            origin: PickerModelOrigin::LiveAcp(owner_backend),
            is_live_acp: is_direct_active_acp,
            is_mock: false,
            requires_agent_switch,
        });
    }
}

/// Computes the ordered unified list of model picker rows.
///
/// - **Antigravity (`AcpAntigravity`)**: strictly isolated to its own official `agy acp` models
///   (hard anti-abuse redline — never reverse-proxied or mixed into the cross-agent pool).
/// - **All other agents (`Native`/QioQio, `Claude Code`, `Codex`, `ZCode`, `Pi`)**:
///   1. Active ACP backend's own live ACP models (direct native path),
///   2. Unified `qioqiod` Gateway pool (all ready catalog models, OAuth subscriptions, and
///      configured/scanned providers incl. ZCode — routed via loopback `qioqiod` `/v1` proxy),
///   3. Probed ACP-only models of other supported agents, locked until the agent changes,
///   4. Static mock catalog strictly when `is_dev_mode && !is_acp`.
pub fn assemble_model_picker_catalog(
    store_snap: &crate::state::DesktopStore,
) -> Vec<PickerModelRow> {
    assemble_model_picker_catalog_for_backend(store_snap, store_snap.active_agent_backend)
}

/// Computes the ordered unified list of model picker rows for a specific target `live_backend`.
pub fn assemble_model_picker_catalog_for_backend(
    store_snap: &crate::state::DesktopStore,
    live_backend: AgentBackend,
) -> Vec<PickerModelRow> {
    let locale = store_snap.active_locale();
    let is_acp = live_backend != AgentBackend::Native;
    let is_dev_mode = store_snap.is_dev_mode();
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();

    // Hard redline: Antigravity stays strictly on official `agy acp` only.
    if live_backend == AgentBackend::AcpAntigravity {
        push_acp_choices_for_backend(
            store_snap,
            AgentBackend::AcpAntigravity,
            true,
            locale,
            &mut seen,
            &mut rows,
        );
        return rows;
    }

    // 1. Active ACP backend's own live ACP models first (native direct path)
    if is_acp {
        push_acp_choices_for_backend(
            store_snap,
            live_backend,
            true,
            locale,
            &mut seen,
            &mut rows,
        );
    }

    let gw_route_note = if is_acp {
        if locale == Locale::ZhCn {
            format!("跨 Agent · 经由 QioQio 网关代理至 {}", live_backend.short_label())
        } else {
            format!("Cross-agent · Via QioQio Gateway into {}", live_backend.short_label())
        }
    } else if locale == Locale::ZhCn {
        "经由 QioQio 本地网关".to_owned()
    } else {
        "Via QioQio Gateway".to_owned()
    };

    // 2. Unified `qioqiod` Gateway Pool (catalog + OAuth subscriptions + API-key/local providers)
    let ready_provider_ids = ready_native_provider_ids(store_snap);
    for m in &store_snap.live_model_catalog {
        if !m.enabled || ready_provider_ids.is_empty() || is_forbidden_abuse_provider_id(&m.id) {
            continue;
        }
        let (prov_str, short_tag) = if m.providers.is_empty() {
            (
                tr(locale, "Gateway", "本地网关").to_owned(),
                tr(locale, "Gateway", "网关").to_owned(),
            )
        } else {
            let ready_provs: Vec<&str> = m
                .providers
                .iter()
                .filter(|pid| ready_provider_ids.contains(pid.as_str()))
                .map(String::as_str)
                .collect();
            if ready_provs.is_empty() {
                continue;
            }
            let mut labels: Vec<String> = Vec::new();
            for pid in &ready_provs {
                let lbl = store_snap
                    .live_providers
                    .iter()
                    .find(|p| p.id == *pid)
                    .map(short_provider_tag)
                    .or_else(|| {
                        store_snap
                            .live_subscriptions
                            .iter()
                            .find(|s| s.id == *pid || s.adapter_id == *pid)
                            .map(short_subscription_tag)
                    })
                    .unwrap_or_else(|| (*pid).to_owned());
                if !labels.contains(&lbl) {
                    labels.push(lbl);
                }
            }
            let tag = labels
                .first()
                .cloned()
                .unwrap_or_else(|| ready_provs[0].to_owned());
            (labels.join(", "), tag)
        };
        if seen.insert(m.id.clone()) {
            let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, prov_str));
            let label = clean_model_display_label(&m.label, &m.id);
            let override_ctx = store_snap.configured_model_limits(&m.id)
                .and_then(|v| v.context_window).map(|n| n.to_string());
            let ctx = override_ctx.as_deref().or_else(|| (!m.context.trim().is_empty()).then_some(m.context.as_str()));
            let tooltip_detail =
                format_tooltip_detail(&label, &m.id, &prov_str, ctx, &gw_route_note, None);
            let subtitle = format!("{prov_str} {} {}", m.id, ctx.unwrap_or_default());
            rows.push(PickerModelRow {
                id: m.id.clone(),
                label,
                subtitle,
                source_tag: Some(short_tag),
                tooltip_detail,
                provider_key: provider_filter_key(brand),
                brand,
                origin: PickerModelOrigin::GatewayCatalog,
                is_live_acp: false,
                is_mock: false,
                requires_agent_switch: None,
            });
        }
    }

    for sub in &store_snap.live_subscriptions {
        if !sub.enabled
            || !sub.token_stored
            || is_forbidden_abuse_provider_id(&sub.id)
            || is_forbidden_abuse_provider_id(&sub.adapter_id)
        {
            continue;
        }
        let short_tag = short_subscription_tag(sub);
        // Only show human-readable email identity (with `@`) in hover tooltip; omit raw UUID hashes.
        let email_hint = sub
            .account_identity
            .as_deref()
            .map(str::trim)
            .filter(|s| s.contains('@'));
        let mut src_parts = vec![sub.label.trim().to_owned()];
        if let Some(plan) = sub
            .plan_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !sub
                .label
                .to_ascii_lowercase()
                .contains(&plan.to_ascii_lowercase())
        {
            src_parts.push(plan.to_owned());
        }
        if let Some(email) = email_hint {
            src_parts.push(email.to_owned());
        }
        let source_desc = src_parts.join(" · ");

        let sub_models = sub.available_models.iter().cloned().chain(
            sub.discovered_models
                .iter()
                .filter(|m| m.available)
                .map(|m| m.id.clone()),
        );
        for mid in sub_models {
            if is_forbidden_abuse_provider_id(&mid) {
                continue;
            }
            if seen.insert(mid.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{mid} {}", sub.adapter_id));
                let label = clean_model_display_label(&mid, &mid);
                let tooltip_detail = format_tooltip_detail(
                    &label,
                    &mid,
                    &source_desc,
                    None,
                    &gw_route_note,
                    None,
                );
                let subtitle = format!("{short_tag} {source_desc} {mid}");
                rows.push(PickerModelRow {
                    id: mid,
                    label,
                    subtitle,
                    source_tag: Some(short_tag.clone()),
                    tooltip_detail,
                    provider_key: provider_filter_key(brand),
                    brand,
                    origin: PickerModelOrigin::GatewaySubscription,
                    is_live_acp: false,
                    is_mock: false,
                    requires_agent_switch: None,
                });
            }
        }
    }

    for prov in &store_snap.live_providers {
        if !prov.enabled
            || (!prov.key_stored && !prov.is_local())
            || is_forbidden_abuse_provider_id(&prov.id)
            || is_forbidden_abuse_provider_id(&prov.name)
        {
            continue;
        }
        let short_tag = short_provider_tag(prov);
        if let Some(ref discovered) = prov.discovered_models {
            for mid in discovered {
                if is_forbidden_abuse_provider_id(mid) {
                    continue;
                }
                if seen.insert(mid.clone()) {
                    let brand = BrandIcon::for_provider_or_model(&format!(
                        "{mid} {short_tag} {}",
                        prov.base_url
                    ));
                    let label = clean_model_display_label(mid, mid);
                    let ctx = prov.model_limits.get(mid).and_then(|v| v.context_window).map(|n| n.to_string());
                    let tooltip_detail = format_tooltip_detail(
                        &label,
                        mid,
                        &short_tag,
                        ctx.as_deref(),
                        &gw_route_note,
                        None,
                    );
                    let subtitle = format!("{short_tag} {mid}");
                    rows.push(PickerModelRow {
                        id: mid.clone(),
                        label,
                        subtitle,
                        source_tag: Some(short_tag.clone()),
                        tooltip_detail,
                        provider_key: provider_filter_key(brand),
                        brand,
                        origin: PickerModelOrigin::GatewayProvider,
                        is_live_acp: false,
                        is_mock: false,
                        requires_agent_switch: None,
                    });
                }
            }
        }
    }

    // Real ACP choices retain dedup priority over mock models with matching IDs.
    let mut external_rows = Vec::new();
    for owner in [
        AgentBackend::AcpZcode,
        AgentBackend::AcpCodeBuddy,
        AgentBackend::AcpClaudeCode,
        AgentBackend::AcpCodex,
        AgentBackend::AcpPi,
    ] {
        if owner != live_backend {
            push_acp_choices_for_backend(
                store_snap, owner, false, locale, &mut seen, &mut external_rows,
            );
        }
    }

    // 3. Static mock catalog strictly for Developer Mode in Native mode
    if is_dev_mode && !is_acp {
        let mock_route = if locale == Locale::ZhCn {
            "内置静态 Mock（仅开发者模式）"
        } else {
            "Built-in static mock (Developer Mode only)"
        };
        for m in catalog_models() {
            if seen.insert(m.id.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, m.provider));
                let ctx_label = if m.context_limit >= 1_000_000 {
                    format!("{}M", m.context_limit / 1_000_000)
                } else {
                    format!("{}k", m.context_limit / 1_000)
                };
                let tooltip_detail = format_tooltip_detail(
                    &m.display_name,
                    &m.id,
                    &m.provider,
                    Some(&ctx_label),
                    mock_route,
                    None,
                );
                let subtitle = format!("{} {} {ctx_label}", m.provider, m.id);
                rows.push(PickerModelRow {
                    id: m.id.clone(),
                    label: m.display_name,
                    subtitle,
                    source_tag: None,
                    tooltip_detail,
                    provider_key: provider_filter_key(brand),
                    brand,
                    origin: PickerModelOrigin::StaticMock,
                    is_live_acp: false,
                    is_mock: true,
                    requires_agent_switch: None,
                });
            }
        }
    }

    // 4. Already-probed external models are visible below the active choices in search.
    rows.extend(external_rows);

    rows
}

/// Returns `true` when `short_tag` is a relay/aggregator channel distinct from the model's
/// native vendor family (e.g. `OpenRouter` serving `z-ai/glm-5.3` or `anthropic/claude-*`),
/// meaning the UI should explicitly surface the channel badge alongside the model label.
#[must_use]
pub(crate) fn is_relay_channel_for_model(model_id: &str, short_tag: &str) -> bool {
    let tag = short_tag.trim();
    if tag.is_empty() || model_id.trim().is_empty() {
        return false;
    }
    let vendor_key = provider_filter_key(BrandIcon::for_provider_or_model(model_id));
    !source_tag_matches_vendor(vendor_key, tag)
}

/// Resolves the active Gateway upstream channel `(short_tag, detail_source)` for `(backend, model_id)`.
/// Returns `None` for direct/live ACP models (including `AcpAntigravity` and `AcpCodeBuddy`, which
/// never proxy through `qioqiod`, as well as any model natively advertised by `backend`) or when no
/// ready Gateway provider matches `model_id`.
#[must_use]
pub(crate) fn resolve_active_model_channel_info(
    store_snap: &crate::state::DesktopStore,
    backend: AgentBackend,
    model_id: &str,
) -> Option<(String, String)> {
    let mid = model_id.trim();
    if mid.is_empty()
        || matches!(
            backend,
            AgentBackend::AcpAntigravity | AgentBackend::AcpCodeBuddy
        )
    {
        return None;
    }
    if backend != AgentBackend::Native
        && store_snap
            .dynamic_acp_models_for_backend(backend)
            .iter()
            .any(|c| c.value == mid)
    {
        return None;
    }
    let ready_ids = ready_native_provider_ids(store_snap);
    if ready_ids.is_empty() {
        return None;
    }
    // 1. Exact Gateway catalog entry
    if let Some(cat) = store_snap
        .live_model_catalog
        .iter()
        .find(|m| m.enabled && m.id == mid)
    {
        let mut short_tags = Vec::new();
        let mut detail_names = Vec::new();
        for pid in &cat.providers {
            if !ready_ids.contains(pid.as_str()) {
                continue;
            }
            if let Some(prov) = store_snap.live_providers.iter().find(|p| p.id == *pid) {
                let tag = short_provider_tag(prov);
                let detail = prov.display_name().trim().to_owned();
                if !short_tags.contains(&tag) {
                    short_tags.push(tag);
                }
                if !detail.is_empty() && !detail_names.contains(&detail) {
                    detail_names.push(detail);
                }
            } else if let Some(sub) = store_snap
                .live_subscriptions
                .iter()
                .find(|s| s.id == *pid || s.adapter_id == *pid)
            {
                let tag = short_subscription_tag(sub);
                let detail = sub.label.trim().to_owned();
                if !short_tags.contains(&tag) {
                    short_tags.push(tag);
                }
                if !detail.is_empty() && !detail_names.contains(&detail) {
                    detail_names.push(detail);
                }
            }
        }
        if let Some(first_tag) = short_tags.first().cloned() {
            let detail = if detail_names.is_empty() {
                short_tags.join(", ")
            } else {
                detail_names.join(", ")
            };
            return Some((first_tag, detail));
        }
    }
    // 2. Ready Gateway provider's discovered models
    if let Some(prov) = store_snap.live_providers.iter().find(|p| {
        ready_ids.contains(p.id.as_str())
            && p.discovered_models
                .as_ref()
                .is_some_and(|ms| ms.iter().any(|m| m == mid))
    }) {
        let tag = short_provider_tag(prov);
        let detail = prov.display_name().trim().to_owned();
        return Some((tag.clone(), if detail.is_empty() { tag } else { detail }));
    }
    // 3. Ready Gateway OAuth subscription
    if let Some(sub) = store_snap.live_subscriptions.iter().find(|s| {
        s.enabled
            && s.token_stored
            && (s.available_models.iter().any(|m| m == mid)
                || s.discovered_models
                    .iter()
                    .any(|m| m.available && m.id == mid))
    }) {
        let tag = short_subscription_tag(sub);
        let detail = sub.label.trim().to_owned();
        return Some((tag.clone(), if detail.is_empty() { tag } else { detail }));
    }
    None
}

/// Returns `true` when a catalog row belongs to left-rail filter key `rail_key`.
/// For `"openrouter"`, matches both `openrouter/*` models and models from other vendors
/// relayed through the `OpenRouter` channel (e.g. `z-ai/glm-5.3`).
pub(super) fn row_matches_vendor_rail(row: &PickerModelRow, rail_key: &str) -> bool {
    if row.provider_key == rail_key {
        return true;
    }
    rail_key == "openrouter"
        && row
            .source_tag
            .as_deref()
            .is_some_and(|tag| tag.eq_ignore_ascii_case("openrouter"))
}

/// Resolves the effective left-rail selection key against the current catalog so stale
/// selections automatically fall back to `None` (`All`).
#[must_use]
pub(super) fn resolve_effective_rail_key<'a>(
    selected: Option<&'a str>,
    rows: &[PickerModelRow],
) -> Option<&'a str> {
    let key = selected?;
    if key == FAVORITES_PROVIDER_KEY {
        return Some(key);
    }
    if rows.iter().any(|r| row_matches_vendor_rail(r, key)) {
        Some(key)
    } else {
        None
    }
}

/// Applies Option 3 left-rail filtering + search query:
/// - `All` (`None`): shows currently usable models (`!r.is_disabled()`) when query is empty so
///   external ACP-only models never spam the default list; when searching, matching external ACP
///   models also appear below usable matches (disabled with explicit switch guidance).
/// - `Favorites`: favorited usable models.
/// - Upper vendor key (`claude`, `openai`, `zhipu`, ...): strictly currently usable models for that vendor.
/// - ACP agent key (`acp:zcode`, `acp:claude`, ...): all models owned by that ACP agent (unlocked
///   when active, or disabled with a switch action when viewing another agent).
#[must_use]
pub(super) fn filter_model_picker_rows_with_catalog(
    store_snap: &crate::state::DesktopStore,
    rows: Vec<PickerModelRow>,
) -> Vec<PickerModelRow> {
    let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
    let effective_rail =
        resolve_effective_rail_key(store_snap.model_picker_provider.as_deref(), &rows);

    rows.into_iter()
        .filter(|r| {
            let prov_ok = match effective_rail {
                None => !r.is_disabled() || !query.is_empty(),
                Some(FAVORITES_PROVIDER_KEY) => {
                    !r.is_disabled() && store_snap.is_favorite_model(&r.id)
                }
                Some(p) if parse_acp_rail_key(p).is_some() => r.provider_key == p,
                Some(p) => !r.is_disabled() && row_matches_vendor_rail(r, p),
            };
            let q_ok = query.is_empty()
                || r.label.to_ascii_lowercase().contains(&query)
                || r.id.to_ascii_lowercase().contains(&query)
                || r.subtitle.to_ascii_lowercase().contains(&query);
            prov_ok && q_ok
        })
        .collect()
}

#[must_use]
pub fn filtered_model_picker_rows(store_snap: &crate::state::DesktopStore) -> Vec<PickerModelRow> {
    let rows = assemble_model_picker_catalog(store_snap);
    filter_model_picker_rows_with_catalog(store_snap, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::http_client::GatewayProviderSummary;

    fn sample_provider(id: &str, name: &str, base_url: &str, protocol: &str) -> GatewayProviderSummary {
        GatewayProviderSummary {
            model_limits: Default::default(),
            id: id.to_owned(),
            name: name.to_owned(),
            base_url: base_url.to_owned(),
            protocol: protocol.to_owned(),
            key_stored: true,
            local: Some(false),
            enabled: true,
            health: "ok".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: None,
            auth_type: Some("api_key".to_owned()),
        }
    }

    #[test]
    fn external_model_has_localized_switch_guidance_but_runnable_model_does_not() {
        let mut model = PickerModelRow {
            id: "model".into(),
            label: "Model".into(),
            subtitle: String::new(),
            source_tag: None,
            tooltip_detail: String::new(),
            provider_key: acp_rail_key(AgentBackend::AcpCodex),
            brand: BrandIcon::OpenAi,
            origin: PickerModelOrigin::LiveAcp(AgentBackend::AcpCodex),
            is_live_acp: false,
            is_mock: false,
            requires_agent_switch: Some(AgentBackend::AcpCodex),
        };
        assert!(model.is_disabled());
        assert_eq!(model.agent_switch_label(Locale::ZhCn).as_deref(), Some("需切换到 Codex"));
        assert_eq!(model.agent_switch_label(Locale::EnUs).as_deref(), Some("Switch to Codex"));
        model.requires_agent_switch = None;
        assert!(!model.is_disabled());
        assert_eq!(model.agent_switch_label(Locale::ZhCn), None);
    }

    #[test]
    fn imported_gateway_providers_use_real_upstream_channel_not_zcode() {
        let openrouter = sample_provider(
            "zcode-openrouter",
            "OpenRouter (ZCode)",
            "https://openrouter.ai/api/v1",
            "openai-compat",
        );
        assert_eq!(short_provider_tag(&openrouter), "OpenRouter");

        let bigmodel_from_cc = sample_provider(
            "claude-code-settings",
            "Claude Code (settings.json)",
            "https://open.bigmodel.cn/api/anthropic",
            "anthropic",
        );
        assert_eq!(short_provider_tag(&bigmodel_from_cc), "BigModel");

        let deepseek = sample_provider(
            "zcode-deepseek",
            "DeepSeek (ZCode)",
            "https://api.deepseek.com/v1",
            "openai-compat",
        );
        assert_eq!(short_provider_tag(&deepseek), "DeepSeek");

        let opencode = sample_provider(
            "zcode-opencode-go-messages",
            "OpenCode Go (Anthropic) (ZCode)",
            "https://opencode.ai/zen/v1",
            "anthropic",
        );
        assert_eq!(short_provider_tag(&opencode), "OpenCode");

        let relay = sample_provider(
            "zcode-new-provider-4",
            "openkey.world (ZCode)",
            "https://gateway.openkey.world",
            "anthropic",
        );
        assert_eq!(short_provider_tag(&relay), "openkey.world");

        // Under Zhipu filter, OpenRouter is a relay channel so its tag must stay visible,
        // while direct BigModel matches the Zhipu vendor icon.
        assert!(!source_tag_matches_vendor("zhipu", "OpenRouter"));
        assert!(source_tag_matches_vendor("zhipu", "BigModel"));
        assert!(source_tag_matches_vendor("openai", "Codex"));
        assert!(is_relay_channel_for_model("z-ai/glm-5.3", "OpenRouter"));
        assert!(!is_relay_channel_for_model("glm-5.3", "BigModel"));
        assert!(is_relay_channel_for_model("anthropic/claude-sonnet-5.5", "OpenRouter"));
        assert!(!is_relay_channel_for_model("claude-sonnet-4-5", "Anthropic"));
        assert!(!is_relay_channel_for_model("openrouter/free", "OpenRouter"));

        let relayed_glm = PickerModelRow {
            id: "z-ai/glm-5.3".into(),
            label: "z-ai/glm-5.3".into(),
            subtitle: "OpenRouter z-ai/glm-5.3".into(),
            source_tag: Some("OpenRouter".into()),
            tooltip_detail: String::new(),
            provider_key: "zhipu",
            brand: BrandIcon::Zhipu,
            origin: PickerModelOrigin::GatewayCatalog,
            is_live_acp: false,
            is_mock: false,
            requires_agent_switch: None,
        };
        assert!(row_matches_vendor_rail(&relayed_glm, "zhipu"));
        assert!(row_matches_vendor_rail(&relayed_glm, "openrouter"));
        assert!(!row_matches_vendor_rail(&relayed_glm, "openai"));
    }

    #[test]
    fn direct_acp_models_never_resolve_to_gateway_provider_channel() {
        use std::sync::Arc;

        use crate::infra::logging::TracingRingBuffer;
        use crate::state::{AcpConfigChoice, AcpDynamicConfigOption, DesktopStore};

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = DesktopStore::bootstrap(
            rt,
            dir.path().join("desktop.toml"),
            dir.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        store.live_providers = vec![sample_provider(
            "zcode-volcengine",
            "火山方舟 Agent Plan (ZCode)",
            "https://ark.cn-beijing.volces.com/api/v3",
            "openai-compat",
        )];
        store.live_model_catalog = vec![qioqio_contract::api::Model {
            id: "deepseek-v4.1-flash".to_owned(),
            label: "DeepSeek-V4.1-Flash".to_owned(),
            alias: None,
            context: "256k".to_owned(),
            providers: vec!["zcode-volcengine".to_owned()],
            enabled: true,
            api_family: None,
            default_route: None,
            provider_entries: None,
        }];

        // Native backend uses Gateway -> truthfully resolves to Volcengine.
        assert_eq!(
            resolve_active_model_channel_info(&store, AgentBackend::Native, "deepseek-v4.1-flash"),
            Some((
                "Volcengine".to_owned(),
                "火山方舟 Agent Plan (ZCode)".to_owned(),
            ))
        );

        // CodeBuddy ACP never proxies through qioqiod Gateway, even before live probe finishes.
        assert_eq!(
            resolve_active_model_channel_info(
                &store,
                AgentBackend::AcpCodeBuddy,
                "deepseek-v4.1-flash"
            ),
            None
        );

        // Another ACP backend (e.g. ZCode) owning the same model ID natively also runs direct ACP.
        store.acp_config_options.insert(
            AgentBackend::AcpZcode,
            vec![AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value: Some("deepseek-v4.1-flash".to_owned()),
                choices: vec![AcpConfigChoice {
                    value: "deepseek-v4.1-flash".to_owned(),
                    label: "DeepSeek-V4.1-Flash".to_owned(),
                    group: None,
                    description: None,
                    meta: None,
                }],
            }],
        );
        assert_eq!(
            resolve_active_model_channel_info(
                &store,
                AgentBackend::AcpZcode,
                "deepseek-v4.1-flash"
            ),
            None
        );

        // Cross-agent Gateway model under Claude Code (not natively owned by Claude Code) still
        // truthfully shows the Gateway channel.
        assert_eq!(
            resolve_active_model_channel_info(
                &store,
                AgentBackend::AcpClaudeCode,
                "deepseek-v4.1-flash"
            ),
            Some((
                "Volcengine".to_owned(),
                "火山方舟 Agent Plan (ZCode)".to_owned(),
            ))
        );
    }
}
