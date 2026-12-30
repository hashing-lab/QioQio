//! Thread-scoped Live Views (`实时视图`) state, session-file sync, auto-discovery, and health probing.

use std::collections::HashSet;

use chrono::Utc;
use uuid::Uuid;

use crate::domain::{
    LiveViewEntry, LiveViewHealth, LiveViewId, LiveViewSource, OpenWebTabMode, RightDockTab,
    ToastLevel, WebTabId, WebUrlError, is_loopback_http_url, live_view_origin_key,
    normalize_live_view_url, parse_user_live_view_input,
};
use crate::i18n::tr;
use crate::state::live_turn::{
    LiveViewEventItem, load_session_live_views, save_session_live_views,
    session_live_views_mtime_ms,
};

use super::*;

const LIVE_VIEW_PROBE_INTERVAL_MS: i64 = 10_000;
const LIVE_VIEW_PROBE_MAX_BYTES: usize = 64 * 1024;
/// Delay before a passive `AutoDiscovered` Live View (never pinned/clicked by the user)
/// automatically closes so transient URLs encountered during a run do not accumulate.
pub const AUTO_DISCOVERED_LIVE_VIEW_IDLE_TTL_MS: i64 = 45_000;
/// Faster auto-close delay once an `AutoDiscovered` endpoint stops responding (`Offline`).
pub const AUTO_DISCOVERED_LIVE_VIEW_OFFLINE_TTL_MS: i64 = 15_000;
/// Cap on simultaneous `AutoDiscovered` origins per thread (oldest evicted first).
pub const MAX_AUTO_DISCOVERED_LIVE_VIEWS_PER_THREAD: usize = 3;

impl DesktopStore {
    pub(super) fn restore_live_views_from_db(&mut self) {
        let Ok(entries) = self.db.load_all_live_views() else {
            return;
        };
        let mut seen_auto_origins: HashMap<(String, String), (LiveViewId, i64)> = HashMap::new();
        for entry in entries {
            if entry.source == LiveViewSource::AutoDiscovered
                && let Some(origin) = live_view_origin_key(&entry.url)
            {
                let key = (entry.thread_id.clone(), origin);
                if let Some((prev_id, prev_ts)) = seen_auto_origins.get(&key).cloned() {
                    if entry.updated_at_ms > prev_ts {
                        self.live_views.remove(&prev_id);
                        let _ = self.db.delete_live_view(&prev_id);
                    } else {
                        let _ = self.db.delete_live_view(&entry.id);
                        continue;
                    }
                }
                seen_auto_origins.insert(key, (entry.id.clone(), entry.updated_at_ms));
            }
            self.live_views.insert(entry.id.clone(), entry);
        }
        self.prune_expired_auto_live_views(Utc::now().timestamp_millis());
    }

    #[must_use]
    pub fn live_views_for_thread(&self, thread_id: &str) -> Vec<&LiveViewEntry> {
        let mut list: Vec<&LiveViewEntry> = self
            .live_views
            .values()
            .filter(|v| v.thread_id == thread_id)
            .collect();
        list.sort_by(|a, b| {
            a.position
                .cmp(&b.position)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        });
        list
    }

    #[must_use]
    pub fn active_thread_live_views(&self) -> Vec<&LiveViewEntry> {
        let Some(tid) = self.active_thread_id.as_deref() else {
            return Vec::new();
        };
        self.live_views_for_thread(tid)
    }

    #[must_use]
    pub fn is_live_view_currently_viewing(&self, view: &LiveViewEntry) -> bool {
        if !self.right_dock_open || self.right_dock_tab != RightDockTab::Web {
            return false;
        }
        let Some(active_tab) = self.active_web_tab() else {
            return false;
        };
        if active_tab.thread_id != view.thread_id {
            return false;
        }
        let tab_url = normalize_live_view_url(&active_tab.url).unwrap_or_else(|_| active_tab.url.clone());
        let view_url = normalize_live_view_url(&view.url).unwrap_or_else(|_| view.url.clone());
        tab_url == view_url
    }

    fn next_live_view_position(&self, thread_id: &str) -> usize {
        self.live_views
            .values()
            .filter(|v| v.thread_id == thread_id)
            .map(|v| v.position.saturating_add(1))
            .max()
            .unwrap_or(0)
    }

    pub(crate) fn is_live_view_dismissed(&self, thread_id: &str, url: &str) -> bool {
        let Some(dismissed) = self.dismissed_live_view_urls.get(thread_id) else {
            return false;
        };
        let norm = normalize_live_view_url(url).unwrap_or_else(|_| url.to_owned());
        if dismissed.contains(&norm) {
            return true;
        }
        live_view_origin_key(&norm).is_some_and(|origin| dismissed.contains(&origin))
    }

    pub(crate) fn mirror_thread_live_views_to_session(&mut self, thread_id: &str) {
        if self.config.use_in_memory_db {
            return;
        }
        let dir = self.thread_session_dir(thread_id);
        let entries = self.live_views_for_thread(thread_id);
        save_session_live_views(&dir, &entries);
        if let Some(mtime) = session_live_views_mtime_ms(&dir) {
            self.session_live_views_mtime_ms
                .insert(thread_id.to_owned(), mtime);
        }
    }

    fn open_web_tab_for_live_view(&mut self, entry: &LiveViewEntry) -> Option<(WebTabId, bool)> {
        let existing_id = self
            .web_tabs
            .values()
            .find(|t| {
                t.thread_id == entry.thread_id
                    && normalize_live_view_url(&t.url).unwrap_or_else(|_| t.url.clone()) == entry.url
            })
            .map(|t| t.id.clone());
        if let Some(tab_id) = existing_id {
            if let Some(tab) = self.web_tabs.get_mut(&tab_id)
                && !entry.is_fallback_title()
                && tab_has_fallback_title(tab)
            {
                tab.title = entry.display_title().to_owned();
                let _ = self.db.upsert_web_tab(tab);
            }
            self.activate_web_tab(&tab_id);
            return Some((tab_id, false));
        }
        let before_count = self.web_tabs.len();
        if let Ok(tab_id) = self.open_web_url(&entry.url, OpenWebTabMode::ReuseMatchingUrl) {
            let created_new = self.web_tabs.len() > before_count;
            if let Some(tab) = self.web_tabs.get_mut(&tab_id)
                && !entry.is_fallback_title()
                && tab_has_fallback_title(tab)
            {
                tab.title = entry.display_title().to_owned();
                let _ = self.db.upsert_web_tab(tab);
            }
            return Some((tab_id, created_new));
        }
        None
    }

    fn evict_excess_auto_live_views(&mut self, thread_id: &str, keep_id: &str) {
        let mut auto_entries: Vec<(LiveViewId, i64)> = self
            .live_views
            .values()
            .filter(|v| {
                v.thread_id == thread_id
                    && v.source == LiveViewSource::AutoDiscovered
                    && v.id != keep_id
            })
            .map(|v| (v.id.clone(), v.updated_at_ms))
            .collect();
        let allowed_others = MAX_AUTO_DISCOVERED_LIVE_VIEWS_PER_THREAD.saturating_sub(1);
        if auto_entries.len() <= allowed_others {
            return;
        }
        auto_entries.sort_by_key(|(_, ts)| *ts);
        let to_evict = auto_entries.len() - allowed_others;
        for (evict_id, _) in auto_entries.into_iter().take(to_evict) {
            self.live_views.remove(&evict_id);
            let _ = self.db.delete_live_view(&evict_id);
            if let Some(tab_id) = self.auto_opened_live_view_tabs.remove(&evict_id) {
                self.close_web_tab(&tab_id);
            }
        }
    }

    /// Registers or updates a Live View entry for `thread_id`.
    /// Returns `(entry, opened_in_dock)`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_live_view_for_thread(
        &mut self,
        thread_id: &str,
        raw_url: &str,
        title: Option<&str>,
        subtitle: Option<&str>,
        source: LiveViewSource,
        initial_health: LiveViewHealth,
        open_hint: Option<bool>,
    ) -> Result<(LiveViewEntry, bool), WebUrlError> {
        let normalized_url = normalize_live_view_url(raw_url)?;
        let origin_key = live_view_origin_key(&normalized_url);
        if source != LiveViewSource::AutoDiscovered
            && let Some(dismissed) = self.dismissed_live_view_urls.get_mut(thread_id)
        {
            dismissed.remove(&normalized_url);
            if let Some(ref ok) = origin_key {
                dismissed.remove(ok);
            }
        }

        let clean_title = title.map(str::trim).filter(|s| !s.is_empty());
        let clean_subtitle = subtitle.map(str::trim).filter(|s| !s.is_empty());
        let now_ms = Utc::now().timestamp_millis();
        let was_empty_for_thread = !self.live_views.values().any(|v| v.thread_id == thread_id);

        let existing_id = self
            .live_views
            .values()
            .find(|v| v.thread_id == thread_id && v.url == normalized_url)
            .or_else(|| {
                if source != LiveViewSource::AutoDiscovered {
                    return None;
                }
                let ok = origin_key.as_deref()?;
                self.live_views.values().find(|v| {
                    v.thread_id == thread_id && live_view_origin_key(&v.url).as_deref() == Some(ok)
                })
            })
            .map(|v| v.id.clone());

        let entry = if let Some(id) = existing_id {
            let existing = self.live_views.get_mut(&id).expect("existing live view");
            if source != LiveViewSource::AutoDiscovered {
                existing.updated_at_ms = now_ms;
            }
            if let Some(t) = clean_title
                && (matches!(source, LiveViewSource::Agent | LiveViewSource::User)
                    || existing.is_fallback_title())
            {
                existing.title = t.to_owned();
            }
            if let Some(sub) = clean_subtitle {
                existing.subtitle = sub.to_owned();
            }
            if source != LiveViewSource::AutoDiscovered {
                existing.source = source;
                self.auto_opened_live_view_tabs.remove(&id);
            }
            if initial_health != LiveViewHealth::Unknown {
                existing.health = initial_health;
                if matches!(initial_health, LiveViewHealth::Online | LiveViewHealth::Offline) {
                    existing.last_checked_ms = now_ms;
                }
            }
            let cloned = existing.clone();
            let _ = self.db.upsert_live_view(&cloned);
            cloned
        } else {
            let id = format!("lv-{}", &Uuid::new_v4().to_string()[..12]);
            let entry = LiveViewEntry {
                id: id.clone(),
                thread_id: thread_id.to_owned(),
                title: clean_title.unwrap_or_default().to_owned(),
                subtitle: clean_subtitle.unwrap_or_default().to_owned(),
                url: normalized_url,
                source,
                position: self.next_live_view_position(thread_id),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                health: initial_health,
                last_checked_ms: if matches!(
                    initial_health,
                    LiveViewHealth::Online | LiveViewHealth::Offline
                ) {
                    now_ms
                } else {
                    0
                },
            };
            let _ = self.db.upsert_live_view(&entry);
            self.live_views.insert(id.clone(), entry.clone());
            if source == LiveViewSource::AutoDiscovered {
                self.evict_excess_auto_live_views(thread_id, &id);
            }
            entry
        };

        self.mirror_thread_live_views_to_session(thread_id);

        let should_open = self.active_thread_id.as_deref() == Some(thread_id)
            && match open_hint {
                Some(explicit) => explicit,
                None => {
                    !(self.right_dock_open && self.right_dock_tab == RightDockTab::Web)
                        && was_empty_for_thread
                }
            };
        if should_open
            && let Some((tab_id, created_new)) = self.open_web_tab_for_live_view(&entry)
            && source == LiveViewSource::AutoDiscovered
            && created_new
        {
            self.auto_opened_live_view_tabs
                .insert(entry.id.clone(), tab_id);
        }
        Ok((entry, should_open))
    }

    pub fn apply_live_view_update_event(
        &mut self,
        thread_id: &str,
        action: &str,
        entry: Option<LiveViewEventItem>,
        items: Vec<LiveViewEventItem>,
        open_hint: Option<bool>,
    ) {
        match action {
            "remove" => {
                if let Some(removed) = entry {
                    let norm = normalize_live_view_url(&removed.url).ok();
                    let target_id = self
                        .live_views
                        .values()
                        .find(|v| {
                            v.thread_id == thread_id
                                && (removed.id.as_deref().is_some_and(|id| v.id == id)
                                    || norm.as_deref().is_some_and(|u| v.url == u))
                        })
                        .map(|v| v.id.clone());
                    if let Some(id) = target_id {
                        self.remove_live_view(&id);
                    }
                }
            }
            "register" => {
                if let Some(item) = entry {
                    let _ = self.register_live_view_for_thread(
                        thread_id,
                        &item.url,
                        (!item.title.is_empty()).then_some(item.title.as_str()),
                        (!item.subtitle.is_empty()).then_some(item.subtitle.as_str()),
                        item.source,
                        LiveViewHealth::Checking,
                        open_hint,
                    );
                }
            }
            _ => {
                for item in items {
                    let _ = self.register_live_view_for_thread(
                        thread_id,
                        &item.url,
                        (!item.title.is_empty()).then_some(item.title.as_str()),
                        (!item.subtitle.is_empty()).then_some(item.subtitle.as_str()),
                        item.source,
                        LiveViewHealth::Unknown,
                        Some(false),
                    );
                }
            }
        }
    }

    pub fn add_user_live_view(&mut self, raw_input: &str) -> Result<LiveViewEntry, WebUrlError> {
        let tid = match self.active_thread_id.clone() {
            Some(tid) => tid,
            None => self.create_thread(None, None),
        };
        let (title, url) = parse_user_live_view_input(raw_input)?;
        let (entry, _) = self.register_live_view_for_thread(
            &tid,
            &url,
            title.as_deref(),
            None,
            LiveViewSource::User,
            LiveViewHealth::Checking,
            Some(true),
        )?;
        Ok(entry)
    }

    /// Removes a Live View entry without closing any open right-dock browser tab.
    pub fn remove_live_view(&mut self, view_id: &str) -> bool {
        let Some(removed) = self.live_views.remove(view_id) else {
            return false;
        };
        self.auto_opened_live_view_tabs.remove(view_id);
        let _ = self.db.delete_live_view(view_id);
        let dismissed = self
            .dismissed_live_view_urls
            .entry(removed.thread_id.clone())
            .or_default();
        if removed.source == LiveViewSource::AutoDiscovered
            && let Some(origin) = live_view_origin_key(&removed.url)
        {
            dismissed.insert(origin);
        }
        dismissed.insert(removed.url);
        self.mirror_thread_live_views_to_session(&removed.thread_id);
        true
    }

    /// Auto-closes expired passive `AutoDiscovered` Live Views (and any right-dock Web tab
    /// they auto-opened) once their delay elapses, leaving explicit `User` and `Agent` views intact.
    pub fn prune_expired_auto_live_views(&mut self, now_ms: i64) -> usize {
        let expired: Vec<(LiveViewId, ThreadId)> = self
            .live_views
            .values()
            .filter(|v| {
                if v.source != LiveViewSource::AutoDiscovered {
                    return false;
                }
                let ttl_ms = if v.health == LiveViewHealth::Offline {
                    AUTO_DISCOVERED_LIVE_VIEW_OFFLINE_TTL_MS
                } else {
                    AUTO_DISCOVERED_LIVE_VIEW_IDLE_TTL_MS
                };
                if now_ms.saturating_sub(v.updated_at_ms) < ttl_ms {
                    return false;
                }
                // Preserve if the user is currently viewing it in a tab they explicitly opened/navigated.
                if self.is_live_view_currently_viewing(v)
                    && !self.auto_opened_live_view_tabs.contains_key(&v.id)
                {
                    return false;
                }
                true
            })
            .map(|v| (v.id.clone(), v.thread_id.clone()))
            .collect();

        if expired.is_empty() {
            return 0;
        }

        let mut affected_threads: HashSet<ThreadId> = HashSet::new();
        for (id, tid) in &expired {
            self.live_views.remove(id);
            let _ = self.db.delete_live_view(id);
            if let Some(tab_id) = self.auto_opened_live_view_tabs.remove(id) {
                self.close_web_tab(&tab_id);
            }
            affected_threads.insert(tid.clone());
        }
        for tid in affected_threads {
            self.mirror_thread_live_views_to_session(&tid);
        }
        expired.len()
    }

    /// Opens or focuses the Live View inside the right-dock Web panel; clicking the
    /// currently visible Live View collapses the right dock while preserving the entry.
    /// Explicitly clicking an `AutoDiscovered` Live View to open it pins it as `User`
    /// so delayed auto-close will not dismiss a view the user chose to inspect.
    pub fn toggle_live_view_in_web_dock(&mut self, view_id: &str) -> bool {
        let Some(mut entry) = self.live_views.get(view_id).cloned() else {
            return false;
        };
        if self.is_live_view_currently_viewing(&entry) {
            self.right_dock_open = false;
            self.web_expanded = false;
            false
        } else {
            if entry.source == LiveViewSource::AutoDiscovered {
                entry.source = LiveViewSource::User;
                entry.updated_at_ms = Utc::now().timestamp_millis();
                if let Some(stored) = self.live_views.get_mut(view_id) {
                    stored.source = LiveViewSource::User;
                    stored.updated_at_ms = entry.updated_at_ms;
                }
                self.auto_opened_live_view_tabs.remove(view_id);
                let _ = self.db.upsert_live_view(&entry);
                self.mirror_thread_live_views_to_session(&entry.thread_id);
            }
            self.open_web_tab_for_live_view(&entry);
            true
        }
    }

    /// Updates an auto-discovered or fallback-titled Live View from the browser tab's page title.
    pub fn sync_live_view_title_from_web_tab(&mut self, thread_id: &str, url: &str, page_title: &str) {
        let clean = page_title.trim();
        if clean.is_empty() {
            return;
        }
        let Ok(norm) = normalize_live_view_url(url) else {
            return;
        };
        if let Some(entry) = self
            .live_views
            .values_mut()
            .find(|v| v.thread_id == thread_id && v.url == norm)
            && (entry.source == LiveViewSource::AutoDiscovered || entry.is_fallback_title())
            && entry.title != clean
        {
            entry.title = clean.to_owned();
            entry.updated_at_ms = Utc::now().timestamp_millis();
            let cloned = entry.clone();
            let _ = self.db.upsert_live_view(&cloned);
        }
    }

    /// Ensures a Live View entry exists when a user manually opens a loopback URL in a Web tab.
    pub(crate) fn ensure_live_view_for_loopback_web_tab(
        &mut self,
        thread_id: &str,
        url: &str,
        title: Option<&str>,
    ) {
        if !is_loopback_http_url(url) {
            return;
        }
        let Ok(norm) = normalize_live_view_url(url) else {
            return;
        };
        if self.is_live_view_dismissed(thread_id, &norm) {
            return;
        }
        let origin_key = live_view_origin_key(&norm);
        if self.live_views.values().any(|v| {
            v.thread_id == thread_id
                && (v.url == norm
                    || origin_key
                        .as_deref()
                        .is_some_and(|ok| live_view_origin_key(&v.url).as_deref() == Some(ok)))
        }) {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        let id = format!("lv-{}", &Uuid::new_v4().to_string()[..12]);
        let entry = LiveViewEntry {
            id: id.clone(),
            thread_id: thread_id.to_owned(),
            title: title.map(str::trim).unwrap_or_default().to_owned(),
            subtitle: String::new(),
            url: norm,
            source: LiveViewSource::User,
            position: self.next_live_view_position(thread_id),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            health: LiveViewHealth::Unknown,
            last_checked_ms: 0,
        };
        let _ = self.db.upsert_live_view(&entry);
        self.live_views.insert(id, entry);
        self.mirror_thread_live_views_to_session(thread_id);
    }

    pub(crate) fn delete_live_views_for_thread(&mut self, thread_id: &str) {
        let removed_ids: Vec<LiveViewId> = self
            .live_views
            .iter()
            .filter(|(_, v)| v.thread_id == thread_id)
            .map(|(k, _)| k.clone())
            .collect();
        for id in &removed_ids {
            self.auto_opened_live_view_tabs.remove(id);
        }
        self.live_views.retain(|_, v| v.thread_id != thread_id);
        self.dismissed_live_view_urls.remove(thread_id);
        self.auto_opened_web_urls.remove(thread_id);
        self.session_live_views_mtime_ms.remove(thread_id);
        let _ = self.db.delete_live_views_for_thread(thread_id);
    }

    /// Merges any new/updated entries written to `<session_dir>/live_views.json` by an external
    /// tool or CLI process without overriding local dismissals or resurrecting expired auto views.
    pub fn sync_session_live_views_if_changed(&mut self, thread_id: &str) {
        if self.config.use_in_memory_db {
            return;
        }
        let dir = self.thread_session_dir(thread_id);
        let Some(mtime) = session_live_views_mtime_ms(&dir) else {
            return;
        };
        if self.session_live_views_mtime_ms.get(thread_id).copied() == Some(mtime) {
            return;
        }
        self.session_live_views_mtime_ms
            .insert(thread_id.to_owned(), mtime);
        let now_ms = Utc::now().timestamp_millis();
        let loaded = load_session_live_views(thread_id, &dir);
        for item in loaded {
            if self.is_live_view_dismissed(thread_id, &item.url) {
                continue;
            }
            if item.source == LiveViewSource::AutoDiscovered
                && now_ms.saturating_sub(item.updated_at_ms) >= AUTO_DISCOVERED_LIVE_VIEW_IDLE_TTL_MS
            {
                continue;
            }
            let _ = self.register_live_view_for_thread(
                thread_id,
                &item.url,
                (!item.title.is_empty()).then_some(item.title.as_str()),
                (!item.subtitle.is_empty()).then_some(item.subtitle.as_str()),
                item.source,
                LiveViewHealth::Unknown,
                Some(false),
            );
        }
    }
}

fn tab_has_fallback_title(tab: &crate::domain::WebTabState) -> bool {
    let trimmed = tab.title.trim();
    if trimmed.is_empty() || trimmed == "New Tab" || trimmed == "Web" || trimmed == tab.url.trim() {
        return true;
    }
    let Ok(parsed) = url::Url::parse(&tab.url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if trimmed.eq_ignore_ascii_case(host) {
        return true;
    }
    if let Some(port) = parsed.port() {
        return trimmed.eq_ignore_ascii_case(&format!("{host}:{port}"));
    }
    false
}

/// Fast pre-check before running URL extraction on streaming tool/assistant text.
#[must_use]
pub(crate) fn has_loopback_url_hint(text: &str) -> bool {
    const HINTS: [&str; 10] = [
        "http://127.0.0.1:",
        "https://127.0.0.1:",
        "http://localhost:",
        "https://localhost:",
        "http://[::1]:",
        "https://[::1]:",
        "http://0.0.0.0:",
        "https://0.0.0.0:",
        "http://[::]:",
        "https://[::]:",
    ];
    HINTS.iter().any(|h| text.contains(h))
}

/// Extracts and decodes the HTML `<title>` element (case-insensitive, bounded to 80 chars).
#[must_use]
pub(crate) fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = start_tag + lower[start_tag..].find('>')? + 1;
    let close_rel = lower[after_open..].find("</title>")?;
    let raw = &html[after_open..after_open + close_rel];
    let unescaped = raw
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'");
    let collapsed: String = unescaped.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let truncated: String = collapsed.chars().take(80).collect();
    Some(truncated)
}

pub(crate) async fn probe_live_view_endpoint(url: &str, require_html: bool) -> (bool, Option<String>) {
    let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_millis(1000));
    if is_loopback_http_url(url) {
        builder = builder.no_proxy();
    }
    let Ok(client) = builder.build() else {
        return (false, None);
    };
    let Ok(resp) = client.get(url).send().await else {
        return (false, None);
    };
    let status = resp.status();
    let ok_status = status.is_success()
        || status.is_redirection()
        || (!require_html && matches!(status.as_u16(), 401 | 403));
    if !ok_status {
        return (false, None);
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_html_ct = ct.contains("text/html") || ct.contains("application/xhtml");
    if require_html && !is_html_ct && !ct.is_empty() {
        return (false, None);
    }
    let bytes = resp.bytes().await.unwrap_or_default();
    let prefix_len = bytes.len().min(LIVE_VIEW_PROBE_MAX_BYTES);
    let body = String::from_utf8_lossy(&bytes[..prefix_len]);
    if require_html && !is_html_ct {
        let trimmed = body.trim_start();
        if !(trimmed.starts_with("<!")
            || trimmed.starts_with("<html")
            || trimmed.starts_with("<HTML"))
        {
            return (false, None);
        }
    }
    let title = extract_html_title(&body);
    (true, title)
}

impl AppState {
    /// Adds a user-entered Live View entry from quick-add, showing a warning toast on invalid URL,
    /// and kicks off an immediate liveness probe.
    pub fn add_user_live_view_and_probe(&mut self, raw_input: &str, cx: &mut Context<Self>) -> bool {
        match self.store.add_user_live_view(raw_input) {
            Ok(_entry) => {
                self.probe_active_thread_live_views(true, cx);
                cx.notify();
                true
            }
            Err(err) => {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Invalid Live View URL", "无效的实时视图地址"),
                    Some(err.to_string()),
                );
                cx.notify();
                false
            }
        }
    }

    /// Probes the active thread's Live Views concurrently (no-op in in-memory tests).
    pub fn probe_active_thread_live_views(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.store.config.use_in_memory_db || self.store.live_view_probe_in_flight {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        if !force && now_ms.saturating_sub(self.store.last_live_view_probe_ms) < LIVE_VIEW_PROBE_INTERVAL_MS {
            return;
        }
        let targets: Vec<(LiveViewId, String, String)> = self
            .store
            .active_thread_live_views()
            .into_iter()
            .map(|v| (v.id.clone(), v.thread_id.clone(), v.url.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        self.store.live_view_probe_in_flight = true;
        self.store.last_live_view_probe_ms = now_ms;
        let rt = self.store.runtime.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let results = rt
                .spawn(async move {
                    let mut handles = Vec::with_capacity(targets.len());
                    for (id, tid, url) in targets {
                        handles.push(tokio::spawn(async move {
                            let (online, title) = probe_live_view_endpoint(&url, false).await;
                            (id, tid, online, title)
                        }));
                    }
                    let mut out = Vec::with_capacity(handles.len());
                    for h in handles {
                        if let Ok(res) = h.await {
                            out.push(res);
                        }
                    }
                    out
                })
                .await
                .unwrap_or_default();
            let _ = weak.update(cx, |this, cx| {
                this.store.live_view_probe_in_flight = false;
                let checked_ms = Utc::now().timestamp_millis();
                let mut changed = false;
                for (id, _tid, online, page_title) in results {
                    if let Some(entry) = this.store.live_views.get_mut(&id) {
                        let next_health = if online {
                            LiveViewHealth::Online
                        } else {
                            LiveViewHealth::Offline
                        };
                        if entry.health != next_health {
                            entry.health = next_health;
                            changed = true;
                        }
                        entry.last_checked_ms = checked_ms;
                        if let Some(t) = page_title
                            && (entry.source == LiveViewSource::AutoDiscovered
                                || entry.is_fallback_title())
                            && entry.title != t
                        {
                            entry.title = t;
                            let cloned = entry.clone();
                            let _ = this.store.db.upsert_live_view(&cloned);
                            changed = true;
                        }
                    }
                }
                if this.store.prune_expired_auto_live_views(checked_ms) > 0 {
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{PresetId, build_preset_snapshot};
    use crate::infra::logging::TracingRingBuffer;
    use std::sync::Arc;

    fn test_store(dir: &tempfile::TempDir) -> DesktopStore {
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let mut store = DesktopStore::bootstrap(
            rt,
            dir.path().join("desktop.toml"),
            dir.path().join("desktop.db"),
            true,
            TracingRingBuffer::default(),
        );
        if store.active_thread_id.is_none() {
            store.create_thread(None, Some("Test".into()));
        }
        store
    }

    #[test]
    fn html_title_extraction_decodes_entities_and_bounds_length() {
        let html = "<!doctype html><html><head><TITLE>  Sec-Bench &amp; Metrics &lt;Live&gt;  </TITLE></head></html>";
        assert_eq!(
            extract_html_title(html).as_deref(),
            Some("Sec-Bench & Metrics <Live>")
        );
        let long = format!("<title>{}</title>", "a".repeat(120));
        assert_eq!(extract_html_title(&long).unwrap().chars().count(), 80);
        assert!(extract_html_title("<html><body>no title</body></html>").is_none());
    }

    #[test]
    fn first_live_view_opens_dock_second_registers_silently_and_tab_close_preserves_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let tid = store.active_thread_id.clone().unwrap();

        let (v1, opened1) = store
            .register_live_view_for_thread(
                &tid,
                "http://0.0.0.0:8788",
                Some("Run Monitor"),
                Some("Steps & score"),
                LiveViewSource::Agent,
                LiveViewHealth::Online,
                None,
            )
            .unwrap();
        assert!(opened1);
        assert_eq!(v1.url, "http://127.0.0.1:8788/");
        assert!(store.right_dock_open);
        assert_eq!(store.right_dock_tab, RightDockTab::Web);
        assert_eq!(store.active_thread_web_tabs().len(), 1);
        let tab1_id = store.active_thread_web_tabs()[0].id.clone();

        // Second view registers silently without switching active tab.
        let (v2, opened2) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:9000/metrics",
                Some("Metrics"),
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                None,
            )
            .unwrap();
        assert!(!opened2);
        assert_eq!(store.active_thread_live_views().len(), 2);
        assert_eq!(
            store.active_web_tab().map(|t| t.url.as_str()),
            Some("http://127.0.0.1:8788/")
        );

        // Closing the browser tab preserves the Live View entry.
        store.close_web_tab(&tab1_id);
        assert!(store.active_thread_web_tabs().is_empty());
        assert_eq!(store.active_thread_live_views().len(), 2);

        // Clicking the Live View entry again reopens a tab with its title.
        assert!(store.toggle_live_view_in_web_dock(&v1.id));
        assert!(store.right_dock_open);
        assert_eq!(store.active_thread_web_tabs().len(), 1);
        assert_eq!(store.active_web_tab().unwrap().title, "Run Monitor");

        // Toggling while currently viewing hides right dock.
        assert!(!store.toggle_live_view_in_web_dock(&v1.id));
        assert!(!store.right_dock_open);

        // Switching to second view opens it.
        assert!(store.toggle_live_view_in_web_dock(&v2.id));
        assert!(store.right_dock_open);
        assert_eq!(
            store.active_web_tab().map(|t| t.url.as_str()),
            Some("http://127.0.0.1:9000/metrics")
        );

        // Removing the Live View deletes it from store and marks URL dismissed without closing Web tab.
        assert!(store.remove_live_view(&v2.id));
        assert_eq!(store.active_thread_live_views().len(), 1);
        assert!(
            store
                .dismissed_live_view_urls
                .get(&tid)
                .is_some_and(|s| s.contains("http://127.0.0.1:9000/metrics"))
        );
        assert_eq!(store.active_thread_web_tabs().len(), 2);
    }

    #[test]
    fn title_sync_updates_fallback_but_preserves_explicit_agent_title() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let tid = store.active_thread_id.clone().unwrap();

        let (auto_v, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:5173",
                None,
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                Some(false),
            )
            .unwrap();
        store.sync_live_view_title_from_web_tab(&tid, "http://127.0.0.1:5173/", "Vite App");
        assert_eq!(store.live_views.get(&auto_v.id).unwrap().title, "Vite App");

        let (agent_v, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:8788",
                Some("Custom Monitor Name"),
                None,
                LiveViewSource::Agent,
                LiveViewHealth::Online,
                Some(false),
            )
            .unwrap();
        store.sync_live_view_title_from_web_tab(&tid, "http://127.0.0.1:8788/", "Raw HTML Title");
        assert_eq!(
            store.live_views.get(&agent_v.id).unwrap().title,
            "Custom Monitor Name"
        );
    }

    #[test]
    fn session_live_views_json_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let tid = snapshot.threads[0].id.clone();
        let entry = LiveViewEntry {
            id: "lv-disk-1".into(),
            thread_id: tid.clone(),
            title: "Disk Monitor".into(),
            subtitle: "Persisted via file".into(),
            url: "http://127.0.0.1:7070/".into(),
            source: LiveViewSource::Agent,
            position: 0,
            created_at_ms: 123,
            updated_at_ms: 456,
            health: LiveViewHealth::Unknown,
            last_checked_ms: 0,
        };
        save_session_live_views(dir.path(), &[&entry]);
        let loaded = load_session_live_views(&tid, dir.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "lv-disk-1");
        assert_eq!(loaded[0].title, "Disk Monitor");
        assert_eq!(loaded[0].subtitle, "Persisted via file");
        assert_eq!(loaded[0].url, "http://127.0.0.1:7070/");
    }

    #[test]
    fn auto_discovered_live_views_dedup_by_origin_cap_and_auto_close_after_delay() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let tid = store.active_thread_id.clone().unwrap();

        // 1. Multiple subpaths & loopback aliases on the same port deduplicate into 1 entry.
        let (v1, opened) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:8082/",
                Some("Portal"),
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                None,
            )
            .unwrap();
        assert!(opened);
        assert!(store.right_dock_open);
        assert_eq!(store.active_thread_web_tabs().len(), 1);

        let (v1_dup_a, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:8082/login.php",
                None,
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                None,
            )
            .unwrap();
        let (v1_dup_b, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://localhost:8082/admin/upload.php",
                None,
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                None,
            )
            .unwrap();
        assert_eq!(v1_dup_a.id, v1.id);
        assert_eq!(v1_dup_b.id, v1.id);
        assert_eq!(store.active_thread_live_views().len(), 1);

        // 2. Before TTL delay, auto-discovered entry stays open.
        assert_eq!(
            store.prune_expired_auto_live_views(v1.updated_at_ms + AUTO_DISCOVERED_LIVE_VIEW_IDLE_TTL_MS - 1),
            0
        );
        assert_eq!(store.active_thread_live_views().len(), 1);

        // 3. After TTL delay, auto-discovered entry AND its auto-opened Web tab close cleanly.
        assert_eq!(
            store.prune_expired_auto_live_views(v1.updated_at_ms + AUTO_DISCOVERED_LIVE_VIEW_IDLE_TTL_MS),
            1
        );
        assert!(store.active_thread_live_views().is_empty());
        assert!(store.active_thread_web_tabs().is_empty());
        assert!(!store.right_dock_open);

        // 4. Offline auto-discovered entry closes on the shorter offline delay,
        //    while explicit Agent / User-pinned views never auto-close.
        let (agent_v, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:8788/",
                Some("Run Monitor"),
                None,
                LiveViewSource::Agent,
                LiveViewHealth::Online,
                Some(false),
            )
            .unwrap();
        let (offline_auto, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:9001/",
                None,
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Offline,
                Some(false),
            )
            .unwrap();
        let (pinned_auto, _) = store
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:9002/",
                None,
                None,
                LiveViewSource::AutoDiscovered,
                LiveViewHealth::Online,
                Some(false),
            )
            .unwrap();
        // Clicking the auto-discovered entry in Summary Panel promotes/pins it to User.
        assert!(store.toggle_live_view_in_web_dock(&pinned_auto.id));
        assert_eq!(
            store.live_views.get(&pinned_auto.id).unwrap().source,
            LiveViewSource::User
        );

        let far_future = offline_auto.updated_at_ms + AUTO_DISCOVERED_LIVE_VIEW_OFFLINE_TTL_MS;
        assert_eq!(store.prune_expired_auto_live_views(far_future), 1);
        assert!(!store.live_views.contains_key(&offline_auto.id));
        assert!(store.live_views.contains_key(&agent_v.id));
        assert!(store.live_views.contains_key(&pinned_auto.id));

        // 5. Concurrent auto-discovered origins are capped at MAX_AUTO_DISCOVERED_LIVE_VIEWS_PER_THREAD.
        for port in [9101, 9102, 9103, 9104] {
            let (entry, _) = store
                .register_live_view_for_thread(
                    &tid,
                    &format!("http://127.0.0.1:{port}/"),
                    None,
                    None,
                    LiveViewSource::AutoDiscovered,
                    LiveViewHealth::Online,
                    Some(false),
                )
                .unwrap();
            if let Some(stored) = store.live_views.get_mut(&entry.id) {
                stored.updated_at_ms = i64::from(port);
            }
        }
        let auto_count = store
            .active_thread_live_views()
            .into_iter()
            .filter(|v| v.source == LiveViewSource::AutoDiscovered)
            .count();
        assert_eq!(auto_count, MAX_AUTO_DISCOVERED_LIVE_VIEWS_PER_THREAD);
    }
}
