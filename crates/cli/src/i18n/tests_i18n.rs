use super::{Locale, TextKey, detect_locale_with, tr};
use crate::interactive::slash::{
    SLASH_COMMANDS, SlashCommand, format_help_text_for, parse_slash_command_localized,
};

#[test]
fn locale_parse_and_detect_precedence_and_fallback() {
    assert_eq!(Locale::parse("en"), Some(Locale::EnUs));
    assert_eq!(Locale::parse("en-US"), Some(Locale::EnUs));
    assert_eq!(Locale::parse("zh"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("zh-CN"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("中文"), Some(Locale::ZhCn));
    assert_eq!(Locale::parse("fr_FR.UTF-8"), None);
    assert_eq!(Locale::parse(""), None);

    // Priority: QIOQIO_LANG > configured > LC_ALL > LC_MESSAGES > LANG > EnUs
    assert_eq!(
        detect_locale_with(Some("zh-CN"), Some("en-US"), Some("zh_CN.UTF-8"), None, None),
        Locale::EnUs
    );
    assert_eq!(
        detect_locale_with(Some("zh-CN"), None, Some("en_US.UTF-8"), None, None),
        Locale::ZhCn
    );
    assert_eq!(
        detect_locale_with(None, None, Some("zh_CN.UTF-8"), None, Some("C.UTF-8")),
        Locale::ZhCn
    );
    assert_eq!(
        detect_locale_with(Some("xx-BOGUS"), None, Some("fr_FR.UTF-8"), None, Some("")),
        Locale::EnUs
    );
    assert_eq!(
        detect_locale_with(Some("xx-BOGUS"), None, None, Some("zh_SG.UTF-8"), None),
        Locale::ZhCn
    );
}

#[test]
fn bilingual_catalog_non_empty_and_slash_literals_invariant_in_zh_cn() {
    for key in [
        TextKey::TranscriptTitle,
        TextKey::CacheLabel,
        TextKey::StateIdle,
        TextKey::HelpHeader,
        TextKey::SetupBanner,
        TextKey::DoctorHeader,
    ] {
        assert!(!tr(Locale::EnUs, key).is_empty());
        assert!(!tr(Locale::ZhCn, key).is_empty());
    }

    let zh_help = format_help_text_for(Locale::ZhCn);
    for cmd in [
        "/setup", "/settings", "/plugins", "/model", "/provider", "/login", "/logout", "/effort",
        "/status", "/doctor", "/rewind", "/distill", "/new", "/resume", "/copy", "/stats",
        "/tree", "/bb", "/compact", "/help", "/quit", "/lang",
    ] {
        assert!(
            zh_help.contains(cmd),
            "zh-CN /help missing English literal {cmd}:\n{zh_help}"
        );
        assert!(SLASH_COMMANDS.iter().any(|s| s.name == cmd));
    }
    assert!(zh_help.contains("帮助") || zh_help.contains("设置"));

    let err_zh = parse_slash_command_localized("/帮助", Locale::ZhCn).unwrap_err();
    assert!(err_zh.contains("未知") && err_zh.contains("/help"));
    assert_eq!(
        parse_slash_command_localized("  /HELP  ", Locale::ZhCn),
        Ok(Some(SlashCommand::Help))
    );
}
