//! Claude Code-style Vim Normal-mode key handler for [`ComposerCore`].

use iocraft::prelude::*;

use crate::ui_core::{ComposerCore, PasteExpandError, VimMode};
use crate::ui_iocraft::composer_view::ComposerKeyOutcome;

/// Routes a non-Ctrl key event while `composer.vim_mode() == VimMode::Normal`.
pub fn handle_vim_normal_key(
    composer: &mut ComposerCore,
    key: &KeyEvent,
    is_busy: bool,
) -> ComposerKeyOutcome {
    if composer.vim_mode() != VimMode::Normal {
        return ComposerKeyOutcome::None;
    }
    match key.code {
        KeyCode::Esc => {
            if is_busy {
                ComposerKeyOutcome::CancelTurn
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::Enter => {
            let display_raw = composer.text().to_owned();
            match composer.expand_for_submit() {
                Ok(_) => {
                    composer.set_vim_insert();
                    ComposerKeyOutcome::Submit { display_raw }
                }
                Err(PasteExpandError::Blank) => ComposerKeyOutcome::None,
                Err(PasteExpandError::OrphanedLabel) => ComposerKeyOutcome::LocalHint(
                    "Paste capsule label was edited; re-paste before submitting.".to_owned(),
                ),
                Err(PasteExpandError::AmbiguousLabel) => ComposerKeyOutcome::LocalHint(
                    "Duplicate paste capsule label in prompt; keep each capsule unique.".to_owned(),
                ),
            }
        }
        KeyCode::Char('i') => {
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('a') => {
            composer.move_right();
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('I') => {
            composer.move_home();
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('A') => {
            composer.move_to_end();
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('o') => {
            composer.move_to_end();
            composer.newline();
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('h') | KeyCode::Left => {
            composer.move_left();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('l') | KeyCode::Right => {
            composer.move_right();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if composer.cursor_row_col().0 == 0 {
                composer.history_prev();
            } else {
                composer.move_line_up();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if composer.cursor_row_col().0 + 1 >= composer.line_count() {
                composer.history_next();
            } else {
                composer.move_line_down();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('w') => {
            composer.move_word_right();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('b') => {
            composer.move_word_left();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('0') | KeyCode::Home => {
            composer.move_home();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('$') | KeyCode::End => {
            composer.move_to_end();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('x') => {
            composer.delete_char_forward();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('D') => {
            composer.set_text("");
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char('C') => {
            composer.set_text("");
            composer.set_vim_insert();
            ComposerKeyOutcome::Handled
        }
        _ => ComposerKeyOutcome::Handled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_iocraft::composer_view::handle_composer_terminal_event;

    fn press(code: KeyCode) -> TerminalEvent {
        TerminalEvent::Key(KeyEvent::new(KeyEventKind::Press, code))
    }

    #[test]
    fn vim_mode_esc_enters_normal_motions_and_edits_work() {
        let mut c = ComposerCore::new();
        c.set_vim_enabled(true);
        assert_eq!(c.vim_mode(), VimMode::Insert);
        c.insert_str("hello world");

        // Esc enters Normal mode without clearing draft.
        assert_eq!(
            handle_composer_terminal_event(&mut c, &press(KeyCode::Esc), false),
            ComposerKeyOutcome::Handled
        );
        assert_eq!(c.vim_mode(), VimMode::Normal);
        assert_eq!(c.text(), "hello world");

        // `0` jumps to start, `x` deletes 'h', `A` jumps to end and enters Insert.
        handle_composer_terminal_event(&mut c, &press(KeyCode::Char('0')), false);
        handle_composer_terminal_event(&mut c, &press(KeyCode::Char('x')), false);
        assert_eq!(c.text(), "ello world");
        handle_composer_terminal_event(&mut c, &press(KeyCode::Char('A')), false);
        assert_eq!(c.vim_mode(), VimMode::Insert);
        handle_composer_terminal_event(&mut c, &press(KeyCode::Char('!')), false);
        assert_eq!(c.text(), "ello world!");
    }
}
