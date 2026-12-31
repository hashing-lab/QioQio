//! `Report` sub-tab of `RightDockTab::Research`: full-height rendered Markdown viewer for
//! `.qioqio/research/<session_id>/report.md` with `Copy Markdown`, `Export .md`,
//! full-width reader padding, Markdown table rendering, and clickable `[n]` citation jumps.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div, px,
};

use crate::i18n::{Locale, tr};
use crate::infra::markdown::{MarkdownSegment, split_markdown_preserving_tables};
use crate::state::{AppState, ResearchPanelSnapshot};
use crate::theme::DesktopPalette;
use crate::ui::code_view::render_treesitter_code_card;
use crate::ui::controls::{ControlSize, ControlTone, action_button, empty_state, inline_label};
use crate::ui::messages_timeline::render_selectable_markdown_chunk_with_citations_and_paths;

pub(super) fn render_report_tab(
    app_state: &Entity<AppState>,
    snapshot: &ResearchPanelSnapshot,
    expanded: bool,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let highlighter = store.highlighter.clone();
    let workdir = store.active_workdir();
    let known_sources = snapshot.sources.len();
    let report_md = snapshot.report_markdown.clone();
    let has_report = report_md.as_deref().is_some_and(|s| !s.trim().is_empty());

    let st_export = app_state.clone();
    let copy_body = report_md.clone().unwrap_or_default();
    let export_body = report_md.clone().unwrap_or_default();
    let export_dir = workdir
        .clone()
        .or_else(|| snapshot.research_dir.clone())
        .unwrap_or_else(std::env::temp_dir);

    v_flex()
        .id("research-report-root")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(LucideIcon::FileText)
                                .size(palette.controls.icon_sm)
                                .text_color(palette.accent),
                        )
                        .child(
                            inline_label(
                                snapshot
                                    .report_path
                                    .as_deref()
                                    .and_then(|p| p.file_name())
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("report.md")
                                    .to_owned(),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .truncate(),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            crate::ui::controls::QuietCopyButton::new(
                                "research-report-copy-btn",
                                tr(locale, "Copy Markdown", "复制 Markdown"),
                                copy_body,
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(!has_report),
                        )
                        .child(
                            action_button(
                                "research-report-export-btn",
                                tr(locale, "Export .md", "导出 .md"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FolderOpen))
                            .disabled(!has_report)
                            .on_click(move |_, _, cx| {
                                let rx = cx.prompt_for_new_path(&export_dir, Some("research-report.md"));
                                let body = export_body.clone();
                                let weak = st_export.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let dest_bg = dest.clone();
                                        let write_res = cx
                                            .background_executor()
                                            .spawn(async move { std::fs::write(&dest_bg, &body) })
                                            .await;
                                        let _ = weak.update(cx, |s, cx| {
                                            match write_res {
                                                Ok(()) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Success,
                                                    tr(locale, "Exported research report", "已导出研究报告"),
                                                    Some(dest.display().to_string()),
                                                ),
                                                Err(err) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Error,
                                                    tr(locale, "Export failed", "导出失败"),
                                                    Some(err.to_string()),
                                                ),
                                            }
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        ),
                ),
        )
        .child(
            v_flex()
                .id("research-report-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scrollbar()
                .px(px(if expanded { 40.0 } else { 18.0 }))
                .py_4()
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .when(expanded, |col| col.max_w(px(860.0)).mx_auto())
                        .gap_3p5()
                        .when(!has_report, |col| {
                            col.child(empty_state(tr(
                                locale,
                                "No research report yet. Deep Research writes report.md here and refreshes across revisions.",
                                "暂无研究报告。深度研究会在 .qioqio/research/<session_id>/report.md 生成主报告，并在追问修订时自动刷新。",
                            )))
                        })
                        .when_some(report_md, |col, md| {
                            let segments = split_markdown_preserving_tables(&md);
                            let report_root = workdir.as_deref().map(|p| p.to_string_lossy().into_owned());
                            let ws_files = store.workspace_files.clone();
                            col.children(segments.into_iter().enumerate().map(|(idx, seg)| {
                                match seg {
                                    MarkdownSegment::Prose(chunk) => div()
                                        .id(("research-report-prose", idx))
                                        .w_full()
                                        .min_w_0()
                                        .child(render_selectable_markdown_chunk_with_citations_and_paths(
                                            app_state,
                                            &format!("research-report-md-{idx}"),
                                            chunk,
                                            known_sources,
                                            report_root.as_deref(),
                                            &ws_files,
                                            palette.fonts.body,
                                            palette.prose_body_fg(),
                                            gpui_kit::relative(1.58),
                                            palette,
                                            locale,
                                        ))
                                        .test_support()
                                        .into_any_element(),
                                    MarkdownSegment::CodeBlock { language, code } => {
                                        render_treesitter_code_card(
                                            app_state,
                                            &format!("research-report-code-{idx}"),
                                            &language,
                                            &code,
                                            &highlighter,
                                            palette,
                                            locale,
                                        )
                                    }
                                    MarkdownSegment::Image { alt, src } => {
                                        crate::ui::messages_timeline::inline_image::render_inline_image_card(
                                            app_state,
                                            format!("research-report-img-{idx}"),
                                            &alt,
                                            &src,
                                            None,
                                            460.0,
                                            320.0,
                                            palette,
                                            locale,
                                        )
                                    }
                                    MarkdownSegment::Table { headers, rows } => {
                                        let mut table_md = String::new();
                                        if !headers.is_empty() {
                                            table_md.push_str("| ");
                                            table_md.push_str(&headers.join(" | "));
                                            table_md.push_str(" |\n| ");
                                            table_md.push_str(
                                                &headers
                                                    .iter()
                                                    .map(|_| "---")
                                                    .collect::<Vec<_>>()
                                                    .join(" | "),
                                            );
                                            table_md.push_str(" |\n");
                                        }
                                        for row in rows {
                                            table_md.push_str("| ");
                                            table_md.push_str(&row.join(" | "));
                                            table_md.push_str(" |\n");
                                        }
                                        div()
                                            .id(("research-report-table", idx))
                                            .w_full()
                                            .min_w_0()
                                            .overflow_x_scrollbar()
                                            .child(
                                                render_selectable_markdown_chunk_with_citations_and_paths(
                                                    app_state,
                                                    &format!("research-report-tbl-{idx}"),
                                                    table_md,
                                                    known_sources,
                                                    report_root.as_deref(),
                                                    &ws_files,
                                                    palette.fonts.body,
                                                    palette.prose_body_fg(),
                                                    gpui_kit::relative(1.58),
                                                    palette,
                                                    locale,
                                                ),
                                            )
                                            .into_any_element()
                                    }
                                }
                            }))
                        }),
                ),
        )
        .test_support()
}
