use super::*;

pub fn assert_session_log_clean(
    session_dir: &Path,
    require_non_empty: bool,
    forbidden_secrets: &[&str],
) {
    let log_path = session_dir.join("session.log");
    assert!(
        log_path.exists(),
        "expected session.log at '{}'",
        log_path.display()
    );
    let content = fs::read_to_string(&log_path).unwrap_or_else(|e| {
        panic!("failed to read session.log '{}': {e}", log_path.display())
    });
    if require_non_empty {
        assert!(
            !content.trim().is_empty(),
            "expected non-empty session.log at '{}'",
            log_path.display()
        );
    }
    for secret in forbidden_secrets {
        assert!(
            !content.contains(secret),
            "session.log '{}' leaked unredacted secret '{secret}'",
            log_path.display()
        );
    }
}

pub fn assert_stdout_free_of_tracing(stdout: &str) {
    for line in stdout.lines() {
        let stripped = strip_ansi_escapes(line);
        let trimmed = stripped.trim_start();
        let has_level_prefix = ["INFO ", "DEBUG ", "WARN ", "ERROR ", "TRACE "]
            .iter()
            .any(|lvl| trimmed.starts_with(lvl));
        let has_ts_level = trimmed.starts_with("20")
            && [
                "Z  INFO ", "Z INFO ", "Z  DEBUG ", "Z DEBUG ", "Z  WARN ", "Z WARN ",
                "Z  ERROR ", "Z ERROR ", "Z  TRACE ", "Z TRACE ",
            ]
            .iter()
            .any(|marker| trimmed.contains(marker));
        assert!(
            !has_level_prefix && !has_ts_level,
            "stdout leaked tracing_subscriber log line: {trimmed}\nfull stdout:\n{stdout}"
        );
    }
}

pub fn assert_lineage_excludes(events: &[Value], head_id: &str, excluded_substr: &str) {
    let lineage = walk_lineage(events, head_id);
    for ev in lineage {
        let serialized = serde_json::to_string(ev).expect("serialize event");
        assert!(
            !serialized.contains(excluded_substr),
            "active lineage under head '{head_id}' unexpectedly contains '{excluded_substr}': {serialized}"
        );
    }
}

pub fn assert_pty_restored(raw_pty_bytes: &[u8], cooked_restored: bool) {
    let raw_text = String::from_utf8_lossy(raw_pty_bytes);
    assert!(
        cooked_restored,
        "PTY slave_fd was NOT restored to cooked/echo mode (ICANON & ECHO)"
    );
    assert!(
        raw_text.contains("\x1b[?1049l"),
        "PTY output missing LeaveAlternateScreen (\\x1b[?1049l)"
    );
    assert!(
        raw_text.contains("\x1b[?25h"),
        "PTY output missing cursor::Show (\\x1b[?25h)"
    );
}

pub fn assert_file_mode_0600(path: &Path) {
    assert!(
        path.exists(),
        "expected file '{}' to exist for 0600 permission check",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .unwrap_or_else(|e| panic!("stat '{}': {e}", path.display()))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode,
            0o600,
            "expected 0600 permissions on '{}', got {mode:#o}",
            path.display()
        );
    }
}

pub fn tui_buffer_text(backend: &ratatui::backend::TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = unicode_width::UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}
