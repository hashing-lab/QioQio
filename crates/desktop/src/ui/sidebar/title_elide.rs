use std::collections::HashMap;

use crate::domain::{SessionStatus, Thread, normalize_single_line_title};
use crate::i18n::Locale;
use crate::theme::{DesktopPalette, text_contains_cjk};

/// Strips a redundant leading `[Schedule] ` / `[schedule] ` marker for display-only sidebar rows,
/// returning `(true, remainder)` when a non-empty remainder exists so the row can render a quiet
/// clock icon instead of burning ~70px of title width.
pub(super) fn split_schedule_prefix(raw: &str) -> (bool, &str) {
    match raw
        .strip_prefix("[Schedule] ")
        .or_else(|| raw.strip_prefix("[schedule] "))
    {
        Some(rest) if !rest.trim().is_empty() => (true, rest),
        _ => (false, raw),
    }
}

fn char_em_width(ch: char) -> f32 {
    if matches!(
        ch,
        'i' | 'l' | 'I' | '1' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | ' ' | '-'
    ) {
        0.55
    } else if matches!(ch, 'W' | 'M' | 'w' | 'm' | '@' | '%') {
        1.25
    } else if ch.is_ascii() {
        0.95
    } else if text_contains_cjk(&ch.to_string()) {
        1.82
    } else {
        1.05
    }
}

fn str_em_width(s: &str) -> f32 {
    s.chars().map(char_em_width).sum()
}

fn common_prefix_em(a: &str, b: &str) -> f32 {
    a.chars()
        .zip(b.chars())
        .take_while(|(ca, cb)| ca == cb)
        .map(|(ch, _)| char_em_width(ch))
        .sum()
}

/// Estimates how many Latin-em units fit in a single sidebar thread title cell before GPUI
/// clips it, accounting for indentation, unbound chat icon, status dot, schedule icon, and room count.
pub(super) fn estimate_title_em_budget(
    list_width: f32,
    indented: bool,
    has_leading_icon: bool,
    has_status_dot: bool,
    has_schedule_icon: bool,
    is_room: bool,
    palette: &DesktopPalette,
) -> f32 {
    let inner_row_width = list_width - 16.0;
    let left_pad = if indented { 31.0 } else { 10.0 };
    let leading_icon = if has_leading_icon {
        (14.0 * palette.ui_scale) + 8.0
    } else {
        0.0
    };
    let right_pad = 10.0;
    let row_gap = 6.0;
    let right_slot = if has_status_dot {
        14.0 + 4.0 + (30.0 * palette.ui_scale).round().max(46.0)
    } else {
        (24.0 * palette.ui_scale).round().max(24.0)
    };
    let sched_icon = if has_schedule_icon {
        15.5 * palette.ui_scale
    } else {
        0.0
    };
    let room_slot = if is_room { 24.0 } else { 0.0 };
    let avail_px = (inner_row_width
        - left_pad
        - leading_icon
        - right_pad
        - row_gap
        - right_slot
        - sched_icon
        - room_slot)
        .max(64.0);
    let em_px = (f32::from(palette.fonts.sm) * 0.55).max(6.0);
    (avail_px / em_px).max(10.0)
}

/// Middle-elides `title` to fit within `budget_em`, keeping head + `…` + differentiating tail.
pub(super) fn middle_elide_to_budget(title: &str, budget_em: f32) -> String {
    if str_em_width(title) <= budget_em {
        return title.to_owned();
    }
    let chars: Vec<(usize, char, f32)> = title
        .char_indices()
        .map(|(idx, ch)| (idx, ch, char_em_width(ch)))
        .collect();
    if chars.len() <= 5 {
        return title.to_owned();
    }

    let avail = (budget_em - 1.1).max(6.0);
    let head_budget = avail * 0.50;

    let mut head_count = 0usize;
    let mut head_w = 0.0f32;
    for &(_, _, w) in &chars {
        if head_count >= 2 && head_w + w > head_budget {
            break;
        }
        head_w += w;
        head_count += 1;
    }

    // Whole glyphs rarely consume exactly half the budget. Reuse the spare
    // width for the suffix that distinguishes otherwise identical titles.
    let tail_budget = avail - head_w;
    let mut tail_count = 0usize;
    let mut tail_w = 0.0f32;
    let max_tail = chars.len().saturating_sub(head_count + 1);
    for &(_, _, w) in chars.iter().rev() {
        if tail_count >= max_tail || (tail_count >= 2 && tail_w + w > tail_budget) {
            break;
        }
        tail_w += w;
        tail_count += 1;
    }

    if head_count + tail_count >= chars.len() {
        return title.to_owned();
    }

    let head_end_byte = chars[head_count].0;
    let tail_start_byte = chars[chars.len() - tail_count].0;
    let head = title[..head_end_byte].trim_end();
    let tail = title[tail_start_byte..].trim_start();
    format!("{head}…{tail}")
}

/// Computes conditional middle-elided titles ONLY for sibling threads within the same visible
/// group that share a long common prefix and would otherwise look identical under tail truncation.
pub(super) fn disambiguate_sibling_titles(
    threads: &[&Thread],
    list_width: f32,
    indented: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> HashMap<String, String> {
    if threads.len() < 2 {
        return HashMap::new();
    }

    let prepared: Vec<(&str, String, f32, f32)> = threads
        .iter()
        .map(|th| {
            let normalized = normalize_single_line_title(th.display_title(locale), 96);
            let (is_sched, stripped) = split_schedule_prefix(&normalized);
            let has_leading_icon = !indented && th.project_id == crate::domain::NO_PROJECT_ID;
            let has_status_dot =
                !matches!(th.status, SessionStatus::Idle | SessionStatus::Completed);
            let is_room = th.is_multi_agent_room() && th.room_participants().len() > 1;
            let budget = estimate_title_em_budget(
                list_width,
                indented,
                has_leading_icon,
                has_status_dot,
                is_sched || (indented && th.pinned),
                is_room,
                palette,
            );
            let base = stripped.to_owned();
            let width = str_em_width(&base);
            (th.id.as_str(), base, width, budget)
        })
        .collect();

    let mut overrides = HashMap::new();
    for (i, (id_i, title_i, width_i, budget_i)) in prepared.iter().enumerate() {
        if *width_i <= *budget_i {
            continue;
        }
        let min_prefix = (budget_i * 0.55).max(8.0);
        let collides = prepared.iter().enumerate().any(|(j, (_, title_j, _, _))| {
            i != j && title_i != title_j && common_prefix_em(title_i, title_j) >= min_prefix
        });
        if collides {
            overrides.insert(
                (*id_i).to_owned(),
                middle_elide_to_budget(title_i, *budget_i),
            );
        }
    }
    overrides
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Thread;

    fn sample_thread(id: &str, title: &str, status: SessionStatus) -> Thread {
        let snap = crate::domain::build_preset_snapshot(crate::domain::PresetId::IdleWorkspace);
        let mut th = snap.threads[0].clone();
        th.id = id.to_owned();
        th.title = title.to_owned();
        th.status = status;
        th.room_config = None;
        th
    }

    #[test]
    fn unique_titles_remain_untouched_while_colliding_siblings_middle_elide() {
        let palette = DesktopPalette::classic_light();
        let t1 = sample_thread(
            "t1",
            "Swerve.fi swUSD 稳定币协议审计 - 复盘",
            SessionStatus::Error,
        );
        let t2 = sample_thread(
            "t2",
            "Swerve.fi swUSD 稳定币协议审计 - PoC",
            SessionStatus::Idle,
        );
        let t3 = sample_thread(
            "t3",
            "Build GPUI desktop workspace with native controls",
            SessionStatus::Idle,
        );
        let refs = [&t1, &t2, &t3];

        let map = disambiguate_sibling_titles(
            &refs,
            crate::infra::config::SIDEBAR_WIDTH_DEFAULT - super::super::RAIL_WIDTH,
            false,
            Locale::ZhCn,
            &palette,
        );
        assert!(map.contains_key("t1"));
        assert!(map.contains_key("t2"));
        assert!(
            !map.contains_key("t3"),
            "unique sibling must keep native tail truncation"
        );
        assert!(map["t1"].contains('…') && map["t1"].ends_with("复盘"));
        assert!(map["t2"].contains('…') && map["t2"].ends_with("PoC"));
        assert_ne!(map["t1"], map["t2"]);
    }

    #[test]
    fn scheduled_prefix_stripped_before_collision_check() {
        let palette = DesktopPalette::classic_light();
        let t1 = sample_thread(
            "s1",
            "[Schedule] pala03_glm5_audit_nightly",
            SessionStatus::Error,
        );
        let t2 = sample_thread(
            "s2",
            "[Schedule] pala03_glm5_audit_replay",
            SessionStatus::Idle,
        );
        let refs = [&t1, &t2];

        let map = disambiguate_sibling_titles(
            &refs,
            crate::infra::config::SIDEBAR_WIDTH_DEFAULT - super::super::RAIL_WIDTH,
            true,
            Locale::ZhCn,
            &palette,
        );
        assert!(map.contains_key("s1"));
        assert!(map["s1"].starts_with("pala03") && map["s1"].ends_with("nightly"));
        if let Some(s2) = map.get("s2") {
            assert!(s2.starts_with("pala03") && s2.ends_with("replay"));
        }
    }
}
