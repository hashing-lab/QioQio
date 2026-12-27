//! SQLite WAL DDL v1, Contentless FTS5 maintenance, and row mappers.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::Value;

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetKind, AssetLink, AssetRecord, AssetScope, LinkState, Sensitivity, StorageMode,
};

/// Current local SQLite physical schema version.
pub const DB_SCHEMA_VERSION: u32 = 1;

const DDL_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assets (
    seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    id            TEXT NOT NULL UNIQUE,
    scope         TEXT NOT NULL,
    kind          TEXT NOT NULL,
    title         TEXT NOT NULL,
    summary       TEXT NOT NULL DEFAULT '',
    storage_mode  TEXT NOT NULL,
    blob_sha256   TEXT,
    external_path TEXT,
    inline_text   TEXT,
    mime_type     TEXT,
    size_bytes    INTEGER NOT NULL DEFAULT 0,
    attrs_json    TEXT NOT NULL DEFAULT '{}',
    tags_json     TEXT NOT NULL DEFAULT '[]',
    status        TEXT NOT NULL DEFAULT 'active',
    sensitivity   TEXT NOT NULL DEFAULT 'normal',
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_assets_kind_status ON assets(kind, status);
CREATE INDEX IF NOT EXISTS idx_assets_sensitivity ON assets(sensitivity);
CREATE INDEX IF NOT EXISTS idx_assets_blob_sha256 ON assets(blob_sha256);
CREATE INDEX IF NOT EXISTS idx_assets_updated_at  ON assets(updated_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS assets_fts USING fts5(
    title,
    summary,
    tags,
    inline_text,
    attrs_text,
    content='',
    contentless_delete=1,
    tokenize = 'unicode61 tokenchars ''_:/.-@'''
);

CREATE TABLE IF NOT EXISTS asset_links (
    id                TEXT PRIMARY KEY,
    src_id            TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    rel               TEXT NOT NULL,
    dst_id            TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    state             TEXT NOT NULL DEFAULT 'discovered',
    evidence_asset_id TEXT REFERENCES assets(id) ON DELETE SET NULL,
    note              TEXT NOT NULL DEFAULT '',
    updated_at        TEXT NOT NULL,
    UNIQUE(src_id, rel, dst_id)
);

CREATE INDEX IF NOT EXISTS idx_asset_links_src ON asset_links(src_id, rel, state);
CREATE INDEX IF NOT EXISTS idx_asset_links_dst ON asset_links(dst_id, rel, state);
"#;

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(inner, _)
            if matches!(inner.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub(crate) fn init_and_migrate(conn: &mut Connection, db_path: Option<&Path>) -> AssetResult<()> {
    conn.busy_timeout(Duration::from_millis(5000))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut attempt: u64 = 0;
    loop {
        let setup_res = (|| -> AssetResult<()> {
            if db_path.is_some() {
                let mode: String =
                    conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
                if !mode.eq_ignore_ascii_case("wal") {
                    conn.execute_batch("PRAGMA journal_mode = WAL;")?;
                }
            }
            conn.execute_batch(
                "PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;",
            )?;

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let has_meta: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_meta')",
                [],
                |r| r.get(0),
            )?;

            if !has_meta {
                tx.execute_batch(DDL_V1)?;
                tx.execute(
                    "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('db_schema_version', ?1)",
                    params![DB_SCHEMA_VERSION.to_string()],
                )?;
                tx.commit()?;
                return Ok(());
            }

            let current_ver: u32 = tx
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'db_schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);

            if current_ver > DB_SCHEMA_VERSION {
                return Err(AssetError::Storage(format!(
                    "database schema version {} is newer than supported version {}; upgrade qioqio-assets",
                    current_ver, DB_SCHEMA_VERSION
                )));
            }

            if current_ver < DB_SCHEMA_VERSION {
                if let Some(path) = db_path
                    && path.exists()
                {
                    let bak = path.with_extension(format!("db.bak-v{current_ver}"));
                    if !bak.exists() {
                        let _ = std::fs::copy(path, &bak);
                    }
                }
                tx.execute_batch(DDL_V1)?;
                tx.execute(
                    "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('db_schema_version', ?1)",
                    params![DB_SCHEMA_VERSION.to_string()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })();

        match setup_res {
            Ok(()) => return Ok(()),
            Err(AssetError::Sqlite(err))
                if is_sqlite_busy(&err) && Instant::now() < deadline =>
            {
                let jitter = (attempt
                    .wrapping_mul(7)
                    .wrapping_add(u64::from(std::process::id()) % 13))
                    % 25;
                let backoff_ms = 5 + jitter;
                attempt = attempt.saturating_add(1);
                std::thread::sleep(Duration::from_millis(backoff_ms));
            }
            Err(err) => return Err(err),
        }
    }
}

pub(crate) const ASSET_SELECT_COLS: &str = "
    seq, id, scope, kind, title, summary, storage_mode,
    blob_sha256, external_path, inline_text, mime_type, size_bytes,
    attrs_json, tags_json, status, sensitivity, created_at, updated_at
";

pub(crate) fn map_asset_row(row: &Row<'_>) -> rusqlite::Result<AssetRecord> {
    let scope_raw: String = row.get(2)?;
    let kind_raw: String = row.get(3)?;
    let storage_raw: String = row.get(6)?;
    let attrs_raw: String = row.get(12)?;
    let tags_raw: String = row.get(13)?;
    let sensitivity_raw: String = row.get(15)?;

    let scope = AssetScope::parse_strict(&scope_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let kind = AssetKind::parse_strict(&kind_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let storage_mode = StorageMode::parse_strict(&storage_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let sensitivity = Sensitivity::parse_strict(&sensitivity_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(e))
    })?;

    Ok(AssetRecord {
        seq: row.get(0)?,
        id: row.get(1)?,
        scope,
        kind,
        title: row.get(4)?,
        summary: row.get(5)?,
        storage_mode,
        blob_sha256: row.get(7)?,
        external_path: row.get(8)?,
        inline_text: row.get(9)?,
        mime_type: row.get(10)?,
        size_bytes: row.get::<_, i64>(11)?.max(0) as u64,
        attrs_json: serde_json::from_str::<BTreeMap<String, Value>>(&attrs_raw).unwrap_or_default(),
        tags: serde_json::from_str::<Vec<String>>(&tags_raw).unwrap_or_default(),
        status: row.get(14)?,
        sensitivity,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

pub(crate) fn map_link_row(row: &Row<'_>) -> rusqlite::Result<AssetLink> {
    let state_raw: String = row.get(4)?;
    let state = LinkState::parse_strict(&state_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(AssetLink {
        id: row.get(0)?,
        src_id: row.get(1)?,
        rel: row.get(2)?,
        dst_id: row.get(3)?,
        state,
        evidence_asset_id: row.get(5)?,
        note: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

pub(crate) fn load_asset_by_id(conn: &Connection, id: &str) -> AssetResult<Option<AssetRecord>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {ASSET_SELECT_COLS} FROM assets WHERE id = ?1");
    if let Some(rec) = conn.query_row(&sql, params![trimmed], map_asset_row).optional()? {
        return Ok(Some(rec));
    }
    // Accept unambiguous short UUID prefixes (e.g. 8-char IDs rendered in M16 summaries).
    if trimmed.len() >= 6
        && trimmed.len() < 36
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        let prefix_sql = format!(
            "SELECT {ASSET_SELECT_COLS} FROM assets WHERE id LIKE ?1 || '%' LIMIT 2"
        );
        let mut stmt = conn.prepare(&prefix_sql)?;
        let mut rows = stmt
            .query_map(params![trimmed], map_asset_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() == 1 {
            return Ok(rows.pop());
        }
        if rows.len() > 1 {
            return Err(AssetError::Validation(format!(
                "ambiguous asset_id prefix '{trimmed}': matches multiple assets; pass a longer prefix or full UUID"
            )));
        }
    }
    Ok(None)
}

pub(crate) fn load_all_assets(conn: &Connection) -> AssetResult<Vec<AssetRecord>> {
    let sql = format!("SELECT {ASSET_SELECT_COLS} FROM assets ORDER BY seq ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_asset_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub(crate) fn delete_fts_row(conn: &Connection, seq: i64) -> AssetResult<()> {
    conn.execute("DELETE FROM assets_fts WHERE rowid = ?1", params![seq])?;
    Ok(())
}

pub(crate) fn upsert_fts_row(conn: &Connection, asset: &AssetRecord) -> AssetResult<()> {
    delete_fts_row(conn, asset.seq)?;
    let tags_raw = asset.tags.join(" ");
    let attrs_raw = flatten_attrs_for_fts(&asset.attrs_json);

    conn.execute(
        "INSERT INTO assets_fts(rowid, title, summary, tags, inline_text, attrs_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            asset.seq,
            normalize_for_fts(&asset.title),
            normalize_for_fts(&asset.summary),
            normalize_for_fts(&tags_raw),
            normalize_for_fts(asset.inline_text.as_deref().unwrap_or("")),
            normalize_for_fts(&attrs_raw),
        ],
    )?;
    Ok(())
}

pub(crate) fn rebuild_fts_from_assets(conn: &mut Connection) -> AssetResult<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS assets_fts;
         CREATE VIRTUAL TABLE assets_fts USING fts5(
            title,
            summary,
            tags,
            inline_text,
            attrs_text,
            content='',
            contentless_delete=1,
            tokenize = 'unicode61 tokenchars ''_:/.-@'''
         );",
    )?;
    let assets = load_all_assets(&tx)?;
    for asset in &assets {
        upsert_fts_row(&tx, asset)?;
    }
    tx.commit()?;
    Ok(assets.len())
}

fn flatten_json_value(val: &Value, parts: &mut Vec<String>) {
    match val {
        Value::Null => {}
        Value::Bool(b) => parts.push(b.to_string()),
        Value::Number(n) => parts.push(n.to_string()),
        Value::String(s) => {
            if !s.trim().is_empty() {
                parts.push(s.clone());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                flatten_json_value(item, parts);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                parts.push(k.clone());
                flatten_json_value(v, parts);
            }
        }
    }
}

pub(crate) fn flatten_attrs_for_fts(attrs: &BTreeMap<String, Value>) -> String {
    let mut parts = Vec::new();
    for (k, v) in attrs {
        parts.push(k.clone());
        flatten_json_value(v, &mut parts);
    }
    parts.join(" ")
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
    )
}

fn is_symbol_token_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | ':' | '/' | '.' | '-' | '@')
}

fn flush_cjk_for_index(cjk: &mut Vec<char>, tokens: &mut Vec<String>) {
    if cjk.is_empty() {
        return;
    }
    for &ch in cjk.iter() {
        tokens.push(ch.to_string());
    }
    for pair in cjk.windows(2) {
        let mut bi = String::with_capacity(6);
        bi.push(pair[0]);
        bi.push(pair[1]);
        tokens.push(bi);
    }
    cjk.clear();
}

fn flush_word_for_index(word: &mut String, tokens: &mut Vec<String>) {
    if word.is_empty() {
        return;
    }
    let full = std::mem::take(word);
    let trimmed = full.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
    if trimmed.is_empty() {
        return;
    }
    tokens.push(trimmed.to_owned());

    if trimmed.contains([':', '/', '.', '-', '@']) {
        for part in trimmed.split([':', '/', '.', '-', '@']) {
            if !part.is_empty() && part != trimmed {
                tokens.push(part.to_owned());
            }
        }
    }
    if trimmed.contains('_') {
        for part in trimmed.split('_') {
            if part.len() >= 2 && part != trimmed {
                tokens.push(part.to_owned());
            }
        }
    }
}

/// Normalizes text for Contentless FTS5 indexing (preserving engineering symbols + CJK bigrams).
pub fn normalize_for_fts(text: &str) -> String {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            flush_word_for_index(&mut word, &mut tokens);
            cjk.push(ch);
        } else if is_symbol_token_char(ch) {
            flush_cjk_for_index(&mut cjk, &mut tokens);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            flush_word_for_index(&mut word, &mut tokens);
            flush_cjk_for_index(&mut cjk, &mut tokens);
        }
    }
    flush_word_for_index(&mut word, &mut tokens);
    flush_cjk_for_index(&mut cjk, &mut tokens);
    tokens.join(" ")
}

fn flush_cjk_for_query(cjk: &mut Vec<char>, terms: &mut Vec<String>) {
    if cjk.is_empty() {
        return;
    }
    if cjk.len() == 1 {
        terms.push(format!("\"{}\"", cjk[0]));
    } else {
        for pair in cjk.windows(2) {
            terms.push(format!("\"{}{}\"", pair[0], pair[1]));
        }
    }
    cjk.clear();
}

fn flush_word_for_query(word: &mut String, terms: &mut Vec<String>) {
    if word.is_empty() {
        return;
    }
    let full = std::mem::take(word);
    let trimmed = full.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
    if trimmed.is_empty() {
        return;
    }
    let safe = trimmed.replace('"', "");
    if !safe.is_empty() {
        terms.push(format!("\"{safe}\"*"));
    }
}

/// Sanitizes an arbitrary query into a safe quoted FTS5 `MATCH` expression.
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();

    for ch in raw.chars() {
        if is_cjk_ideograph(ch) {
            flush_word_for_query(&mut word, &mut terms);
            cjk.push(ch);
        } else if is_symbol_token_char(ch) {
            flush_cjk_for_query(&mut cjk, &mut terms);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            flush_word_for_query(&mut word, &mut terms);
            flush_cjk_for_query(&mut cjk, &mut terms);
        }
    }
    flush_word_for_query(&mut word, &mut terms);
    flush_cjk_for_query(&mut cjk, &mut terms);
    (!terms.is_empty()).then(|| terms.join(" "))
}
