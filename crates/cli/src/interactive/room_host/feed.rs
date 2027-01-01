//! Minimal append-only public feed (`<session_dir>/room_feed.jsonl`) and sliding-window
//! `<room_delta>` builder for Multi-Agent Rooms.

use std::fs::{self, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;
use qioqio_daemon::local_session::{RoomFeedEntry, RoomFeedKind, RoomTaskWorktree};

pub(super) const DEFAULT_DELTA_MAX_ENTRIES: usize = 24;
pub(super) const DEFAULT_DELTA_MAX_CHARS: usize = 12_000;

pub(super) struct RoomFeedStore {
    path: PathBuf,
    entries: Vec<RoomFeedEntry>,
    next_seq: u64,
}

impl RoomFeedStore {
    pub(super) fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("create room feed directory '{}'", parent.display()))?;
        }
        let mut entries = Vec::new();
        let mut max_seq = 0u64;
        if path.is_file() {
            let file = fs::File::open(&path)
                .with_context(|| format!("open room feed '{}'", path.display()))?;
            let reader = BufReader::new(file);
            for (idx, line_res) in reader.lines().enumerate() {
                let line_no = idx + 1;
                let line = match line_res {
                    Ok(line) => line,
                    Err(err) => {
                        tracing::warn!(
                            path = %path.display(),
                            line = line_no,
                            error = %err,
                            "ignoring truncated/unreadable trailing room_feed.jsonl line"
                        );
                        break;
                    }
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<RoomFeedEntry>(trimmed) {
                    Ok(entry) => {
                        max_seq = max_seq.max(entry.seq);
                        entries.push(entry);
                    }
                    Err(err) => {
                        tracing::warn!(
                            path = %path.display(),
                            line = line_no,
                            error = %err,
                            "skipping malformed room_feed.jsonl line"
                        );
                    }
                }
            }
        }
        Ok(Self {
            path,
            entries,
            next_seq: max_seq.saturating_add(1),
        })
    }

    pub(super) fn latest_seq(&self) -> u64 {
        self.entries.last().map_or(0, |entry| entry.seq)
    }

    /// Returns the highest public feed `seq` already authored by `member_id`, used on Room Host
    /// restart so returning members do not get re-fed historical messages they already answered.
    pub(super) fn last_seq_for_member(&self, member_id: &str) -> u64 {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.member_id.as_deref() == Some(member_id))
            .map_or(0, |entry| entry.seq)
    }

    pub(super) fn first_entry_from_seq(&self, target_seq: u64) -> Option<&RoomFeedEntry> {
        self.entries.iter().find(|entry| entry.seq >= target_seq)
    }

    pub(super) fn seq_for_request_id(&self, request_id: &str) -> Option<u64> {
        let trimmed = request_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.request_id.as_deref() == Some(trimmed))
            .map(|entry| entry.seq)
    }

    /// Atomically truncates `room_feed.jsonl` to retain only entries with `seq < target_seq`,
    /// returning the new latest seq (`0` when rewound to empty).
    ///
    /// Writes, fsyncs, and renames the replacement file BEFORE mutating in-memory `entries`
    /// so an I/O failure never leaves memory/disk split-brain.
    pub(super) fn truncate_before_seq(&mut self, target_seq: u64) -> Result<u64> {
        let kept: Vec<RoomFeedEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.seq < target_seq)
            .cloned()
            .collect();
        let new_latest = kept.last().map_or(0, |entry| entry.seq);

        let tmp_path = self
            .path
            .with_extension(format!("jsonl.tmp.{}", std::process::id()));
        let write_res: Result<()> = (|| {
            let mut tmp = fs::File::create(&tmp_path)
                .with_context(|| format!("create temp room feed '{}'", tmp_path.display()))?;
            for entry in &kept {
                serde_json::to_writer(&mut tmp, entry)?;
                tmp.write_all(b"\n")?;
            }
            tmp.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, &self.path)
            .with_context(|| format!("replace room feed '{}'", self.path.display()))
        {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        self.entries = kept;
        self.next_seq = new_latest.saturating_add(1);
        Ok(new_latest)
    }

    pub(super) fn append(
        &mut self,
        kind: RoomFeedKind,
        member_id: Option<String>,
        handle: Option<String>,
        target_handles: Vec<String>,
        text: String,
        task_worktree: Option<RoomTaskWorktree>,
    ) -> Result<RoomFeedEntry> {
        self.append_with_request_id(
            kind,
            member_id,
            handle,
            target_handles,
            text,
            task_worktree,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn append_with_request_id(
        &mut self,
        kind: RoomFeedKind,
        member_id: Option<String>,
        handle: Option<String>,
        target_handles: Vec<String>,
        text: String,
        task_worktree: Option<RoomTaskWorktree>,
        request_id: Option<String>,
    ) -> Result<RoomFeedEntry> {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let entry = RoomFeedEntry {
            seq,
            kind,
            member_id,
            handle,
            target_handles,
            text,
            timestamp: Utc::now().to_rfc3339(),
            task_worktree,
            request_id,
        };
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open room feed '{}' for append", self.path.display()))?;
        serde_json::to_writer(&mut file, &entry)?;
        file.write_all(b"\n")?;
        file.flush()?;
        self.entries.push(entry.clone());
        Ok(entry)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn build_room_delta(
        &self,
        last_seen_seq: u64,
        exclude_member_id: Option<&str>,
        max_entries: usize,
        max_chars: usize,
    ) -> Option<String> {
        self.build_room_delta_up_to(
            last_seen_seq,
            u64::MAX,
            exclude_member_id,
            max_entries,
            max_chars,
            None,
        )
    }

    pub(super) fn build_room_delta_up_to(
        &self,
        last_seen_seq: u64,
        max_seq: u64,
        exclude_member_id: Option<&str>,
        max_entries: usize,
        max_chars: usize,
        blackboard_summary: Option<&str>,
    ) -> Option<String> {
        let matching: Vec<&RoomFeedEntry> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.seq > last_seen_seq
                    && entry.seq <= max_seq
                    && exclude_member_id
                        .is_none_or(|excluded| entry.member_id.as_deref() != Some(excluded))
            })
            .collect();
        if matching.is_empty() {
            return blackboard_summary
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|bb| format!("<room_blackboard>\n{bb}\n</room_blackboard>"));
        }

        let limit = max_entries.max(1);
        let start = matching.len().saturating_sub(limit);
        let window = &matching[start..];

        let char_budget = max_chars.max(128);
        let mut selected: Vec<(u64, String)> = Vec::new();
        let mut used_chars = 0usize;

        for entry in window.iter().rev() {
            let mut formatted = format_feed_entry(entry);
            let len = formatted.chars().count();
            if !selected.is_empty() && used_chars.saturating_add(len).saturating_add(1) > char_budget
            {
                break;
            }
            if len > char_budget {
                formatted = clip_chars(&formatted, char_budget);
                used_chars = char_budget;
            } else {
                used_chars = used_chars.saturating_add(len).saturating_add(1);
            }
            selected.push((entry.seq, formatted));
        }
        selected.reverse();

        let from_seq = selected.first().map_or(0, |(seq, _)| *seq);
        let to_seq = selected.last().map_or(0, |(seq, _)| *seq);
        let body = selected
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n");

        let mut rendered =
            format!("<room_delta from_seq=\"{from_seq}\" to_seq=\"{to_seq}\">\n{body}\n</room_delta>");
        if let Some(bb) = blackboard_summary.map(str::trim).filter(|s| !s.is_empty()) {
            rendered.push_str("\n<room_blackboard>\n");
            rendered.push_str(bb);
            rendered.push_str("\n</room_blackboard>");
        }
        Some(rendered)
    }
}

fn format_feed_entry(entry: &RoomFeedEntry) -> String {
    let speaker = match entry.kind {
        RoomFeedKind::User => {
            if entry.target_handles.is_empty() {
                "user".to_owned()
            } else {
                let targets = entry
                    .target_handles
                    .iter()
                    .map(|h| format!("@{}", h.trim_start_matches('@')))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("user -> {targets}")
            }
        }
        RoomFeedKind::MemberReply => {
            let handle = entry
                .handle
                .as_deref()
                .or(entry.member_id.as_deref())
                .unwrap_or("member");
            format!("@{}", handle.trim_start_matches('@'))
        }
        RoomFeedKind::LeaderUpdate => {
            let handle = entry
                .handle
                .as_deref()
                .or(entry.member_id.as_deref())
                .unwrap_or("lead");
            format!("@{} (lead)", handle.trim_start_matches('@'))
        }
    };
    let mut line = format!("[#{} {}]: {}", entry.seq, speaker, entry.text.trim());
    if let Some(wt) = &entry.task_worktree {
        line.push_str(&format!(" [worktree: {} @ {}]", wt.branch, wt.path));
    }
    line
}

fn clip_chars(raw: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "...[truncated]";
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    let keep = max_chars.saturating_sub(SUFFIX.len());
    let mut out: String = raw.chars().take(keep).collect();
    out.push_str(SUFFIX);
    out
}
