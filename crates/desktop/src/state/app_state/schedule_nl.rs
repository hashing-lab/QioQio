//! Natural-language scheduled task draft parser (reuses the lightweight aux LLM pipeline).
//!
//! Strictly fills the schedule editor form for user inspection and live next-3-runs preview;
//! never creates or activates a schedule without explicit user confirmation.

use chrono::{Datelike as _, Local, Utc};
use gpui_kit::Context;
use serde::Deserialize;

use crate::domain::{WorkMode, format_local_datetime_full};
use crate::i18n::tr;

use super::next_suggestion::{request_aux_llm_text, resolve_aux_llm_endpoint};
use super::{
    AppState, DesktopStore, ScheduleScope, ScheduleTriggerKind, local_tz_offset_secs,
};

const NL_PARSE_TIMEOUT_SECS: u64 = 25;
const NL_PARSE_MAX_TOKENS: u32 = 512;

/// Validated structured draft parsed from a natural-language schedule description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNlScheduleDraft {
    pub title: String,
    pub prompt: String,
    pub trigger_kind: ScheduleTriggerKind,
    pub trigger_expr: String,
    pub work_mode: Option<WorkMode>,
    pub scope: Option<ScheduleScope>,
    pub max_runs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawNlScheduleJson {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default, alias = "triggerKind")]
    trigger_kind: Option<String>,
    #[serde(default, alias = "triggerExpr", alias = "trigger")]
    trigger_expr: Option<String>,
    #[serde(default, alias = "workMode")]
    work_mode: Option<String>,
    #[serde(default, alias = "sessionMode")]
    session_mode: Option<String>,
    #[serde(default, alias = "maxRuns")]
    max_runs: Option<u64>,
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```JSON"))
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|rest| rest.trim().trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    let start = stripped.find('{')?;
    let end = stripped.rfind('}')?;
    (end >= start).then(|| &stripped[start..=end])
}

/// Parses and validates an auxiliary LLM JSON payload into a safe schedule draft.
pub fn parse_nl_schedule_draft_json(
    raw: &str,
    now_ms: i64,
    tz_offset_secs: i32,
) -> Result<ParsedNlScheduleDraft, String> {
    let json_slice = extract_json_object(raw)
        .ok_or_else(|| "Model output did not contain a JSON object".to_owned())?;
    let parsed: RawNlScheduleJson =
        serde_json::from_str(json_slice).map_err(|err| format!("Invalid JSON payload: {err}"))?;

    let prompt = parsed
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Parsed draft is missing 'prompt'".to_owned())?
        .to_owned();
    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| prompt.chars().take(36).collect());

    let kind_raw = parsed
        .trigger_kind
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let trigger_kind = match kind_raw.as_str() {
        "once" | "one_shot" | "one-shot" => ScheduleTriggerKind::Once,
        "interval" | "every" => ScheduleTriggerKind::Interval,
        "cron" => ScheduleTriggerKind::Cron,
        _ => return Err(format!("Unsupported trigger_kind '{kind_raw}'")),
    };
    let trigger_expr = parsed
        .trigger_expr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Parsed draft is missing 'trigger_expr'".to_owned())?
        .to_owned();

    // Validate against the canonical trigger parser before touching form state.
    DesktopStore::parse_draft_trigger(trigger_kind, &trigger_expr, now_ms, tz_offset_secs)?;

    let work_mode = parsed
        .work_mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .and_then(|s| match s.as_str() {
            "plan" | "read_only" | "readonly" => Some(WorkMode::Plan),
            "act" | "execute" => Some(WorkMode::Act),
            "auto" => Some(WorkMode::Auto),
            _ => None,
        });

    let scope = parsed
        .session_mode
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .and_then(|s| match s.as_str() {
            "dedicated" | "dedicated_thread" | "persistent" => Some(ScheduleScope::DedicatedThread),
            "existing" | "existing_thread" | "current" | "current_thread" => {
                Some(ScheduleScope::ExistingThread)
            }
            "new" | "new_thread" | "new_thread_each_run" | "fresh" | "stateless" => {
                Some(ScheduleScope::NewThreadEachRun)
            }
            _ => None,
        });

    Ok(ParsedNlScheduleDraft {
        title,
        prompt,
        trigger_kind,
        trigger_expr,
        work_mode,
        scope,
        max_runs: parsed.max_runs.filter(|&m| m > 0),
    })
}

pub(super) fn build_nl_schedule_system_prompt(now_ms: i64, tz_offset_secs: i32) -> String {
    let now_local_str = format_local_datetime_full(now_ms, tz_offset_secs);
    let weekday = Local::now().weekday();
    let tz_hours = tz_offset_secs / 3600;
    let tz_mins = (tz_offset_secs.abs() % 3600) / 60;
    let tz_label = format!("UTC{tz_hours:+03}:{tz_mins:02}");
    format!(
        "You convert a user's natural-language request into a structured scheduled task draft.\n\
         Current local datetime: {now_local_str} ({weekday:?}, {tz_label}).\n\
         Return ONLY a single JSON object (no prose, no markdown fences) with these keys:\n\
         - \"title\": concise human title in the user's language (<= 20 chars)\n\
         - \"prompt\": concise actionable instruction faithful to the user's words (do NOT pad or add unnecessary fluff)\n\
         - \"trigger_kind\": one of \"once\", \"interval\", \"cron\"\n\
         - \"trigger_expr\":\n\
           * for \"once\": local datetime \"YYYY-MM-DD HH:MM\" strictly in the future, OR relative delay like \"15m\", \"2h\"\n\
           * for \"interval\": duration >= 60s like \"15m\", \"1h\", \"6h\", \"1d\"\n\
           * for \"cron\": standard 5-field cron (min hour dom mon dow, e.g. \"0 9 * * MON-FRI\")\n\
         - \"work_mode\": \"plan\" (if user says read-only/inspect/check/report only), \"act\" (default), or \"auto\"\n\
         - \"session_mode\": \"dedicated\" (default for recurring standalone patrols), \"existing\" (if user says in this thread/conversation), or \"new\" (if user explicitly wants a fresh thread each run)\n\
         - \"max_runs\": null or positive integer if user specified a run count limit."
    )
}

impl AppState {
    /// Parses a natural-language schedule description via the configured auxiliary LLM endpoint
    /// and seeds the Schedule Editor form for user review (never auto-submits).
    pub fn parse_schedule_nl_draft_live(&mut self, raw_nl: String, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let trimmed = raw_nl.trim().to_owned();
        if trimmed.is_empty() {
            self.store.schedule_draft.nl_error = Some(
                tr(
                    locale,
                    "Describe when and what should run first.",
                    "请先输入想要定时执行的时间和任务内容。",
                )
                .to_owned(),
            );
            cx.notify();
            return;
        }

        let Some(ref_thread) = self
            .store
            .active_thread()
            .or_else(|| self.store.threads.first())
            .cloned()
        else {
            self.store.schedule_draft.nl_error = Some(
                tr(
                    locale,
                    "No model configured yet. Configure a provider in Settings or fill the fields below.",
                    "暂未检测到可用模型，请先在设置中配置模型或直接手动填写下方表单。",
                )
                .to_owned(),
            );
            cx.notify();
            return;
        };

        let Some(endpoint) = resolve_aux_llm_endpoint(&self.store, &ref_thread) else {
            self.store.schedule_draft.nl_error = Some(
                tr(
                    locale,
                    "No ready LLM endpoint available for AI parsing. Fill the form manually below.",
                    "当前没有可用的模型端点进行 AI 解析，请直接手动填写下方表单。",
                )
                .to_owned(),
            );
            cx.notify();
            return;
        };

        self.store.schedule_draft.nl_generation =
            self.store.schedule_draft.nl_generation.wrapping_add(1);
        let generation = self.store.schedule_draft.nl_generation;
        self.store.schedule_draft.nl_in_flight = true;
        self.store.schedule_draft.nl_error = None;
        self.store.schedule_draft.error = None;
        cx.notify();

        let now_ms = Utc::now().timestamp_millis();
        let tz = local_tz_offset_secs();
        let system_prompt = build_nl_schedule_system_prompt(now_ms, tz);
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = request_aux_llm_text(
                &endpoint,
                &system_prompt,
                &trimmed,
                NL_PARSE_MAX_TOKENS,
                NL_PARSE_TIMEOUT_SECS,
            )
            .await;
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let raw_out = rx.await.ok().flatten();
            let _ = weak.update(cx, |this, cx| {
                if this.store.schedule_draft.nl_generation != generation {
                    return;
                }
                this.store.schedule_draft.nl_in_flight = false;
                let loc = this.store.active_locale();
                let Some(text) = raw_out else {
                    this.store.schedule_draft.nl_error = Some(
                        tr(
                            loc,
                            "AI parsing timed out or failed. You can refine the description or fill fields manually.",
                            "AI 解析失败或超时，请调整描述或手动填写下方表单。",
                        )
                        .to_owned(),
                    );
                    cx.notify();
                    return;
                };
                let parse_now_ms = Utc::now().timestamp_millis();
                match parse_nl_schedule_draft_json(&text, parse_now_ms, tz) {
                    Ok(parsed) => {
                        this.store.apply_parsed_nl_schedule_draft(parsed);
                    }
                    Err(err) => {
                        this.store.schedule_draft.nl_error = Some(match loc {
                            crate::i18n::Locale::ZhCn => {
                                format!("无法解析为有效定时规则（{err}），请补充更明确的时间。")
                            }
                            crate::i18n::Locale::EnUs => {
                                format!("Could not parse a valid schedule ({err}). Try specifying a clearer time.")
                            }
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl DesktopStore {
    /// Applies a validated [`ParsedNlScheduleDraft`] into `schedule_draft` seeds for user review.
    pub fn apply_parsed_nl_schedule_draft(&mut self, parsed: ParsedNlScheduleDraft) {
        self.schedule_draft.trigger_kind = parsed.trigger_kind;
        if let Some(wm) = parsed.work_mode {
            self.schedule_draft.work_mode = wm;
        }
        if self.schedule_draft.editing_id.is_none()
            && let Some(scope) = parsed.scope
        {
            let can_existing = scope != ScheduleScope::ExistingThread
                || self.schedule_draft.target_thread_id.is_some()
                || !self.eligible_schedule_target_threads(None).is_empty();
            if can_existing {
                self.schedule_draft.scope = scope;
                if scope == ScheduleScope::ExistingThread
                    && self.schedule_draft.target_thread_id.is_none()
                {
                    self.schedule_draft.target_thread_id = self
                        .eligible_schedule_target_threads(
                            self.active_project().map(|p| p.id.as_str()),
                        )
                        .first()
                        .map(|t| t.id.clone())
                        .or_else(|| {
                            self.eligible_schedule_target_threads(None)
                                .first()
                                .map(|t| t.id.clone())
                        });
                }
            }
        }
        self.schedule_draft.seed_title = Some(parsed.title);
        self.schedule_draft.seed_trigger = Some(parsed.trigger_expr);
        self.schedule_draft.seed_prompt = Some(parsed.prompt);
        self.schedule_draft.seed_max_runs = Some(
            parsed
                .max_runs
                .map(|m| m.to_string())
                .unwrap_or_default(),
        );
        self.schedule_draft.error = None;
        self.schedule_draft.nl_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::parse_datetime_or_delay_ms;

    #[test]
    fn parses_fenced_chinese_cron_draft_cleanly() {
        let tz = 8 * 3600;
        let now = parse_datetime_or_delay_ms("2026-12-22 20:00", 0, tz).unwrap();
        let raw = "```json\n{\n  \"title\": \"工作日早间构建巡检\",\n  \"prompt\": \"检查 git status 与最新 CI 结果并总结异常\",\n  \"trigger_kind\": \"cron\",\n  \"trigger_expr\": \"0 9 * * MON-FRI\",\n  \"work_mode\": \"plan\",\n  \"session_mode\": \"dedicated\",\n  \"max_runs\": null\n}\n```";
        let draft = parse_nl_schedule_draft_json(raw, now, tz).expect("valid cron draft");
        assert_eq!(draft.title, "工作日早间构建巡检");
        assert_eq!(draft.trigger_kind, ScheduleTriggerKind::Cron);
        assert_eq!(draft.trigger_expr, "0 9 * * MON-FRI");
        assert_eq!(draft.work_mode, Some(WorkMode::Plan));
        assert_eq!(draft.scope, Some(ScheduleScope::DedicatedThread));
        assert_eq!(draft.max_runs, None);
    }

    #[test]
    fn rejects_invalid_interval_or_past_once_timestamp() {
        let tz = 8 * 3600;
        let now = parse_datetime_or_delay_ms("2026-12-22 20:00", 0, tz).unwrap();
        let too_fast = r#"{"title":"fast","prompt":"ping","trigger_kind":"interval","trigger_expr":"10s"}"#;
        assert!(parse_nl_schedule_draft_json(too_fast, now, tz).is_err());

        let past_once = r#"{"title":"past","prompt":"remind","trigger_kind":"once","trigger_expr":"2026-12-22 19:00"}"#;
        assert!(parse_nl_schedule_draft_json(past_once, now, tz).is_err());

        let valid_once = r#"{"title":"发版检查","prompt":"跑 clippy","trigger_kind":"once","trigger_expr":"2026-12-23 15:00","session_mode":"new","max_runs":1}"#;
        let parsed = parse_nl_schedule_draft_json(valid_once, now, tz).expect("valid once");
        assert_eq!(parsed.trigger_kind, ScheduleTriggerKind::Once);
        assert_eq!(parsed.scope, Some(ScheduleScope::NewThreadEachRun));
        assert_eq!(parsed.max_runs, Some(1));
    }
}
