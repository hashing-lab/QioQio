//! 本机 Provider 只读自动探测与安全缓存导入。
//!
//! - 支持探测本机运行中的模型服务（Ollama / LM Studio / vLLM / llama.cpp）与本机
//!   Agent / 工具只读配置（`~/.claude/settings.json`、`~/.codex/config.toml` + `auth.json`、
//!   `~/.config/opencode/opencode.json`、`~/.pi/agent/models.json`、`~/.cc-switch/`、Magpie）。
//! - 严守安全红线：绝不通过 Control API 返回明文密钥，扫描结果仅携带掩码；完整密钥仅暂存于
//!   进程内带 TTL 的只读缓存，待用户显式确认导入时直接写入本机 Keychain。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use http::Method;
use qioqio_contract::ProviderProtocol;
use qioqio_policy::providers::ProviderRegistry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::launch::format_unix_rfc3339;
use crate::providers::{http_request_bytes, parse_http_url_full};

const SCAN_SESSION_MAX: usize = 8;
const SCAN_SESSION_TTL: Duration = Duration::from_secs(15 * 60);
const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const SQLITE_QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MODELS_PER_PROVIDER: usize = 50;

/// 可覆盖的本机服务探测地址（生产使用默认端口，单测注入 ephemeral 回环地址）。
#[derive(Debug, Clone)]
pub struct LocalProbeEndpoints {
    pub ollama_tags_url: Option<String>,
    pub ollama_base_url: Option<String>,
    pub lmstudio_models_url: Option<String>,
    pub lmstudio_base_url: Option<String>,
    pub vllm_models_url: Option<String>,
    pub vllm_base_url: Option<String>,
    pub llamacpp_models_url: Option<String>,
    pub llamacpp_base_url: Option<String>,
}

impl Default for LocalProbeEndpoints {
    fn default() -> Self {
        Self {
            ollama_tags_url: Some("http://127.0.0.1:11434/api/tags".to_string()),
            ollama_base_url: Some("http://127.0.0.1:11434/v1".to_string()),
            lmstudio_models_url: Some("http://127.0.0.1:1234/v1/models".to_string()),
            lmstudio_base_url: Some("http://127.0.0.1:1234/v1".to_string()),
            vllm_models_url: Some("http://127.0.0.1:8000/v1/models".to_string()),
            vllm_base_url: Some("http://127.0.0.1:8000/v1".to_string()),
            llamacpp_models_url: Some("http://127.0.0.1:8080/v1/models".to_string()),
            llamacpp_base_url: Some("http://127.0.0.1:8080/v1".to_string()),
        }
    }
}

/// Control API 对外返回的脱敏本机探测候选项（绝不含明文密钥）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProviderCandidateView {
    pub id: String,
    pub source: String,
    pub source_label: String,
    pub config_path: String,
    pub name: String,
    pub base_url: String,
    pub protocol: ProviderProtocol,
    pub local: bool,
    pub has_key: bool,
    pub api_key_masked: String,
    pub models: Vec<String>,
    pub already_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_provider_id: Option<String>,
}

/// `POST /api/providers/scan-local` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProviderScanResult {
    pub scan_id: String,
    pub scanned_at: String,
    pub items: Vec<LocalProviderCandidateView>,
}

/// `POST /api/providers/scan-local/import` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProviderImportResult {
    pub imported: usize,
    pub updated: usize,
    pub skipped: usize,
    pub failed: usize,
    pub provider_ids: Vec<String>,
    pub errors: Vec<String>,
}

/// 进程内缓存候选项（持有可选明文密钥；永不实现 Serialize，Debug 强制脱敏）。
#[derive(Clone)]
pub struct ScannedProviderInternal {
    pub view: LocalProviderCandidateView,
    pub api_key: Option<String>,
}

impl std::fmt::Debug for ScannedProviderInternal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScannedProviderInternal")
            .field("view", &self.view)
            .field("has_api_key", &self.api_key.is_some())
            .finish()
    }
}

#[derive(Debug, Clone)]
struct RawCandidate {
    source: &'static str,
    source_label: String,
    config_path: String,
    name: String,
    base_url: String,
    protocol: ProviderProtocol,
    local: bool,
    api_key: Option<String>,
    models: Vec<String>,
}

struct CachedLocalScan {
    scan_id: String,
    created_at: Instant,
    items: Vec<ScannedProviderInternal>,
}

/// 最近扫描会话缓存（仅进程内内存；最多保留 8 次，15 分钟过期）。
#[derive(Default)]
pub struct LocalProviderScanStore {
    sessions: Mutex<VecDeque<CachedLocalScan>>,
}

impl std::fmt::Debug for LocalProviderScanStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .sessions
            .lock()
            .map(|g| g.len())
            .unwrap_or(0);
        f.debug_struct("LocalProviderScanStore")
            .field("sessions", &count)
            .finish()
    }
}

impl LocalProviderScanStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 保存一次扫描快照并返回脱敏视图。
    pub fn store(
        &self,
        items: Vec<ScannedProviderInternal>,
        scanned_at: String,
    ) -> LocalProviderScanResult {
        let scan_id = format!("lscan-{}", uuid::Uuid::new_v4().simple());
        let views = items.iter().map(|i| i.view.clone()).collect();
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_expired_scans(&mut guard);
        while guard.len() >= SCAN_SESSION_MAX {
            guard.pop_front();
        }
        guard.push_back(CachedLocalScan {
            scan_id: scan_id.clone(),
            created_at: Instant::now(),
            items,
        });
        LocalProviderScanResult {
            scan_id,
            scanned_at,
            items: views,
        }
    }

    /// 按 `scan_id` 与勾选 `item_ids` 取出待导入的内部候选项。
    ///
    /// # Errors
    /// `scan_id` 不存在/已过期，或 `item_ids` 为空/无匹配项。
    pub fn get_selected(
        &self,
        scan_id: &str,
        item_ids: &[String],
    ) -> Result<Vec<ScannedProviderInternal>, String> {
        if item_ids.is_empty() {
            return Err("itemIds cannot be empty".into());
        }
        let wanted: BTreeSet<&str> = item_ids.iter().map(String::as_str).collect();
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_expired_scans(&mut guard);
        let Some(session) = guard.iter().rev().find(|s| s.scan_id == scan_id) else {
            return Err("scan session not found or expired; please rescan".into());
        };
        let selected: Vec<ScannedProviderInternal> = session
            .items
            .iter()
            .filter(|item| wanted.contains(item.view.id.as_str()))
            .cloned()
            .collect();
        if selected.is_empty() {
            return Err("no matching items found in scan session".into());
        }
        Ok(selected)
    }
}

fn prune_expired_scans(sessions: &mut VecDeque<CachedLocalScan>) {
    sessions.retain(|s| s.created_at.elapsed() <= SCAN_SESSION_TTL);
}

#[must_use]
pub fn now_unix_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_unix_rfc3339(secs)
}

#[must_use]
pub fn normalize_base_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

#[must_use]
pub fn normalize_url_key(raw: &str) -> String {
    normalize_base_url(raw).to_ascii_lowercase()
}

/// 生成与前端展示规则一致的脱敏 API Key 字符串。
#[must_use]
pub fn mask_api_key(raw: Option<&str>, local: bool) -> String {
    let cleaned = raw.map(str::trim).unwrap_or("");
    if cleaned.is_empty() {
        return if local {
            "无需密钥".to_string()
        } else {
            "未配置密钥".to_string()
        };
    }
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= 8 {
        let prefix: String = chars.iter().take(2).collect();
        return format!("{prefix}••••••••");
    }
    let prefix: String = chars.iter().take(4).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••••••{suffix}")
}

fn format_display_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(h) = home
        && let Ok(rel) = path.strip_prefix(h)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

fn is_self_qioqio_loop_url(raw_url: &str, extra_self_ports: &[u16]) -> bool {
    let Ok((host, port, _, _)) = parse_http_url_full(raw_url) else {
        return true;
    };
    let h = host.trim().to_ascii_lowercase();
    let is_loopback = h == "127.0.0.1" || h == "localhost" || h == "::1";
    if !is_loopback {
        return false;
    }
    (18080..=18082).contains(&port) || extra_self_ports.contains(&port)
}

fn is_local_service_host(raw_url: &str) -> bool {
    let Ok((host, _, _, _)) = parse_http_url_full(raw_url) else {
        return false;
    };
    let h = host.trim().to_ascii_lowercase();
    h == "127.0.0.1" || h == "localhost" || h == "::1"
}

fn dedup_models(models: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in models {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
            if out.len() >= MAX_MODELS_PER_PROVIDER {
                break;
            }
        }
    }
    out
}

fn infer_protocol(hint: Option<&str>, base_url: &str) -> ProviderProtocol {
    let h = hint.unwrap_or("").to_ascii_lowercase();
    let u = base_url.to_ascii_lowercase();
    if h.contains("anthropic") || h.contains("claude") || u.contains("anthropic") {
        ProviderProtocol::Anthropic
    } else if h.contains("gemini") || h.contains("google") || u.contains("googleapis") {
        ProviderProtocol::Gemini
    } else if h.contains("responses") {
        ProviderProtocol::OpenaiResponses
    } else if h == "openai-chat" {
        ProviderProtocol::OpenaiChat
    } else {
        ProviderProtocol::OpenaiCompat
    }
}

/// 扫描本机运行中的模型服务与只读配置文件。
pub async fn scan_local_providers(
    home_dir: Option<&Path>,
    existing: Option<&ProviderRegistry>,
    probe_local_services: bool,
    probe_endpoints: Option<&LocalProbeEndpoints>,
    self_ports: &[u16],
) -> Vec<ScannedProviderInternal> {
    let mut raw = Vec::new();

    if probe_local_services {
        let endpoints = probe_endpoints.cloned().unwrap_or_default();
        raw.extend(probe_local_model_services(&endpoints).await);
    }

    if let Some(home) = home_dir {
        raw.extend(scan_cc_switch_db(home).await);
        raw.extend(scan_cc_switch_json(home));
        raw.extend(scan_claude_settings(home));
        raw.extend(scan_codex_config(home));
        raw.extend(scan_zcode_config(home));
        raw.extend(scan_opencode_config(home));
        raw.extend(scan_pi_models(home));
        raw.extend(scan_magpie_providers(home));
    }

    finalize_candidates(raw, existing, self_ports)
}

fn finalize_candidates(
    raw: Vec<RawCandidate>,
    existing: Option<&ProviderRegistry>,
    self_ports: &[u16],
) -> Vec<ScannedProviderInternal> {
    let existing_list = existing.map(ProviderRegistry::list).unwrap_or_default();
    let mut dedup_keys = BTreeSet::new();
    let mut out = Vec::new();

    for item in raw {
        if is_forbidden_zcode_provider(&item.name)
            || is_forbidden_zcode_provider(&item.base_url)
            || is_forbidden_zcode_provider(item.source)
        {
            continue;
        }
        let normalized_url = normalize_base_url(&item.base_url);
        if normalized_url.is_empty() || is_self_qioqio_loop_url(&normalized_url, self_ports) {
            continue;
        }
        let clean_key = item
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let local = item.local || is_local_service_host(&normalized_url);
        let has_key = clean_key.is_some();
        let masked = mask_api_key(clean_key.as_deref(), local);
        let dedup_key = format!(
            "{}|{}|{:?}|{}",
            item.source,
            normalize_url_key(&normalized_url),
            item.protocol,
            item.name.trim().to_ascii_lowercase()
        );
        if !dedup_keys.insert(dedup_key) {
            continue;
        }

        let target_url_key = normalize_url_key(&normalized_url);
        let matched = existing_list
            .iter()
            .find(|p| normalize_url_key(&p.base_url) == target_url_key);
        let scan_item_id = format!("scan-{}", out.len() + 1);
        let name = if item.name.trim().is_empty() {
            item.source_label.clone()
        } else {
            item.name.trim().to_string()
        };

        out.push(ScannedProviderInternal {
            view: LocalProviderCandidateView {
                id: scan_item_id,
                source: item.source.to_string(),
                source_label: item.source_label,
                config_path: item.config_path,
                name,
                base_url: normalized_url,
                protocol: item.protocol,
                local,
                has_key,
                api_key_masked: masked,
                models: dedup_models(item.models),
                already_configured: matched.is_some(),
                matched_provider_id: matched.map(|m| m.id.clone()),
            },
            api_key: clean_key,
        });
    }

    out
}

async fn probe_local_model_services(endpoints: &LocalProbeEndpoints) -> Vec<RawCandidate> {
    let (ollama, lmstudio, vllm, llamacpp) = tokio::join!(
        probe_ollama(endpoints),
        probe_openai_local(
            endpoints.lmstudio_models_url.as_deref(),
            endpoints.lmstudio_base_url.as_deref(),
            "LM Studio",
            "LM Studio（本机）",
            false,
        ),
        probe_openai_local(
            endpoints.vllm_models_url.as_deref(),
            endpoints.vllm_base_url.as_deref(),
            "vLLM / MLX",
            "vLLM / MLX（本机）",
            true,
        ),
        probe_openai_local(
            endpoints.llamacpp_models_url.as_deref(),
            endpoints.llamacpp_base_url.as_deref(),
            "llama.cpp",
            "llama.cpp（本机）",
            true,
        ),
    );
    let mut out = Vec::new();
    for item in [ollama, lmstudio, vllm, llamacpp].into_iter().flatten() {
        out.push(item);
    }
    out
}

async fn probe_ollama(endpoints: &LocalProbeEndpoints) -> Option<RawCandidate> {
    let probe_url = endpoints.ollama_tags_url.as_deref()?;
    let base_url = endpoints.ollama_base_url.as_deref()?;
    let (status, bytes) =
        http_request_bytes(Method::GET, probe_url, &[], None, LOCAL_PROBE_TIMEOUT)
            .await
            .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    let models_arr = json.get("models")?.as_array()?;
    let models = models_arr
        .iter()
        .filter_map(|m| {
            m.get("name")
                .or_else(|| m.get("model"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect();
    Some(RawCandidate {
        source: "local_service",
        source_label: "Ollama".to_string(),
        config_path: probe_url.to_string(),
        name: "Ollama（本机）".to_string(),
        base_url: base_url.to_string(),
        protocol: ProviderProtocol::OpenaiCompat,
        local: true,
        api_key: None,
        models,
    })
}

async fn probe_openai_local(
    probe_url: Option<&str>,
    base_url: Option<&str>,
    source_label: &str,
    display_name: &str,
    require_list_shape: bool,
) -> Option<RawCandidate> {
    let probe_url = probe_url?;
    let base_url = base_url?;
    let (status, bytes) =
        http_request_bytes(Method::GET, probe_url, &[], None, LOCAL_PROBE_TIMEOUT)
            .await
            .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    if require_list_shape && json.get("object").and_then(Value::as_str) != Some("list") {
        return None;
    }
    let data = json.get("data")?.as_array()?;
    let models: Vec<String> = data
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(ToString::to_string))
        .collect();
    if require_list_shape && models.is_empty() {
        return None;
    }
    Some(RawCandidate {
        source: "local_service",
        source_label: source_label.to_string(),
        config_path: probe_url.to_string(),
        name: display_name.to_string(),
        base_url: base_url.to_string(),
        protocol: ProviderProtocol::OpenaiCompat,
        local: true,
        api_key: None,
        models,
    })
}

async fn scan_cc_switch_db(home: &Path) -> Vec<RawCandidate> {
    let db_path = home.join(".cc-switch/cc-switch.db");
    if !db_path.is_file() {
        return Vec::new();
    }
    let sqlite_bin = Path::new("/usr/bin/sqlite3");
    if !sqlite_bin.exists() {
        return Vec::new();
    }
    let query = "SELECT id, app_type, name, settings_config, website_url, is_current FROM providers ORDER BY is_current DESC, sort_index ASC, created_at ASC;";
    let mut cmd = tokio::process::Command::new(sqlite_bin);
    cmd.arg("-readonly")
        .arg("-json")
        .arg(&db_path)
        .arg(query)
        .stdin(std::process::Stdio::null());
    let Ok(Ok(output)) = tokio::time::timeout(SQLITE_QUERY_TIMEOUT, cmd.output()).await else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(rows) = serde_json::from_str::<Vec<Value>>(trimmed) else {
        return Vec::new();
    };
    let display_path = format_display_path(&db_path, Some(home));
    rows.iter()
        .filter_map(|row| parse_cc_switch_row(row, &display_path))
        .collect()
}

fn parse_cc_switch_row(row: &Value, display_path: &str) -> Option<RawCandidate> {
    let app_type = row
        .get("app_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let row_name = row.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let settings_raw = row.get("settings_config").and_then(Value::as_str)?;
    let cfg: Value = serde_json::from_str(settings_raw).ok()?;

    match app_type.as_str() {
        "claude" | "claude-desktop" => {
            let env = cfg.get("env")?.as_object()?;
            let base_url = env
                .get("ANTHROPIC_BASE_URL")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let api_key = non_empty_str(
                env.get("ANTHROPIC_AUTH_TOKEN")
                    .or_else(|| env.get("ANTHROPIC_API_KEY"))
                    .and_then(Value::as_str),
            );
            if base_url.is_none() && api_key.is_none() {
                return None;
            }
            let url = base_url.unwrap_or_else(|| "https://api.anthropic.com".to_string());
            let mut models = Vec::new();
            for key in [
                "ANTHROPIC_MODEL",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            ] {
                if let Some(m) = non_empty_str(env.get(key).and_then(Value::as_str)) {
                    models.push(m);
                }
            }
            let label = if row_name.is_empty() {
                "Claude Provider (cc-switch)".to_string()
            } else {
                format!("{row_name} (cc-switch)")
            };
            Some(RawCandidate {
                source: "cc-switch",
                source_label: "cc-switch".to_string(),
                config_path: display_path.to_string(),
                name: label,
                base_url: url,
                protocol: ProviderProtocol::Anthropic,
                local: false,
                api_key,
                models,
            })
        }
        "codex" => {
            let auth = cfg.get("auth");
            let api_key = non_empty_str(
                auth.and_then(|a| {
                    a.get("OPENAI_API_KEY")
                        .or_else(|| a.get("api_key"))
                        .or_else(|| a.get("apiKey"))
                })
                .and_then(Value::as_str),
            );
            let auth_url = non_empty_str(
                auth.and_then(|a| {
                    a.get("OPENAI_BASE_URL")
                        .or_else(|| a.get("base_url"))
                        .or_else(|| a.get("baseUrl"))
                })
                .and_then(Value::as_str),
            );
            let parsed_toml = cfg
                .get("config")
                .and_then(Value::as_str)
                .map(parse_codex_toml)
                .unwrap_or_default();
            let base_url = parsed_toml.base_url.or(auth_url);
            if base_url.is_none() && api_key.is_none() {
                return None;
            }
            let url = base_url.unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            let protocol = match parsed_toml.wire_api.as_deref() {
                Some("responses") | None => ProviderProtocol::OpenaiResponses,
                Some("chat") => ProviderProtocol::OpenaiChat,
                Some(_) => ProviderProtocol::OpenaiCompat,
            };
            let name_base = if !row_name.is_empty() {
                row_name.to_string()
            } else if let Some(n) = parsed_toml.provider_name {
                n
            } else {
                "Codex Provider".to_string()
            };
            Some(RawCandidate {
                source: "cc-switch",
                source_label: "cc-switch".to_string(),
                config_path: display_path.to_string(),
                name: format!("{name_base} (cc-switch)"),
                base_url: url,
                protocol,
                local: false,
                api_key,
                models: parsed_toml.model.into_iter().collect(),
            })
        }
        "opencode" => {
            let opts = cfg.get("options").and_then(Value::as_object);
            let base_url = non_empty_str(
                opts.and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
                    .or_else(|| cfg.get("baseURL"))
                    .or_else(|| cfg.get("baseUrl"))
                    .and_then(Value::as_str),
            )?;
            let api_key = non_empty_str(
                opts.and_then(|o| o.get("apiKey").or_else(|| o.get("api_key")))
                    .or_else(|| cfg.get("apiKey"))
                    .and_then(Value::as_str),
            );
            let npm = cfg.get("npm").and_then(Value::as_str);
            let protocol = infer_protocol(npm, &base_url);
            let models = cfg
                .get("models")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            let name_base = if row_name.is_empty() {
                cfg.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("OpenCode Provider")
            } else {
                row_name
            };
            Some(RawCandidate {
                source: "cc-switch",
                source_label: "cc-switch".to_string(),
                config_path: display_path.to_string(),
                name: format!("{name_base} (cc-switch)"),
                base_url,
                protocol,
                local: false,
                api_key,
                models,
            })
        }
        "gemini" => {
            let env = cfg.get("env").and_then(Value::as_object);
            let base_url = non_empty_str(
                env.and_then(|e| {
                    e.get("GOOGLE_GEMINI_BASE_URL")
                        .or_else(|| e.get("GEMINI_BASE_URL"))
                })
                .and_then(Value::as_str),
            );
            let api_key = non_empty_str(
                env.and_then(|e| e.get("GEMINI_API_KEY"))
                    .and_then(Value::as_str),
            );
            if base_url.is_none() && api_key.is_none() {
                return None;
            }
            let url = base_url
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com/v1beta".to_string());
            let name_base = if row_name.is_empty() {
                "Gemini Provider"
            } else {
                row_name
            };
            Some(RawCandidate {
                source: "cc-switch",
                source_label: "cc-switch".to_string(),
                config_path: display_path.to_string(),
                name: format!("{name_base} (cc-switch)"),
                base_url: url,
                protocol: ProviderProtocol::Gemini,
                local: false,
                api_key,
                models: Vec::new(),
            })
        }
        _ => None,
    }
}

fn scan_cc_switch_json(home: &Path) -> Vec<RawCandidate> {
    let path = home.join(".cc-switch/config.json");
    let Some(json) = read_json_file(&path) else {
        return Vec::new();
    };
    let display = format_display_path(&path, Some(home));
    extract_generic_provider_entries(&json, "cc-switch", "cc-switch", &display)
}

fn scan_claude_settings(home: &Path) -> Vec<RawCandidate> {
    let path = home.join(".claude/settings.json");
    let Some(json) = read_json_file(&path) else {
        return Vec::new();
    };
    let Some(env) = json.get("env").and_then(Value::as_object) else {
        return Vec::new();
    };
    let base_url = non_empty_str(env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str));
    let api_key = non_empty_str(
        env.get("ANTHROPIC_AUTH_TOKEN")
            .or_else(|| env.get("ANTHROPIC_API_KEY"))
            .and_then(Value::as_str),
    );
    if base_url.is_none() && api_key.is_none() {
        return Vec::new();
    }
    let resolved_url = base_url.unwrap_or_else(|| "https://api.anthropic.com".to_string());
    let mut models = Vec::new();
    for key in [
        "ANTHROPIC_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    ] {
        if let Some(m) = non_empty_str(env.get(key).and_then(Value::as_str)) {
            models.push(m);
        }
    }
    vec![RawCandidate {
        source: "agent",
        source_label: "Claude Code".to_string(),
        config_path: format_display_path(&path, Some(home)),
        name: "Claude Code".to_string(),
        base_url: resolved_url,
        protocol: ProviderProtocol::Anthropic,
        local: false,
        api_key,
        models,
    }]
}

#[derive(Default)]
struct CodexTomlExtract {
    model: Option<String>,
    provider_name: Option<String>,
    base_url: Option<String>,
    wire_api: Option<String>,
}

fn parse_codex_toml(raw: &str) -> CodexTomlExtract {
    let mut active_provider: Option<String> = None;
    let mut top_model: Option<String> = None;
    let mut sections: BTreeMap<String, CodexProviderSection> = BTreeMap::new();
    let mut current_section = String::new();

    for raw_line in raw.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current_section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = unquote_toml_value(v.trim());
        if current_section.is_empty() {
            if key == "model_provider" {
                active_provider = Some(val);
            } else if key == "model" {
                top_model = Some(val);
            }
        } else if let Some(prov_id) = current_section.strip_prefix("model_providers.") {
            let prov_id = prov_id.trim_matches('"').to_string();
            let entry = sections.entry(prov_id).or_default();
            match key {
                "name" => entry.name = Some(val),
                "base_url" => entry.base_url = Some(val),
                "wire_api" => entry.wire_api = Some(val),
                _ => {}
            }
        }
    }

    let selected = active_provider
        .as_deref()
        .and_then(|id| sections.get(id).cloned())
        .or_else(|| {
            sections
                .values()
                .find(|sec| sec.base_url.is_some())
                .cloned()
        })
        .unwrap_or_default();

    CodexTomlExtract {
        model: top_model,
        provider_name: selected.name,
        base_url: selected.base_url,
        wire_api: selected.wire_api,
    }
}

#[derive(Default, Clone)]
struct CodexProviderSection {
    name: Option<String>,
    base_url: Option<String>,
    wire_api: Option<String>,
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn unquote_toml_value(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

fn scan_codex_config(home: &Path) -> Vec<RawCandidate> {
    let toml_path = home.join(".codex/config.toml");
    let auth_path = home.join(".codex/auth.json");

    let toml_extract = std::fs::read_to_string(&toml_path)
        .ok()
        .map(|s| parse_codex_toml(&s))
        .unwrap_or_default();
    let auth_json = read_json_file(&auth_path);
    let api_key = non_empty_str(
        auth_json
            .as_ref()
            .and_then(|a| {
                a.get("OPENAI_API_KEY")
                    .or_else(|| a.get("api_key"))
                    .or_else(|| a.get("apiKey"))
            })
            .and_then(Value::as_str),
    );
    let auth_url = non_empty_str(
        auth_json
            .as_ref()
            .and_then(|a| {
                a.get("OPENAI_BASE_URL")
                    .or_else(|| a.get("base_url"))
                    .or_else(|| a.get("baseUrl"))
            })
            .and_then(Value::as_str),
    );

    let base_url = toml_extract.base_url.or(auth_url);
    if base_url.is_none() && api_key.is_none() {
        return Vec::new();
    }
    let resolved_url = base_url.unwrap_or_else(|| "https://api.openai.com/v1".to_string());
    let protocol = match toml_extract.wire_api.as_deref() {
        Some("chat") => ProviderProtocol::OpenaiChat,
        Some("responses") | None => ProviderProtocol::OpenaiResponses,
        Some(_) => ProviderProtocol::OpenaiCompat,
    };
    let cfg_path = if toml_path.is_file() {
        format_display_path(&toml_path, Some(home))
    } else {
        format_display_path(&auth_path, Some(home))
    };
    let name = toml_extract
        .provider_name
        .filter(|n| !n.trim().is_empty())
        .map_or_else(|| "Codex CLI".to_string(), |n| format!("{n} (Codex)"));
    vec![RawCandidate {
        source: "agent",
        source_label: "Codex CLI".to_string(),
        config_path: cfg_path,
        name,
        base_url: resolved_url,
        protocol,
        local: false,
        api_key,
        models: toml_extract.model.into_iter().collect(),
    }]
}

fn zcode_template_default_base_url(template_id: &str) -> Option<&'static str> {
    let lower = template_id.trim().to_ascii_lowercase();
    match lower.as_str() {
        "deepseek" => Some("https://api.deepseek.com/v1"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com"),
        "volcengine-agent-plan" | "volcengine" => Some("https://ark.cn-beijing.volces.com/api/v3"),
        "opencode-go-messages" => Some("https://opencode.ai/zen/v1"),
        "bigmodel-coding" | "bigmodel-coding-plan" | "zhipu-coding" => {
            Some("https://open.bigmodel.cn/api/coding/paas/v4")
        }
        "bigmodel" | "zhipu" => Some("https://open.bigmodel.cn/api/paas/v4"),
        "moonshot" | "kimi" => Some("https://api.moonshot.cn/v1"),
        "minimax" => Some("https://api.minimax.chat/v1"),
        "siliconflow" => Some("https://api.siliconflow.cn/v1"),
        "qwen" | "dashscope" => Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
        "gemini" | "google" => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        _ => {
            if lower.contains("bigmodel") || lower.contains("zhipu") || lower.contains("glm") {
                if lower.contains("coding") {
                    Some("https://open.bigmodel.cn/api/coding/paas/v4")
                } else {
                    Some("https://open.bigmodel.cn/api/paas/v4")
                }
            } else if lower.contains("deepseek") {
                Some("https://api.deepseek.com/v1")
            } else if lower.contains("openrouter") {
                Some("https://openrouter.ai/api/v1")
            } else if lower.contains("volcengine") {
                Some("https://ark.cn-beijing.volces.com/api/v3")
            } else if lower.contains("moonshot") || lower.contains("kimi") {
                Some("https://api.moonshot.cn/v1")
            } else if lower.contains("minimax") {
                Some("https://api.minimax.chat/v1")
            } else if lower.contains("qwen") || lower.contains("dashscope") {
                Some("https://dashscope.aliyuncs.com/compatible-mode/v1")
            } else if lower.contains("siliconflow") {
                Some("https://api.siliconflow.cn/v1")
            } else {
                None
            }
        }
    }
}

fn is_forbidden_zcode_provider(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
}

fn collect_zcode_models_from_value(val: &Value, out: &mut Vec<String>) {
    let mut push = |s: &str| {
        let clean = s.trim();
        if !clean.is_empty() && !out.iter().any(|x| x == clean) {
            out.push(clean.to_string());
        }
    };
    match val {
        Value::String(s) => push(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                } else if let Some(obj) = item.as_object()
                    && let Some(id) = obj
                        .get("id")
                        .or_else(|| obj.get("modelId"))
                        .or_else(|| obj.get("model"))
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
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

fn scan_zcode_config(home: &Path) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    let provider_cfg_path = home.join(".zcode/v2/provider_config.json");
    if let Some(json) = read_json_file(&provider_cfg_path)
        && let Some(rules) = json
            .pointer("/config/providerConfigRules/providerRules")
            .and_then(Value::as_array)
    {
        let display_path = format_display_path(&provider_cfg_path, Some(home));
        for rule in rules {
            let Some(obj) = rule.as_object() else {
                continue;
            };
            if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let template_id = obj
                .get("templateId")
                .or_else(|| obj.get("providerId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let raw_provider_id = obj
                .get("providerId")
                .and_then(Value::as_str)
                .unwrap_or(template_id);
            if is_forbidden_zcode_provider(raw_provider_id) || is_forbidden_zcode_provider(template_id)
            {
                continue;
            }
            let Some(cfg) = obj.get("config").and_then(Value::as_object) else {
                continue;
            };
            let access = cfg.get("access").and_then(Value::as_object);
            let api_key = non_empty_str(
                access
                    .and_then(|a| {
                        a.get("apiKey")
                            .or_else(|| a.get("api_key"))
                            .or_else(|| a.get("authToken"))
                            .or_else(|| a.get("token"))
                            .or_else(|| a.get("accessToken"))
                    })
                    .and_then(Value::as_str),
            );
            let Some(api_key) = api_key else {
                continue;
            };
            let api_obj = cfg.get("api").and_then(Value::as_object);
            let base_url = non_empty_str(
                api_obj
                    .and_then(|a| a.get("baseUrl").or_else(|| a.get("baseURL")))
                    .and_then(Value::as_str),
            )
            .or_else(|| zcode_template_default_base_url(template_id).map(ToString::to_string));
            let Some(base_url) = base_url else {
                continue;
            };
            let api_type = api_obj
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
                .or_else(|| {
                    if template_id.contains("messages") || template_id == "anthropic" {
                        Some("anthropic")
                    } else {
                        None
                    }
                });
            let protocol = infer_protocol(api_type, &base_url);
            let name = non_empty_str(obj.get("providerName").and_then(Value::as_str))
                .or_else(|| non_empty_str(obj.get("providerId").and_then(Value::as_str)))
                .unwrap_or_else(|| "ZCode Provider".to_string());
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
                if let Some(val) = cfg.get(field) {
                    collect_zcode_models_from_value(val, &mut models);
                }
            }
            out.push(RawCandidate {
                source: "agent",
                source_label: "ZCode".to_string(),
                config_path: display_path.clone(),
                name: format!("{name} (ZCode)"),
                base_url,
                protocol,
                local: false,
                api_key: Some(api_key),
                models,
            });
        }
    }

    let cfg_path = home.join(".zcode/v2/config.json");
    if let Some(json) = read_json_file(&cfg_path)
        && let Some(providers) = json.get("provider").and_then(Value::as_object)
    {
        let display_path = format_display_path(&cfg_path, Some(home));
        for (key, val) in providers {
            if is_forbidden_zcode_provider(key) {
                continue;
            }
            let Some(obj) = val.as_object() else {
                continue;
            };
            let opts = obj.get("options").and_then(Value::as_object);
            let Some(api_key) = non_empty_str(
                opts.and_then(|o| {
                    o.get("apiKey")
                        .or_else(|| o.get("api_key"))
                        .or_else(|| o.get("authToken"))
                        .or_else(|| o.get("token"))
                })
                .and_then(Value::as_str),
            ) else {
                continue;
            };
            let Some(base_url) = non_empty_str(
                opts.and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
                    .and_then(Value::as_str),
            )
            .or_else(|| zcode_template_default_base_url(key).map(ToString::to_string)) else {
                continue;
            };
            let kind = obj.get("kind").and_then(Value::as_str);
            let protocol = infer_protocol(kind, &base_url);
            let name = non_empty_str(obj.get("name").and_then(Value::as_str))
                .unwrap_or_else(|| key.clone());
            let mut models = Vec::new();
            for field in ["models", "modelList", "availableModels", "defaultModel"] {
                if let Some(mv) = obj.get(field) {
                    collect_zcode_models_from_value(mv, &mut models);
                }
            }
            out.push(RawCandidate {
                source: "agent",
                source_label: "ZCode".to_string(),
                config_path: display_path.clone(),
                name: format!("{name} (ZCode)"),
                base_url,
                protocol,
                local: false,
                api_key: Some(api_key),
                models,
            });
        }
    }
    out
}

fn scan_opencode_config(home: &Path) -> Vec<RawCandidate> {
    let cfg_path = home.join(".config/opencode/opencode.json");
    let Some(json) = read_json_file(&cfg_path) else {
        return Vec::new();
    };
    let auth_json = read_json_file(&home.join(".local/share/opencode/auth.json"));
    let display_path = format_display_path(&cfg_path, Some(home));
    let Some(providers) = json.get("provider").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, val) in providers {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let opts = obj.get("options").and_then(Value::as_object);
        let Some(base_url) = non_empty_str(
            opts.and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
                .or_else(|| obj.get("baseURL"))
                .or_else(|| obj.get("baseUrl"))
                .and_then(Value::as_str),
        ) else {
            continue;
        };
        let fallback_auth_key = auth_json
            .as_ref()
            .and_then(|a| a.get(key))
            .and_then(|entry| entry.get("key").or_else(|| entry.get("apiKey")))
            .and_then(Value::as_str);
        let api_key = non_empty_str(
            opts.and_then(|o| o.get("apiKey").or_else(|| o.get("api_key")))
                .and_then(Value::as_str)
                .or(fallback_auth_key),
        );
        let npm = obj.get("npm").and_then(Value::as_str);
        let protocol = infer_protocol(npm, &base_url);
        let models = obj
            .get("models")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let name = non_empty_str(obj.get("name").and_then(Value::as_str))
            .unwrap_or_else(|| key.clone());
        out.push(RawCandidate {
            source: "agent",
            source_label: "OpenCode".to_string(),
            config_path: display_path.clone(),
            name,
            base_url,
            protocol,
            local: false,
            api_key,
            models,
        });
    }
    out
}

fn scan_pi_models(home: &Path) -> Vec<RawCandidate> {
    let path = home.join(".pi/agent/models.json");
    let Some(json) = read_json_file(&path) else {
        return Vec::new();
    };
    let display = format_display_path(&path, Some(home));
    let Some(providers) = json.get("providers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, val) in providers {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let Some(base_url) = non_empty_str(
            obj.get("baseUrl")
                .or_else(|| obj.get("base_url"))
                .and_then(Value::as_str),
        ) else {
            continue;
        };
        let api_hint = obj.get("api").and_then(Value::as_str);
        let protocol = infer_protocol(api_hint, &base_url);
        let api_key = non_empty_str(
            obj.get("apiKey")
                .or_else(|| obj.get("api_key"))
                .and_then(Value::as_str),
        )
        .filter(|k| !k.ends_with("_API_KEY"));
        let models = obj
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("id").and_then(Value::as_str).map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        out.push(RawCandidate {
            source: "agent",
            source_label: "Pi".to_string(),
            config_path: display.clone(),
            name: format!("{key} (Pi)"),
            base_url,
            protocol,
            local: false,
            api_key,
            models,
        });
    }
    out
}

fn scan_magpie_providers(home: &Path) -> Vec<RawCandidate> {
    let candidates = [
        home.join("Library/Application Support/Magpie/providers.json"),
        home.join(".config/magpie/providers.json"),
        home.join(".magpie/providers.json"),
    ];
    let mut out = Vec::new();
    for path in candidates {
        let Some(json) = read_json_file(&path) else {
            continue;
        };
        let display = format_display_path(&path, Some(home));
        out.extend(extract_generic_provider_entries(
            &json, "magpie", "Magpie", &display,
        ));
    }
    out
}

fn extract_generic_provider_entries(
    json: &Value,
    source: &'static str,
    source_label: &str,
    display_path: &str,
) -> Vec<RawCandidate> {
    let arr_opt = json
        .as_array()
        .or_else(|| json.get("providers").and_then(Value::as_array));
    let mut out = Vec::new();
    if let Some(arr) = arr_opt {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(c) = parse_generic_provider_obj(item, idx, source, source_label, display_path) {
                out.push(c);
            }
        }
        return out;
    }
    if let Some(map) = json.get("providers").and_then(Value::as_object) {
        for (idx, (k, item)) in map.iter().enumerate() {
            if let Some(mut c) =
                parse_generic_provider_obj(item, idx, source, source_label, display_path)
            {
                if c.name.starts_with(source_label) {
                    c.name = format!("{k} ({source_label})");
                }
                out.push(c);
            }
        }
    }
    out
}

fn parse_generic_provider_obj(
    item: &Value,
    idx: usize,
    source: &'static str,
    source_label: &str,
    display_path: &str,
) -> Option<RawCandidate> {
    let obj = item.as_object()?;
    let base_url = non_empty_str(
        obj.get("baseUrl")
            .or_else(|| obj.get("baseURL"))
            .or_else(|| obj.get("base_url"))
            .or_else(|| obj.get("endpoint"))
            .and_then(Value::as_str),
    )?;
    let api_key = non_empty_str(
        obj.get("apiKey")
            .or_else(|| obj.get("api_key"))
            .or_else(|| obj.get("token"))
            .and_then(Value::as_str),
    );
    let hint = obj
        .get("protocol")
        .or_else(|| obj.get("type"))
        .and_then(Value::as_str);
    let protocol = infer_protocol(hint, &base_url);
    let name = non_empty_str(obj.get("name").and_then(Value::as_str))
        .unwrap_or_else(|| format!("{source_label} #{}", idx + 1));
    let models = obj
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    m.as_str()
                        .or_else(|| m.get("id").and_then(Value::as_str))
                        .or_else(|| m.get("name").and_then(Value::as_str))
                        .map(ToString::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(RawCandidate {
        source,
        source_label: source_label.to_string(),
        config_path: display_path.to_string(),
        name,
        base_url,
        protocol,
        local: false,
        api_key,
        models,
    })
}

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn non_empty_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn scans_agent_and_magpie_configs_and_masks_secrets() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-prov-disc-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::create_dir_all(dir.join(".codex")).unwrap();
        std::fs::create_dir_all(dir.join(".config/opencode")).unwrap();
        std::fs::create_dir_all(dir.join(".local/share/opencode")).unwrap();
        std::fs::create_dir_all(dir.join(".pi/agent")).unwrap();
        std::fs::create_dir_all(dir.join("Library/Application Support/Magpie")).unwrap();

        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://relay.example.com/anthropic","ANTHROPIC_AUTH_TOKEN":"sk-ant-secret-12345678","ANTHROPIC_MODEL":"claude-sonnet-4-6"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".codex/config.toml"),
            r#"model = "gpt-5.4"
model_provider = "custom_relay"

[model_providers.custom_relay]
name = "My Codex Relay"
base_url = "https://codex-relay.example.com/v1"
wire_api = "responses"
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".codex/auth.json"),
            r#"{"OPENAI_API_KEY":"sk-codex-secret-99887766"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".config/opencode/opencode.json"),
            r#"{"provider":{"zp":{"name":"Zhipu GLM","npm":"@ai-sdk/openai-compatible","options":{"baseURL":"https://open.bigmodel.cn/api/paas/v4"},"models":{"glm-4.6":{}}}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".local/share/opencode/auth.json"),
            r#"{"zp":{"type":"api","key":"zhipu-secret-key-abcd"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".pi/agent/models.json"),
            r#"{"providers":{"deepseek":{"baseUrl":"https://api.deepseek.com/v1","api":"openai-completions","apiKey":"sk-ds-secret-55443322","models":[{"id":"deepseek-chat"}]}}}"#,
        )
        .unwrap();
        // Also inject a self-loop Magpie entry that MUST be filtered out alongside a real one
        std::fs::write(
            dir.join("Library/Application Support/Magpie/providers.json"),
            r#"[{"name":"Loop Self","baseUrl":"http://127.0.0.1:18080/v1","apiKey":"sk-loop"},{"name":"OpenRouter","baseUrl":"https://openrouter.ai/api/v1","apiKey":"sk-or-secret-abcdef"}]"#,
        )
        .unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let results = rt.block_on(scan_local_providers(Some(&dir), None, false, None, &[]));
        assert_eq!(results.len(), 5, "expected 5 providers, got {results:#?}");

        let store = LocalProviderScanStore::new();
        let scan_res = store.store(results, "2026-11-26T07:00:00Z".into());
        let serialized = serde_json::to_string(&scan_res).unwrap();
        assert!(!serialized.contains("sk-ant-secret-12345678"));
        assert!(!serialized.contains("sk-codex-secret-99887766"));
        assert!(!serialized.contains("zhipu-secret-key-abcd"));
        assert!(!serialized.contains("sk-ds-secret-55443322"));
        assert!(!serialized.contains("sk-or-secret-abcdef"));
        assert!(!serialized.contains("127.0.0.1:18080"));
        assert!(serialized.contains("••••••••"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probes_local_ollama_and_lmstudio_http_services() {
        async fn spawn_mock(body: &'static str) -> u16 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });
            port
        }

        let ollama_port = spawn_mock(r#"{"models":[{"name":"qwen2.5-coder:32b"}]}"#).await;
        let lms_port =
            spawn_mock(r#"{"object":"list","data":[{"id":"qwen3-30b-a3b"}]}"#).await;

        let endpoints = LocalProbeEndpoints {
            ollama_tags_url: Some(format!("http://127.0.0.1:{ollama_port}/api/tags")),
            ollama_base_url: Some(format!("http://127.0.0.1:{ollama_port}/v1")),
            lmstudio_models_url: Some(format!("http://127.0.0.1:{lms_port}/v1/models")),
            lmstudio_base_url: Some(format!("http://127.0.0.1:{lms_port}/v1")),
            vllm_models_url: None,
            vllm_base_url: None,
            llamacpp_models_url: None,
            llamacpp_base_url: None,
        };

        let items = scan_local_providers(None, None, true, Some(&endpoints), &[]).await;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].view.source, "local_service");
        assert_eq!(items[0].view.source_label, "Ollama");
        assert_eq!(items[0].view.models, vec!["qwen2.5-coder:32b"]);
        assert_eq!(items[0].view.api_key_masked, "无需密钥");
        assert_eq!(items[1].view.source_label, "LM Studio");
        assert_eq!(items[1].view.models, vec!["qwen3-30b-a3b"]);
    }
}
