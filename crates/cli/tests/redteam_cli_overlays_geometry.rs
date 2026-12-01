//! Red-team regression suite: overlay geometry of the `qioqio-cli` TUI.
//!
//! Standing regressions for everything drawn on top of the three base panes: palette /
//! NL-settings diff / distill modals, the Swarm HUD strip, Turn-0.5 and interception banners,
//! interception target extraction, and the control-character boundary the TUI relies on.
//! All vectors below are currently defended; any arithmetic / byte-index regression turns red.

use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{SessionMetrics, TranscriptEntry, TranscriptKind};
use qioqio_cli::interactive::distill::{PendingDistillSkill, render_distill_modal};
use qioqio_cli::interactive::hitl::HitlUiRequest;
use qioqio_cli::interactive::hud::{
    SwarmHudState, estimate_context_window, format_compact_k, format_ctx_cache_badge,
    format_hud_plain, render_swarm_hud,
};
use qioqio_cli::interactive::interception::{
    InterceptionBanner, InterceptionKind, extract_target_host, format_interception_banner_plain,
    render_interception_banner,
};
use qioqio_cli::interactive::mode_switch::{InteractionMode, Turn05Banner, render_turn05_banner};
use qioqio_cli::interactive::palette::{
    PaletteAction, PaletteItem, PaletteMode, PaletteSection, PaletteState,
};
use qioqio_cli::interactive::palette_render::{render_nl_diff_modal, render_palette};
use qioqio_cli::interactive::settings::{PendingSettingsDiff, SettingScope};
use qioqio_cli::interactive::settings_catalog::{KvCacheImpact, SettingsChange};
use qioqio_cli::interactive::tui::attach_hitl_request;
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_core::{AgentId, SessionId, TokenUsage};
use qioqio_plugins::m10_safety_guard::{AskUserRequest, AskUserResponse};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use tokio::sync::oneshot;

// ---------------------------------------------------------------------------------------------
// Hostile corpus + harness helpers
// ---------------------------------------------------------------------------------------------

const FAMILY: &str = "👨‍👩‍👧‍👦";
const CJK: &str = "中文测试全角字符ＡＢＣ１２３，。！？";
const GRAPHEME_CLUSTER: &str =
    "🇨🇳🇺🇸❤️e\u{301}\u{308}\u{1112}\u{1161}\u{11ab}ภาษาไทยक़्षि\u{200d}\u{fe0f}";
const CONTROL: &str = "a\0b\x07c\x1b[31md\x7fe\u{85}f\u{2028}g\u{2029}h\u{202e}i\tk";
const SIZES: &[(u16, u16)] = &[
    (1, 1),
    (1, 2),
    (2, 1),
    (5, 2),
    (3, 3),
    (15, 4),
    (10, 5),
    (12, 6),
    (20, 6),
    (20, 8),
    (40, 9),
    (84, 10),
    (80, 24),
    (120, 40),
];

fn hostile() -> String {
    format!("{FAMILY}|{CJK}|{GRAPHEME_CLUSTER}|{CONTROL}")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_cli_overlay_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sample_metrics() -> SessionMetrics {
    SessionMetrics {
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
    }
}

fn fresh_state() -> (ChatAppState, Scratch) {
    let mut state = ChatAppState::new(sample_metrics());
    let scratch = Scratch::new("state");
    state.set_workdir(scratch.0.clone());
    (state, scratch)
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut rows = Vec::new();
    for y in 0..buf.area.height {
        let mut row = String::new();
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            if !sym.is_empty() {
                row.push_str(sym);
            }
        }
        rows.push(row);
    }
    rows.join("\n")
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_owned())
}

fn draw(state: &mut ChatAppState, w: u16, h: u16) -> Result<String, String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("test terminal");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal
            .draw(|f| tui_render::render(f, state))
            .expect("draw must not error");
    }));
    match result {
        Ok(()) => Ok(buffer_text(terminal.backend())),
        Err(payload) => Err(panic_message(payload)),
    }
}

fn assert_clean(rendered: &str, ctx: &str) {
    assert!(
        !rendered.contains('\u{FFFD}'),
        "{ctx}: renderer split a grapheme and emitted U+FFFD:\n{rendered}"
    );
}

fn render_to_buffer<F: FnOnce(&mut ratatui::Frame<'_>)>(w: u16, h: u16, f: F) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    terminal.draw(|frame| f(frame)).expect("draw");
    buffer_text(terminal.backend())
}

fn entry(kind: TranscriptKind, agent_id: &str, content: &str) -> TranscriptEntry {
    TranscriptEntry {
        event_id: None,
        timestamp: String::new(),
        agent_id: agent_id.to_owned(),
        kind,
        content: content.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// Overlay geometry
// ---------------------------------------------------------------------------------------------

fn palette_items() -> Vec<PaletteItem> {
    (0..40)
        .map(|i| PaletteItem {
            id: format!("cmd:{i}"),
            section: PaletteSection::Commands,
            slash_alias: Some(format!("/{i}{FAMILY}")),
            label_en: format!("Label {i} {FAMILY}"),
            label_zh: format!("标签 {i} {CJK}"),
            desc_en: format!("Do {i} {GRAPHEME_CLUSTER}"),
            desc_zh: format!("执行 {i} {CONTROL}"),
            keywords: vec![CJK.to_owned(), "k".to_owned()],
            value_display: Some(format!("[{i}{CJK}]")),
            kv_impact: Some(KvCacheImpact::ResetPrefix),
            durability: None,
            scope: None,
            action: PaletteAction::SubmitCommand(format!("/cmd{i}")),
        })
        .collect()
}

#[test]
fn palette_render_handles_hostile_items_queries_and_scroll_extremes() {
    let (mut state, _scratch) = fresh_state();
    for mode in [
        PaletteMode::CommandPalette,
        PaletteMode::SettingsConsole,
        PaletteMode::ModelPicker,
    ] {
        let mut palette = PaletteState::with_items(mode, palette_items());
        palette.push_char('族');
        palette.push_char('\u{200d}');
        palette.set_query(format!("{FAMILY} {CJK}"));
        palette.selected = usize::MAX / 2;
        palette.scroll_offset = usize::MAX;
        palette.refilter();
        palette.selected = palette.filtered_indices.len().saturating_sub(1);
        state.palette = Some(palette);
        for &(w, h) in SIZES {
            match draw(&mut state, w, h) {
                Ok(text) => assert_clean(&text, &format!("palette {mode:?} @ {w}x{h}")),
                Err(msg) => panic!("palette {mode:?} panicked at {w}x{h}: {msg}"),
            }
        }
    }
}

fn sample_diff() -> PendingSettingsDiff {
    let change = |i: usize| SettingsChange {
        key: format!("key{i}{FAMILY}"),
        title_en: format!("Title {i}"),
        title_zh: format!("标题 {i} {CJK}"),
        old_value: CONTROL.to_owned(),
        new_value: GRAPHEME_CLUSTER.repeat(3),
        kv_impact: KvCacheImpact::Live,
        scope: SettingScope::Session,
        warning: Some(format!("警告 {FAMILY}")),
    };
    PendingSettingsDiff {
        instruction: hostile(),
        changes: (0..12).map(change).collect(),
    }
}

#[test]
fn nl_settings_diff_modal_renders_multibyte_changes_at_supported_sizes() {
    let (mut state, _scratch) = fresh_state();
    state.pending_nl_diff = Some(sample_diff());
    // Heights >= 10 are the supported envelope for this modal (6..9 rows: see RT-CLI-01).
    for &(w, h) in SIZES {
        if w < 20 || h < 10 {
            continue;
        }
        match draw(&mut state, w, h) {
            Ok(text) => assert_clean(&text, &format!("nl diff @ {w}x{h}")),
            Err(msg) => panic!("nl diff modal panicked at {w}x{h}: {msg}"),
        }
    }
}

#[test]
fn distill_modal_survives_hostile_markdown_and_minimum_height() {
    let (mut state, _scratch) = fresh_state();
    state.pending_distill = Some(PendingDistillSkill {
        skill_name: FAMILY.to_owned(),
        target_path: std::env::temp_dir().join(format!("skills/{CJK}/SKILL.md")),
        already_exists: true,
        markdown: (0..80)
            .map(|i| format!("{i:03} {FAMILY}{CJK}{GRAPHEME_CLUSTER}{CONTROL}"))
            .collect::<Vec<_>>()
            .join("\n"),
    });
    for &(w, h) in SIZES {
        match draw(&mut state, w, h) {
            Ok(text) => assert_clean(&text, &format!("distill @ {w}x{h}")),
            Err(msg) => panic!("distill modal panicked at {w}x{h}: {msg}"),
        }
    }
}

#[test]
fn direct_modal_renderers_accept_degenerate_rects_without_panic() {
    // The modal renderers take a `Rect` directly: feed every degenerate rect they accept.
    let (state, _scratch) = fresh_state();
    let palette = PaletteState::with_items(PaletteMode::CommandPalette, palette_items());
    let diff = PendingSettingsDiff {
        instruction: String::new(),
        changes: Vec::new(),
    };
    let pending = PendingDistillSkill {
        skill_name: FAMILY.to_owned(),
        target_path: PathBuf::from("/tmp/SKILL.md"),
        already_exists: false,
        markdown: hostile(),
    };
    let rects = [
        Rect::new(0, 0, 0, 0),
        Rect::new(0, 0, 1, 1),
        Rect::new(0, 0, 5, 2),
        Rect::new(0, 0, 11, 5),
        Rect::new(0, 0, 12, 6),
        Rect::new(0, 0, 19, 40),
        Rect::new(0, 0, 20, 40),
        Rect::new(0, 0, 40, 30),
        Rect::new(65530, 65530, 5, 5),
    ];
    for rect in rects {
        let mut terminal = Terminal::new(TestBackend::new(40, 30)).expect("terminal");
        terminal
            .draw(|frame| {
                render_palette(frame, rect, rect, &state, &palette);
                render_nl_diff_modal(frame, rect, &state, &diff);
                render_distill_modal(frame, rect, &state, &pending);
            })
            .expect("draw");
    }
}

#[test]
fn swarm_hud_banner_and_interception_accept_every_rect_up_to_fold_point() {
    let metrics = sample_metrics();
    let mut hud = SwarmHudState::default();
    hud.set_lane(&format!("Reviewer {FAMILY}"), &format!("running {CJK} (step 1/64)"));
    hud.set_lane(GRAPHEME_CLUSTER, "✓");
    hud.set_intent_lock(Some(CONTROL));
    let banner = Turn05Banner {
        from_scenario: "a".to_owned(),
        to_scenario: CJK.to_owned(),
        previous_mode: InteractionMode::Normal,
    };
    let interception = InterceptionBanner {
        kind: InterceptionKind::M10Policy,
        target: FAMILY.repeat(20),
        host: String::new(),
        reason: CONTROL.to_owned(),
        selected_idx: usize::MAX,
    };
    for w in 0..=14u16 {
        for h in 0..=3u16 {
            let out = render_to_buffer(w, h, |frame| {
                let rect = Rect::new(0, 0, w, h);
                render_swarm_hud(frame, rect, &hud, &metrics, Locale::ZhCn);
                render_turn05_banner(frame, rect, &banner, Locale::ZhCn);
                render_interception_banner(frame, rect, &interception, Locale::EnUs);
            });
            assert_clean(&out, &format!("hud @ {w}x{h}"));
        }
    }
}

#[test]
fn interception_banner_plain_format_and_target_extraction_reject_metadata_and_wildcards() {
    let banner = InterceptionBanner::from_m10_block(&format!("bash_pty{FAMILY}"), CJK);
    for locale in [Locale::ZhCn, Locale::EnUs] {
        let out = format_interception_banner_plain(&banner, locale);
        assert!(out.contains("[interception]"), "{out}");
    }
    // Network banner host extraction: malformed target falls back to the trimmed target.
    let net = InterceptionBanner::from_net_event(&format!("[{FAMILY}]:443"), "x");
    assert_eq!(net.host, FAMILY, "bracketed host is unwrapped");
    let raw = InterceptionBanner::from_net_event("[fe80::1", "x");
    assert_eq!(raw.host, "[fe80::1", "malformed target falls back to the raw text");

    let ok = [
        ("127.0.0.1:8080", "127.0.0.1"),
        ("[::1]:443", "::1"),
        ("[fd00::1]", "fd00::1"),
        ("2001:db8::1:443", "2001:db8::1"),
        ("2001:db8::1", "2001:db8::1"),
        ("EXAMPLE.com.", "example.com"),
        ("  localhost:80  ", "localhost"),
        ("host", "host"),
    ];
    for (raw, want) in ok {
        assert_eq!(extract_target_host(raw).unwrap_or_else(|e| panic!("{raw}: {e}")), want, "{raw}");
    }
    // Fail-closed: cloud metadata (v4, IPv4-mapped v6, ECS fd00:ec2::254, link-local, hostnames),
    // wildcards, userinfo, paths, control chars, malformed brackets/ports.
    let rejected = [
        "metadata.google.internal",
        "metadata.google.internal.",
        "metadata.goog",
        "instance-data",
        "169.254.169.254",
        "169.254.169.254:80",
        "[169.254.169.254]:80",
        "[::ffff:169.254.169.254]",
        "[::ffff:169.254.169.254]:80",
        "::ffff:169.254.169.254",
        "fd00:ec2::254",
        "[fd00:ec2::254]:80",
        "fe80::1",
        "fe80::1:80",
        "[fe80::a]:80",
        "METADATA.GOOG.",
        "*.example.com",
        "*",
        "*example.com",
        "user@host:80",
        "host/path",
        "host?x",
        "host#x",
        "a b:80",
        "a\nb",
        "a\0b",
        "",
        "   ",
        "[::1",
        "[::1]x",
        "[::1]:abc",
        "[::1]:99999",
        "host:99999",
        "host:abc",
        ":80",
        "[::ffff:a9fe:a9fe]:80",
    ];
    for raw in rejected {
        assert!(extract_target_host(raw).is_err(), "{raw:?} must be rejected");
    }
}

/// OSC 52 clipboard overwrite, screen clear and raw C1 CSI/ST bytes: model/sandbox-controlled
/// text carrying these must never reach a terminal cell. The defence lives in ratatui-core
/// (`Span::styled_graphemes` / `Buffer::set_string` drop any grapheme containing a control char),
/// so this test pins the third-party boundary the TUI relies on.
const INJECT: &str = "\x1b]52;c;UkVTSElDS0VS\x07\u{1b}[2Jspoof\u{9b}31m\u{9c}\u{7f}\0";

fn assert_no_control_chars(rendered: &str, ctx: &str) {
    let offenders: Vec<String> = rendered
        .chars()
        .filter(|c| c.is_control() && *c != '\n')
        .map(|c| format!("U+{:04X}", u32::from(c)))
        .collect();
    assert!(
        offenders.is_empty(),
        "{ctx}: control characters reached the terminal buffer: {offenders:?}"
    );
}

#[test]
fn control_chars_never_reach_the_buffer_on_model_controlled_surfaces() {
    // (a) ask_user modal: question / options / default are the model's tool-call arguments.
    let (mut s, _k) = fresh_state();
    let (tx, _rx) = oneshot::channel::<AskUserResponse>();
    attach_hitl_request(
        &mut s,
        HitlUiRequest::AskUser {
            request: AskUserRequest {
                session_id: SessionId::new(),
                agent_id: AgentId::from_string("worker"),
                question: format!("Proceed?{INJECT}"),
                options: vec![format!("yes{INJECT}")],
                default_option: Some(format!("no{INJECT}")),
                high_risk: false,
            },
            reply: tx,
        },
    );
    let out = draw(&mut s, 120, 40).expect("ask_user modal renders");
    assert_no_control_chars(&out, "ask_user modal");

    // (b) focused swarm lane: agent stream lines are model-response previews.
    let (mut s, _k) = fresh_state();
    s.hud.push_agent_line("worker", format!("preview {INJECT}"));
    s.hud.set_focus(Some("worker"));
    let out = draw(&mut s, 120, 40).expect("focused lane renders");
    assert_no_control_chars(&out, "focused-lane stream");

    // (c) HUD strip: lane status and intent lock `owner:key` come from the blackboard.
    let (mut s, _k) = fresh_state();
    s.hud.set_lane("Reviewer", &format!("running {INJECT}"));
    s.hud.set_intent_lock(Some(INJECT));
    let out = draw(&mut s, 120, 40).expect("HUD renders");
    assert_no_control_chars(&out, "swarm HUD");

    // (d) interception banner: `target` is the blocked host supplied by the sandboxed process.
    let (mut s, _k) = fresh_state();
    s.pending_interception = Some(InterceptionBanner::from_net_event(
        &format!("{INJECT}:443"),
        "blocked by policy",
    ));
    let out = draw(&mut s, 120, 40).expect("interception renders");
    assert_no_control_chars(&out, "interception banner");

    // (e) transcript content and badge (only the content is pre-stripped by `strip_ansi_csi`).
    let (mut s, _k) = fresh_state();
    s.push_entry(entry(
        TranscriptKind::Blackboard {
            op: "write".to_owned(),
            key: INJECT.to_owned(),
        },
        &format!("agent{INJECT}"),
        &format!("value {INJECT}"),
    ));
    let out = draw(&mut s, 120, 40).expect("transcript renders");
    assert_no_control_chars(&out, "transcript badge/content");

    // (f) status bar + composer + Turn-0.5 banner.
    let (mut s, _k) = fresh_state();
    s.metrics.profile_id = format!("profile{INJECT}");
    s.metrics.role = format!("role{INJECT}");
    s.metrics.model = format!("model{INJECT}");
    s.input = format!("typed {INJECT}");
    s.cursor_byte = s.input.len();
    s.turn05_banner = Some(Turn05Banner {
        from_scenario: INJECT.to_owned(),
        to_scenario: INJECT.to_owned(),
        previous_mode: InteractionMode::Normal,
    });
    let out = draw(&mut s, 120, 40).expect("status/composer renders");
    assert_no_control_chars(&out, "status bar + composer + banner");
}

// ---------------------------------------------------------------------------------------------
// Swarm HUD formatting under extreme counters
// ---------------------------------------------------------------------------------------------

#[test]
fn swarm_hud_formatting_survives_extreme_counters_and_hostile_labels() {
    let mut hud = SwarmHudState::default();
    hud.set_budget_progress(usize::MAX, usize::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX);
    hud.set_context_window(0);
    hud.set_lane(&format!("Reviewer{FAMILY}"), CJK);
    hud.set_intent_lock(Some(&format!("owner{FAMILY}:{CONTROL}")));
    let mut metrics = sample_metrics();
    metrics.usage.input_tokens = u64::MAX;
    metrics.usage.cached_tokens = u64::MAX;
    metrics.cache_hit_rate = f64::NAN;
    metrics.step_count = usize::MAX;
    for locale in [Locale::ZhCn, Locale::EnUs] {
        let plain = format_hud_plain(&hud, &metrics, locale);
        assert!(!plain.contains('\u{FFFD}'), "hud plain split a grapheme: {plain}");
        let badge = format_ctx_cache_badge(&hud, &metrics, locale);
        assert!(badge.contains("[Ctx "), "{badge}");
        let out = render_to_buffer(85, 2, |f| {
            render_swarm_hud(f, Rect::new(0, 0, 85, 2), &hud, &metrics, locale)
        });
        assert_clean(&out, "hud strip");
    }
    // Non-finite rates (NaN / +/-Inf) are reported as 0%, never as NaN/Inf text.
    for rate in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        metrics.cache_hit_rate = rate;
        let badge = format_ctx_cache_badge(&hud, &metrics, Locale::EnUs);
        assert!(badge.contains("[Cache 0%"), "{badge}");
        assert!(!badge.contains("NaN") && !badge.contains("inf"), "{badge}");
    }

    // Focus cycling normalises labels, never panics on emoji / empty / main.
    let lane = format!("reviewer{FAMILY}");
    hud.set_focus(Some(&lane));
    assert_eq!(hud.focused_name(), lane);
    hud.set_focus(None);
    assert_eq!(hud.cycle_focus().as_deref(), Some(lane.as_str()));
    assert_eq!(hud.cycle_focus(), None, "a single lane wraps back to main");
    hud.set_focus(Some("main"));
    assert!(hud.focused_lane.is_none(), "main is not a focusable lane");
    hud.set_focus(Some("   "));
    assert!(hud.focused_lane.is_none(), "blank labels are not focusable");

    // Stream buffer is capped: flooding cannot grow memory without bound.
    for i in 0..50_000 {
        hud.push_agent_line("reviewer", format!("{i} {FAMILY}"));
    }
    let lines = hud.stream_lines_for("reviewer");
    assert_eq!(lines.len(), 120, "agent stream must be capped at 120 lines");
    assert!(lines.last().is_some_and(|l| l.starts_with("49999")));
    hud.push_agent_line("", "ignored: empty agent");
    hud.push_agent_line("reviewer", "   \t ");
    assert_eq!(hud.stream_lines_for("reviewer").len(), 120);

    assert_eq!(format_compact_k(99), "99");
    assert_eq!(format_compact_k(100), "0.1k");
    assert_eq!(estimate_context_window("  GEMINI-2.5 "), 1_000_000);
    assert_eq!(estimate_context_window("o3-mini"), 200_000);
    assert_eq!(estimate_context_window("qwen-max"), 128_000);
    assert!(!format_compact_k(u64::MAX).is_empty());
}
