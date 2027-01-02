//! Conversational scheduled-task creation inside the normal chat page:
//! - Reuses the standard new-thread / active-thread workspace & Composer with a locked
//!   non-deletable `"Create scheduled task"` (`创建定时任务`) mode tag.
//! - Parses natural-language requests (and multi-turn revisions) via the auxiliary LLM with a
//!   fast deterministic fallback when offline/unconfigured, emitting an inline
//!   [`TimelineItem::ScheduleProposalCard`] for review.
//! - Never activates a schedule until the user explicitly confirms on the review card.

use chrono::{Local, Utc};
use gpui_kit::Context;
use uuid::Uuid;

use crate::domain::{
    CreateScheduleRequest, ScheduleProposalDraft, ScheduleProposalStatus, ScheduleSessionMode,
    ScheduleWorkMode, SessionStatus, ThreadId, ThreadTitleSource, TimelineItem, WorkMode,
};
use crate::i18n::{Locale, tr};

use super::next_suggestion::{request_aux_llm_text, resolve_aux_llm_endpoint};
use super::schedule_nl::{
    ParsedNlScheduleDraft, build_nl_schedule_system_prompt, parse_nl_schedule_draft_json,
};
use super::{
    AppState, DesktopStore, PrimaryMode, ScheduleDraftState, SchedulePage, ScheduleScope,
    ScheduleTriggerKind, local_tz_offset_secs,
};

const CONV_NL_TIMEOUT_SECS: u64 = 25;
const CONV_NL_MAX_TOKENS: u32 = 512;

pub(crate) fn trigger_kind_from_str(raw: &str) -> ScheduleTriggerKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "once" | "one_shot" | "one-shot" => ScheduleTriggerKind::Once,
        "cron" => ScheduleTriggerKind::Cron,
        _ => ScheduleTriggerKind::Interval,
    }
}

pub(crate) const fn trigger_kind_as_str(kind: ScheduleTriggerKind) -> &'static str {
    match kind {
        ScheduleTriggerKind::Once => "once",
        ScheduleTriggerKind::Interval => "interval",
        ScheduleTriggerKind::Cron => "cron",
    }
}

fn work_mode_to_schedule(mode: WorkMode) -> ScheduleWorkMode {
    match mode {
        WorkMode::Act => ScheduleWorkMode::Act,
        WorkMode::Plan => ScheduleWorkMode::Plan,
        WorkMode::Auto => ScheduleWorkMode::Auto,
        WorkMode::FullAccess => ScheduleWorkMode::FullAccess,
    }
}

/// Starter examples rendered (capsule-free) beneath the centered Composer on an empty
/// schedule-guided conversation page.
pub(crate) struct ScheduleStarterExample {
    pub id: &'static str,
    pub title: &'static str,
    pub prompt: &'static str,
}

#[must_use]
pub(crate) fn schedule_starter_examples(locale: Locale) -> [ScheduleStarterExample; 3] {
    match locale {
        Locale::ZhCn => [
            ScheduleStarterExample {
                id: "sched-starter-weekday-ci",
                title: "工作日早间 CI 与依赖巡检",
                prompt: "每个工作日早上 9:30 检查主分支 CI 与 Cargo.lock 依赖安全，仅汇报新增异常",
            },
            ScheduleStarterExample {
                id: "sched-starter-weekly-health",
                title: "每周一代码健康度周报",
                prompt: "每周一上午 10:00 汇总上周提交改动、未处理审批与失败测试，生成简明周报",
            },
            ScheduleStarterExample {
                id: "sched-starter-once-followup",
                title: "2 小时后跟进构建结果",
                prompt: "2 小时后提醒我检查当前发布流水线是否通过，失败时给出定位摘要",
            },
        ],
        Locale::EnUs => [
            ScheduleStarterExample {
                id: "sched-starter-weekday-ci",
                title: "Weekday morning CI & dependency patrol",
                prompt: "Every weekday at 09:30 check main branch CI and Cargo.lock advisories; report only new issues",
            },
            ScheduleStarterExample {
                id: "sched-starter-weekly-health",
                title: "Monday weekly repo health digest",
                prompt: "Every Monday at 10:00 summarize last week's commits, open approvals, and failing tests",
            },
            ScheduleStarterExample {
                id: "sched-starter-once-followup",
                title: "Follow up on release build in 2 hours",
                prompt: "In 2h check whether the current release pipeline passed and summarize any failure",
            },
        ],
    }
}

/// Extracts an optional `HH:MM` (or Chinese `X点Y分` / `X点半`) clock time from natural text.
fn extract_clock_hm(text: &str) -> Option<(u32, u32)> {
    // 1. ASCII HH:MM or H:MM (including fullwidth colon `：`)
    let normalized = text.replace('：', ":");
    let bytes = normalized.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b':' {
            let mut h_start = i;
            while h_start > 0 && bytes[h_start - 1].is_ascii_digit() {
                h_start -= 1;
            }
            let mut m_end = i + 1;
            while m_end < bytes.len() && bytes[m_end].is_ascii_digit() {
                m_end += 1;
            }
            if h_start < i
                && m_end > i + 1
                && let (Ok(mut h), Ok(m)) = (
                    normalized[h_start..i].parse::<u32>(),
                    normalized[i + 1..m_end].parse::<u32>(),
                )
            {
                let prefix = &normalized[..h_start];
                let pm = prefix.ends_with("下午")
                    || prefix.ends_with("晚上")
                    || prefix.ends_with("晚间")
                    || prefix.ends_with("下午 ")
                    || prefix.ends_with("晚上 ")
                    || normalized[m_end..].trim_start().to_ascii_lowercase().starts_with("pm");
                if pm && (1..=11).contains(&h) {
                    h += 12;
                }
                if h <= 23 && m <= 59 {
                    return Some((h, m));
                }
            }
        }
    }

    // 2. Chinese `9点30` / `9点半` / `10点`
    let chars: Vec<char> = text.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '点' && idx > 0 {
            let mut h_start = idx;
            while h_start > 0 && chars[h_start - 1].is_ascii_digit() {
                h_start -= 1;
            }
            if h_start < idx {
                let h_str: String = chars[h_start..idx].iter().collect();
                if let Ok(mut h) = h_str.parse::<u32>() {
                    let prefix: String = chars[h_start.saturating_sub(3)..h_start].iter().collect();
                    if (prefix.contains("下午") || prefix.contains("晚上") || prefix.contains("晚"))
                        && (1..=11).contains(&h)
                    {
                        h += 12;
                    }
                    let mut m = 0u32;
                    if idx + 1 < chars.len() {
                        if chars[idx + 1] == '半' {
                            m = 30;
                        } else if chars[idx + 1].is_ascii_digit() {
                            let mut m_end = idx + 1;
                            while m_end < chars.len() && chars[m_end].is_ascii_digit() {
                                m_end += 1;
                            }
                            let m_str: String = chars[idx + 1..m_end].iter().collect();
                            if let Ok(parsed_m) = m_str.parse::<u32>() {
                                m = parsed_m;
                            }
                        }
                    }
                    if h <= 23 && m <= 59 {
                        return Some((h, m));
                    }
                }
            }
        }
    }
    None
}

/// Extracts a duration token like `30m`, `2h`, `1d`, `30 分钟`, `2 小时` -> `(value, unit_char)`.
fn extract_duration_token(text: &str) -> Option<(u64, char)> {
    let lower = text.to_ascii_lowercase();
    for raw_tok in lower.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '。' | ';')) {
        let tok = raw_tok.trim_start_matches('+');
        if let Some(num) = tok.strip_suffix("min").or_else(|| tok.strip_suffix('m'))
            && !num.is_empty()
            && let Ok(v) = num.parse::<u64>()
            && v > 0
        {
            return Some((v, 'm'));
        }
        if let Some(num) = tok.strip_suffix("hr").or_else(|| tok.strip_suffix('h'))
            && !num.is_empty()
            && let Ok(v) = num.parse::<u64>()
            && v > 0
        {
            return Some((v, 'h'));
        }
        if let Some(num) = tok.strip_suffix('d')
            && !num.is_empty()
            && let Ok(v) = num.parse::<u64>()
            && v > 0
        {
            return Some((v, 'd'));
        }
    }
    // Chinese durations: `30分钟`, `30 分钟`, `2小时`, `2 小时`, `1天`
    let chars: Vec<char> = text.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        let unit = match ch {
            '分' => Some('m'),
            '小' if idx + 1 < chars.len() && chars[idx + 1] == '时' => Some('h'),
            '时' if idx == 0 || chars[idx - 1] != '小' => None,
            '天' if idx > 0 && (chars[idx - 1].is_ascii_digit() || chars[idx - 1].is_whitespace()) => Some('d'),
            _ => None,
        };
        if let Some(u) = unit {
            let mut end = idx;
            while end > 0 && chars[end - 1].is_whitespace() {
                end -= 1;
            }
            let mut start = end;
            while start > 0 && chars[start - 1].is_ascii_digit() {
                start -= 1;
            }
            if start < end {
                let num_str: String = chars[start..end].iter().collect();
                if let Ok(v) = num_str.parse::<u64>()
                    && v > 0
                {
                    return Some((v, u));
                }
            }
        }
    }
    None
}

fn extract_weekday_cron(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if text.contains("工作日") || lower.contains("weekday") || lower.contains("mon-fri") {
        return Some("1-5");
    }
    let map = [
        ("周一", "monday", "1"),
        ("星期一", "mon ", "1"),
        ("周二", "tuesday", "2"),
        ("星期二", "tue ", "2"),
        ("周三", "wednesday", "3"),
        ("星期三", "wed ", "3"),
        ("周四", "thursday", "4"),
        ("星期四", "thu ", "4"),
        ("周五", "friday", "5"),
        ("星期五", "fri ", "5"),
        ("周六", "saturday", "6"),
        ("星期六", "sat ", "6"),
        ("周日", "sunday", "0"),
        ("周天", "sun ", "0"),
        ("星期日", "sunday", "0"),
        ("星期天", "sunday", "0"),
    ];
    for (zh, en, dow) in map {
        if text.contains(zh) || lower.contains(en) {
            return Some(dow);
        }
    }
    None
}

/// Fast deterministic natural-language parser used as an offline/mock/timeout fallback so
/// conversational schedule creation ALWAYS produces a clean, editable [`ScheduleProposalDraft`].
#[must_use]
pub(crate) fn parse_schedule_deterministic_fallback(
    user_text: &str,
    previous: Option<&ScheduleProposalDraft>,
    default_work_mode: WorkMode,
    locale: Locale,
) -> ScheduleProposalDraft {
    let trimmed = user_text.trim();
    let lower = trimmed.to_ascii_lowercase();

    let clock = extract_clock_hm(trimmed);
    let dur = extract_duration_token(trimmed);
    let weekday = extract_weekday_cron(trimmed);

    let is_once_hint = trimmed.contains("后")
        || trimmed.contains("单次")
        || trimmed.contains("一次")
        || lower.starts_with("in ")
        || lower.contains(" in ")
        || lower.contains("once");
    let is_every_hint = trimmed.contains("每隔")
        || trimmed.contains("每 ")
        || trimmed.starts_with('每')
        || lower.contains("every ");
    let is_daily_hint = trimmed.contains("每天")
        || trimmed.contains("每日")
        || lower.contains("daily")
        || lower.contains("every day");

    let (trigger_kind, trigger_expr) = if let Some(dow) = weekday {
        let (h, m) = clock.unwrap_or((9, 0));
        ("cron".to_owned(), format!("{m} {h} * * {dow}"))
    } else if is_daily_hint {
        let (h, m) = clock.unwrap_or((9, 0));
        ("cron".to_owned(), format!("{m} {h} * * *"))
    } else if is_every_hint && let Some((v, u)) = dur {
        ("interval".to_owned(), format!("{v}{u}"))
    } else if is_once_hint && let Some((v, u)) = dur {
        ("once".to_owned(), format!("{v}{u}"))
    } else if let Some((h, m)) = clock {
        ("cron".to_owned(), format!("{m} {h} * * *"))
    } else if let Some((v, u)) = dur {
        let kind = if is_once_hint { "once" } else { "interval" };
        (kind.to_owned(), format!("{v}{u}"))
    } else if let Some(prev) = previous {
        (prev.trigger_kind.clone(), prev.trigger_expr.clone())
    } else {
        ("interval".to_owned(), "1h".to_owned())
    };

    let work_mode = if trimmed.contains("只读")
        || lower.contains("read-only")
        || lower.contains("readonly")
        || lower.contains("plan mode")
    {
        WorkMode::Plan
    } else if lower.contains("full access")
        || lower.contains("full_access")
        || trimmed.contains("完全访问")
        || trimmed.contains("完全免审批")
    {
        WorkMode::FullAccess
    } else if lower.contains("auto mode") || trimmed.contains("全自动") || trimmed.contains("自动模式") {
        WorkMode::Auto
    } else {
        previous.map_or(default_work_mode, |p| p.work_mode)
    };

    let reuse_current_thread = if trimmed.contains("每次新建")
        || lower.contains("new thread each run")
        || lower.contains("fresh thread")
    {
        false
    } else if trimmed.contains("复用") || trimmed.contains("当前会话") || trimmed.contains("持久") {
        true
    } else {
        previous.is_none_or(|p| p.reuse_current_thread)
    };

    // On follow-up revision, keep existing prompt/title if user only tweaked timing, or append new instructions.
    let (title, prompt) = if let Some(prev) = previous {
        let is_pure_time_tweak = trimmed.chars().count() <= 24
            && (clock.is_some() || dur.is_some() || weekday.is_some())
            && !trimmed.contains("顺便")
            && !trimmed.contains("增加")
            && !trimmed.contains("加上")
            && !lower.contains("also");
        let next_prompt = if is_pure_time_tweak {
            prev.prompt.clone()
        } else {
            format!("{} ({trimmed})", prev.prompt)
        };
        (prev.title.clone(), next_prompt)
    } else {
        let derived_title = derive_short_schedule_title(trimmed, locale);
        (derived_title, trimmed.to_owned())
    };

    ScheduleProposalDraft {
        title,
        prompt,
        trigger_kind,
        trigger_expr,
        work_mode,
        reuse_current_thread,
        max_runs: previous.and_then(|p| p.max_runs),
    }
}

fn derive_short_schedule_title(raw: &str, locale: Locale) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches("请帮我")
        .trim_start_matches("帮我")
        .trim();
    let snippet: String = cleaned.chars().take(24).collect();
    if snippet.is_empty() {
        tr(locale, "Scheduled Task", "定时计划").to_owned()
    } else if cleaned.chars().count() > 24 {
        format!("{snippet}…")
    } else {
        snippet
    }
}

fn from_parsed_nl_draft(
    parsed: ParsedNlScheduleDraft,
    previous: Option<&ScheduleProposalDraft>,
    default_work_mode: WorkMode,
) -> ScheduleProposalDraft {
    let reuse_current_thread = match parsed.scope {
        Some(ScheduleScope::NewThreadEachRun) => false,
        Some(ScheduleScope::DedicatedThread | ScheduleScope::ExistingThread) => true,
        None => previous.is_none_or(|p| p.reuse_current_thread),
    };
    ScheduleProposalDraft {
        title: parsed.title,
        prompt: parsed.prompt,
        trigger_kind: trigger_kind_as_str(parsed.trigger_kind).to_owned(),
        trigger_expr: parsed.trigger_expr,
        work_mode: parsed
            .work_mode
            .unwrap_or_else(|| previous.map_or(default_work_mode, |p| p.work_mode)),
        reuse_current_thread,
        max_runs: parsed.max_runs.or_else(|| previous.and_then(|p| p.max_runs)),
    }
}

impl DesktopStore {
    /// Returns `true` when the active conversation is in guided schedule-creation mode
    /// (renders the locked non-deletable `"Create scheduled task"` tag in the Composer).
    #[must_use]
    pub fn is_active_schedule_guided(&self) -> bool {
        self.active_thread_id
            .as_ref()
            .is_some_and(|tid| self.schedule_guided_threads.contains(tid))
    }

    /// Enters the standard New Thread workspace page pre-tagged for conversational schedule
    /// creation (called by `+ New schedule` on the Schedules page).
    pub fn start_conversational_schedule_creation(&mut self) -> ThreadId {
        let tid = self.create_thread(None, None);
        self.primary_mode = PrimaryMode::Workspace;
        self.schedule_guided_threads.insert(tid.clone());
        tid
    }

    /// Enables conversational schedule creation inside the active single-agent conversation
    /// (falling back to a fresh guided thread when absent or inside a multi-agent Room).
    pub fn start_schedule_creation_in_active_thread(&mut self) -> ThreadId {
        if let Some(tid) = self
            .active_thread()
            .filter(|t| !t.archived && !t.is_multi_agent_room())
            .map(|t| t.id.clone())
        {
            self.primary_mode = PrimaryMode::Workspace;
            self.schedule_guided_threads.insert(tid.clone());
            return tid;
        }
        self.start_conversational_schedule_creation()
    }

    /// Returns the latest pending [`ScheduleProposalDraft`] in `thread_id`, if any.
    #[must_use]
    pub fn latest_pending_schedule_proposal(&self, thread_id: &str) -> Option<&ScheduleProposalDraft> {
        self.timelines.get(thread_id)?.iter().rev().find_map(|item| {
            if let TimelineItem::ScheduleProposalCard {
                draft,
                status: ScheduleProposalStatus::Pending,
                ..
            } = item
            {
                Some(draft)
            } else {
                None
            }
        })
    }

    /// Toggles the inline parameter-tweaks drawer inside a pending [`ScheduleProposalCard`].
    pub fn toggle_schedule_proposal_tweaks(&mut self, card_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        if let Some(items) = self.timelines.get_mut(&tid)
            && let Some(TimelineItem::ScheduleProposalCard {
                tweaks_expanded, ..
            }) = items.iter_mut().find(|i| i.id() == card_id)
        {
            *tweaks_expanded = !*tweaks_expanded;
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    /// Mutates a pending [`ScheduleProposalCard`]'s draft in place (e.g. inline frequency preset,
    /// session mode, or work mode switch) and persists cleanly to SQLite.
    pub fn update_schedule_proposal_draft(
        &mut self,
        card_id: &str,
        mutate: impl FnOnce(&mut ScheduleProposalDraft),
    ) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        if let Some(items) = self.timelines.get_mut(&tid)
            && let Some(TimelineItem::ScheduleProposalCard {
                draft,
                status: ScheduleProposalStatus::Pending,
                error,
                ..
            }) = items.iter_mut().find(|i| i.id() == card_id)
        {
            mutate(draft);
            *error = None;
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    /// Cancels a pending [`ScheduleProposalCard`] on the active thread.
    pub fn cancel_schedule_proposal(&mut self, card_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        self.cancel_schedule_proposal_for_thread(&tid, card_id);
    }

    /// Cancels a pending [`ScheduleProposalCard`] on a specific thread and exits guided schedule mode.
    pub fn cancel_schedule_proposal_for_thread(&mut self, tid: &str, card_id: &str) {
        if let Some(items) = self.timelines.get_mut(tid)
            && let Some(TimelineItem::ScheduleProposalCard {
                status,
                tweaks_expanded,
                error,
                ..
            }) = items.iter_mut().find(|i| i.id() == card_id)
        {
            *status = ScheduleProposalStatus::Cancelled;
            *tweaks_expanded = false;
            *error = None;
            let _ = self.db.replace_thread_timeline(tid, items);
        }
        self.schedule_guided_threads.remove(tid);
    }

    /// Transfers a [`ScheduleProposalCard`]'s draft into the full advanced Schedule Editor form.
    pub fn open_schedule_proposal_in_editor(&mut self, card_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        let draft_opt = self.timelines.get(&tid).and_then(|items| {
            items.iter().find_map(|i| match i {
                TimelineItem::ScheduleProposalCard { id, draft, .. } if id == card_id => {
                    Some(draft.clone())
                }
                _ => None,
            })
        });
        let Some(draft) = draft_opt else {
            return;
        };
        self.open_schedule_editor(None);
        let next_gen = self.schedule_draft.nl_generation.wrapping_add(1);
        let scope = if draft.reuse_current_thread {
            ScheduleScope::ExistingThread
        } else {
            ScheduleScope::NewThreadEachRun
        };
        self.schedule_draft = ScheduleDraftState {
            editing_id: None,
            trigger_kind: trigger_kind_from_str(&draft.trigger_kind),
            scope,
            target_thread_id: Some(tid),
            work_mode: draft.work_mode,
            enabled: true,
            error: None,
            seed_nl: Some(String::new()),
            nl_in_flight: false,
            nl_error: None,
            nl_generation: next_gen,
            seed_title: Some(draft.title),
            seed_trigger: Some(draft.trigger_expr),
            seed_prompt: Some(draft.prompt),
            seed_max_runs: Some(draft.max_runs.map(|m| m.to_string()).unwrap_or_default()),
        };
        self.schedule_page = SchedulePage::Editor;
    }

    /// Appends a reviewable [`TimelineItem::ScheduleProposalCard`] to `tid`, cancelling any older
    /// unconfirmed proposal card in the same thread so only the latest card stays active.
    pub fn push_schedule_proposal_card(
        &mut self,
        tid: &str,
        draft: ScheduleProposalDraft,
        revised: bool,
    ) -> String {
        let locale = self.active_locale();
        let card_id = format!("sched-prop-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let title_for_thread = draft.title.clone();
        let items = self.timelines.entry(tid.to_owned()).or_default();
        for existing in items.iter_mut() {
            if let TimelineItem::ScheduleProposalCard {
                status,
                tweaks_expanded,
                ..
            } = existing
                && *status == ScheduleProposalStatus::Pending
            {
                *status = ScheduleProposalStatus::Cancelled;
                *tweaks_expanded = false;
            }
        }
        items.push(TimelineItem::ScheduleProposalCard {
            id: card_id.clone(),
            draft,
            status: ScheduleProposalStatus::Pending,
            created_schedule_id: None,
            error: None,
            tweaks_expanded: false,
            revised,
        });
        let _ = self.db.replace_thread_timeline(tid, items);

        if let Some(thread) = self.threads.iter_mut().find(|t| t.id == tid) {
            if thread.title_source == ThreadTitleSource::Provisional
                && !title_for_thread.trim().is_empty()
            {
                thread.title = title_for_thread;
            }
            thread.status = SessionStatus::Idle;
            thread.updated_at = tr(locale, "just now", "刚刚").to_owned();
            thread.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(thread);
        }
        self.pending_scroll_to_bottom = true;
        card_id
    }
}

impl AppState {
    /// Handles a natural-language schedule creation or revision turn inside a normal chat thread,
    /// rendering an inline [`TimelineItem::ScheduleProposalCard`] for user confirmation.
    pub fn submit_conversational_schedule_message(
        &mut self,
        raw_text: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw_text.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let tid = self
            .store
            .active_thread_id
            .clone()
            .unwrap_or_else(|| self.store.start_conversational_schedule_creation());
        self.store.primary_mode = PrimaryMode::Workspace;
        self.store.schedule_guided_threads.insert(tid.clone());

        let previous = self.store.latest_pending_schedule_proposal(&tid).cloned();
        let revised = previous.is_some();
        let locale = self.store.active_locale();
        let default_work_mode = self
            .store
            .active_thread()
            .map_or(WorkMode::Act, |t| t.work_mode);

        // Append the authentic user message to the thread timeline.
        let chips = std::mem::take(&mut self.store.composer_chips);
        let msg_id = format!("usr-sched-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let hm = Local::now().format("%H:%M").to_string();
        let items = self.store.timelines.entry(tid.clone()).or_default();
        items.push(TimelineItem::UserMessage {
            id: msg_id,
            text: trimmed.clone(),
            chips,
            timestamp: hm,
            target_member_handles: Vec::new(),
        });
        let _ = self.store.db.replace_thread_timeline(&tid, items);
        self.store.pending_scroll_to_bottom = true;

        // If an auxiliary LLM endpoint is ready (and not in offline headless UI test mode),
        // parse asynchronously with revision context; otherwise resolve immediately via fallback.
        let endpoint = if self.store.disable_auto_acp_probe {
            None
        } else {
            self.store
                .active_thread()
                .and_then(|th| resolve_aux_llm_endpoint(&self.store, th))
        };

        let Some(endpoint) = endpoint else {
            let draft = parse_schedule_deterministic_fallback(
                &trimmed,
                previous.as_ref(),
                default_work_mode,
                locale,
            );
            self.store.push_schedule_proposal_card(&tid, draft, revised);
            cx.notify();
            return;
        };

        self.store.set_active_status(SessionStatus::Thinking);
        let nl_gen = {
            let entry = self
                .store
                .conv_schedule_nl_gen
                .entry(tid.clone())
                .or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        };
        cx.notify();

        let now_ms = Utc::now().timestamp_millis();
        let tz = local_tz_offset_secs();
        let mut system_prompt = build_nl_schedule_system_prompt(now_ms, tz);
        if let Some(ref prev) = previous {
            let prev_json = serde_json::json!({
                "title": prev.title,
                "prompt": prev.prompt,
                "trigger_kind": prev.trigger_kind,
                "trigger_expr": prev.trigger_expr,
                "work_mode": format!("{:?}", prev.work_mode).to_ascii_lowercase(),
                "session_mode": if prev.reuse_current_thread { "existing" } else { "new" },
                "max_runs": prev.max_runs,
            });
            system_prompt.push_str(&format!(
                "\nThe user is revising an existing pending schedule draft: {prev_json}\n\
                 Apply ONLY the requested modifications and keep all unspecified fields intact."
            ));
        }

        let user_prompt = trimmed.clone();
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = request_aux_llm_text(
                &endpoint,
                &system_prompt,
                &user_prompt,
                CONV_NL_MAX_TOKENS,
                CONV_NL_TIMEOUT_SECS,
            )
            .await;
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let raw_out = rx.await.ok().flatten();
            let _ = weak.update(cx, |this, cx| {
                let current_gen = this
                    .store
                    .conv_schedule_nl_gen
                    .get(&tid)
                    .copied()
                    .unwrap_or(0);
                let still_guided = this.store.schedule_guided_threads.contains(&tid);
                let is_streaming = this
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .is_some_and(|t| matches!(t.status, SessionStatus::Streaming));
                if current_gen != nl_gen || !still_guided || is_streaming {
                    if let Some(th) = this.store.threads.iter_mut().find(|t| t.id == tid)
                        && th.status == SessionStatus::Thinking
                    {
                        th.status = SessionStatus::Idle;
                        cx.notify();
                    }
                    return;
                }
                let loc = this.store.active_locale();
                let parse_now_ms = Utc::now().timestamp_millis();
                let draft = raw_out
                    .as_deref()
                    .and_then(|out| parse_nl_schedule_draft_json(out, parse_now_ms, tz).ok())
                    .map(|parsed| from_parsed_nl_draft(parsed, previous.as_ref(), default_work_mode))
                    .unwrap_or_else(|| {
                        parse_schedule_deterministic_fallback(
                            &trimmed,
                            previous.as_ref(),
                            default_work_mode,
                            loc,
                        )
                    });
                this.store.push_schedule_proposal_card(&tid, draft, revised);
                cx.notify();
            });
        })
        .detach();
    }

    /// Confirms and activates a pending [`TimelineItem::ScheduleProposalCard`] on the active thread.
    pub fn confirm_schedule_proposal_live(&mut self, card_id: String, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        self.confirm_schedule_proposal_for_thread_live(tid, card_id, cx);
    }

    /// Confirms and activates a pending [`TimelineItem::ScheduleProposalCard`] on a specific thread,
    /// binding the schedule to that thread (when `reuse_current_thread == true`), removing the locked
    /// guided Composer tag, and persisting via `create_schedule_live`.
    pub fn confirm_schedule_proposal_for_thread_live(
        &mut self,
        tid: String,
        card_id: String,
        cx: &mut Context<Self>,
    ) {
        let draft_opt = self.store.timelines.get(&tid).and_then(|items| {
            items.iter().find_map(|item| match item {
                TimelineItem::ScheduleProposalCard {
                    id,
                    draft,
                    status: ScheduleProposalStatus::Pending,
                    ..
                } if id == &card_id => Some(draft.clone()),
                _ => None,
            })
        });
        let Some(draft) = draft_opt else {
            return;
        };

        let now_ms = Utc::now().timestamp_millis();
        let tz = local_tz_offset_secs();
        let kind = trigger_kind_from_str(&draft.trigger_kind);
        let trigger = match DesktopStore::parse_draft_trigger(kind, &draft.trigger_expr, now_ms, tz)
        {
            Ok(trig) => trig,
            Err(err) => {
                if let Some(items) = self.store.timelines.get_mut(&tid)
                    && let Some(TimelineItem::ScheduleProposalCard { error, .. }) =
                        items.iter_mut().find(|i| i.id() == card_id)
                {
                    *error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let target_thread = self.store.threads.iter().find(|t| t.id == tid).cloned();
        let target_proj = target_thread
            .as_ref()
            .and_then(|t| self.store.projects.iter().find(|p| p.id == t.project_id))
            .or_else(|| self.store.active_project())
            .cloned();
        let project_id = target_proj
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let project_root = target_proj
            .as_ref()
            .map(|p| p.root_path.clone())
            .filter(|s| !s.is_empty());

        let (thread_id_for_sched, session_mode) = if draft.reuse_current_thread
            && target_thread
                .as_ref()
                .is_some_and(|t| !t.archived && !t.is_multi_agent_room())
        {
            (Some(tid.clone()), Some(ScheduleSessionMode::ReuseThread))
        } else {
            (None, Some(ScheduleSessionMode::NewThreadEachRun))
        };

        let model = target_thread
            .as_ref()
            .map(|t| t.model_id.clone())
            .filter(|m| !m.trim().is_empty());
        let profile = target_thread.as_ref().and_then(|t| t.scenario_id.clone());
        let executor = target_thread
            .as_ref()
            .and_then(|t| t.agent_backend.executor_flag().map(str::to_owned));

        let sched_id = format!("sched-{}", &Uuid::new_v4().to_string()[..8]);
        let session_dir = thread_id_for_sched
            .as_deref()
            .map(|t| self.store.thread_session_dir(t).display().to_string());
        let req = CreateScheduleRequest {
            id: Some(sched_id.clone()),
            project_id,
            project_root,
            thread_id: thread_id_for_sched,
            session_dir,
            session_mode,
            title: draft.title.clone(),
            prompt: draft.prompt.clone(),
            trigger,
            work_mode: work_mode_to_schedule(draft.work_mode),
            enabled: true,
            tz_offset_secs: tz,
            max_runs: draft.max_runs,
            model,
            provider: None,
            profile,
            executor,
            max_retries: 0,
            retry_backoff_secs: None,
            webhook_url: None,
        };

        // Mark card confirmed and clear guided Composer mode immediately.
        if let Some(items) = self.store.timelines.get_mut(&tid)
            && let Some(TimelineItem::ScheduleProposalCard {
                status,
                created_schedule_id,
                error,
                tweaks_expanded,
                ..
            }) = items.iter_mut().find(|i| i.id() == card_id)
        {
            *status = ScheduleProposalStatus::Confirmed;
            *created_schedule_id = Some(sched_id);
            *error = None;
            *tweaks_expanded = false;
            let _ = self.store.db.replace_thread_timeline(&tid, items);
        }
        self.store.schedule_guided_threads.remove(&tid);
        if let Some(thread) = self.store.threads.iter_mut().find(|t| t.id == tid)
            && thread.title_source == ThreadTitleSource::Provisional
            && !draft.title.trim().is_empty()
        {
            thread.title = draft.title;
            let _ = self.store.db.upsert_thread(thread);
        }

        self.create_schedule_live(req, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_fallback_parses_weekday_daily_interval_and_once_phrases() {
        let wd = parse_schedule_deterministic_fallback(
            "每个工作日早上 9:30 检查主分支 CI 与依赖安全",
            None,
            WorkMode::Act,
            Locale::ZhCn,
        );
        assert_eq!(wd.trigger_kind, "cron");
        assert_eq!(wd.trigger_expr, "30 9 * * 1-5");
        assert!(wd.reuse_current_thread);

        let iv = parse_schedule_deterministic_fallback(
            "每 30 分钟检查一次构建状态",
            None,
            WorkMode::Act,
            Locale::ZhCn,
        );
        assert_eq!(iv.trigger_kind, "interval");
        assert_eq!(iv.trigger_expr, "30m");

        let once = parse_schedule_deterministic_fallback(
            "2 小时后提醒我检查发布流水线",
            None,
            WorkMode::Act,
            Locale::ZhCn,
        );
        assert_eq!(once.trigger_kind, "once");
        assert_eq!(once.trigger_expr, "2h");

        let weekly = parse_schedule_deterministic_fallback(
            "每周一上午 10:00 汇总提交并只读汇报",
            None,
            WorkMode::Act,
            Locale::ZhCn,
        );
        assert_eq!(weekly.trigger_kind, "cron");
        assert_eq!(weekly.trigger_expr, "0 10 * * 1");
        assert_eq!(weekly.work_mode, WorkMode::Plan);
    }

    #[test]
    fn deterministic_fallback_preserves_fields_on_time_only_revision() {
        let initial = ScheduleProposalDraft {
            title: "CI 巡检".into(),
            prompt: "检查主分支 CI".into(),
            trigger_kind: "cron".into(),
            trigger_expr: "30 9 * * 1-5".into(),
            work_mode: WorkMode::Act,
            reuse_current_thread: true,
            max_runs: None,
        };
        let revised = parse_schedule_deterministic_fallback(
            "改成每天 10:00",
            Some(&initial),
            WorkMode::Act,
            Locale::ZhCn,
        );
        assert_eq!(revised.trigger_kind, "cron");
        assert_eq!(revised.trigger_expr, "0 10 * * *");
        assert_eq!(revised.title, "CI 巡检");
        assert_eq!(revised.prompt, "检查主分支 CI");
    }
}
