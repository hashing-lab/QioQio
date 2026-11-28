use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::UNIX_EPOCH;

use qioqio_core::{EventEnvelope, EventPayload};
use rusqlite::{Connection, OptionalExtension, params};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ActorState, ControllerEvent};
use crate::interactive::palette::{PaletteAction, PaletteItem, PaletteSection};
use crate::interactive::session_ops::session_discovery_roots;
use crate::interactive::slash::SlashOutcome;

/// Maximum total character count allowed in `<workdir>/.qioqio/MEMORY.md`.
pub const MEMORY_MAX_CHARS: usize = 1500;

/// Parsed `#` one-line project memory command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryCommand<'a> {
    Empty,
    Entry(&'a str),
}

/// Result of attempting to append a line to `<workdir>/.qioqio/MEMORY.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryAppendResult {
    Empty { message: String },
    Appended { total_chars: usize, message: String },
    RejectedOverflow { current_chars: usize, attempted_chars: usize, message: String },
}

/// Parses `#` / `# <text>` project memory submissions without hijacking `#word` or `#123`.
pub fn parse_memory_command(raw: &str) -> Option<MemoryCommand<'_>> {
    let after = raw.trim().strip_prefix('#')?;
    if after.is_empty() {
        return Some(MemoryCommand::Empty);
    }
    if after.starts_with(char::is_whitespace) {
        let entry = after.trim();
        Some(if entry.is_empty() { MemoryCommand::Empty } else { MemoryCommand::Entry(entry) })
    } else {
        None
    }
}

/// Returns `true` when workspace memory must be isolated from automatic prompt injection.
pub fn is_untrusted_mode(
    scenario_id: &str,
    untrusted_flag: bool,
    read_only_rootfs: bool,
    env_untrusted: bool,
) -> bool {
    untrusted_flag
        || read_only_rootfs
        || env_untrusted
        || matches!(scenario_id.trim(), "code-audit" | "pentest-ctf")
}

/// Appends a single-line entry to `<workdir>/.qioqio/MEMORY.md`, rejecting overflows > `1500` chars
/// without modifying existing file contents.
pub fn append_project_memory(
    workdir: &Path,
    entry: &str,
    locale: Locale,
    untrusted: bool,
) -> Result<MemoryAppendResult, String> {
    static WRITE_LOCK: OnceLock<StdMutex<()>> = OnceLock::new();
    let normalized: String = entry.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return Ok(MemoryAppendResult::Empty {
            message: tr(locale, TextKey::MemoryEmptyUsage).to_owned(),
        });
    }

    let _guard = WRITE_LOCK
        .get_or_init(|| StdMutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let qioqio_dir = workdir.join(".qioqio");
    let memory_path = qioqio_dir.join("MEMORY.md");
    let existing = if memory_path.is_file() {
        std::fs::read_to_string(&memory_path)
            .map_err(|e| format!("failed to read '{}': {e}", memory_path.display()))?
    } else {
        String::new()
    };
    let current_chars = existing.chars().count();
    let new_content = if existing.is_empty() {
        normalized
    } else if existing.ends_with('\n') {
        format!("{existing}{normalized}")
    } else {
        format!("{existing}\n{normalized}")
    };
    let attempted_chars = new_content.chars().count();

    if attempted_chars > MEMORY_MAX_CHARS {
        let message = tr(locale, TextKey::MemoryOverflowRejectedFmt)
            .replace("{attempted}", &attempted_chars.to_string())
            .replace("{max}", &MEMORY_MAX_CHARS.to_string())
            .replace("{current}", &current_chars.to_string());
        return Ok(MemoryAppendResult::RejectedOverflow { current_chars, attempted_chars, message });
    }

    std::fs::create_dir_all(&qioqio_dir)
        .map_err(|e| format!("failed to create '{}': {e}", qioqio_dir.display()))?;
    crate::policy::ensure_qioqio_git_excluded(workdir);
    std::fs::write(&memory_path, new_content.as_bytes())
        .map_err(|e| format!("failed to write '{}': {e}", memory_path.display()))?;

    let tpl = if untrusted {
        tr(locale, TextKey::MemorySavedUntrustedToastFmt)
    } else {
        tr(locale, TextKey::MemorySavedToastFmt)
    };
    let message = tpl
        .replace("{chars}", &attempted_chars.to_string())
        .replace("{max}", &MEMORY_MAX_CHARS.to_string());
    Ok(MemoryAppendResult::Appended { total_chars: attempted_chars, message })
}

/// Loads `<workdir>/.qioqio/MEMORY.md` for dynamic prompt injection unless `untrusted == true`.
pub fn load_project_memory_for_prompt(workdir: &Path, untrusted: bool) -> Option<String> {
    if untrusted {
        return None;
    }
    let content = std::fs::read_to_string(workdir.join(".qioqio").join("MEMORY.md")).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Search hit returned from SQLite `FTS5` `/history` queries.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryHit {
    pub session_id: String,
    pub session_dir: PathBuf,
    pub timestamp: String,
    pub first_prompt: String,
    pub matched_role: String,
    pub snippet: String,
    pub score: f64,
    pub step_count: usize,
}

/// Lightweight incremental SQLite `FTS5` (`unicode61` + `bm25`) cross-session index.
pub struct HistoryFtsIndex {
    conn: Connection,
}

impl HistoryFtsIndex {
    /// Opens or creates `<db_path>` and initializes the `indexed_sessions` and `history_fts` tables.
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .map_err(|e| format!("failed to open history FTS5 db '{}': {e}", db_path.display()))?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(2000));
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS indexed_sessions (
                session_dir TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                events_path TEXT NOT NULL,
                mtime_ms INTEGER NOT NULL,
                file_size INTEGER NOT NULL,
                first_prompt TEXT NOT NULL,
                session_ts TEXT NOT NULL,
                step_count INTEGER NOT NULL
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(
                session_dir UNINDEXED,
                session_id UNINDEXED,
                timestamp UNINDEXED,
                role UNINDEXED,
                snippet UNINDEXED,
                title,
                body,
                tokenize='unicode61'
            );",
        )
        .map_err(|e| format!("failed to initialize history FTS5 schema: {e}"))?;
        Ok(Self { conn })
    }

    /// Incrementally indexes all session directories found under `dirs`.
    pub fn index_session_dirs(&self, dirs: &[PathBuf]) -> Result<usize, String> {
        let session_dirs = collect_session_dirs(dirs);
        self.prune_missing_sessions()?;

        let mut reindexed = 0usize;
        for dir in session_dirs {
            let events_path = dir.join("events.jsonl");
            let Ok(meta) = std::fs::metadata(&events_path) else {
                continue;
            };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0i64, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            let file_size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
            let dir_str = dir.to_string_lossy().into_owned();

            let existing: Option<(i64, i64)> = self
                .conn
                .query_row(
                    "SELECT mtime_ms, file_size FROM indexed_sessions WHERE session_dir = ?1",
                    params![&dir_str],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| format!("failed to query indexed_sessions: {e}"))?;
            if existing == Some((mtime_ms, file_size)) {
                continue;
            }

            let parsed = parse_session_events_for_fts(&dir, &events_path)?;
            let tx = self
                .conn
                .unchecked_transaction()
                .map_err(|e| format!("failed to begin FTS transaction: {e}"))?;
            tx.execute("DELETE FROM history_fts WHERE session_dir = ?1", params![&dir_str])
                .map_err(|e| format!("failed to clear prior FTS rows: {e}"))?;

            let title_norm = normalize_for_fts(&format!("{} {}", parsed.session_id, parsed.first_prompt));
            for (ts, role, raw_text) in &parsed.entries {
                let snippet = make_single_line_preview(raw_text, 120);
                let body_norm = normalize_for_fts(raw_text);
                if title_norm.is_empty() && body_norm.is_empty() {
                    continue;
                }
                tx.execute(
                    "INSERT INTO history_fts (session_dir, session_id, timestamp, role, snippet, title, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![&dir_str, &parsed.session_id, ts, role, snippet, &title_norm, body_norm],
                )
                .map_err(|e| format!("failed to insert FTS row: {e}"))?;
            }

            tx.execute(
                "INSERT OR REPLACE INTO indexed_sessions
                 (session_dir, session_id, events_path, mtime_ms, file_size, first_prompt, session_ts, step_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    &dir_str,
                    &parsed.session_id,
                    events_path.to_string_lossy().into_owned(),
                    mtime_ms,
                    file_size,
                    &parsed.first_prompt,
                    &parsed.session_ts,
                    i64::try_from(parsed.step_count).unwrap_or(i64::MAX),
                ],
            )
            .map_err(|e| format!("failed to upsert indexed_sessions: {e}"))?;
            tx.commit().map_err(|e| format!("failed to commit FTS transaction: {e}"))?;
            reindexed += 1;
        }
        Ok(reindexed)
    }

    fn prune_missing_sessions(&self) -> Result<(), String> {
        let mut stmt = self
            .conn
            .prepare("SELECT session_dir, events_path FROM indexed_sessions")
            .map_err(|e| format!("failed to prepare prune query: {e}"))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|e| format!("failed to list indexed_sessions: {e}"))?;

        let mut stale = Vec::new();
        for row in rows {
            let (session_dir, events_path) =
                row.map_err(|e| format!("failed to read indexed_sessions row: {e}"))?;
            if !Path::new(&events_path).is_file() {
                stale.push(session_dir);
            }
        }
        drop(stmt);

        if stale.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| format!("failed to start prune transaction: {e}"))?;
        for sdir in stale {
            tx.execute("DELETE FROM history_fts WHERE session_dir = ?1", params![&sdir])
                .map_err(|e| format!("failed to prune history_fts: {e}"))?;
            tx.execute("DELETE FROM indexed_sessions WHERE session_dir = ?1", params![&sdir])
                .map_err(|e| format!("failed to prune indexed_sessions: {e}"))?;
        }
        tx.commit().map_err(|e| format!("failed to commit prune transaction: {e}"))?;
        Ok(())
    }

    /// Searches indexed sessions via SQLite `FTS5` `bm25()`, deduplicating by `session_dir`.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<HistoryHit>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if query.trim().is_empty() {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT session_id, session_dir, session_ts, first_prompt, step_count
                     FROM indexed_sessions
                     ORDER BY mtime_ms DESC, session_id ASC
                     LIMIT ?1",
                )
                .map_err(|e| format!("failed to prepare recent history query: {e}"))?;
            let rows = stmt
                .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                    let first_prompt: String = row.get(3)?;
                    let step_count_i64: i64 = row.get(4)?;
                    Ok(HistoryHit {
                        session_id: row.get(0)?,
                        session_dir: PathBuf::from(row.get::<_, String>(1)?),
                        timestamp: row.get(2)?,
                        first_prompt: first_prompt.clone(),
                        matched_role: "session".to_owned(),
                        snippet: first_prompt,
                        score: 0.0,
                        step_count: usize::try_from(step_count_i64.max(0)).unwrap_or(0),
                    })
                })
                .map_err(|e| format!("failed to execute recent history query: {e}"))?;
            let mut hits = Vec::new();
            for row in rows {
                hits.push(row.map_err(|e| format!("failed to collect history row: {e}"))?);
            }
            return Ok(hits);
        }

        let Some(fts_query) = sanitize_fts5_query(query) else {
            return Ok(Vec::new());
        };
        let fetch_limit = i64::try_from(limit.saturating_mul(10).max(100)).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT f.session_id, f.session_dir, s.session_ts, s.first_prompt,
                        f.role, f.snippet, bm25(history_fts) AS score, s.step_count
                 FROM history_fts AS f
                 JOIN indexed_sessions AS s ON s.session_dir = f.session_dir
                 WHERE history_fts MATCH ?1
                 ORDER BY score ASC, s.mtime_ms DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("failed to prepare FTS5 search query: {e}"))?;
        let rows = stmt
            .query_map(params![fts_query, fetch_limit], |row| {
                let step_count_i64: i64 = row.get(7)?;
                Ok(HistoryHit {
                    session_id: row.get(0)?,
                    session_dir: PathBuf::from(row.get::<_, String>(1)?),
                    timestamp: row.get(2)?,
                    first_prompt: row.get(3)?,
                    matched_role: row.get(4)?,
                    snippet: row.get(5)?,
                    score: row.get(6)?,
                    step_count: usize::try_from(step_count_i64.max(0)).unwrap_or(0),
                })
            })
            .map_err(|e| format!("failed to execute FTS5 search query: {e}"))?;

        let mut seen_dirs = HashSet::new();
        let mut hits = Vec::new();
        for row in rows {
            let hit = row.map_err(|e| format!("failed to read FTS5 hit: {e}"))?;
            if seen_dirs.insert(hit.session_dir.clone()) {
                hits.push(hit);
                if hits.len() >= limit {
                    break;
                }
            }
        }
        Ok(hits)
    }
}

struct ParsedSessionForFts {
    session_id: String,
    session_ts: String,
    first_prompt: String,
    step_count: usize,
    entries: Vec<(String, String, String)>,
}

fn collect_session_dirs(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for root in roots {
        if root.join("events.jsonl").is_file() {
            let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            if seen.insert(canon.clone()) {
                out.push(canon);
            }
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("events.jsonl").is_file() {
                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                if seen.insert(canon.clone()) {
                    out.push(canon);
                }
            }
        }
    }
    out
}

fn parse_session_events_for_fts(dir: &Path, events_path: &Path) -> Result<ParsedSessionForFts, String> {
    let file = File::open(events_path)
        .map_err(|e| format!("failed to open '{}': {e}", events_path.display()))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut session_ts = String::new();
    let mut first_prompt = String::new();
    let mut step_count = 0usize;
    let mut entries = Vec::new();

    loop {
        buf.clear();
        let bytes = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| format!("failed to read '{}': {e}", events_path.display()))?;
        if bytes == 0 {
            break;
        }
        let line_cow = String::from_utf8_lossy(&buf);
        let trimmed = line_cow.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<EventEnvelope>(trimmed) else {
            continue;
        };
        let ev_ts = ev.timestamp.format("%Y-%m-%d %H:%M:%S").to_string();
        if session_ts.is_empty() {
            session_ts = ev_ts.clone();
        }
        match ev.payload {
            EventPayload::UserInput { content, .. } if !content.trim().is_empty() => {
                if first_prompt.is_empty() {
                    first_prompt = make_single_line_preview(&content, 60);
                }
                entries.push((ev_ts, "user".to_owned(), content));
            }
            EventPayload::SteeringInject { content, .. } if !content.trim().is_empty() => {
                entries.push((ev_ts, "steering".to_owned(), content));
            }
            EventPayload::ModelResponse { content, .. } => {
                step_count = step_count.saturating_add(1);
                if !content.trim().is_empty() {
                    entries.push((ev_ts, "assistant".to_owned(), content));
                }
            }
            EventPayload::CompactionCheckpoint { summary, .. } if !summary.trim().is_empty() => {
                entries.push((ev_ts, "compaction".to_owned(), summary));
            }
            EventPayload::ExternalAgentOutput { executor_id, content, .. }
                if !content.trim().is_empty() =>
            {
                entries.push((ev_ts, format!("ext:{executor_id}"), content));
            }
            _ => {}
        }
    }

    if first_prompt.is_empty() {
        first_prompt = "(empty session)".to_owned();
    }
    if session_ts.is_empty() {
        session_ts = "unknown".to_owned();
    }
    let session_id = dir.file_name().and_then(|n| n.to_str()).unwrap_or("session").to_owned();
    Ok(ParsedSessionForFts { session_id, session_ts, first_prompt, step_count, entries })
}

fn make_single_line_preview(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(max_chars).collect();
    if compact.chars().count() > max_chars {
        out.push_str("...");
    }
    out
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

/// Normalizes ASCII/alphanumeric words + CJK unigrams & bigrams so `unicode61` matches both
/// English terms and Chinese/CJK substrings cleanly.
pub fn normalize_for_fts(text: &str) -> String {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();
    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            cjk.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk_for_index(&mut cjk, &mut tokens);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            flush_cjk_for_index(&mut cjk, &mut tokens);
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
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

/// Sanitizes an arbitrary user search query into a safe quoted FTS5 `MATCH` expression, neutralizing
/// `*`, `"`, `(`, `)`, `:`, `^`, `-`, `+`, `{`, `}`, `[`, `]`, `/`, `\`, and `AND`/`OR`/`NOT`/`NEAR`.
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();
    for ch in raw.chars() {
        if is_cjk_ideograph(ch) {
            if !word.is_empty() {
                terms.push(format!("\"{}\"*", std::mem::take(&mut word)));
            }
            cjk.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk_for_query(&mut cjk, &mut terms);
            for lc in ch.to_lowercase() {
                word.push(lc);
            }
        } else {
            if !word.is_empty() {
                terms.push(format!("\"{}\"*", std::mem::take(&mut word)));
            }
            flush_cjk_for_query(&mut cjk, &mut terms);
        }
    }
    if !word.is_empty() {
        terms.push(format!("\"{word}\"*"));
    }
    flush_cjk_for_query(&mut cjk, &mut terms);
    (!terms.is_empty()).then(|| terms.join(" "))
}

/// Builds `PaletteItem` entries for `PaletteMode::HistorySearch`, preserving BM25 rank order.
pub fn build_history_palette_items(hits: &[HistoryHit]) -> Vec<PaletteItem> {
    hits.iter()
        .map(|hit| {
            let short_id: String = hit.session_id.chars().take(16).collect();
            let label = format!("{} | {}", hit.timestamp, make_single_line_preview(&hit.snippet, 64));
            let desc_en = format!(
                "{} · [{}] {} ({} steps)",
                hit.session_id, hit.matched_role, hit.first_prompt, hit.step_count
            );
            let desc_zh = format!(
                "{} · [{}] {} ({} 步)",
                hit.session_id, hit.matched_role, hit.first_prompt, hit.step_count
            );
            PaletteItem {
                id: format!("history:{}", hit.session_id),
                section: PaletteSection::History,
                slash_alias: Some(short_id),
                label_en: label.clone(),
                label_zh: label,
                desc_en,
                desc_zh,
                keywords: vec![
                    hit.session_id.clone(),
                    hit.matched_role.clone(),
                    hit.snippet.clone(),
                    hit.first_prompt.clone(),
                ],
                value_display: Some(hit.matched_role.clone()),
                kv_impact: None,
                durability: None,
                scope: None,
                action: PaletteAction::SelectHistorySession {
                    session_dir: hit.session_dir.display().to_string(),
                },
            }
        })
        .collect()
}

/// Formats `HistoryHit` results as a numbered list for `--ui plain`.
pub fn format_history_hits_plain(hits: &[HistoryHit], query: Option<&str>, locale: Locale) -> String {
    if hits.is_empty() {
        return tr(locale, TextKey::HistoryEmptyFtsNotice).to_owned();
    }
    let mut out = String::new();
    let header = match query.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => tr(locale, TextKey::HistoryPlainHeaderFmt).replace("{query}", q),
        None => tr(locale, TextKey::HistoryPlainRecentHeader).to_owned(),
    };
    let _ = writeln!(out, "{header}");
    for (idx, hit) in hits.iter().enumerate() {
        let _ = writeln!(
            out,
            "  [{}] {} | {} | [{}] {} ({} steps) | \"{}\"",
            idx + 1,
            hit.session_id,
            hit.timestamp,
            hit.matched_role,
            make_single_line_preview(&hit.snippet, 72),
            hit.step_count,
            hit.first_prompt
        );
    }
    out.trim_end().to_owned()
}

/// Queries the SQLite FTS5 index across discovery roots for TUI `PaletteMode::HistorySearch`.
pub(crate) fn query_history_hits_for_ui(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    qioqio_home: &Path,
    qioqio_home_explicit: bool,
    query: &str,
    limit: usize,
) -> Vec<HistoryHit> {
    let fallback_wd = PathBuf::from(".");
    let wd = workdir.unwrap_or(&fallback_wd);
    let fallback_sd = wd.join(".qioqio").join("sessions").join("current");
    let sd = session_dir.unwrap_or(&fallback_sd);
    let roots = session_discovery_roots(wd, sd, Some(qioqio_home));
    let db_path = if qioqio_home_explicit || !cfg!(test) {
        qioqio_home.join("history_fts.sqlite")
    } else if let Some(w) = workdir {
        w.join(".qioqio").join("history_fts.sqlite")
    } else {
        return Vec::new();
    };
    let Ok(idx) = HistoryFtsIndex::open(&db_path) else {
        return Vec::new();
    };
    let _ = idx.index_session_dirs(&roots);
    idx.search(query, limit).unwrap_or_default()
}

impl ActorState {
    pub(super) fn handle_memory_hash_input(&mut self, raw: &str) -> bool {
        let Some(cmd) = parse_memory_command(raw) else {
            return false;
        };
        let entry = match cmd {
            MemoryCommand::Empty => "",
            MemoryCommand::Entry(text) => text,
        };
        match append_project_memory(&self.workdir, entry, self.locale, self.untrusted_repo) {
            Ok(MemoryAppendResult::Appended { message, .. })
            | Ok(MemoryAppendResult::Empty { message }) => {
                self.emit(ControllerEvent::SystemNotice(message));
            }
            Ok(MemoryAppendResult::RejectedOverflow { message, .. }) => {
                self.emit(ControllerEvent::ErrorNotice(message));
            }
            Err(err) => {
                self.emit(ControllerEvent::ErrorNotice(err));
            }
        }
        true
    }

    pub(super) fn run_history_slash(&self, query: Option<String>) -> anyhow::Result<SlashOutcome> {
        let roots =
            session_discovery_roots(&self.workdir, &self.session_dir, Some(&self.qioqio_home));
        let db_path = self.qioqio_home.join("history_fts.sqlite");
        let idx = HistoryFtsIndex::open(&db_path).map_err(anyhow::Error::msg)?;
        let _ = idx.index_session_dirs(&roots).map_err(anyhow::Error::msg)?;
        let hits = idx
            .search(query.as_deref().unwrap_or(""), 20)
            .map_err(anyhow::Error::msg)?;
        if hits.is_empty() {
            Ok(SlashOutcome::Output(tr(self.locale, TextKey::HistoryEmptyFtsNotice).to_owned()))
        } else {
            Ok(SlashOutcome::OpenHistorySearch { query, hits })
        }
    }
}
