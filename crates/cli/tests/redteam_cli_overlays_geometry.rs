//! Red-team regression suite: inline overlays, HUD formatters, interception target
//! extraction, and popup geometry under hostile Unicode / narrow terminal widths.

use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::SessionMetrics;
use qioqio_cli::interactive::hud::{
    SwarmHudState, estimate_context_window, format_compact_k, format_ctx_cache_badge,
    format_hud_plain,
};
use qioqio_cli::interactive::interception::{
    InterceptionBanner, extract_target_host, format_interception_banner_plain,
};
use qioqio_cli::ui_core::{
    ApprovalPrompt, ApprovalTier, AskUserPrompt, ConfirmKind, ConfirmPrompt, PopupItem, PopupKind,
    PopupMenuModel, SandboxBadge, TokenBudgetStatus, UiViewSnapshot,
};
use qioqio_cli::ui_iocraft::approval_view::{
    ApprovalCardState, AskUserCardState, ConfirmCardState, render_approval_card,
    render_ask_user_card, render_confirm_card,
};
use qioqio_cli::ui_iocraft::composer_view::render_popup_menu;
use qioqio_cli::ui_iocraft::hud::render_hud_bar;
use qioqio_cli::ui_iocraft::theme::render_element_to_plain;
use qioqio_core::TokenUsage;

const FAMILY: &str = "👨‍👩‍👧‍👦";
const CJK: &str = "中文测试全角字符ＡＢＣ１２３，。！？";
const GRAPHEME_CLUSTER: &str =
    "🇨🇳🇺🇸❤️e\u{301}\u{308}\u{1112}\u{1161}\u{11ab}ภาษาไทยक़्षि\u{200d}\u{fe0f}";
const CONTROL: &str = "a\0b\x07c\x1b[31md\x7fe\u{85}f\u{2028}g\u{2029}h\u{202e}i\tk";
const WIDTHS: &[usize] = &[10, 20, 40, 80, 120];

fn hostile() -> String {
    format!("{FAMILY}|{CJK}|{GRAPHEME_CLUSTER}|{CONTROL}")
}

#[test]
fn popup_and_inline_modals_survive_hostile_unicode_across_widths() {
    let h = hostile();
    let popup = PopupMenuModel {
        kind: PopupKind::Slash,
        items: (0..15)
            .map(|i| PopupItem {
                title: format!("/cmd{i}"),
                description: format!("{h} desc {i}"),
                detail: Some(format!("usage {i}")),
            })
            .collect(),
        selected: 10,
    };

    let approval = ApprovalCardState::new(ApprovalPrompt {
        id: 1,
        tier: ApprovalTier::Standard,
        tool_name: "write".to_owned(),
        target: h.clone(),
        reason: h.clone(),
        session_scope_label: "write".to_owned(),
    });
    let ask = AskUserCardState::new(AskUserPrompt {
        id: 2,
        question: h.clone(),
        options: vec![CJK.to_owned(), FAMILY.to_owned()],
        default_option: None,
        high_risk: false,
    });
    let confirm = ConfirmCardState::new(ConfirmPrompt {
        id: 3,
        kind: ConfirmKind::Distill,
        preview: format!("{h}\n{CJK}"),
    });
    let snap = UiViewSnapshot {
        model_id: format!("claude-sonnet-4-{CJK}"),
        reasoning_effort: Some("high".to_owned()),
        context_usage_pct: Some(92.0),
        token_budget_status: TokenBudgetStatus::NearLimit,
        sandbox_badge: SandboxBadge::Guard,
        sandbox_backend: Some("os".to_owned()),
        ..UiViewSnapshot::default()
    };

    for &w in WIDTHS {
        let mut p_el = render_popup_menu(&popup, w);
        let p_txt = render_element_to_plain(&mut p_el, w);
        assert!(!p_txt.contains('\u{FFFD}') && !p_txt.contains('\x1b'));

        let mut a_el = render_approval_card(&approval, w);
        assert!(!render_element_to_plain(&mut a_el, w).contains('\u{FFFD}'));

        let mut q_el = render_ask_user_card(&ask, w);
        assert!(!render_element_to_plain(&mut q_el, w).contains('\u{FFFD}'));

        let mut c_el = render_confirm_card(&confirm, w);
        assert!(!render_element_to_plain(&mut c_el, w).contains('\u{FFFD}'));

        let mut h_el = render_hud_bar(&snap, w);
        let h_txt = render_element_to_plain(&mut h_el, w);
        assert!(!h_txt.contains('\u{FFFD}'));
        assert_eq!(h_txt.lines().count(), 1, "HUD must remain single-line at width {w}:\n{h_txt}");
    }
}

#[test]
fn hud_plain_and_interception_target_extraction_reject_malformed_hosts() {
    let mut hud = SwarmHudState::default();
    hud.set_lane(&hostile(), &hostile());
    let metrics = SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "claude-sonnet-4".to_owned(),
        step_count: 3,
        usage: TokenUsage {
            input_tokens: 1000,
            output_tokens: 250,
            cached_tokens: 800,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.8,
        head_event_id: None,
    };
    let _ = format_hud_plain(&hud, &metrics, Locale::EnUs);
    let _ = format_hud_plain(&hud, &metrics, Locale::ZhCn);
    assert!(estimate_context_window("claude-sonnet-4") > 0);
    assert!(!format_compact_k(12_345).is_empty());
    assert!(format_ctx_cache_badge(&hud, &metrics, Locale::EnUs).contains("Ctx"));

    let banner = InterceptionBanner::from_net_event("api.example.com:443", "blocked");
    let plain = format_interception_banner_plain(&banner, Locale::EnUs);
    assert!(plain.contains("api.example.com"));

    for bad in ["", "*", "*.example.com", "169.254.169.254:80", "metadata.google.internal"] {
        assert!(extract_target_host(bad).is_err(), "must reject {bad:?}");
    }
    assert_eq!(extract_target_host("api.example.com:443").unwrap(), "api.example.com");
}
