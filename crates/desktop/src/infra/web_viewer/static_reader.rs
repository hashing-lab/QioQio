//! Pure-Rust inert HTTP(S) static document reader fallback backend.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::domain::{
    StaticWebDocument, WebBackend, WebBackendEvent, WebBackendKind, WebInputEvent,
    validate_web_url,
};

const MAX_RAW_DOWNLOAD_BYTES: usize = 512 * 1024;
const MAX_RENDERED_CONTENT_BYTES: usize = 256 * 1024;
const FETCH_TIMEOUT_SECS: u64 = 15;
const MAX_REDIRECTS: usize = 8;

pub struct StaticReaderBackend {
    event_tx: mpsc::UnboundedSender<WebBackendEvent>,
    client: reqwest::Client,
    tab_urls: HashMap<String, String>,
    in_flight: Arc<Mutex<HashMap<String, (u64, AbortHandle)>>>,
    next_seq: u64,
    fallback_runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl StaticReaderBackend {
    #[must_use]
    pub fn new(event_tx: mpsc::UnboundedSender<WebBackendEvent>) -> Self {
        let client = build_static_http_client();
        Self {
            event_tx,
            client,
            tab_urls: HashMap::new(),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            next_seq: 1,
            fallback_runtime: None,
        }
    }

    fn cancel_in_flight(&mut self, tab_id: &str) {
        if let Ok(mut guard) = self.in_flight.lock()
            && let Some((_, handle)) = guard.remove(tab_id)
        {
            handle.abort();
        }
    }

    fn runtime_handle(&mut self) -> anyhow::Result<tokio::runtime::Handle> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            return Ok(handle);
        }
        if let Some(rt) = &self.fallback_runtime {
            return Ok(rt.handle().clone());
        }
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .thread_name("qioqio-static-reader")
                .build()?,
        );
        let handle = rt.handle().clone();
        self.fallback_runtime = Some(rt);
        Ok(handle)
    }

    fn start_fetch(&mut self, tab_id: &str, url: &str) -> anyhow::Result<()> {
        let parsed = match validate_web_url(url) {
            Ok(parsed) => parsed,
            Err(err) => {
                let _ = self.event_tx.send(WebBackendEvent::LoadFailed {
                    tab_id: tab_id.to_owned(),
                    url: url.to_owned(),
                    error: err.to_string(),
                });
                return Err(err.into());
            }
        };

        let normalized_url = parsed.to_string();
        self.tab_urls
            .insert(tab_id.to_owned(), normalized_url.clone());
        self.cancel_in_flight(tab_id);

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);

        let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
            tab_id: tab_id.to_owned(),
            is_loading: true,
        });

        let handle = self.runtime_handle()?;
        let client = self.client.clone();
        let event_tx = self.event_tx.clone();
        let tab_id_owned = tab_id.to_owned();
        let in_flight = Arc::clone(&self.in_flight);

        let join = handle.spawn(async move {
            let outcome = fetch_static_document(&client, &normalized_url).await;
            if let Ok(mut guard) = in_flight.lock()
                && guard.get(&tab_id_owned).is_some_and(|(s, _)| *s == seq)
            {
                guard.remove(&tab_id_owned);
            }
            match outcome {
                Ok(doc) => {
                    let _ = event_tx.send(WebBackendEvent::StaticDocumentReady {
                        tab_id: tab_id_owned,
                        doc,
                    });
                }
                Err(err) => {
                    let _ = event_tx.send(WebBackendEvent::LoadFailed {
                        tab_id: tab_id_owned,
                        url: normalized_url,
                        error: err.to_string(),
                    });
                }
            }
        });

        if let Ok(mut guard) = self.in_flight.lock() {
            guard.insert(tab_id.to_owned(), (seq, join.abort_handle()));
        }
        Ok(())
    }
}

impl Drop for StaticReaderBackend {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.in_flight.lock() {
            for (_, (_, handle)) in guard.drain() {
                handle.abort();
            }
        }
    }
}

impl WebBackend for StaticReaderBackend {
    fn kind(&self) -> WebBackendKind {
        WebBackendKind::StaticReader
    }

    fn navigate(&mut self, tab_id: &str, url: &str, _incognito: bool) -> anyhow::Result<()> {
        self.start_fetch(tab_id, url)
    }

    fn go_back(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn go_forward(&mut self, _tab_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn reload(&mut self, tab_id: &str) -> anyhow::Result<()> {
        if let Some(url) = self.tab_urls.get(tab_id).cloned() {
            self.start_fetch(tab_id, &url)?;
        }
        Ok(())
    }

    fn stop(&mut self, tab_id: &str) -> anyhow::Result<()> {
        self.cancel_in_flight(tab_id);
        let _ = self.event_tx.send(WebBackendEvent::LoadingChanged {
            tab_id: tab_id.to_owned(),
            is_loading: false,
        });
        Ok(())
    }

    fn set_zoom(&mut self, _tab_id: &str, _zoom: f64) -> anyhow::Result<()> {
        Ok(())
    }

    fn resize(
        &mut self,
        _tab_id: &str,
        _width: u32,
        _height: u32,
        _scale_factor: f32,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn send_input(&mut self, _tab_id: &str, _event: WebInputEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn capture_snapshot_png(&mut self, _tab_id: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn close_tab(&mut self, tab_id: &str) {
        self.cancel_in_flight(tab_id);
        self.tab_urls.remove(tab_id);
    }

    fn clear_browsing_data(&mut self) -> anyhow::Result<()> {
        // StaticReaderBackend is stateless/cookie-free; rebuild client cleanly.
        self.client = build_static_http_client();
        Ok(())
    }
}

fn build_static_http_client() -> reqwest::Client {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error(std::io::Error::other("too many redirects"));
        }
        match validate_web_url(attempt.url().as_str()) {
            Ok(_) => attempt.follow(),
            Err(err) => attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                err.to_string(),
            )),
        }
    });
    reqwest::Client::builder()
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .redirect(policy)
        .user_agent(concat!("qioqio-desktop/", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn fetch_static_document(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<StaticWebDocument> {
    validate_web_url(url)?;
    let mut resp = client.get(url).send().await?;
    let final_url = resp.url().to_string();
    validate_web_url(&final_url)?;

    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("HTTP {}", status);
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut raw_bytes = Vec::new();
    let mut download_truncated = false;
    while let Some(chunk) = resp.chunk().await? {
        if raw_bytes.len() + chunk.len() > MAX_RAW_DOWNLOAD_BYTES {
            let take = MAX_RAW_DOWNLOAD_BYTES.saturating_sub(raw_bytes.len());
            raw_bytes.extend_from_slice(&chunk[..take]);
            download_truncated = true;
            break;
        }
        raw_bytes.extend_from_slice(&chunk);
    }

    let text = String::from_utf8_lossy(&raw_bytes);
    let looks_html = content_type.contains("text/html")
        || content_type.contains("application/xhtml+xml")
        || (content_type.is_empty() && looks_like_html_markup(&text));

    if looks_html {
        let extracted = extract_html_document(&final_url, &text, download_truncated);
        Ok(extracted)
    } else {
        let (content, text_truncated) = truncate_utf8_bytes(&text, MAX_RENDERED_CONTENT_BYTES);
        let title = url::Url::parse(&final_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| final_url.clone());
        Ok(StaticWebDocument {
            url: final_url,
            title,
            content,
            is_html: false,
            truncated: download_truncated || text_truncated,
        })
    }
}

fn looks_like_html_markup(text: &str) -> bool {
    let sample = text.trim_start();
    let lower: String = sample.chars().take(128).collect::<String>().to_ascii_lowercase();
    lower.starts_with("<!doctype html") || lower.starts_with("<html") || lower.contains("<body")
}

/// Extracts `<title>` and clean readable text from an HTML response, bounded to `MAX_RENDERED_CONTENT_BYTES`.
#[must_use]
pub fn extract_html_document(
    url: &str,
    html: &str,
    download_truncated: bool,
) -> StaticWebDocument {
    let title = extract_html_title(html)
        .filter(|t| !t.is_empty())
        .or_else(|| {
            url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
        })
        .unwrap_or_else(|| url.to_owned());

    let cleaned = html_to_readable_text(html);
    let (content, text_truncated) = truncate_utf8_bytes(&cleaned, MAX_RENDERED_CONTENT_BYTES);

    StaticWebDocument {
        url: url.to_owned(),
        title,
        content,
        is_html: true,
        truncated: download_truncated || text_truncated,
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_idx = lower.find("<title")?;
    let after_open = &html[start_idx..];
    let gt_rel = after_open.find('>')?;
    let content_start = start_idx + gt_rel + 1;
    let close_rel = lower[content_start..].find("</title>")?;
    let raw_title = &html[content_start..content_start + close_rel];
    let decoded = decode_html_entities(raw_title);
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

fn html_to_readable_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(64 * 1024));
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut skip_tag_until: Option<&str> = None;

    while i < bytes.len() {
        if let Some(end_tag) = skip_tag_until {
            if let Some(pos) = find_ascii_case_insensitive(&html[i..], end_tag) {
                i += pos + end_tag.len();
                skip_tag_until = None;
                continue;
            }
            break;
        }

        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                break;
            }
            if let Some(gt_rel) = html[i..].find('>') {
                let tag_inner = html[i + 1..i + gt_rel].trim();
                let tag_name = tag_inner
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_closing = tag_inner.starts_with('/');
                let clean_name = tag_name.trim_start_matches('/');

                if !is_closing {
                    match clean_name {
                        "script" => {
                            skip_tag_until = Some("</script>");
                            i += gt_rel + 1;
                            continue;
                        }
                        "style" => {
                            skip_tag_until = Some("</style>");
                            i += gt_rel + 1;
                            continue;
                        }
                        "noscript" => {
                            skip_tag_until = Some("</noscript>");
                            i += gt_rel + 1;
                            continue;
                        }
                        "svg" => {
                            skip_tag_until = Some("</svg>");
                            i += gt_rel + 1;
                            continue;
                        }
                        "head" => {
                            skip_tag_until = Some("</head>");
                            i += gt_rel + 1;
                            continue;
                        }
                        "br" | "hr" => out.push('\n'),
                        "li" => {
                            if !out.ends_with('\n') && !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str("- ");
                        }
                        "p" | "div" | "section" | "article" | "header" | "footer" | "main"
                        | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr" | "blockquote"
                        | "pre"
                            if !out.ends_with('\n') && !out.is_empty() =>
                        {
                            out.push('\n');
                        }
                        _ => {}
                    }
                } else if matches!(
                    clean_name,
                    "p" | "div"
                        | "section"
                        | "article"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "li"
                        | "tr"
                        | "blockquote"
                        | "pre"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
                i += gt_rel + 1;
                continue;
            }
        }

        // Copy UTF-8 char up to next '<'
        let next_lt = html[i..].find('<').map_or(html.len(), |rel| i + rel);
        let segment = decode_html_entities(&html[i..next_lt]);
        out.push_str(&segment);
        i = next_lt;
    }

    normalize_extracted_lines(&out)
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let n_bytes = needle_lower.as_bytes();
    let h_bytes = haystack.as_bytes();
    if n_bytes.is_empty() || h_bytes.len() < n_bytes.len() {
        return None;
    }
    h_bytes
        .windows(n_bytes.len())
        .position(|w| w.eq_ignore_ascii_case(n_bytes))
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input.as_bytes()[i] == b'&'
            && let Some(semi_rel) = input[i..].find(';')
            && semi_rel <= 12
        {
            let entity = &input[i + 1..i + semi_rel];
            if let Some(ch) = decode_single_entity(entity) {
                out.push_str(ch);
                i += semi_rel + 1;
                continue;
            }
            if let Some(codepoint) = decode_numeric_entity(entity)
                && let Some(c) = char::from_u32(codepoint)
            {
                out.push(c);
                i += semi_rel + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<&'static str> {
    match entity {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" | "#39" => Some("'"),
        "nbsp" => Some(" "),
        "mdash" => Some("—"),
        "ndash" => Some("–"),
        "hellip" => Some("..."),
        _ => None,
    }
}

fn decode_numeric_entity(entity: &str) -> Option<u32> {
    let rest = entity.strip_prefix('#')?;
    if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        rest.parse::<u32>().ok()
    }
}

fn normalize_extracted_lines(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut prev_blank = true;
    for line in raw.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(collapsed);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    #[test]
    fn extracts_title_and_readable_text_stripping_scripts_and_styles() {
        let html = r#"<!DOCTYPE html>
        <html>
          <head>
            <title>QioQio &amp; Docs</title>
            <style>body { color: red; }</style>
            <script>console.log("secret");</script>
          </head>
          <body>
            <!-- hidden comment -->
            <h1>Welcome</h1>
            <p>Hello &lt;world&gt;!</p>
            <ul><li>First item</li><li>Second item</li></ul>
          </body>
        </html>"#;

        let doc = extract_html_document("https://example.com/docs", html, false);
        assert_eq!(doc.title, "QioQio & Docs");
        assert!(doc.is_html);
        assert!(!doc.truncated);
        assert!(doc.content.contains("Welcome"));
        assert!(doc.content.contains("Hello <world>!"));
        assert!(doc.content.contains("- First item"));
        assert!(doc.content.contains("- Second item"));
        assert!(!doc.content.contains("console.log"));
        assert!(!doc.content.contains("color: red"));
        assert!(!doc.content.contains("hidden comment"));
    }

    #[tokio::test]
    async fn fetches_local_http_html_and_blocks_unsafe_redirects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    if first_line.contains("/redir-file") {
                        let resp = "HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\n\r\n";
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if first_line.contains("/plain") {
                        let body = "plain text body";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let body = "<html><head><title>Local Test</title></head><body><p>Rendered OK</p></body></html>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut backend = StaticReaderBackend::new(tx);

        // 1. HTML fetch
        backend
            .navigate("tab-1", &format!("http://{addr}/page"), false)
            .unwrap();
        let mut got_doc = None;
        for _ in 0..4 {
            match tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                WebBackendEvent::StaticDocumentReady { tab_id, doc } => {
                    assert_eq!(tab_id, "tab-1");
                    got_doc = Some(doc);
                    break;
                }
                WebBackendEvent::LoadingChanged { .. } => continue,
                other => panic!("unexpected event: {other:?}"),
            }
        }
        let doc = got_doc.expect("static doc");
        assert_eq!(doc.title, "Local Test");
        assert!(doc.content.contains("Rendered OK"));
        assert!(doc.is_html);

        // 2. Redirect to file:// must be blocked
        backend
            .navigate("tab-2", &format!("http://{addr}/redir-file"), false)
            .unwrap();
        let mut got_err = None;
        for _ in 0..4 {
            match tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                WebBackendEvent::LoadFailed { tab_id, error, .. } => {
                    assert_eq!(tab_id, "tab-2");
                    got_err = Some(error);
                    break;
                }
                WebBackendEvent::LoadingChanged { .. } => continue,
                other => panic!("unexpected event for blocked redirect: {other:?}"),
            }
        }
        assert!(got_err.is_some());

        // 3. Direct forbidden scheme rejected synchronously
        assert!(backend.navigate("tab-3", "javascript:alert(1)", false).is_err());

        server.abort();
    }
}
