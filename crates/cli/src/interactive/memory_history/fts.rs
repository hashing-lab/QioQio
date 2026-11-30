use super::*;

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
    pub(crate) fn handle_memory_hash_input(&mut self, raw: &str) -> bool {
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

    pub(crate) fn run_history_slash(&self, query: Option<String>) -> anyhow::Result<SlashOutcome> {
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
