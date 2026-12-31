use gpui_kit::base::input::{InlineToken, InputContent};

use crate::i18n::Locale;

const PASTE_ID_PREFIX: &str = "composer-paste-";

/// The input widget owns the paste as an atomic edit, including Undo and Redo.
/// Escaped backing text allows the capsule to travel with the draft snapshot.
pub(super) fn paste_token(text: &str, locale: Locale) -> Option<InlineToken> {
    let line_count = text.lines().count();
    if line_count < 5 {
        return None;
    }
    let encoded = serde_json::to_string(text)
        .ok()?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let id = format!("{PASTE_ID_PREFIX}{}", uuid::Uuid::new_v4());
    let label = match locale {
        Locale::EnUs => format!("[Pasted {line_count} lines]"),
        Locale::ZhCn => format!("[已粘贴 {line_count} 行]"),
    };
    Some(InlineToken::new(id, encoded).with_label(label))
}

pub(crate) fn expanded_paste_text(content: &InputContent) -> String {
    let mut text = content.text().to_string();
    for span in content.tokens().iter().rev() {
        let token = span.token();
        if token.id().starts_with(PASTE_ID_PREFIX)
            && let Ok(original) = serde_json::from_str::<String>(token.text())
        {
            text.replace_range(span.range(), &original);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_capsule_preserves_multiline_text_and_surrounding_draft() {
        let body = "一\nquoted: \"text\"\r\n\\slash\n\u{2028}separator\nlast line\n";
        let token = paste_token(body, Locale::EnUs).unwrap();
        assert_eq!(token.label().as_ref(), "[Pasted 5 lines]");
        let zh_token = paste_token(body, Locale::ZhCn).unwrap();
        assert_eq!(zh_token.label().as_ref(), "[已粘贴 5 行]");
        let text = format!("before {} after", token.text());
        let range = 7..7 + token.text().len();
        let draft = InputContent::new(text).with_token(range, token).unwrap();
        assert_eq!(expanded_paste_text(&draft), format!("before {body} after"));
        assert_eq!(
            expanded_paste_text(&InputContent::new("before  after")),
            "before  after"
        );
    }
}
