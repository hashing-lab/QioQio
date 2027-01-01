use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use super::scanner::{ScannerEnv, clean_secret, dedup_push_path, json_str};
use super::{AuthKind, CredSourceKind, ScanReport, ScannedCredential, canonical_provider_name};

pub(crate) fn is_forbidden_antigravity_provider(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
        || lower.starts_with("agy:")
        || lower.ends_with("-agy")
        || lower.ends_with("_agy")
}

fn is_forbidden_zcode_provider(raw: &str) -> bool {
    is_forbidden_antigravity_provider(raw)
}

fn zcode_default_endpoint(raw_id: &str) -> (Option<&'static str>, Option<&'static str>) {
    let lower = raw_id.trim().to_ascii_lowercase();
    if lower.contains("anthropic") || lower.contains("claude") || lower.contains("messages") {
        (Some("https://api.anthropic.com"), Some("anthropic"))
    } else if lower.contains("deepseek") {
        (Some("https://api.deepseek.com/v1"), Some("openai"))
    } else if lower.contains("openrouter") {
        (Some("https://openrouter.ai/api/v1"), Some("openai"))
    } else if lower.contains("openai") {
        (Some("https://api.openai.com/v1"), Some("openai"))
    } else if lower.contains("bigmodel") || lower.contains("zhipu") || lower.contains("glm") {
        if lower.contains("coding") {
            (
                Some("https://open.bigmodel.cn/api/coding/paas/v4"),
                Some("openai"),
            )
        } else {
            (Some("https://open.bigmodel.cn/api/paas/v4"), Some("openai"))
        }
    } else if lower.contains("volcengine") {
        (
            Some("https://ark.cn-beijing.volces.com/api/v3"),
            Some("openai"),
        )
    } else if lower.contains("moonshot") || lower.contains("kimi") {
        (Some("https://api.moonshot.cn/v1"), Some("openai"))
    } else if lower.contains("minimax") {
        (Some("https://api.minimax.chat/v1"), Some("openai"))
    } else if lower.contains("siliconflow") {
        (Some("https://api.siliconflow.cn/v1"), Some("openai"))
    } else if lower.contains("qwen") || lower.contains("dashscope") {
        (
            Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
            Some("openai"),
        )
    } else if lower.contains("gemini") || lower.contains("google") {
        (
            Some("https://generativelanguage.googleapis.com/v1beta/openai"),
            Some("openai"),
        )
    } else {
        (None, Some("openai"))
    }
}

fn collect_zcode_models_value(val: &Value, out: &mut Vec<String>) {
    let mut push = |s: &str| {
        let clean = s.trim();
        if !clean.is_empty() && !out.iter().any(|x| x == clean) {
            out.push(clean.to_owned());
        }
    };
    match val {
        Value::String(s) => push(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                } else if let Some(obj) = item.as_object()
                    && let Some(id) = json_str(obj, &["id", "modelId", "model", "name"])
                {
                    push(id);
                }
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if v.get("enabled").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                if let Some(id) = v
                    .get("id")
                    .or_else(|| v.get("modelId"))
                    .and_then(Value::as_str)
                {
                    push(id);
                } else {
                    push(k);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn scan_zcode(env: &ScannerEnv, report: &mut ScanReport) {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(d) = &env.zcode_home {
        dedup_push_path(&mut dirs, &mut seen, d.clone());
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut dirs, &mut seen, h.join(".zcode"));
        }
    }
    for dir in dirs {
        let v2 = dir.join("v2");
        let pcfg = v2.join("provider_config.json");
        if pcfg.is_file() {
            parse_zcode_provider_config_file(&pcfg, &mut report.credentials, &mut report.warnings);
        }
        let cfg = v2.join("config.json");
        if cfg.is_file() {
            parse_zcode_config_file(&cfg, &mut report.credentials, &mut report.warnings);
        }
    }
}

pub(crate) fn parse_zcode_provider_config_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed ZCode provider_config.json: {}", path.display()));
        return;
    };
    let Some(rules) = val
        .pointer("/config/providerConfigRules/providerRules")
        .and_then(Value::as_array)
    else {
        return;
    };
    for rule in rules {
        let Some(obj) = rule.as_object() else {
            continue;
        };
        if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let raw_id = json_str(obj, &["providerId"]).unwrap_or("zcode-provider");
        let tpl_id = json_str(obj, &["templateId"]).unwrap_or(raw_id);
        if is_forbidden_zcode_provider(raw_id) || is_forbidden_zcode_provider(tpl_id) {
            continue;
        }
        let Some(cfg) = obj.get("config").and_then(Value::as_object) else {
            continue;
        };
        let access = cfg.get("access").and_then(Value::as_object);
        let Some(api_key) = access.and_then(|a| {
            clean_secret(json_str(
                a,
                &["apiKey", "api_key", "authToken", "token", "accessToken"],
            ))
        }) else {
            continue;
        };
        let api_obj = cfg.get("api").and_then(Value::as_object);
        let (def_url, def_adapter) = zcode_default_endpoint(tpl_id);
        let base_url = api_obj
            .and_then(|a| clean_secret(json_str(a, &["baseUrl", "baseURL"])))
            .or_else(|| def_url.map(str::to_owned));
        let Some(base_url) = base_url else {
            continue;
        };
        let api_type = api_obj.and_then(|a| json_str(a, &["type"])).unwrap_or("");
        let adapter_kind = if api_type.contains("anthropic") {
            Some("anthropic".to_owned())
        } else if api_type.contains("gemini") {
            Some("gemini".to_owned())
        } else {
            def_adapter.map(str::to_owned)
        };
        let mut models = Vec::new();
        for field in [
            "personalModelIds",
            "modelOrder",
            "models",
            "modelList",
            "availableModels",
            "customModels",
            "defaultModel",
        ] {
            if let Some(mv) = cfg.get(field) {
                collect_zcode_models_value(mv, &mut models);
            }
        }
        out.push(ScannedCredential {
            provider: canonical_provider_name(raw_id),
            source: CredSourceKind::ZCode,
            auth_kind: AuthKind::ApiKey,
            secret: Some(api_key),
            base_url: Some(base_url),
            adapter_kind,
            model_hint: models.first().cloned(),
            models,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}

pub(crate) fn parse_zcode_config_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed ZCode config.json: {}", path.display()));
        return;
    };
    let Some(providers) = val.get("provider").and_then(Value::as_object) else {
        return;
    };
    for (key, pval) in providers {
        if is_forbidden_zcode_provider(key) {
            continue;
        }
        let Some(obj) = pval.as_object() else {
            continue;
        };
        let opts = obj.get("options").and_then(Value::as_object);
        let Some(api_key) = opts
            .and_then(|o| clean_secret(json_str(o, &["apiKey", "api_key", "authToken", "token"])))
        else {
            continue;
        };
        let (def_url, def_adapter) = zcode_default_endpoint(key);
        let base_url = opts
            .and_then(|o| clean_secret(json_str(o, &["baseURL", "baseUrl"])))
            .or_else(|| def_url.map(str::to_owned));
        let Some(base_url) = base_url else {
            continue;
        };
        let kind = json_str(obj, &["kind"]).unwrap_or("");
        let adapter_kind = if kind.eq_ignore_ascii_case("anthropic") {
            Some("anthropic".to_owned())
        } else if kind.eq_ignore_ascii_case("gemini") {
            Some("gemini".to_owned())
        } else {
            def_adapter.map(str::to_owned)
        };
        let mut models = Vec::new();
        for field in ["models", "modelList", "availableModels", "defaultModel"] {
            if let Some(mv) = obj.get(field) {
                collect_zcode_models_value(mv, &mut models);
            }
        }
        out.push(ScannedCredential {
            provider: canonical_provider_name(key),
            source: CredSourceKind::ZCode,
            auth_kind: AuthKind::ApiKey,
            secret: Some(api_key),
            base_url: Some(base_url),
            adapter_kind,
            model_hint: models.first().cloned(),
            models,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}
