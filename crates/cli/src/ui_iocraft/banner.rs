//! Cat-Q startup logo banner for interactive CLI sessions (`IocraftFrontend` and `--ui plain`).
//!
//! Renders the stylized cat-Q mascot as crisp Unicode half-blocks (`▀▄█`) with
//! transparent background alongside application name, version, active model/scenario,
//! and current working directory.

use std::path::Path;

use iocraft::prelude::*;

use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED, COLOR_TEXT, sanitize_terminal_text,
};

/// User-facing CLI binary / application name.
pub const APP_NAME: &str = "qioqio-harness";
/// Compile-time application version from workspace `Cargo.toml`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Fixed column width of [`LOGO_LINES`].
pub const LOGO_WIDTH: usize = 23;

/// Minimum terminal width to place metadata beside the logo rather than below it.
const SIDE_BY_SIDE_MIN_WIDTH: usize = 54;

/// 23×9 Unicode half-block rendering of the `qioqio` cat-Q logo.
pub const LOGO_LINES: [&str; 9] = [
    "    ▄███▄       ▄███   ",
    "    ██  ▀███████▀  ██  ",
    "    ██▄▄██████▄    ██  ",
    "   █████████▀      ▀██ ",
    "  █████▀ █▄    ▄▄   ██ ",
    "  ███▄▄  ▀▀ ▄▄ ▀▀  ▄██ ",
    "  ▀██▄▄▀    ▀    ▀ ▄██ ",
    "   ▀██▄▄      ▄▄▄▄▄▀▀  ",
    "     ▀▀████████▀▀█████▀",
];

/// Resolves a working directory path into a clean absolute display string.
pub fn display_workdir(workdir: &Path) -> String {
    if workdir.is_absolute() {
        return workdir.display().to_string();
    }
    if let Ok(canon) = std::fs::canonicalize(workdir) {
        return canon.display().to_string();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let joined = if workdir == Path::new(".") {
            cwd
        } else {
            cwd.join(workdir)
        };
        return joined.display().to_string();
    }
    workdir.display().to_string()
}

fn truncate_right_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn truncate_left_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let start = chars.len() - (max_chars - 1);
    let mut out = String::with_capacity(max_chars);
    out.push('…');
    for ch in &chars[start..] {
        out.push(*ch);
    }
    out
}

fn format_model_scenario_parts(model_id: &str, scenario_id: &str) -> (String, String) {
    let model = sanitize_terminal_text(model_id.trim());
    let scenario = sanitize_terminal_text(scenario_id.trim());
    let model_label = if model.is_empty() {
        "unconfigured".to_owned()
    } else {
        model
    };
    let scenario_label = if scenario.is_empty() {
        "minimal".to_owned()
    } else {
        scenario
    };
    (model_label, scenario_label)
}

/// Formats the cat-Q startup banner as plain UTF-8 text (for `--ui plain` REPL).
pub fn format_startup_banner_plain(
    app_name: &str,
    version: &str,
    workdir: &str,
    model_id: &str,
    scenario_id: &str,
) -> String {
    let clean_name = sanitize_terminal_text(app_name);
    let clean_ver = sanitize_terminal_text(version);
    let clean_dir = sanitize_terminal_text(workdir);
    let (model_label, scenario_label) = format_model_scenario_parts(model_id, scenario_id);

    let mut out = String::new();
    for (idx, logo_row) in LOGO_LINES.iter().enumerate() {
        out.push_str("  ");
        out.push_str(logo_row);
        match idx {
            2 => {
                out.push_str("   ");
                out.push_str(&clean_name);
                out.push_str(" v");
                out.push_str(&clean_ver);
            }
            3 => {
                out.push_str("   ");
                out.push_str(&model_label);
                out.push_str(" · ");
                out.push_str(&scenario_label);
            }
            4 => {
                out.push_str("   ");
                out.push_str(&clean_dir);
            }
            6 => {
                out.push_str("   /help · /scenario · /mode · /quit");
            }
            _ => {}
        }
        out.push('\n');
    }
    out
}

/// Renders the cat-Q startup banner as a copy-friendly, `TextWrap::NoWrap`
/// `iocraft` element ready for `TranscriptBuffer`.
pub fn render_startup_banner_element(
    app_name: &str,
    version: &str,
    workdir: &str,
    model_id: &str,
    scenario_id: &str,
    max_width: usize,
) -> AnyElement<'static> {
    let clean_name = sanitize_terminal_text(app_name);
    let clean_ver = sanitize_terminal_text(version);
    let clean_dir = sanitize_terminal_text(workdir);
    let (model_label, scenario_label) = format_model_scenario_parts(model_id, scenario_id);
    let width = max_width.max(20);

    let mut rows: Vec<AnyElement<'static>> = Vec::new();

    if width >= SIDE_BY_SIDE_MIN_WIDTH {
        // 2 left margin + 23 logo + 3 gutter = 28 columns before metadata.
        let right_budget = width.saturating_sub(2 + LOGO_WIDTH + 3).max(16);
        let title_ver = format!(" v{clean_ver}");
        let name_budget = right_budget.saturating_sub(title_ver.chars().count());
        let name_text = truncate_right_ellipsis(&clean_name, name_budget.max(4));
        let meta_line_dir = truncate_left_ellipsis(&clean_dir, right_budget);
        let hint_line = truncate_right_ellipsis("/help · /scenario · /mode · Ctrl+O", right_budget);

        // Split budget cleanly between model and scenario so the combined line never wraps.
        let sep = " · ";
        let scen_budget = scenario_label.chars().count().min(right_budget / 2);
        let scen_text = truncate_right_ellipsis(&scenario_label, scen_budget.max(4));
        let model_budget = right_budget
            .saturating_sub(sep.chars().count() + scen_text.chars().count())
            .max(4);
        let model_text = truncate_right_ellipsis(&model_label, model_budget);

        for (idx, logo_row) in LOGO_LINES.iter().enumerate() {
            let mut spans = vec![
                MixedTextContent::new(format!("  {logo_row}")).color(ACCENT_PRIMARY),
            ];
            match idx {
                2 => {
                    spans.push(MixedTextContent::new("   ").color(COLOR_DIM));
                    spans.push(
                        MixedTextContent::new(name_text.clone())
                            .color(COLOR_TEXT)
                            .weight(Weight::Bold),
                    );
                    spans.push(MixedTextContent::new(title_ver.clone()).color(COLOR_MUTED));
                }
                3 => {
                    spans.push(MixedTextContent::new("   ").color(COLOR_DIM));
                    spans.push(MixedTextContent::new(model_text.clone()).color(ACCENT_PRIMARY));
                    spans.push(MixedTextContent::new(sep).color(COLOR_DIM));
                    spans.push(MixedTextContent::new(scen_text.clone()).color(ACCENT_CODE));
                }
                4 => {
                    spans.push(MixedTextContent::new("   ").color(COLOR_DIM));
                    spans.push(MixedTextContent::new(meta_line_dir.clone()).color(COLOR_MUTED));
                }
                6 => {
                    spans.push(MixedTextContent::new("   ").color(COLOR_DIM));
                    spans.push(MixedTextContent::new(hint_line.clone()).color(COLOR_DIM));
                }
                _ => {}
            }
            rows.push(
                element! {
                    MixedText(contents: spans, wrap: TextWrap::NoWrap)
                }
                .into_any(),
            );
        }
    } else {
        let logo_budget = width.saturating_sub(2);
        for logo_row in LOGO_LINES {
            let clipped: String = logo_row.chars().take(logo_budget).collect();
            rows.push(
                element! {
                    Text(
                        content: format!("  {clipped}"),
                        color: ACCENT_PRIMARY,
                        wrap: TextWrap::NoWrap,
                    )
                }
                .into_any(),
            );
        }
        let body_budget = width.saturating_sub(2).max(12);
        let title_ver = format!(" v{clean_ver}");
        let name_text = truncate_right_ellipsis(
            &clean_name,
            body_budget.saturating_sub(title_ver.chars().count()).max(4),
        );
        rows.push(
            element! {
                MixedText(
                    contents: vec![
                        MixedTextContent::new("  ").color(COLOR_DIM),
                        MixedTextContent::new(name_text)
                            .color(COLOR_TEXT)
                            .weight(Weight::Bold),
                        MixedTextContent::new(title_ver).color(COLOR_MUTED),
                    ],
                    wrap: TextWrap::NoWrap,
                )
            }
            .into_any(),
        );
        let meta = truncate_right_ellipsis(&format!("{model_label} · {scenario_label}"), body_budget);
        rows.push(
            element! {
                Text(
                    content: format!("  {meta}"),
                    color: ACCENT_CODE,
                    wrap: TextWrap::NoWrap,
                )
            }
            .into_any(),
        );
        let dir_line = truncate_left_ellipsis(&clean_dir, body_budget);
        rows.push(
            element! {
                Text(
                    content: format!("  {dir_line}"),
                    color: COLOR_MUTED,
                    wrap: TextWrap::NoWrap,
                )
            }
            .into_any(),
        );
    }

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            #(rows)
        }
    }
    .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_iocraft::theme::render_element_to_plain;

    #[test]
    fn logo_lines_have_uniform_column_width() {
        for (idx, row) in LOGO_LINES.iter().enumerate() {
            assert_eq!(
                row.chars().count(),
                LOGO_WIDTH,
                "LOGO_LINES[{idx}] width mismatch: {row:?}"
            );
        }
    }

    #[test]
    fn wide_banner_renders_logo_app_version_and_workdir_without_overflow() {
        let mut el = render_startup_banner_element(
            APP_NAME,
            APP_VERSION,
            "/data/git/qioqio-harness",
            "glm-5.3-flash",
            "minimal",
            96,
        );
        let plain = render_element_to_plain(&mut el, 96);
        assert!(plain.contains("▄███▄"), "expected cat ears in banner:\n{plain}");
        assert!(plain.contains(APP_NAME), "expected app name in banner:\n{plain}");
        assert!(
            plain.contains(&format!("v{APP_VERSION}")),
            "expected version in banner:\n{plain}"
        );
        assert!(
            plain.contains("/data/git/qioqio-harness"),
            "expected workdir in banner:\n{plain}"
        );
        assert!(plain.contains("glm-5.3-flash"));
        assert!(plain.contains("minimal"));
        // 9 logo rows + 1 bottom margin row <= 11 lines (no MinContent wrap explosion).
        let line_count = plain.lines().count();
        assert!(
            line_count <= 11,
            "wide banner should stay compact (<=11 lines), got {line_count}:\n{plain}"
        );
    }

    #[test]
    fn narrow_banner_stacks_cleanly_with_truncated_workdir() {
        let long_dir = "/very/deep/nested/workspace/directory/qioqio-harness";
        let mut el = render_startup_banner_element(
            APP_NAME,
            APP_VERSION,
            long_dir,
            "claude-sonnet-4",
            "software-dev",
            40,
        );
        let plain = render_element_to_plain(&mut el, 40);
        assert!(plain.contains("▄███▄"));
        assert!(plain.contains(APP_NAME));
        assert!(plain.contains(&format!("v{APP_VERSION}")));
        assert!(plain.contains("qioqio-harness"));
        let line_count = plain.lines().count();
        assert!(
            line_count <= 14,
            "narrow stacked banner should stay compact (<=14 lines), got {line_count}:\n{plain}"
        );
    }

    #[test]
    fn plain_banner_includes_logo_name_version_and_workdir() {
        let out = format_startup_banner_plain(
            APP_NAME,
            APP_VERSION,
            "/tmp/my-project",
            "gpt-5",
            "minimal",
        );
        assert!(out.contains("▄███▄"));
        assert!(out.contains(&format!("{APP_NAME} v{APP_VERSION}")));
        assert!(out.contains("/tmp/my-project"));
        assert_eq!(out.lines().count(), LOGO_LINES.len());
    }
}
