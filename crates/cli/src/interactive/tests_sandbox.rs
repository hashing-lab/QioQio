//! Tests for the denylist-only default-on `guard` sandbox posture: mode resolution,
//! zero-allowlist provisioning, `/sandbox` hot-switching (`guard|strict|off|allow
//! <path>|cross-warn`), and the HUD badge.

use qioqio_profiles::UserAuxConfig;
use qioqio_sandbox::SandboxMode;
use serde_json::json;

use super::tests::{TempDirGuard, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController,
};
use crate::wiring::plugin_configs::{
    apply_sandbox_mode_override, build_m06_sandbox_config, build_local_sandbox_config,
    resolve_sandbox_mode,
};

#[test]
fn sandbox_mode_resolution_defaults_and_cli_overrides() {
    let profile = load_local_test_profile(&[]);
    assert_eq!(
        resolve_sandbox_mode(&profile),
        SandboxMode::Guard,
        "default profile resolves to the denylist-only guard tier"
    );

    let mut profile = load_local_test_profile(&[]);
    apply_sandbox_mode_override(&mut profile, true, false);
    assert_eq!(resolve_sandbox_mode(&profile), SandboxMode::StrictUntrusted);

    let mut profile = load_local_test_profile(&[]);
    apply_sandbox_mode_override(&mut profile, true, true);
    assert_eq!(resolve_sandbox_mode(&profile), SandboxMode::Off, "--no-sandbox wins");

    let mut profile = load_local_test_profile(&[]);
    apply_sandbox_mode_override(&mut profile, false, false);
    assert_eq!(resolve_sandbox_mode(&profile), SandboxMode::Guard);

    // Legacy profiles using the old `workspace_write` string keep resolving to guard.
    let mut legacy = load_local_test_profile(&[]);
    legacy.sandbox.mode = "workspace_write".to_owned();
    assert_eq!(resolve_sandbox_mode(&legacy), SandboxMode::Guard);
}

#[test]
fn sandbox_default_profile_config_is_denylist_guard_with_red_lines() {
    let profile = load_local_test_profile(&[]);
    let ws = TempDirGuard::new("sandbox_cfg");
    let cfg = build_m06_sandbox_config(&profile, ws.path(), false);

    assert!(cfg.is_guard());
    assert!(cfg.network_allowed, "guard opens the network");
    assert!(!cfg.require_sandbox, "guard degrades instead of blocking");
    assert!(
        cfg.writable_paths.iter().any(|p| p == ws.path()),
        "workspace itself must be writable"
    );
    // Zero-allowlist posture: no toolchain-cache enumeration anywhere.
    assert!(
        !cfg.writable_paths.iter().any(|p| p.ends_with(".cargo/registry") || p.ends_with(".npm")),
        "guard must not enumerate toolchain caches: {:?}",
        cfg.writable_paths
    );
    // OS layer carries the write-only blacklist (reads stay open for subprocesses).
    assert!(
        cfg.denied_paths.iter().any(|p| p.ends_with(".ssh")),
        "~/.ssh must be deny-write"
    );
    assert!(
        cfg.denied_paths.iter().any(|p| p == std::path::Path::new("/etc")),
        "/etc must be deny-write"
    );
    assert!(
        cfg.denied_paths
            .iter()
            .any(|p| p.ends_with(".git/hooks")),
        ".git/hooks must be deny-write"
    );
    // App-layer persistence protection (HighRisk HITL tier).
    assert!(
        cfg.protected_write_paths
            .iter()
            .any(|p| p.ends_with(".cargo/bin")),
        "~/.cargo/bin must stay write-protected"
    );
    assert!(
        cfg.protected_write_paths
            .iter()
            .any(|p| p.ends_with("hooks")),
        ".git/hooks must stay write-protected"
    );
    assert!(
        cfg.cross_workspace_write_prompt,
        "cross-workspace reminder defaults on"
    );
    assert!(cfg.fallback_policy == qioqio_plugins::m06_sandbox_isolation::SandboxFallbackPolicy::Warn);

    // The OS sandbox config carries the deny-write-only posture.
    let local_cfg = build_local_sandbox_config(&profile);
    assert!(local_cfg.deny_write_only, "guard = deny-write-only OS posture");
    assert!(!local_cfg.fail_closed);

    // strict_untrusted: profile lists only, no deny-write posture, network off.
    let mut strict_profile = load_local_test_profile(&[]);
    apply_sandbox_mode_override(&mut strict_profile, true, false);
    let strict_cfg = build_m06_sandbox_config(&strict_profile, ws.path(), false);
    assert_eq!(strict_cfg.mode, SandboxMode::StrictUntrusted);
    assert!(!strict_cfg.network_allowed, "strict keeps the network closed");
    assert!(
        strict_cfg.writable_paths.iter().any(|p| p == ws.path()),
        "strict keeps the profile writable list"
    );
    assert!(
        !strict_cfg
            .denied_paths
            .iter()
            .any(|p| p == std::path::Path::new("/etc")),
        "strict uses the profile deny list, not the guard blacklist"
    );
    assert!(strict_cfg.protected_write_paths.is_empty());
    assert!(!build_local_sandbox_config(&strict_profile).deny_write_only);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandbox_slash_command_shows_status_and_hot_switches() {
    let ws = TempDirGuard::new("sandbox_slash");
    let mock = write_mock_script(
        ws.path(),
        "sandbox.json",
        json!({ "schema_version": 1, "turns": [] }),
    );
    let profile = load_local_test_profile(&[]);
    let cfg = ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("home")),
    };
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn controller");

    // Status display: default tier with backend + badge.
    let out = ctrl
        .execute_slash(crate::interactive::slash::SlashCommand::Sandbox(None))
        .await
        .expect("/sandbox");
    let crate::interactive::slash::SlashOutcome::Output(text) = out else {
        panic!("expected Output, got {out:?}");
    };
    // Backend is still "pending" before the first turn provisions the sandbox.
    assert!(text.contains("🛡"), "status shows a badge: {text}");
    assert!(text.contains("guard"));

    // Hot-switch to off → SandboxStatusChanged event with mode=off.
    let out = ctrl
        .execute_slash(crate::interactive::slash::SlashCommand::Sandbox(Some(
            "off".to_owned(),
        )))
        .await
        .expect("/sandbox off");
    let crate::interactive::slash::SlashOutcome::Output(text) = out else {
        panic!("expected Output, got {out:?}");
    };
    assert!(text.contains("off"), "switch notice: {text}");
    let mut saw_off = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let ControllerEvent::SandboxStatusChanged(status) = ev
            && status.mode == SandboxMode::Off
        {
            saw_off = true;
            break;
        }
    }
    assert!(saw_off, "SandboxStatusChanged(off) event missing");

    // Hot-switch back to guard.
    let out = ctrl
        .execute_slash(crate::interactive::slash::SlashCommand::Sandbox(Some(
            "guard".to_owned(),
        )))
        .await
        .expect("/sandbox guard");
    let crate::interactive::slash::SlashOutcome::Output(text) = out else {
        panic!("expected Output, got {out:?}");
    };
    assert!(text.contains("guard"), "{text}");

    // `allow <path>` records a session grant.
    let out = ctrl
        .execute_slash(crate::interactive::slash::SlashCommand::Sandbox(Some(
            format!("allow {}", ws.path().join("extra").display()),
        )))
        .await
        .expect("/sandbox allow");
    let crate::interactive::slash::SlashOutcome::Output(text) = out else {
        panic!("expected Output, got {out:?}");
    };
    assert!(text.contains("Granted") || text.contains("授予"), "{text}");

    // `cross-warn off` toggles the reminder live.
    let out = ctrl
        .execute_slash(crate::interactive::slash::SlashCommand::Sandbox(Some(
            "cross-warn off".to_owned(),
        )))
        .await
        .expect("/sandbox cross-warn off");
    let crate::interactive::slash::SlashOutcome::Output(text) = out else {
        panic!("expected Output, got {out:?}");
    };
    assert!(text.contains("off"), "cross-warn notice: {text}");

    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn sandbox_hud_badge_renders_in_tui_gauge() {
    use crate::interactive::tui_state::ChatAppState;
    use crate::interactive::controller::SessionMetrics;

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.sandbox_status = Some(qioqio_plugins::m06_sandbox_isolation::SandboxStatus {
        mode: SandboxMode::Guard,
        backend: "os".to_owned(),
        session_allowed_paths: Vec::new(),
        degrade_reason: None,
    });
    let frame = render_plain_screen(&mut state, 100, 24);
    assert!(
        frame.contains("🛡 guard"),
        "HUD badge missing from the gauge:\n{frame}"
    );

    state.sandbox_status.as_mut().unwrap().mode = SandboxMode::Off;
    let frame = render_plain_screen(&mut state, 100, 24);
    assert!(frame.contains("⚠ sandbox:off"), "off badge missing:\n{frame}");
}

#[test]
fn guard_os_denywrite_list_never_blocks_undeclared_tool_caches() {
    // Zero-false-positive contract: the OS deny-write blacklist only ever contains the
    // narrow guard set — arbitrary tool caches ($TMPDIR, ~/.bun-custom-cache, …) are
    // absent, so default-allow writes keep working for any known or future toolchain.
    let home = TempDirGuard::new("sandbox_deny_home");
    let ws = TempDirGuard::new("sandbox_deny_ws");
    let deny = qioqio_sandbox::guard_deny_write_paths(home.path(), ws.path());

    for undeclared in [
        home.path().join(".bun-custom-cache"),
        home.path().join(".cache"),
        home.path().join(".npm"),
        home.path().join(".cargo"),
        home.path().join(".rustup"),
        std::env::temp_dir(),
    ] {
        assert!(
            !deny.iter().any(|d| undeclared.starts_with(d)),
            "undeclared cache {undeclared:?} must not be deny-listed: {deny:?}"
        );
    }

    // ...while the spec'd high-risk targets are all present.
    let sys_roots = qioqio_sandbox::GUARD_SYSTEM_DENY_WRITE_DIRS;
    let mut required: Vec<std::path::PathBuf> = vec![
        home.path().join(".ssh"),
        home.path().join(".aws"),
        home.path().join(".gnupg"),
        home.path().join(".kube"),
        home.path().join(".bashrc"),
        home.path().join(".zshrc"),
        home.path().join(".profile"),
        ws.path().join(".git/hooks"),
        ws.path().join(".envrc"),
        ws.path().join(".aiignore"),
    ];
    required.extend(sys_roots.iter().map(std::path::PathBuf::from));
    for required in &required {
        assert!(
            deny.iter().any(|d| required.starts_with(d)),
            "guard deny-write list missing {required:?}: {deny:?}"
        );
    }
}


fn render_plain_screen(
    state: &mut crate::interactive::tui_state::ChatAppState,
    cols: u16,
    rows: u16,
) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|f| crate::interactive::tui_render::render(f, state))
        .expect("draw");
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

// Keep the user-aux import referenced (test scaffolding parity with sibling files).
const _USER_AUX: Option<UserAuxConfig> = None;
