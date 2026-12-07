use super::*;

pub(super) fn ready_native_provider_ids(store: &crate::state::DesktopStore) -> std::collections::HashSet<&str> {
    let mut ids = std::collections::HashSet::new();
    for prov in &store.live_providers {
        if prov.enabled && (prov.key_stored || prov.is_local()) {
            ids.insert(prov.id.as_str());
        }
    }
    for sub in &store.live_subscriptions {
        if sub.enabled && sub.token_stored {
            ids.insert(sub.id.as_str());
            ids.insert(sub.adapter_id.as_str());
        }
    }
    ids
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerModelRow {
    pub id: String,
    pub label: String,
    pub subtitle: String,
    pub provider_key: &'static str,
    pub brand: BrandIcon,
    pub is_live_acp: bool,
    pub is_mock: bool,
}

pub(super) fn format_clean_model_subtitle(
    source: &str,
    raw_id: &str,
    display_label: &str,
    context: Option<&str>,
    extra: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let s = source.trim();
    if !s.is_empty() {
        parts.push(s.to_owned());
    }
    let id_t = raw_id.trim();
    let lbl_t = display_label.trim();
    if !id_t.is_empty() && !id_t.eq_ignore_ascii_case(lbl_t) {
        parts.push(id_t.to_owned());
    }
    if let Some(ctx) = context.map(str::trim).filter(|v| !v.is_empty()) {
        parts.push(ctx.to_owned());
    }
    if let Some(ex) = extra.map(str::trim).filter(|v| !v.is_empty()) {
        parts.push(ex.to_owned());
    }
    parts.join(" · ")
}

pub(super) fn provider_filter_key(brand: BrandIcon) -> &'static str {
    match brand {
        BrandIcon::Claude | BrandIcon::Anthropic => "claude",
        BrandIcon::OpenAi => "openai",
        BrandIcon::Zhipu => "zhipu",
        BrandIcon::DeepSeek => "deepseek",
        BrandIcon::Gemini | BrandIcon::Antigravity => "gemini",
        BrandIcon::OpenRouter => "openrouter",
        _ => "other",
    }
}

/// Computes the ordered list of model picker rows (filtered by active Agent Runtime,
/// provider/favorites rail selection, and search query) shared by UI rendering and keyboard nav.
pub fn assemble_model_picker_catalog(store_snap: &crate::state::DesktopStore) -> Vec<PickerModelRow> {
    let locale = store_snap.active_locale();
    let live_backend = store_snap.active_agent_backend;
    let is_acp = live_backend != AgentBackend::Native;
    let is_dev_mode = store_snap.is_dev_mode();
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();

    if is_acp {
        for choice in store_snap.dynamic_acp_models_for_active_backend() {
            if seen.insert(choice.value.clone()) {
                let hint = choice.group.as_deref().unwrap_or(&choice.value);
                let inferred_brand = BrandIcon::for_provider_or_model(&format!(
                    "{} {} {}",
                    choice.label, choice.value, hint
                ));
                let brand = if inferred_brand == BrandIcon::QioQio {
                    BrandIcon::for_agent_backend(live_backend)
                } else {
                    inferred_brand
                };
                let src = choice
                    .group
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{} ACP", live_backend.short_label()));
                let subtitle = format_clean_model_subtitle(
                    &src,
                    &choice.value,
                    &choice.label,
                    None,
                    choice.description.as_deref(),
                );
                rows.push(PickerModelRow {
                    id: choice.value.clone(),
                    label: choice.label.clone(),
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: true,
                    is_mock: false,
                });
            }
        }
        return rows;
    }

    let ready_provider_ids = ready_native_provider_ids(store_snap);
    for m in &store_snap.live_model_catalog {
        if !m.enabled || ready_provider_ids.is_empty() {
            continue;
        }
        let prov_str = if m.providers.is_empty() {
            tr(locale, "Gateway", "本地网关").to_owned()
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
            ready_provs.join(", ")
        };
        if seen.insert(m.id.clone()) {
            let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, prov_str));
            let label = if m.label.trim().is_empty() {
                m.id.clone()
            } else {
                m.label.clone()
            };
            let subtitle = format_clean_model_subtitle(
                &prov_str,
                &m.id,
                &label,
                Some(m.context.as_str()),
                None,
            );
            rows.push(PickerModelRow {
                id: m.id.clone(),
                label,
                subtitle,
                provider_key: provider_filter_key(brand),
                brand,
                is_live_acp: false,
                is_mock: false,
            });
        }
    }

    for sub in &store_snap.live_subscriptions {
        if !sub.enabled || !sub.token_stored {
            continue;
        }
        let acct = sub
            .account_identity
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let plan = sub
            .plan_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut src_parts = vec![sub.label.trim().to_owned()];
        if let Some(p) = plan
            && !sub.label.to_ascii_lowercase().contains(&p.to_ascii_lowercase())
        {
            src_parts.push(p.to_owned());
        }
        if let Some(a) = acct {
            src_parts.push(a.to_owned());
        }
        let source_desc = src_parts.join(" · ");

        let sub_models = sub.available_models.iter().cloned().chain(
            sub.discovered_models
                .iter()
                .filter(|m| m.available)
                .map(|m| m.id.clone()),
        );
        for mid in sub_models {
            if seen.insert(mid.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{mid} {}", sub.adapter_id));
                let subtitle = format_clean_model_subtitle(&source_desc, &mid, &mid, None, None);
                rows.push(PickerModelRow {
                    id: mid.clone(),
                    label: mid,
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: false,
                    is_mock: false,
                });
            }
        }
    }

    for prov in &store_snap.live_providers {
        if !prov.enabled || (!prov.key_stored && !prov.is_local()) {
            continue;
        }
        if let Some(ref discovered) = prov.discovered_models {
            for mid in discovered {
                if seen.insert(mid.clone()) {
                    let brand = BrandIcon::for_provider_or_model(&format!(
                        "{mid} {} {}",
                        prov.id, prov.name
                    ));
                    let subtitle = format_clean_model_subtitle(
                        prov.display_name(),
                        mid,
                        mid,
                        None,
                        None,
                    );
                    rows.push(PickerModelRow {
                        id: mid.clone(),
                        label: mid.clone(),
                        subtitle,
                        provider_key: provider_filter_key(brand),
                        brand,
                        is_live_acp: false,
                        is_mock: false,
                    });
                }
            }
        }
    }

    if is_dev_mode {
        for m in catalog_models() {
            if seen.insert(m.id.clone()) {
                let brand = BrandIcon::for_provider_or_model(&format!("{} {}", m.id, m.provider));
                let ctx_label = if m.context_limit >= 1_000_000 {
                    format!("{}M", m.context_limit / 1_000_000)
                } else {
                    format!("{}k", m.context_limit / 1_000)
                };
                let subtitle = format_clean_model_subtitle(
                    &m.provider,
                    &m.id,
                    &m.display_name,
                    Some(&ctx_label),
                    None,
                );
                rows.push(PickerModelRow {
                    id: m.id.clone(),
                    label: m.display_name,
                    subtitle,
                    provider_key: provider_filter_key(brand),
                    brand,
                    is_live_acp: false,
                    is_mock: true,
                });
            }
        }
    }

    rows
}

#[must_use]
pub fn filtered_model_picker_rows(store_snap: &crate::state::DesktopStore) -> Vec<PickerModelRow> {
    let rows = assemble_model_picker_catalog(store_snap);
    let query = store_snap.model_picker_query.trim().to_ascii_lowercase();
    let selected_provider = store_snap.model_picker_provider.as_deref();
    let available_provider_keys: std::collections::HashSet<&'static str> =
        rows.iter().map(|r| r.provider_key).collect();

    rows.into_iter()
        .filter(|r| {
            let prov_ok = match selected_provider {
                None => true,
                Some(FAVORITES_PROVIDER_KEY) => store_snap.is_favorite_model(&r.id),
                Some(p) => !available_provider_keys.contains(p) || r.provider_key == p,
            };
            let q_ok = query.is_empty()
                || r.label.to_ascii_lowercase().contains(&query)
                || r.id.to_ascii_lowercase().contains(&query)
                || r.subtitle.to_ascii_lowercase().contains(&query);
            prov_ok && q_ok
        })
        .collect()
}
