//! Shared runtime static Web/SPA server for `RemoteHubServer` and `RelayServer`.
//!
//! Serves either an external `--web-dist` / `$QIOQIO_WEB_DIST` build directory (with `canonicalize`
//! containment, binary asset MIME detection, and SPA `index.html` fallback) or the built-in
//! lightweight fallback PWA shell (`assets/web_pwa/`), while honoring `--no-pwa` (`serve_pwa: false`)
//! and strict security headers (including `'wasm-unsafe-eval'` for Shiki WASM).

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::error::{DaemonError, DaemonResult};

const PWA_INDEX_HTML: &[u8] = include_bytes!("../../assets/web_pwa/index.html");
const PWA_APP_JS: &[u8] = include_bytes!("../../assets/web_pwa/app.js");
const PWA_E2EE_JS: &[u8] = include_bytes!("../../assets/web_pwa/e2ee.js");
const PWA_MANIFEST_JSON: &[u8] = include_bytes!("../../assets/web_pwa/manifest.webmanifest");
const PWA_SW_JS: &[u8] = include_bytes!("../../assets/web_pwa/sw.js");

/// Shared Content-Security-Policy allowing same-origin assets, WS/WSS, and Shiki WASM.
pub const STATIC_WEB_CSP: &str = "default-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; frame-ancestors 'none'";

/// Validates an explicit `--web-dist` / `$QIOQIO_WEB_DIST` directory and returns its canonical path.
pub fn validate_web_dist_dir(dir: &Path) -> DaemonResult<PathBuf> {
    if !dir.is_dir() {
        return Err(DaemonError::InvalidTarget(format!(
            "web dist directory does not exist: {}",
            dir.display()
        )));
    }
    let index = dir.join("index.html");
    if !index.is_file() {
        return Err(DaemonError::InvalidTarget(format!(
            "web dist directory missing index.html: {}",
            dir.display()
        )));
    }
    let canon = std::fs::canonicalize(dir)?;
    let canon_index = std::fs::canonicalize(canon.join("index.html"))?;
    if !canon_index.starts_with(&canon) || !canon_index.is_file() {
        return Err(DaemonError::Unauthorized(
            "web dist index.html escapes dist directory".to_owned(),
        ));
    }
    Ok(canon)
}

/// Resolves an optional `web_dist_dir` for runtime static serving, logging a warning and falling
/// back to the built-in shell if the configured path is missing or invalid.
#[must_use]
pub fn resolve_web_dist_dir(dir: Option<&Path>) -> Option<PathBuf> {
    let dir = dir?;
    match validate_web_dist_dir(dir) {
        Ok(canon) => Some(canon),
        Err(err) => {
            tracing::warn!(path = %dir.display(), error = %err, "invalid web_dist_dir; falling back to built-in PWA shell");
            None
        }
    }
}

/// Returns the MIME content-type for a static asset path.
#[must_use]
pub fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn has_static_asset_ext(rel_path: &str) -> bool {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some(
            "js"
                | "mjs"
                | "css"
                | "json"
                | "webmanifest"
                | "svg"
                | "png"
                | "ico"
                | "wasm"
                | "woff2"
                | "map"
                | "txt"
        )
    )
}

fn is_unsafe_url_path(path: &str) -> bool {
    if path.contains('\0') || path.contains('\\') {
        return true;
    }
    path.split('/').any(|seg| seg == "..")
}

/// Serves static assets or SPA fallback (or `404` when `serve_pwa == false`).
/// Callers MUST match `/api/remote/*` and `/api/relay/health` before delegating here.
pub async fn serve_static_asset_or_404(
    sock: &mut TcpStream,
    method: &str,
    path: &str,
    serve_pwa: bool,
    canonical_dist_root: Option<&Path>,
) -> DaemonResult<()> {
    let head_only = method == "HEAD";
    if method != "GET" && !head_only {
        return write_http_json(sock, 405, r#"{"error":"method_not_allowed"}"#).await;
    }

    if !serve_pwa {
        return write_http_json_with_head(sock, 404, r#"{"error":"not_found"}"#, head_only).await;
    }

    if is_unsafe_url_path(path) {
        return write_http_json_with_head(sock, 400, r#"{"error":"invalid_path"}"#, head_only).await;
    }

    if let Some(dist_root) = canonical_dist_root {
        return serve_from_dist_dir(sock, path, dist_root, head_only).await;
    }

    serve_builtin_pwa(sock, path, head_only).await
}

async fn serve_from_dist_dir(
    sock: &mut TcpStream,
    path: &str,
    dist_root: &Path,
    head_only: bool,
) -> DaemonResult<()> {
    let trimmed = path.trim_start_matches('/');
    let rel_path = if trimmed.is_empty() { "index.html" } else { trimmed };
    let candidate = dist_root.join(rel_path);

    if let Ok(resolved) = std::fs::canonicalize(&candidate)
        && resolved.starts_with(dist_root)
        && resolved.is_file()
    {
        let body = tokio::fs::read(&resolved).await?;
        let content_type = mime_for_path(&resolved);
        let cache_control = if rel_path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        };
        return write_http_bytes(sock, 200, content_type, cache_control, &body, head_only).await;
    }

    if path.starts_with("/api/") || path.starts_with("/relay/") || has_static_asset_ext(rel_path) {
        return write_http_json_with_head(sock, 404, r#"{"error":"not_found"}"#, head_only).await;
    }

    let index_path = dist_root.join("index.html");
    let Ok(resolved_index) = std::fs::canonicalize(&index_path) else {
        return write_http_json_with_head(sock, 404, r#"{"error":"not_found"}"#, head_only).await;
    };
    if !resolved_index.starts_with(dist_root) || !resolved_index.is_file() {
        return write_http_json_with_head(sock, 404, r#"{"error":"not_found"}"#, head_only).await;
    }
    let body = tokio::fs::read(&resolved_index).await?;
    write_http_bytes(
        sock,
        200,
        "text/html; charset=utf-8",
        "no-store",
        &body,
        head_only,
    )
    .await
}

async fn serve_builtin_pwa(
    sock: &mut TcpStream,
    path: &str,
    head_only: bool,
) -> DaemonResult<()> {
    match path {
        "/" | "/index.html" => {
            write_http_bytes(
                sock,
                200,
                "text/html; charset=utf-8",
                "no-store",
                PWA_INDEX_HTML,
                head_only,
            )
            .await
        }
        "/app.js" => {
            write_http_bytes(
                sock,
                200,
                "application/javascript; charset=utf-8",
                "no-store",
                PWA_APP_JS,
                head_only,
            )
            .await
        }
        "/e2ee.js" => {
            write_http_bytes(
                sock,
                200,
                "application/javascript; charset=utf-8",
                "no-store",
                PWA_E2EE_JS,
                head_only,
            )
            .await
        }
        "/manifest.webmanifest" => {
            write_http_bytes(
                sock,
                200,
                "application/manifest+json; charset=utf-8",
                "no-store",
                PWA_MANIFEST_JSON,
                head_only,
            )
            .await
        }
        "/sw.js" => {
            write_http_bytes(
                sock,
                200,
                "application/javascript; charset=utf-8",
                "no-store",
                PWA_SW_JS,
                head_only,
            )
            .await
        }
        _ => write_http_json_with_head(sock, 404, r#"{"error":"not_found"}"#, head_only).await,
    }
}

/// Writes an HTTP JSON response with strict security headers.
pub async fn write_http_json(
    stream: &mut TcpStream,
    status: u16,
    json_body: &str,
) -> DaemonResult<()> {
    write_http_json_with_head(stream, status, json_body, false).await
}

async fn write_http_json_with_head(
    stream: &mut TcpStream,
    status: u16,
    json_body: &str,
    head_only: bool,
) -> DaemonResult<()> {
    write_http_bytes(
        stream,
        status,
        "application/json; charset=utf-8",
        "no-store",
        json_body.as_bytes(),
        head_only,
    )
    .await
}

/// Writes a raw binary HTTP response (`&[u8]`) with strict security headers.
pub async fn write_http_bytes(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    cache_control: &str,
    body: &[u8],
    head_only: bool,
) -> DaemonResult<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: {cache_control}\r\n\
         Content-Security-Policy: {STATIC_WEB_CSP}\r\n\
         Referrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    if !head_only && !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_table_and_unsafe_path_checks() {
        assert_eq!(mime_for_path(Path::new("index.html")), "text/html; charset=utf-8");
        assert_eq!(
            mime_for_path(Path::new("assets/app.mjs")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(mime_for_path(Path::new("icon.png")), "image/png");
        assert_eq!(mime_for_path(Path::new("shiki.wasm")), "application/wasm");
        assert_eq!(mime_for_path(Path::new("font.woff2")), "font/woff2");
        assert_eq!(mime_for_path(Path::new("unknown.bin")), "application/octet-stream");

        assert!(is_unsafe_url_path("/assets/../../etc/passwd"));
        assert!(is_unsafe_url_path("/assets\\app.js"));
        assert!(is_unsafe_url_path("/foo\0bar"));
        assert!(!is_unsafe_url_path("/assets/index-abc123.js"));
    }

    #[test]
    fn validate_web_dist_requires_directory_and_index_html() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(validate_web_dist_dir(tmp.path()).is_err());
        std::fs::write(tmp.path().join("index.html"), "<!doctype html>").unwrap();
        assert!(validate_web_dist_dir(tmp.path()).is_ok());
    }
}
