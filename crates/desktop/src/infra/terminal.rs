use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Config as TermConfig;
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalColor {
    DefaultFg,
    DefaultBg,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: TerminalColor,
    pub bg: TerminalColor,
    pub bold: bool,
    pub dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRenderLine {
    pub row: usize,
    pub spans: Vec<TerminalSpan>,
}

struct TermDims {
    columns: usize,
    screen_lines: usize,
}

impl Dimensions for TermDims {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

/// Real `alacritty_terminal` VT100/ANSI emulator backing the T3 Code terminal drawer.
pub struct EmbeddedTerminal {
    pub id: String,
    pub title: String,
    pub cwd: String,
    cols: usize,
    rows: usize,
    term: Term<VoidListener>,
    processor: Processor,
}

impl EmbeddedTerminal {
    pub fn new(id: impl Into<String>, title: impl Into<String>, cwd: impl Into<String>) -> Self {
        let cols = 108;
        let rows = 18;
        let dims = TermDims {
            columns: cols,
            screen_lines: rows,
        };
        let mut instance = Self {
            id: id.into(),
            title: title.into(),
            cwd: cwd.into(),
            cols,
            rows,
            term: Term::new(TermConfig::default(), &dims, VoidListener),
            processor: Processor::new(),
        };
        instance.feed_banner();
        instance
    }

    fn feed_banner(&mut self) {
        let banner = format!(
            "\x1b[1;36mqioqio-desktop\x1b[0m \x1b[90m· alacritty_terminal v0.26 · mock pty ({})\x1b[0m\r\n\
             \x1b[32m➜\x1b[0m \x1b[1;34m{}\x1b[0m \x1b[35mgit:(t3code/gpui-desktop)\x1b[0m Type \x1b[33mhelp\x1b[0m, \x1b[33mgit status\x1b[0m, \x1b[33mcargo test\x1b[0m, or \x1b[33mansi\x1b[0m\r\n",
            self.title, self.cwd
        );
        self.feed_bytes(banner.as_bytes());
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(20);
        let rows = rows.max(4);
        self.cols = cols;
        self.rows = rows;
        let dims = TermDims {
            columns: cols,
            screen_lines: rows,
        };
        self.term.resize(dims);
    }

    pub fn clear(&mut self) {
        self.feed_bytes(b"\x1b[2J\x1b[H");
    }

    pub fn cursor_position(&self) -> (usize, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    pub fn inject_mock_build_burst(&mut self) {
        let stream = "\r\n\x1b[1;32m   Compiling\x1b[0m qioqio-core v0.7.0\r\n\
                      \x1b[1;32m   Compiling\x1b[0m qioqio-desktop v0.7.0\r\n\
                      \x1b[1;36m    Finished\x1b[0m `dev` profile [unoptimized + debuginfo] in 1.42s\r\n\
                      \x1b[1;32m     Running\x1b[0m unittests src/lib.rs (24 passed; 0 failed)\r\n";
        self.feed_bytes(stream.as_bytes());
    }

    pub fn execute_mock_command(&mut self, raw_cmd: &str) {
        let cmd = raw_cmd.trim();
        let prompt_line = format!(
            "\x1b[32m➜\x1b[0m \x1b[1;34m{}\x1b[0m \x1b[37m{}\x1b[0m\r\n",
            self.cwd, cmd
        );
        self.feed_bytes(prompt_line.as_bytes());

        match cmd {
            "" => {}
            "clear" | "cls" => {
                self.clear();
            }
            "help" => {
                self.feed_bytes(
                    b"\x1b[1;33mMock Shell Commands:\x1b[0m\r\n\
                      \x1b[36m  git status\x1b[0m    Inspect worktree dirty files\r\n\
                      \x1b[36m  git log\x1b[0m       Show recent checkpoint commits\r\n\
                      \x1b[36m  cargo test\x1b[0m    Simulate workspace test suite\r\n\
                      \x1b[36m  ls\x1b[0m            List workspace crates\r\n\
                      \x1b[36m  ansi\x1b[0m          Render 16-color + RGB truecolor test\r\n\
                      \x1b[36m  clear\x1b[0m         Clear terminal screen\r\n",
                );
            }
            "ls" => {
                self.feed_bytes(
                    b"\x1b[1;34madapters/\x1b[0m  \x1b[1;34mcli/\x1b[0m  \x1b[1;34mcore/\x1b[0m  \x1b[1;34mdaemon/\x1b[0m  \x1b[1;32mdesktop/\x1b[0m  \x1b[1;34mevals/\x1b[0m  \x1b[1;34mllm/\x1b[0m  \x1b[1;34mplugins/\x1b[0m  \x1b[1;34mprofiles/\x1b[0m  \x1b[1;34msandbox/\x1b[0m  \x1b[1;34mtools/\x1b[0m\r\n",
                );
            }
            "git status" => {
                self.feed_bytes(
                    b"On branch \x1b[1;35mt3code/gpui-desktop\x1b[0m\r\n\
                      Changes to be committed:\r\n\
                      \x1b[32m\tmodified:   crates/core/src/engine.rs\x1b[0m\r\n\
                      Changes not staged for commit:\r\n\
                      \x1b[31m\tmodified:   apps/web/src/components/DiffPanel.tsx\x1b[0m\r\n\
                      Untracked files:\r\n\
                      \x1b[33m\tprofiles/scenarios/software-dev.toml\x1b[0m\r\n",
                );
            }
            "git log" => {
                self.feed_bytes(
                    b"\x1b[33m9f2a1c4\x1b[0m (HEAD -> t3code/gpui-desktop) feat(desktop): add T3 Code GPUI shell\r\n\
                      \x1b[33m7b0e8d1\x1b[0m (refs/t3/checkpoints/turn-2) checkpoint: durable pre-turn snapshot\r\n\
                      \x1b[33m4c11a90\x1b[0m (main) chore: release v0.7.0\r\n",
                );
            }
            "cargo test" | "cargo check" => {
                self.inject_mock_build_burst();
            }
            "ansi" => {
                self.feed_bytes(
                    b"\x1b[31mRED \x1b[32mGREEN \x1b[33mYELLOW \x1b[34mBLUE \x1b[35mMAGENTA \x1b[36mCYAN \x1b[38;2;99;102;241mTRUECOLOR-INDIGO\x1b[0m\r\n",
                );
            }
            other => {
                let msg = format!(
                    "\x1b[90m[mock-pty]\x1b[0m executed `{other}` -> \x1b[32mexit 0\x1b[0m\r\n"
                );
                self.feed_bytes(msg.as_bytes());
            }
        }
    }

    /// Extracts visible grid rows from `alacritty_terminal::Term` into merged styled spans.
    pub fn snapshot_lines(&self) -> Vec<TerminalRenderLine> {
        let grid = self.term.grid();
        let mut lines = Vec::with_capacity(self.rows);

        for row in 0..self.rows {
            let line = Line(row as i32);
            let mut spans: Vec<TerminalSpan> = Vec::new();
            for col in 0..self.cols {
                let cell = &grid[line][Column(col)];
                if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut fg = map_color(cell.fg, true);
                let mut bg = map_color(cell.bg, false);
                if cell.flags.contains(CellFlags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let bold = cell.flags.contains(CellFlags::BOLD);
                let dim = cell.flags.contains(CellFlags::DIM);

                if let Some(last) = spans.last_mut()
                    && last.fg == fg
                    && last.bg == bg
                    && last.bold == bold
                    && last.dim == dim
                {
                    last.text.push(cell.c);
                } else {
                    let mut text = String::with_capacity(16);
                    text.push(cell.c);
                    spans.push(TerminalSpan {
                        text,
                        fg,
                        bg,
                        bold,
                        dim,
                    });
                }
            }

            // Trim trailing default-background whitespace for clean rendering.
            while let Some(last) = spans.last_mut() {
                if last.bg == TerminalColor::DefaultBg {
                    let trimmed = last.text.trim_end_matches(' ');
                    if trimmed.is_empty() {
                        spans.pop();
                    } else {
                        last.text.truncate(trimmed.len());
                        break;
                    }
                } else {
                    break;
                }
            }

            lines.push(TerminalRenderLine { row, spans });
        }

        // Trim trailing completely blank lines while preserving at least one visible line.
        while lines.len() > 1 && lines.last().is_some_and(|l| l.spans.is_empty()) {
            lines.pop();
        }
        lines
    }

    pub fn plain_text_snapshot(&self) -> String {
        self.snapshot_lines()
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|s| s.text)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn map_color(color: AnsiColor, is_fg: bool) -> TerminalColor {
    match color {
        AnsiColor::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
                TerminalColor::DefaultFg
            }
            NamedColor::Background => TerminalColor::DefaultBg,
            NamedColor::Black | NamedColor::DimBlack => TerminalColor::Ansi(0),
            NamedColor::Red | NamedColor::DimRed => TerminalColor::Ansi(1),
            NamedColor::Green | NamedColor::DimGreen => TerminalColor::Ansi(2),
            NamedColor::Yellow | NamedColor::DimYellow => TerminalColor::Ansi(3),
            NamedColor::Blue | NamedColor::DimBlue => TerminalColor::Ansi(4),
            NamedColor::Magenta | NamedColor::DimMagenta => TerminalColor::Ansi(5),
            NamedColor::Cyan | NamedColor::DimCyan => TerminalColor::Ansi(6),
            NamedColor::White | NamedColor::DimWhite => TerminalColor::Ansi(7),
            NamedColor::BrightBlack => TerminalColor::Ansi(8),
            NamedColor::BrightRed => TerminalColor::Ansi(9),
            NamedColor::BrightGreen => TerminalColor::Ansi(10),
            NamedColor::BrightYellow => TerminalColor::Ansi(11),
            NamedColor::BrightBlue => TerminalColor::Ansi(12),
            NamedColor::BrightMagenta => TerminalColor::Ansi(13),
            NamedColor::BrightCyan => TerminalColor::Ansi(14),
            NamedColor::BrightWhite => TerminalColor::Ansi(15),
            NamedColor::Cursor => {
                if is_fg {
                    TerminalColor::DefaultFg
                } else {
                    TerminalColor::DefaultBg
                }
            }
        },
        AnsiColor::Indexed(idx) => TerminalColor::Ansi(idx),
        AnsiColor::Spec(rgb) => TerminalColor::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alacritty_terminal_parses_ansi_colors_and_commands() {
        let mut term = EmbeddedTerminal::new("t-1", "zsh", "~/qioqio-harness");
        term.clear();
        term.execute_mock_command("ansi");
        let lines = term.snapshot_lines();
        let has_rgb = lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.fg == TerminalColor::Rgb(99, 102, 241) && s.text.contains("TRUECOLOR"))
        });
        assert!(has_rgb, "expected RGB truecolor span in alacritty grid");

        term.execute_mock_command("git status");
        let text = term.plain_text_snapshot();
        assert!(text.contains("t3code/gpui-desktop"));
        assert!(text.contains("crates/core/src/engine.rs"));

        term.clear();
        let after_clear = term.plain_text_snapshot();
        assert!(after_clear.trim().is_empty());
    }
}
