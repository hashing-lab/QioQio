//! `TranscriptPane` virtualized canvas blitter, clipboard helpers, and keyboard scroll router.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use iocraft::prelude::*;
use iocraft::taffy;

use crate::interactive::clipboard_notify::encode_osc52;
use crate::ui_core::SemanticBlock;
use crate::ui_iocraft::blocks::render_semantic_block_with_full_output;
use crate::ui_iocraft::theme::{ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED};
use crate::ui_iocraft::transcript_view::{SELECTION_BG, TranscriptBuffer, TranscriptSelection};

/// Copies `text` to the user's clipboard using OSC 52 (works directly over SSH
/// in Ghostty, iTerm2, WezTerm, Kitty, Alacritty, and tmux) plus a best-effort
/// non-blocking native OS clipboard helper when available locally.
pub fn copy_to_system_clipboard(text: &str) {
    if text.is_empty() {
        return;
    }
    let osc = encode_osc52(text);
    let seq = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;\x1b{osc}\x1b\\")
    } else {
        osc
    };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(seq.as_bytes());
    let _ = out.flush();
    drop(out);

    spawn_local_clipboard_copy(text);
}

fn spawn_local_clipboard_copy(text: &str) {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[("wl-copy", &[])]
    } else if std::env::var_os("DISPLAY").is_some() {
        &[
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    } else {
        &[]
    };
    for (bin, args) in candidates {
        if let Ok(mut child) = Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            return;
        }
    }
}

pub fn is_expandable_block(block: &SemanticBlock) -> bool {
    matches!(
        block,
        SemanticBlock::ThinkingBlock { .. } | SemanticBlock::ToolCallBlock { .. }
    )
}

/// Renders one [`SemanticBlock`] offscreen at `content_width` into a `Canvas`
/// in compact mode.
pub fn render_block_to_canvas(block: &SemanticBlock, content_width: usize) -> Canvas {
    render_block_to_canvas_with_options(block, content_width, false, None)
}

/// Renders one [`SemanticBlock`] offscreen at `content_width` into a `Canvas`,
/// honoring `Ctrl+O` Detailed Transcript Mode and optional full tool output.
pub fn render_block_to_canvas_with_options(
    block: &SemanticBlock,
    content_width: usize,
    expanded: bool,
    full_tool_output: Option<&str>,
) -> Canvas {
    let w = content_width.max(20);
    let mut el = render_semantic_block_with_full_output(block, w, expanded, full_tool_output);
    el.render(Some(w))
}

/// Routes keyboard scroll shortcuts (`PgUp`/`PgDn`, `Shift+Up`/`Shift+Down`,
/// `Alt+Up`/`Alt+Down`, `Alt+[/]` jump between tool/thinking blocks,
/// `Ctrl+B`/`Ctrl+F` in detailed mode, and `Home`/`End`) to [`TranscriptBuffer`].
pub fn handle_transcript_scroll_key(
    transcript: &mut TranscriptBuffer,
    key: &KeyEvent,
    viewport_rows: usize,
    composer_empty: bool,
) -> bool {
    if key.kind == KeyEventKind::Release {
        return false;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let page = (viewport_rows / 2).max(3);

    match key.code {
        KeyCode::PageUp => {
            transcript.scroll_up(page, viewport_rows);
            true
        }
        KeyCode::PageDown => {
            transcript.scroll_down(page);
            true
        }
        KeyCode::Char('b' | 'B') if ctrl && transcript.is_expanded() => {
            transcript.scroll_up(page, viewport_rows);
            true
        }
        KeyCode::Char('f' | 'F') if ctrl && transcript.is_expanded() => {
            transcript.scroll_down(page);
            true
        }
        KeyCode::Char('[') if alt => transcript.jump_expandable(true, viewport_rows),
        KeyCode::Char(']') if alt => transcript.jump_expandable(false, viewport_rows),
        KeyCode::Up if shift || alt => {
            transcript.scroll_up(1, viewport_rows);
            true
        }
        KeyCode::Down if shift || alt => {
            transcript.scroll_down(1);
            true
        }
        KeyCode::Home if ctrl || (composer_empty && !transcript.is_empty()) => {
            transcript.scroll_to_top(viewport_rows);
            true
        }
        KeyCode::End if ctrl || (composer_empty && transcript.is_scrolled_up()) => {
            transcript.scroll_to_bottom();
            true
        }
        _ => false,
    }
}

#[derive(Default, Props)]
pub struct TranscriptPaneProps {
    pub canvases: Vec<Arc<Canvas>>,
    pub scroll_from_bottom: usize,
    pub selection: Option<TranscriptSelection>,
    pub viewport_rows_out: Option<Arc<AtomicUsize>>,
}

/// Custom `iocraft` component that fills all remaining vertical space above the
/// docked bottom region and blits ONLY the visible transcript slice in O(rows).
#[derive(Default)]
pub struct TranscriptPane {
    canvases: Vec<Arc<Canvas>>,
    scroll_from_bottom: usize,
    selection: Option<TranscriptSelection>,
    viewport_rows_out: Option<Arc<AtomicUsize>>,
}

impl Component for TranscriptPane {
    type Props<'a> = TranscriptPaneProps;

    fn new(_props: &Self::Props<'_>) -> Self {
        Self::default()
    }

    fn update(
        &mut self,
        props: &mut Self::Props<'_>,
        _hooks: Hooks,
        updater: &mut ComponentUpdater,
    ) {
        self.canvases = std::mem::take(&mut props.canvases);
        self.scroll_from_bottom = props.scroll_from_bottom;
        self.selection = props.selection;
        self.viewport_rows_out = props.viewport_rows_out.take();

        updater.set_layout_style(taffy::style::Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            size: taffy::geometry::Size {
                width: taffy::style::Dimension::Percent(1.0),
                height: taffy::style::Dimension::Auto,
            },
            min_size: taffy::geometry::Size {
                width: taffy::style::Dimension::Length(1.0),
                height: taffy::style::Dimension::Length(1.0),
            },
            ..Default::default()
        });
    }

    fn draw(&mut self, drawer: &mut ComponentDrawer<'_>) {
        let size = drawer.size();
        let vw = size.width as usize;
        let vh = size.height as usize;
        if let Some(out) = &self.viewport_rows_out {
            out.store(vh.max(1), Ordering::Relaxed);
        }
        if vw == 0 || vh == 0 {
            return;
        }

        let total_lines: usize = self.canvases.iter().map(|c| c.height()).sum();
        let show_scrollbar = total_lines > vh && vw >= 4;
        let content_w = if show_scrollbar { vw - 1 } else { vw };

        let max_scroll = total_lines.saturating_sub(vh);
        let from_bottom = self.scroll_from_bottom.min(max_scroll);
        let start_line = total_lines
            .saturating_sub(vh)
            .saturating_sub(from_bottom);
        let end_line = (start_line + vh).min(total_lines);

        let mut dst = drawer.canvas();

        let mut cursor_line = 0usize;
        for block_canvas in &self.canvases {
            let bh = block_canvas.height();
            let block_end = cursor_line + bh;
            if block_end <= start_line {
                cursor_line = block_end;
                continue;
            }
            if cursor_line >= end_line {
                break;
            }
            let src_start = start_line.saturating_sub(cursor_line);
            let src_end = (end_line - cursor_line).min(bh);
            let max_x = content_w.min(block_canvas.width());
            for src_y in src_start..src_end {
                let abs_line = cursor_line + src_y;
                let dst_y = (abs_line - start_line) as isize;
                for x in 0..max_x {
                    let selected = self.selection.is_some_and(|s| s.contains(abs_line, x));
                    let cell = block_canvas.cell(x, src_y);
                    if !selected && cell.is_none_or(CanvasCell::is_empty) {
                        continue;
                    }
                    if selected {
                        dst.set_background_color(x as isize, dst_y, 1, 1, SELECTION_BG);
                    } else if let Some(bg) = cell.and_then(|c| c.background_color) {
                        dst.set_background_color(x as isize, dst_y, 1, 1, bg);
                    }
                    if let Some(c) = cell {
                        if let (Some(txt), Some(style)) = (c.text(), c.text_style()) {
                            let mut st = *style;
                            if selected {
                                st.color = Some(Color::White);
                            }
                            dst.set_text(x as isize, dst_y, txt, st);
                        }
                        if let Some(url) = &c.hyperlink {
                            dst.set_hyperlink(x as isize, dst_y, 1, 1, Some(Arc::clone(url)));
                        }
                    }
                }
            }
            cursor_line = block_end;
        }

        if show_scrollbar {
            let thumb_size = (vh * vh / total_lines).clamp(1, vh);
            let thumb_pos = (start_line * (vh - thumb_size))
                .checked_div(max_scroll)
                .unwrap_or(0);
            let mut track_style = CanvasTextStyle::default();
            track_style.color = Some(COLOR_DIM);
            let mut thumb_style = CanvasTextStyle::default();
            thumb_style.color = Some(COLOR_MUTED);
            let sx = (vw - 1) as isize;
            for y in 0..vh {
                if y >= thumb_pos && y < thumb_pos + thumb_size {
                    dst.set_text(sx, y as isize, "┃", thumb_style);
                } else {
                    dst.set_text(sx, y as isize, "│", track_style);
                }
            }
        }

        if from_bottom > 0 && content_w >= 24 {
            let badge = format!(" ↓ {from_bottom} lines · End ");
            let bw = badge.chars().count();
            if bw < content_w {
                let bx = (content_w - bw) as isize;
                let by = (vh - 1) as isize;
                dst.set_background_color(bx, by, bw, 1, Color::Rgb { r: 38, g: 44, b: 56 });
                let mut badge_style = CanvasTextStyle::default();
                badge_style.color = Some(ACCENT_PRIMARY);
                badge_style.weight = Weight::Bold;
                dst.set_text(bx, by, &badge, badge_style);
            }
        }
    }
}
