use qioqio_profiles::{ProfileConfig, UserAuxConfig};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::settings::{
    PendingSettingsDiff, SettingScope, SettingsChange, build_setting_change, effort_label,
    parse_effort, resolve_plugin_id, toggle_setting_change,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Polarity {
    Enable,
    Disable,
    Toggle,
}

fn contains_secret_mutation_intent(lower: &str) -> bool {
    let hard_markers = [
        "api_key",
        "api key",
        "apikey",
        "secret",
        "password",
        "passwd",
        "credential",
        "sk-",
        "bearer ",
        "密钥",
        "密码",
        "凭据",
        "令牌",
    ];
    if hard_markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if lower.contains("token")
        && !lower.contains("max_tokens")
        && !lower.contains("max tokens")
        && !lower.contains("output token")
        && !lower.contains("token limit")
        && !lower.contains("token budget")
    {
        return true;
    }
    false
}

fn split_nl_clauses(input: &str) -> Vec<String> {
    let mut normalized = input
        .replace(['，', ',', '；', ';'], "\n")
        .replace("并且", "\n")
        .replace("同时", "\n")
        .replace("而且", "\n")
        .replace("然后", "\n");
    for sep in [" and then ", " and ", " then "] {
        let mut rebuilt = String::with_capacity(normalized.len());
        let mut rest = normalized.as_str();
        while let Some(idx) = rest.to_ascii_lowercase().find(sep) {
            rebuilt.push_str(&rest[..idx]);
            rebuilt.push('\n');
            rest = &rest[idx + sep.len()..];
        }
        rebuilt.push_str(rest);
        normalized = rebuilt;
    }
    normalized
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn detect_polarity(lower: &str, raw: &str) -> Option<Polarity> {
    let disable_en = [
        "disable", "turn off", "switch off", "deactivate", "off", "false", "no ",
    ];
    let enable_en = [
        "enable", "turn on", "switch on", "activate", "on", "true",
    ];
    let disable_zh = ["关闭", "禁用", "停用", "关掉", "取消"];
    let enable_zh = ["开启", "打开", "启用", "打开", "设为开"];

    if disable_zh.iter().any(|k| raw.contains(k))
        || disable_en.iter().any(|k| has_word_or_phrase(lower, k.trim()))
    {
        return Some(Polarity::Disable);
    }
    if enable_zh.iter().any(|k| raw.contains(k))
        || enable_en.iter().any(|k| has_word_or_phrase(lower, k.trim()))
    {
        return Some(Polarity::Enable);
    }
    if raw.contains("切换") || has_word_or_phrase(lower, "toggle") {
        return Some(Polarity::Toggle);
    }
    None
}

fn has_word_or_phrase(haystack: &str, needle: &str) -> bool {
    if needle.contains(' ') {
        return haystack.contains(needle);
    }
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok == needle)
}

fn extract_signed_integer(text: &str) -> Option<i64> {
    let mut num_buf = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_digit() {
            if num_buf.is_empty() && i > 0 && chars[i - 1] == '-' {
                num_buf.push('-');
            }
            num_buf.push(ch);
        } else if !num_buf.is_empty() {
            break;
        }
    }
    if num_buf.is_empty() || num_buf == "-" {
        None
    } else {
        num_buf.parse::<i64>().ok()
    }
}

fn extract_plugin_token(lower: &str, raw: &str) -> Option<&'static str> {
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if let Some(pid) = resolve_plugin_id(tok) {
            return Some(pid);
        }
    }
    if lower.contains("blind review")
        || lower.contains("clean critic")
        || raw.contains("盲审")
        || raw.contains("独立评审")
    {
        return Some("m08_clean_critic");
    }
    if lower.contains("scaffolds") || raw.contains("脚手架") {
        return Some("m12_temporary_scaffolds");
    }
    if lower.contains("safety guard") || raw.contains("安全护栏") {
        return Some("m10_safety_guard");
    }
    if lower.contains("deterministic verifier") || raw.contains("确定性验证") {
        return Some("m07_deterministic_verifier");
    }
    if lower.contains("context hygiene") || raw.contains("上下文压缩") {
        return Some("m05_context_hygiene");
    }
    if lower.contains("blackboard") || raw.contains("黑板") {
        return Some("m04_state_blackboard");
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn parse_clause(
    clause: &str,
    inherited_polarity: Option<Polarity>,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Result<(Option<SettingsChange>, Option<Polarity>), String> {
    let lower = clause.to_ascii_lowercase();
    let explicit_pol = detect_polarity(&lower, clause);
    let pol = explicit_pol.or(inherited_polarity);

    // 1. Language switch
    if lower.contains("chinese")
        || clause.contains("中文")
        || clause.contains("简体")
        || has_word_or_phrase(&lower, "zh")
        || lower.contains("zh-cn")
    {
        let ch = build_setting_change("language", "zh-CN", profile, user_aux, scope, locale)?;
        return Ok((Some(ch), explicit_pol));
    }
    if lower.contains("english")
        || clause.contains("英文")
        || clause.contains("英语")
        || has_word_or_phrase(&lower, "en")
        || lower.contains("en-us")
    {
        let ch = build_setting_change("language", "en-US", profile, user_aux, scope, locale)?;
        return Ok((Some(ch), explicit_pol));
    }

    // 1b. Per-response output cap: checked before the session token budget because the
    //     phrase "model max_tokens" also contains "max_tokens". `auto` / `0` restores the
    //     adaptive mode.
    if lower.contains("model.max_tokens")
        || lower.contains("model max_tokens")
        || lower.contains("model max tokens")
        || lower.contains("max_output_tokens")
        || lower.contains("max output tokens")
        || lower.contains("output max tokens")
        || clause.contains("输出上限")
        || clause.contains("单次输出")
    {
        let auto = lower.contains("auto") || clause.contains("自动");
        let value = match (auto, extract_signed_integer(clause)) {
            (_, Some(n)) if n < 0 => return Err("model.max_tokens must be > 0".to_owned()),
            (_, Some(0)) | (true, _) => "auto".to_owned(),
            (false, Some(n)) => n.to_string(),
            (false, None) => {
                return Err("missing numeric value for model.max_tokens".to_owned());
            }
        };
        let ch = build_setting_change("model.max_tokens", &value, profile, user_aux, scope, locale)?;
        return Ok((Some(ch), explicit_pol));
    }

    // 2. Budget limits (reject <= 0 cleanly!)
    let budget_key = if lower.contains("max_steps")
        || lower.contains("max steps")
        || has_word_or_phrase(&lower, "steps")
        || clause.contains("步数")
    {
        Some("max_steps")
    } else if lower.contains("max_tokens") || lower.contains("max tokens") || lower.contains("token budget") {
        Some("max_tokens")
    } else if lower.contains("max_wall_secs")
        || lower.contains("wall secs")
        || lower.contains("timeout")
        || clause.contains("超时")
    {
        Some("max_wall_secs")
    } else {
        None
    };
    if let Some(bkey) = budget_key {
        let Some(val) = extract_signed_integer(clause) else {
            return Err(format!("missing numeric value for {bkey}"));
        };
        if val <= 0 {
            return Err(format!("{bkey} must be > 0 (got {val})"));
        }
        let ch = build_setting_change(bkey, &val.to_string(), profile, user_aux, scope, locale)?;
        return Ok((Some(ch), explicit_pol));
    }

    // 3. Reasoning effort
    if (lower.contains("effort") || lower.contains("reasoning") || clause.contains("推理") || clause.contains("思考"))
        && !lower.contains("sandwich")
        && !clause.contains("三明治")
    {
        for tok in clause.split(|c: char| c.is_whitespace() || c == '=' || c == ':') {
            if let Some(eff) = parse_effort(tok) {
                let eff_str = effort_label(eff);
                let ch = build_setting_change("reasoning_effort", eff_str, profile, user_aux, scope, locale)?;
                return Ok((Some(ch), explicit_pol));
            }
        }
    }

    // 4. Role executor switches (e.g. worker -> acp:pi_agent)
    let role_key = if lower.contains("planner") {
        Some("planner_executor")
    } else if lower.contains("reviewer") {
        Some("reviewer_executor")
    } else if lower.contains("worker") {
        Some("worker_executor")
    } else {
        None
    };
    if let Some(rk) = role_key {
        for (needle, target) in [
            ("pi_agent", "acp:pi_agent"),
            ("pi-acp", "acp:pi_agent"),
            ("pi", "acp:pi_agent"),
            ("claude", "acp:claude_code"),
            ("codex", "acp:codex"),
            ("codebuddy", "acp:codebuddy"),
            ("gemini", "acp:gemini_cli"),
            ("opencode", "acp:opencode"),
            ("native", "native"),
        ] {
            if has_word_or_phrase(&lower, needle) {
                let ch = build_setting_change(rk, target, profile, user_aux, scope, locale)?;
                return Ok((Some(ch), explicit_pol));
            }
        }
    }

    // 5. Network / Sandbox backend
    if lower.contains("network") || clause.contains("网络") || lower.contains("whitelist") || clause.contains("白名单") || clause.contains("离线") {
        if lower.contains("offline") || clause.contains("离线") {
            let ch = build_setting_change("network_mode", "offline", profile, user_aux, scope, locale)?;
            return Ok((Some(ch), explicit_pol));
        }
        if lower.contains("whitelist") || lower.contains("scoped_whitelist") || clause.contains("白名单") {
            let ch = build_setting_change("network_mode", "scoped_whitelist", profile, user_aux, scope, locale)?;
            return Ok((Some(ch), explicit_pol));
        }
    }
    if lower.contains("sandbox") || clause.contains("沙箱") {
        for (needle, target) in [
            ("git_worktree", "git_worktree"),
            ("worktree", "git_worktree"),
            ("docker", "docker"),
            ("local", "local"),
        ] {
            if has_word_or_phrase(&lower, needle) {
                let ch = build_setting_change("sandbox_backend", target, profile, user_aux, scope, locale)?;
                return Ok((Some(ch), explicit_pol));
            }
        }
    }

    // 6. Boolean / Toggle switches
    let target_key = if lower.contains("sandbox mode")
        || lower.contains("sandbox_tier")
        || clause.contains("沙箱档位")
        || clause.contains("沙箱模式")
    {
        Some("sandbox_mode")
    } else if lower.contains("bell") || clause.contains("响铃") || clause.contains("铃声") {
        Some("bell_on_idle")
    } else if lower.contains("self_heal")
        || lower.contains("self-heal")
        || lower.contains("selfheal")
        || clause.contains("自愈")
    {
        Some("self_heal")
    } else if lower.contains("heal_interval")
        || clause.contains("自愈间隔")
        || clause.contains("重试间隔")
    {
        Some("self_heal_interval_secs")
    } else if lower.contains("hud") || clause.contains("泳道") {
        Some("hud_enabled")
    } else if lower.contains("hitl") || lower.contains("approval") || clause.contains("审批") || clause.contains("人工确认") {
        Some("hitl_enabled")
    } else if lower.contains("ast_grep") || lower.contains("ast-grep") {
        Some("m01.enable_ast_grep")
    } else if lower.contains("codemode") || lower.contains("code_mode") {
        Some("m03.enable_codemode")
    } else if lower.contains("reasoning sandwich") || lower.contains("sandwich") || clause.contains("三明治") {
        Some("m09.enable_reasoning_sandwich")
    } else if lower.contains("loop detection") || clause.contains("循环检测") {
        Some("m12.loop_detection_enabled")
    } else if lower.contains("reflector") || clause.contains("反思") {
        Some("m12.reflector_enabled")
    } else if lower.contains("dehydrator") || clause.contains("脱水") {
        Some("m13.enable_dehydrator")
    } else if lower.contains("terse") || clause.contains("精简") {
        Some("m13.terse_worker_mode")
    } else if lower.contains("slot_clock") || lower.contains("slot clock") || clause.contains("时钟") {
        Some("m13.slot_clock_enabled")
    } else if lower.contains("m13") || lower.contains("compressor") || clause.contains("压缩器") {
        Some("m13_output_compressor")
    } else {
        extract_plugin_token(&lower, clause)
    };

    if let Some(key) = target_key {
        let change = match pol {
            Some(Polarity::Enable) => build_setting_change(key, "true", profile, user_aux, scope, locale)?,
            Some(Polarity::Disable) => build_setting_change(key, "false", profile, user_aux, scope, locale)?,
            Some(Polarity::Toggle) => toggle_setting_change(key, profile, user_aux, scope, locale)?,
            None => return Ok((None, None)),
        };
        return Ok((Some(change), explicit_pol));
    }

    Ok((None, explicit_pol))
}

pub fn parse_nl_settings_with_context(
    input: &str,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Result<PendingSettingsDiff, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(tr(locale, TextKey::NlUnsupportedErr).to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if contains_secret_mutation_intent(&lower) {
        return Err(tr(locale, TextKey::NlSecretRejectedErr).to_owned());
    }

    let clauses = split_nl_clauses(trimmed);
    let mut changes: Vec<SettingsChange> = Vec::new();
    let mut inherited_pol: Option<Polarity> = None;

    for clause in clauses {
        let (maybe_change, explicit_pol) =
            parse_clause(&clause, inherited_pol, profile, user_aux, scope, locale)?;
        if let Some(pol) = explicit_pol {
            inherited_pol = Some(pol);
        }
        if let Some(ch) = maybe_change
            && !changes.iter().any(|existing| existing.key == ch.key)
        {
            changes.push(ch);
        }
    }

    if changes.is_empty() {
        return Err(tr(locale, TextKey::NlUnsupportedErr).to_owned());
    }

    Ok(PendingSettingsDiff {
        instruction: trimmed.to_owned(),
        changes,
    })
}

/// Deterministic offline bilingual NL `/settings` parser (`staged_tests` public seam).
pub fn parse_nl_settings_instruction(input: &str) -> Result<PendingSettingsDiff, String> {
    parse_nl_settings_with_context(
        input,
        &ProfileConfig::default(),
        &UserAuxConfig::default(),
        SettingScope::Session,
        Locale::EnUs,
    )
}
