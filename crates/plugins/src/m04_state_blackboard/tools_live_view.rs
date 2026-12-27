//! Native Agent `live_view` tool: explicitly registers, lists, or removes per-session
//! Live View observation endpoints (`<session_dir>/live_views.json` + blackboard mirror
//! `core:live_views`) so Desktop displays named live endpoints in the Summary Panel
//! decoupled from right-dock browser tab lifecycle.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, CoreError,
    CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub const LIVE_VIEWS_BLACKBOARD_KEY: &str = "core:live_views";
pub const LIVE_VIEWS_FILE_NAME: &str = "live_views.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLiveViewItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    pub url: String,
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

fn default_source() -> String {
    "agent".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLiveViewList {
    #[serde(default)]
    pub items: Vec<SessionLiveViewItem>,
}

pub struct LiveViewTool {
    store: Arc<dyn BlackboardStore>,
    session_dir: Option<PathBuf>,
}

impl LiveViewTool {
    pub fn new(store: Arc<dyn BlackboardStore>) -> Self {
        Self {
            store,
            session_dir: None,
        }
    }

    pub fn with_session_dir(store: Arc<dyn BlackboardStore>, session_dir: Option<PathBuf>) -> Self {
        Self { store, session_dir }
    }
}

/// Validates strictly `http://` or `https://` with non-empty host and normalizes
/// wildcard bind hosts (`0.0.0.0`, `::`, `[::]`) to `127.0.0.1`.
pub(crate) fn normalize_live_view_url(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        return Err("url is required and cannot be empty".to_owned());
    }
    let (scheme, rest) = cleaned
        .split_once("://")
        .ok_or_else(|| "url must start with http:// or https://".to_owned())?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err(format!(
            "url scheme `{scheme_lower}:` is forbidden; only http:// and https:// are allowed"
        ));
    }
    if rest.is_empty() {
        return Err("url is missing host".to_owned());
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let suffix = &rest[auth_end..];
    if authority.is_empty() {
        return Err("url is missing host".to_owned());
    }
    // Reject embedded credentials ambiguity or whitespace inside authority.
    if authority.chars().any(char::is_whitespace) {
        return Err("url host contains whitespace".to_owned());
    }
    let (host, port_part) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let close = after_bracket
            .find(']')
            .ok_or_else(|| "invalid IPv6 host in url".to_owned())?;
        let ipv6 = &authority[..=close + 1];
        let tail = &after_bracket[close + 1..];
        if !tail.is_empty() && !tail.starts_with(':') {
            return Err("invalid port syntax in url".to_owned());
        }
        (ipv6, tail)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
            (h, &authority[h.len()..])
        } else {
            (authority, "")
        }
    } else {
        (authority, "")
    };
    if host.is_empty() {
        return Err("url is missing host".to_owned());
    }
    let normalized_host = match host {
        "0.0.0.0" | "[::]" | "::" => "127.0.0.1",
        other => other,
    };
    let normalized_suffix = if suffix.is_empty() { "/" } else { suffix };
    Ok(format!(
        "{scheme_lower}://{normalized_host}{port_part}{normalized_suffix}"
    ))
}

pub fn read_session_live_views_file(session_dir: &Path) -> SessionLiveViewList {
    let path = session_dir.join(LIVE_VIEWS_FILE_NAME);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SessionLiveViewList::default();
    };
    serde_json::from_str::<SessionLiveViewList>(&raw).unwrap_or_default()
}

pub fn save_session_live_views_file(session_dir: &Path, list: &SessionLiveViewList) -> CoreResult<()> {
    std::fs::create_dir_all(session_dir).map_err(|e| {
        CoreError::tool("live_view", format!("create session dir for live_views.json: {e}"))
    })?;
    let body = serde_json::to_string_pretty(list)
        .map_err(|e| CoreError::tool("live_view", format!("serialize live_views.json: {e}")))?;
    let path = session_dir.join(LIVE_VIEWS_FILE_NAME);
    let tmp = session_dir.join(format!(".{LIVE_VIEWS_FILE_NAME}.{}.tmp", Uuid::new_v4()));
    std::fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| CoreError::tool("live_view", format!("write temp live_views.json: {e}")))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| CoreError::tool("live_view", format!("commit live_views.json: {e}")))?;
    Ok(())
}

async fn load_current_list(
    store: &dyn BlackboardStore,
    session_dir: Option<&Path>,
) -> SessionLiveViewList {
    if let Some(dir) = session_dir {
        let from_file = read_session_live_views_file(dir);
        if !from_file.items.is_empty() {
            return from_file;
        }
    }
    if let Ok(Some(entry)) = store.read(LIVE_VIEWS_BLACKBOARD_KEY).await
        && let Ok(list) = serde_json::from_value::<SessionLiveViewList>(entry.value)
    {
        return list;
    }
    SessionLiveViewList::default()
}

async fn persist_list(
    store: &dyn BlackboardStore,
    session_dir: Option<&Path>,
    list: &SessionLiveViewList,
    author: &AgentId,
) -> CoreResult<()> {
    if let Some(dir) = session_dir {
        save_session_live_views_file(dir, list)?;
    }
    let val = serde_json::to_value(list).map_err(|e| {
        CoreError::tool("live_view", format!("encode live_views blackboard value: {e}"))
    })?;
    let entry = BlackboardEntry::new(
        LIVE_VIEWS_BLACKBOARD_KEY,
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        val,
        author.clone(),
    );
    store.write(entry).await?;
    Ok(())
}

fn default_title_from_url(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme)
        .to_owned()
}

pub(crate) async fn exec_live_view(
    store: &dyn BlackboardStore,
    session_dir: Option<&Path>,
    args: &Value,
    author: &AgentId,
) -> CoreResult<ToolOutput> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "register".to_owned());

    let mut list = load_current_list(store, session_dir).await;
    let now_ms = Utc::now().timestamp_millis();

    match action.as_str() {
        "list" => {
            let payload = json!({
                "action": "list",
                "entry": Value::Null,
                "open": Value::Null,
                "items": list.items,
            });
            Ok(ToolOutput::ok(payload.to_string()))
        }
        "register" => {
            let raw_url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::tool("live_view", "live_view register requires `url`"))?;
            let normalized_url =
                normalize_live_view_url(raw_url).map_err(|e| CoreError::tool("live_view", e))?;
            let req_id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let req_title = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let req_subtitle = args
                .get("subtitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_owned);
            let open_hint = args.get("open").and_then(Value::as_bool);

            let entry = if let Some(existing) = list.items.iter_mut().find(|item| {
                item.url == normalized_url
                    || req_id.as_deref().is_some_and(|id| item.id == id)
            }) {
                existing.url = normalized_url.clone();
                if let Some(t) = req_title {
                    existing.title = t;
                } else if existing.title.trim().is_empty() {
                    existing.title = default_title_from_url(&normalized_url);
                }
                if let Some(sub) = req_subtitle
                    && !sub.is_empty()
                {
                    existing.subtitle = sub;
                }
                existing.source = "agent".to_owned();
                existing.updated_at_ms = now_ms;
                existing.clone()
            } else {
                let id = req_id.unwrap_or_else(|| format!("lv-{}", &Uuid::new_v4().to_string()[..8]));
                let item = SessionLiveViewItem {
                    id,
                    title: req_title.unwrap_or_else(|| default_title_from_url(&normalized_url)),
                    subtitle: req_subtitle.unwrap_or_default(),
                    url: normalized_url,
                    source: "agent".to_owned(),
                    updated_at_ms: now_ms,
                };
                list.items.push(item.clone());
                item
            };

            persist_list(store, session_dir, &list, author).await?;
            let payload = json!({
                "action": "register",
                "entry": entry,
                "open": open_hint,
                "items": list.items,
            });
            Ok(ToolOutput::ok(payload.to_string()))
        }
        "remove" => {
            let req_id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let req_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if req_id.is_none() && req_url.is_none() {
                return Err(CoreError::tool(
                    "live_view",
                    "live_view remove requires `id` or `url`",
                ));
            }
            let normalized_url = req_url
                .map(normalize_live_view_url)
                .transpose()
                .map_err(|e| CoreError::tool("live_view", e))?;
            let mut removed_entry = None;
            list.items.retain(|item| {
                let match_id = req_id.is_some_and(|id| item.id == id);
                let match_url = normalized_url.as_deref().is_some_and(|u| item.url == u);
                if (match_id || match_url) && removed_entry.is_none() {
                    removed_entry = Some(item.clone());
                    false
                } else {
                    !(match_id || match_url)
                }
            });
            persist_list(store, session_dir, &list, author).await?;
            let payload = json!({
                "action": "remove",
                "entry": removed_entry,
                "open": Value::Null,
                "items": list.items,
            });
            Ok(ToolOutput::ok(payload.to_string()))
        }
        other => Err(CoreError::tool(
            "live_view",
            format!("unsupported live_view action `{other}`; expected register, list, or remove"),
        )),
    }
}

#[async_trait]
impl Tool for LiveViewTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "live_view".to_owned(),
            description: "Register, list, or remove named live web view URLs (dashboards, monitors, dev previews, metrics UIs) in the session's Summary Panel Live Views section.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "action": {
                            "type": "string",
                            "enum": ["register", "list", "remove"],
                            "description": "Operation to perform (defaults to 'register')."
                        },
                        "url": {
                            "type": "string",
                            "description": "HTTP/HTTPS URL of the live view endpoint (0.0.0.0 is normalized to 127.0.0.1). Required for 'register'."
                        },
                        "title": {
                            "type": "string",
                            "description": "Concise human-readable title shown in Live Views."
                        },
                        "subtitle": {
                            "type": "string",
                            "description": "Short note describing what this view observes."
                        },
                        "id": {
                            "type": "string",
                            "description": "Optional stable identifier for updating or removing an entry."
                        },
                        "open": {
                            "type": "boolean",
                            "description": "Optional hint to open (true) or register silently (false) in the Desktop right dock."
                        }
                    }),
                ),
                ("additionalProperties".to_owned(), json!(false)),
            ]),
            read_only: true,
            deferred: false,
            tags: vec!["live_view".to_owned(), "observability".to_owned()],
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let env_dir = ctx
            .env
            .get("QIOQIO_SESSION_DIR")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let dir = self.session_dir.as_deref().or(env_dir.as_deref());
        exec_live_view(self.store.as_ref(), dir, &args, &ctx.agent_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::InMemoryBlackboardStore;

    #[test]
    fn normalizes_wildcard_and_rejects_forbidden_schemes() {
        assert_eq!(
            normalize_live_view_url("http://0.0.0.0:8788").unwrap(),
            "http://127.0.0.1:8788/"
        );
        assert_eq!(
            normalize_live_view_url("https://[::]:8443/dash").unwrap(),
            "https://127.0.0.1:8443/dash"
        );
        assert_eq!(
            normalize_live_view_url("http://localhost:5173").unwrap(),
            "http://localhost:5173/"
        );
        assert!(normalize_live_view_url("file:///etc/passwd").is_err());
        assert!(normalize_live_view_url("javascript:alert(1)").is_err());
        assert!(normalize_live_view_url("localhost:5173").is_err());
    }

    #[tokio::test]
    async fn register_dedup_list_and_remove_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("worker");

        let out1 = exec_live_view(
            &store,
            Some(dir.path()),
            &json!({
                "action": "register",
                "url": "http://0.0.0.0:8788",
                "title": "Run Monitor",
                "subtitle": "Live step timeline",
                "open": true
            }),
            &author,
        )
        .await
        .unwrap();
        let v1: Value = serde_json::from_str(&out1.content).unwrap();
        assert_eq!(v1["action"], "register");
        assert_eq!(v1["entry"]["url"], "http://127.0.0.1:8788/");
        assert_eq!(v1["entry"]["title"], "Run Monitor");
        assert_eq!(v1["open"], true);
        assert_eq!(v1["items"].as_array().unwrap().len(), 1);

        // Re-registering same normalized URL updates in place instead of duplicating.
        let out2 = exec_live_view(
            &store,
            Some(dir.path()),
            &json!({
                "url": "http://127.0.0.1:8788/",
                "title": "Run Monitor v2",
                "subtitle": "Updated metrics"
            }),
            &author,
        )
        .await
        .unwrap();
        let v2: Value = serde_json::from_str(&out2.content).unwrap();
        assert_eq!(v2["items"].as_array().unwrap().len(), 1);
        assert_eq!(v2["entry"]["title"], "Run Monitor v2");
        assert_eq!(v2["entry"]["subtitle"], "Updated metrics");

        // Second distinct URL adds alongside first.
        let out3 = exec_live_view(
            &store,
            Some(dir.path()),
            &json!({
                "url": "http://127.0.0.1:3000/metrics",
                "title": "Metrics"
            }),
            &author,
        )
        .await
        .unwrap();
        let v3: Value = serde_json::from_str(&out3.content).unwrap();
        assert_eq!(v3["items"].as_array().unwrap().len(), 2);

        // File persisted on disk.
        let on_disk = read_session_live_views_file(dir.path());
        assert_eq!(on_disk.items.len(), 2);

        // List returns both entries.
        let listed = exec_live_view(&store, Some(dir.path()), &json!({"action": "list"}), &author)
            .await
            .unwrap();
        let vl: Value = serde_json::from_str(&listed.content).unwrap();
        assert_eq!(vl["items"].as_array().unwrap().len(), 2);

        // Remove by URL removes only the matching entry.
        let removed = exec_live_view(
            &store,
            Some(dir.path()),
            &json!({"action": "remove", "url": "http://0.0.0.0:8788"}),
            &author,
        )
        .await
        .unwrap();
        let vr: Value = serde_json::from_str(&removed.content).unwrap();
        assert_eq!(vr["items"].as_array().unwrap().len(), 1);
        assert_eq!(vr["items"][0]["url"], "http://127.0.0.1:3000/metrics");

        // Reject forbidden scheme.
        assert!(
            exec_live_view(
                &store,
                Some(dir.path()),
                &json!({"url": "file:///etc/passwd"}),
                &author
            )
            .await
            .is_err()
        );
    }
}
