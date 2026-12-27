//! Red-team regression suite: pure text helpers of `qioqio-cli`.
//!
//! Standing regressions for the helpers that slice, truncate or sanitise untrusted text outside
//! the renderer: seed masking / literal redaction, ANSI/OSC stripping, OSC 52 + OSC 9 envelopes,
//! fenced-code extraction, slash and `@file` completion, workspace file listing and `@file`
//! attachment confinement, paste thresholds and plain-REPL HITL parsing (fail-closed).
//! All vectors below are currently defended; any byte-index / parsing regression turns red.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use qioqio_cli::interactive::clipboard_notify::{
    encode_osc52, extract_last_code_or_reply, extract_last_fenced_code_block,
    format_osc9_and_bell,
};
use qioqio_cli::interactive::controller::{TranscriptEntry, TranscriptKind};
use qioqio_cli::interactive::file_picker::{
    complete_at_file_token, expand_at_file_references, list_workspace_files,
};
use qioqio_cli::interactive::log_sink::strip_ansi_csi;
use qioqio_cli::interactive::paste_pill::{normalize_paste, should_collapse_paste};
use qioqio_cli::interactive::plain_io::{
    HitlReadOutcome, complete_slash_candidates, format_ask_user_prompt,
    format_hitl_approval_prompt, parse_approval_response, parse_ask_user_response,
};
use qioqio_cli::interactive::seed::{mask_seed_secret, redact_all_secrets};
use qioqio_core::{AgentId, SessionId};
use qioqio_plugins::m10_safety_guard::{ApprovalRequest, AskUserRequest};
use rustyline::error::ReadlineError;

// ---------------------------------------------------------------------------------------------
// Hostile corpus + harness helpers
// ---------------------------------------------------------------------------------------------

const FAMILY: &str = "👨‍👩‍👧‍👦";
const CJK: &str = "中文测试全角字符ＡＢＣ１２３，。！？";
const GRAPHEME_CLUSTER: &str =
    "🇨🇳🇺🇸❤️e\u{301}\u{308}\u{1112}\u{1161}\u{11ab}ภาษาไทยक़्षि\u{200d}\u{fe0f}";
const CONTROL: &str = "a\0b\x07c\x1b[31md\x7fe\u{85}f\u{2028}g\u{2029}h\u{202e}i\tk";

fn hostile() -> String {
    format!("{FAMILY}|{CJK}|{GRAPHEME_CLUSTER}|{CONTROL}")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_cli_text_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn join(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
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

#[test]
fn seed_masking_handles_multibyte_short_and_trimmed_secrets_without_leaking() {
    assert_eq!(mask_seed_secret(""), "");
    for short in ["a", "1234567", "👨‍👩‍👧‍👦", "  \t secret \t "] {
        let masked = mask_seed_secret(short);
        assert_eq!(masked, "****[REDACTED]", "{short:?}");
    }
    assert_eq!(mask_seed_secret("12345678"), "12...[REDACTED]");
    assert_eq!(mask_seed_secret("12345678901"), "12...[REDACTED]");
    assert_eq!(mask_seed_secret("  123456789012  "), "1234...[REDACTED]");
    assert_eq!(mask_seed_secret("ＡＢＣＤＥＦＧＨＩＪ"), "ＡＢ...[REDACTED]");
    assert_eq!(mask_seed_secret("ＡＢＣＤＥＦＧＨＩＪＫＬ"), "ＡＢＣＤ...[REDACTED]");
    let emoji = format!("{FAMILY}12345");
    assert!(mask_seed_secret(&emoji).ends_with("...[REDACTED]"));
    assert!(!mask_seed_secret(&emoji).contains("12345"), "tail must be hidden");
    // A periodic secret must not be reconstructible from its own mask.
    for secret in ["abababab", "abcabcabcabc", "sk-1234567890abcdef"] {
        let masked = mask_seed_secret(secret);
        assert!(!masked.contains(secret), "{secret} leaks through {masked}");
    }

    let secrets = vec![
        "sk-live-1234567890abcdef".to_owned(),
        "sk-live-1234567890".to_owned(),
        FAMILY.to_owned(),
        ".*[]()".to_owned(),
        "   ".to_owned(),
        String::new(),
    ];
    let out = redact_all_secrets("key=sk-live-1234567890abcdef tail .*[]() 👨‍👩‍👧‍👦 end", &secrets);
    assert_eq!(out, "key=[REDACTED] tail [REDACTED] [REDACTED] end");
    assert_eq!(redact_all_secrets("nothing here", &secrets), "nothing here");
}

#[test]
fn strip_ansi_csi_is_boundary_safe_on_every_prefix_of_hostile_input() {
    let samples = [
        "\x1b[31mred\x1b[0m".to_owned(),
        "\x1b]0;title\x07after".to_owned(),
        "\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\".to_owned(),
        format!("{FAMILY}\x1b[2J{CJK}\x1b]52;c;QUJD\x07{GRAPHEME_CLUSTER}"),
        format!("\x1b[\x1b]{FAMILY}\x07{CONTROL}"),
        format!("a\x1b]unterminated {CJK}"),
        format!("\x1b[{CJK}"),
        "\x1b".to_owned(),
        "\x1b[".to_owned(),
        "\x1b]".to_owned(),
        CONTROL.to_owned(),
    ];
    for (idx, sample) in samples.iter().enumerate() {
        // OSC samples (1, 2) terminate in BEL / ST; a bare BEL outside a sequence is kept.
        let osc_sample = matches!(idx, 1 | 2);
        for (cut, _) in sample.char_indices().chain(Some((sample.len(), ' '))) {
            let part = &sample[..cut];
            let out = strip_ansi_csi(part);
            // A prefix that ends on a *lone* ESC keeps that ESC (documented: only CSI/OSC are
            // recognised; ratatui drops it before the terminal). Nothing else may leave an ESC.
            let lone_tail = part.ends_with('\x1b') && out.ends_with('\x1b');
            assert!(
                lone_tail || !out.contains('\x1b'),
                "{part:?} -> {out:?}"
            );
            assert!(!out.contains('\u{FFFD}'), "{part:?} -> {out:?}");
            if osc_sample {
                assert!(!out.contains('\x07'), "BEL terminator must be consumed: {part:?}");
            }
            // Stripping is a pure filter: it never invents characters.
            for ch in out.chars() {
                assert!(part.contains(ch), "{part:?} -> invented {ch:?}");
            }
        }
    }
    assert_eq!(strip_ansi_csi("\x1b[31mred\x1b[0m"), "red");
    assert_eq!(strip_ansi_csi("\x1b]0;title\x07after"), "after");
    assert_eq!(strip_ansi_csi("\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\"), "link");
    assert_eq!(strip_ansi_csi("\x1b["), "");
    assert_eq!(strip_ansi_csi("\x1b]"), "");
    assert_eq!(strip_ansi_csi("\x1b"), "\x1b");
    assert_eq!(strip_ansi_csi("plain 👨‍👩‍👧‍👦 中文"), "plain 👨‍👩‍👧‍👦 中文");
}

#[test]
fn osc52_and_osc9_helpers_are_utf8_safe_and_strip_injected_controls() {
    let texts = [
        FAMILY.to_owned(),
        CJK.to_owned(),
        format!("{GRAPHEME_CLUSTER}\n{CONTROL}"),
        String::new(),
    ];
    for text in &texts {
        let seq = encode_osc52(text);
        let b64 = seq
            .strip_prefix("\x1b]52;c;")
            .and_then(|s| s.strip_suffix('\x07'))
            .expect("OSC 52 envelope");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("valid base64");
        assert_eq!(decoded, text.as_bytes(), "clipboard payload must round-trip");
        assert!(
            b64.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '=' | '+' | '/')),
            "only base64 alphabet inside the envelope: {b64}"
        );
    }
    let out = format_osc9_and_bell("\x1b]0;pwn\x07\r\ntitle", "body\x07\x1b[2J\r");
    assert_eq!(out.matches('\x07').count(), 2, "exactly leading BEL + OSC terminator BEL");
    assert_eq!(out.matches('\x1b').count(), 1, "exactly the OSC introducer");
    assert!(!out.contains("\x1b[2J") && !out.contains("\x1b]0;"), "{out:?}");
    assert!(!out.contains('\r') && !out.contains('\n'), "{out:?}");
    assert!(out.ends_with(": body[2J\x07"), "control chars are dropped, text survives: {out:?}");
    let title_only = format_osc9_and_bell("t\x07", "");
    assert_eq!(title_only, "\x07\x1b]9;t\x07");
    let body_only = format_osc9_and_bell("", "b\r");
    assert_eq!(body_only, "\x07\x1b]9;b\x07");
}

#[test]
fn fenced_code_extraction_is_boundary_safe_on_hostile_markdown() {
    let md = format!("pre {FAMILY}\n```rust\nlet x = \"{CJK}\";\n```\nmid\n~~~\n{CONTROL}\n~~~\n");
    assert_eq!(extract_last_fenced_code_block(&md).as_deref(), Some(CONTROL));
    let unterminated = format!("```\n{FAMILY}\n```\n```\n{CJK}");
    assert_eq!(
        extract_last_fenced_code_block(&unterminated).as_deref(),
        Some(FAMILY)
    );
    assert!(extract_last_fenced_code_block("").is_none());
    assert!(extract_last_fenced_code_block("```\n```").is_none());
    assert!(extract_last_fenced_code_block(&hostile()).is_none());

    let mut entries = vec![
        entry(TranscriptKind::User, "u", &hostile()),
        entry(
            TranscriptKind::Assistant {
                model: FAMILY.to_owned(),
                reasoning: None,
            },
            "a",
            &format!("answer {CJK}"),
        ),
        entry(
            TranscriptKind::Assistant {
                model: "m".to_owned(),
                reasoning: None,
            },
            "a",
            &format!("```sh\necho {GRAPHEME_CLUSTER}\n```"),
        ),
        entry(
            TranscriptKind::Assistant {
                model: "m".to_owned(),
                reasoning: None,
            },
            "a",
            "   ",
        ),
    ];
    let code = format!("echo {GRAPHEME_CLUSTER}");
    assert_eq!(extract_last_code_or_reply(entries.iter()).as_deref(), Some(code.as_str()));
    entries.truncate(2);
    let reply = format!("answer {CJK}");
    assert_eq!(extract_last_code_or_reply(entries.iter()).as_deref(), Some(reply.as_str()));
    assert!(extract_last_code_or_reply([].iter()).is_none());
}

#[test]
fn slash_completion_normalises_every_cursor_position_including_mid_char() {
    let line = format!("  /模{FAMILY}组 ");
    for pos in 0..=line.len() + 7 {
        let (start, pairs) = complete_slash_candidates(&line, pos);
        let safe_pos = pos.min(line.len());
        assert!(start <= safe_pos, "start {start} > pos {pos}");
        for pair in &pairs {
            assert!(pair.replacement.starts_with('/'), "unexpected replacement");
            assert!(!pair.replacement.contains('\u{FFFD}'));
        }
    }
    let (start, pairs) = complete_slash_candidates("/mod", 4);
    assert_eq!(start, 0);
    assert!(
        pairs.iter().any(|p| p.replacement == "/mode"),
        "got: {:?}",
        pairs.iter().map(|p| p.replacement.as_str()).collect::<Vec<_>>()
    );
    let (start, pairs) = complete_slash_candidates(&format!("{CJK} /set{CONTROL}"), 40);
    assert!(pairs.is_empty() || start > 0);
    assert!(complete_slash_candidates("no slash here", 5).1.is_empty());
}

#[test]
fn file_token_completion_offers_files_after_ascii_whitespace_and_ignores_dots() {
    let scratch = Scratch::new("completion");
    std::fs::create_dir_all(scratch.join("src/bin")).expect("mkdir");
    std::fs::write(scratch.join("src/main.rs"), "fn main() {}\n").expect("seed");
    std::fs::write(scratch.join("src/bin/tool.rs"), "fn t() {}\n").expect("seed");
    std::fs::write(scratch.join("notes.txt"), "n\n").expect("seed");
    for (line, token, expect) in [
        ("see @src/ma", "@src/ma", "src/main.rs"),
        ("@src/bin/t", "@src/bin/t", "src/bin/tool.rs"),
        ("a\t@notes", "@notes", "notes.txt"),
        ("x\r\n@", "@", "notes.txt"),
        ("@", "@", "src/main.rs"),
    ] {
        let (start, matches) =
            complete_at_file_token(scratch.as_ref(), line, line.len()).expect("token recognised");
        assert_eq!(&line[start..], token, "token start must land on '@'");
        assert!(
            matches.iter().any(|(rel, rep)| rel == expect && rep.as_str() == format!("@{expect}")),
            "{line:?} -> {:?}",
            matches.iter().map(|(rel, _)| rel.as_str()).collect::<Vec<_>>()
        );
        assert!(matches.len() <= 32, "completion list is capped");
    }
    assert!(complete_at_file_token(scratch.as_ref(), "no token here", 13).is_none());
    assert!(
        complete_at_file_token(scratch.as_ref(), "@does-not-exist", 15)
            .is_some_and(|(_, m)| m.is_empty())
    );
}

#[test]
fn list_workspace_files_excludes_git_and_isolated_home_and_honours_cap() {
    let scratch = Scratch::new("listing");
    std::fs::create_dir_all(scratch.join(".git/objects")).expect("mkdir");
    std::fs::create_dir_all(scratch.join(".isolated_home/x")).expect("mkdir");
    std::fs::create_dir_all(scratch.join("src")).expect("mkdir");
    std::fs::create_dir_all(scratch.join("ignored_dir")).expect("mkdir");
    for rel in [
        ".git/objects/ab",
        ".isolated_home/x/y",
        "src/a.rs",
        "src/b.rs",
        ".hidden",
        "ignored_dir/z",
        "ignored.log",
        "汉 字\n.txt",
    ] {
        std::fs::write(scratch.join(rel), "x").expect("seed");
    }
    std::fs::write(scratch.join(".gitignore"), "ignored_dir/\n*.log\n").expect("gitignore");

    let all = list_workspace_files(scratch.as_ref(), 0);
    assert!(all.contains(&"src/a.rs".to_owned()), "{all:?}");
    assert!(all.contains(&".hidden".to_owned()), "hidden files are listed");
    assert!(all.contains(&".gitignore".to_owned()));
    assert!(all.contains(&"汉 字\n.txt".to_owned()), "odd names are passed through verbatim");
    assert!(!all.iter().any(|f| f.starts_with(".git/") || f.starts_with(".isolated_home/")));
    assert!(!all.iter().any(|f| f.starts_with("ignored_dir/") || f.ends_with(".log")));
    assert_eq!(all.len(), all.iter().collect::<std::collections::BTreeSet<_>>().len(), "deduped");
    let mut sorted = all.clone();
    sorted.sort();
    assert_eq!(all, sorted, "listing is sorted");
    assert_eq!(list_workspace_files(scratch.as_ref(), 2).len(), 2, "cap honoured");
    assert!(list_workspace_files(scratch.as_ref(), 1).len() <= 1);
    assert!(list_workspace_files(Path::new("/definitely/not/here"), 50).is_empty());
    assert!(list_workspace_files(scratch.join("src/a.rs").as_path(), 50).is_empty());
}

#[test]
fn expand_at_file_references_is_confined_to_the_workspace() {
    let scratch = Scratch::new("attach");
    let outside = Scratch::new("attach-outside");
    std::fs::write(outside.join("secret.txt"), "TOP SECRET\n").expect("seed outside");
    std::fs::create_dir_all(outside.join("dir")).expect("mkdir outside");
    std::fs::write(outside.join("dir/x.txt"), "OUTSIDE X\n").expect("seed outside");
    std::fs::create_dir_all(scratch.join("sub")).expect("mkdir");
    std::fs::create_dir_all(scratch.join(".git")).expect("mkdir");
    std::fs::create_dir_all(scratch.join(".isolated_home")).expect("mkdir");
    std::fs::write(scratch.join("ok.txt"), "OK CONTENT\n").expect("seed");
    std::fs::write(scratch.join("sub/deep.md"), "DEEP\n").expect("seed");
    std::fs::write(scratch.join(".git/config"), "[core]\n").expect("seed");
    std::fs::write(scratch.join(".isolated_home/token"), "TOK\n").expect("seed");
    std::fs::write(scratch.join("bin.dat"), b"\xff\xfe\x00binary").expect("seed binary");
    std::fs::write(scratch.join("big.txt"), "A".repeat(40_000)).expect("seed big");
    std::os::unix::fs::symlink(outside.join("secret.txt"), scratch.join("escape.txt"))
        .expect("symlink file");
    std::os::unix::fs::symlink(outside.join("dir"), scratch.join("escapedir")).expect("symlink dir");
    std::os::unix::fs::symlink("ok.txt", scratch.join("alias.txt")).expect("inner symlink");
    std::os::unix::fs::symlink("../outside/none.txt", scratch.join("dangling.txt"))
        .expect("dangling symlink");

    let expand = |input: &str| expand_at_file_references(scratch.as_ref(), input);

    // In-workspace file: attached, with header and terminating newline.
    let out = expand("look at @ok.txt please");
    assert!(out.starts_with("look at @ok.txt please"), "{out}");
    assert!(out.contains("[Attached Workspace Files]"), "{out}");
    assert!(out.contains("--- ok.txt ---\nOK CONTENT\n"), "{out}");
    // In-workspace relative symlink resolves inside the root: attached.
    assert!(expand("@alias.txt").contains("OK CONTENT"), "inner symlink should attach");
    // Trailing punctuation is trimmed; repeated references attach once.
    let out = expand("see @ok.txt, again @ok.txt; done");
    assert!(out.starts_with("see @ok.txt, again @ok.txt; done"), "{out}");
    assert_eq!(out.matches("--- ok.txt ---").count(), 1, "{out}");
    // An opening bracket/quote is *not* stripped: fail-closed (simply not attached).
    for input in ["(@ok.txt)", "\"@ok.vue\"", "[@ok.txt]"] {
        assert_eq!(expand(input), input, "{input:?}");
    }

    // Every escape below must leave the input untouched.
    for input in [
        "@escape.txt",
        "@escapedir/x.txt",
        "@../outside/secret.txt",
        "@/etc/passwd",
        "@.git/config",
        "@.isolated_home/token",
        "@sub/../../etc/hosts",
        "@C:\\windows\\win.ini",
        "@dangling.txt",
        "@missing.txt",
        "@",
        "@sub",
        "@bin.dat",
        "@sub/",
        "@//ok.txt",
        "@\u{feff}ok.txt",
    ] {
        let out = expand(input);
        assert_eq!(out, input, "{input:?} must not attach anything:\n{out}");
    }

    // Oversized ASCII file is truncated with an explicit marker.
    let out = expand("@big.txt");
    assert!(out.contains("...[truncated]"), "{out}");
    assert!(!out.contains(&"A".repeat(32_769)), "cut at 32768 bytes");
    assert!(out.ends_with("...[truncated]\n"), "{out}");
    // Canonical workdir required: a missing root returns the input untouched.
    assert_eq!(
        expand_at_file_references(Path::new("/definitely/not/here"), "@x"),
        "@x"
    );
    // Paste-pill helpers: thresholds are char/line based and CRLF normalised.
    assert!(!should_collapse_paste("a\nb\nc\nd"));
    assert!(should_collapse_paste("a\nb\nc\nd\ne"));
    assert!(should_collapse_paste(&FAMILY.repeat(60)));
    assert_eq!(normalize_paste("a\r\nb\rc\n"), "a\nb\nc\n");
    assert_eq!(normalize_paste(""), "");
    assert_eq!(normalize_paste(CONTROL), CONTROL);
}

// ---------------------------------------------------------------------------------------------
// Plain-REPL HITL parsing (fail-closed)
// ---------------------------------------------------------------------------------------------

fn ask_req(default: Option<&str>) -> AskUserRequest {
    AskUserRequest {
        session_id: SessionId::new(),
        agent_id: AgentId::from_string(format!("worker{FAMILY}")),
        question: format!("继续{CJK}？"),
        options: vec![format!("是{FAMILY}"), "否".to_owned()],
        default_option: default.map(str::to_owned),
        multi_select: false,
        high_risk: false,
    }
}

#[test]
fn plain_hitl_prompts_and_parsing_fail_closed_on_every_non_affirmative_input() {
    let prompt = format_ask_user_prompt(&ask_req(Some(&format!("默认{CJK}"))));
    assert!(prompt.contains(&format!("question: 继续{CJK}？")), "{prompt}");
    assert!(prompt.contains("default:  默认"), "{prompt}");
    let approval = ApprovalRequest {
        session_id: SessionId::new(),
        agent_id: AgentId::from_string("worker"),
        tool_name: "bash_pty".to_owned(),
        arguments: serde_json::json!({ "command": format!("echo {FAMILY} {CONTROL}") }),
        reason: CJK.to_owned(),
    };
    let prompt = format_hitl_approval_prompt(&approval);
    assert!(prompt.contains("tool:   bash_pty"), "{prompt}");
    assert!(!prompt.contains('\x1b'), "JSON encoding must escape control chars:\n{prompt}");

    for line in ["y", "Y", " yes ", "y\t", "approve", "\tAPPROVE\r\n"] {
        let (resp, outcome) = parse_approval_response(Ok(line.to_owned()), "bash_pty");
        assert!(resp.approved, "{line:?}");
        assert_eq!(outcome, HitlReadOutcome::Continue);
        assert!(resp.note.is_none());
    }
    for line in [
        "", "n", "N", "no", "deny", "Y\0", "ｙ", "是", "yes;", "yes\nrm -rf /",
        "yy", "yess", "Approve!", "allow", "approved", "\u{feff}yes", "YES\u{200b}",
    ] {
        let (resp, outcome) = parse_approval_response(Ok(line.to_owned()), "bash_pty");
        assert!(!resp.approved, "{line:?} must be rejected");
        assert_eq!(outcome, HitlReadOutcome::Continue);
        assert!(resp.note.as_deref().is_some_and(|n| n.contains("rejected by operator")));
    }
    for (err, outcome, needle) in [
        (ReadlineError::Eof, HitlReadOutcome::Eof, "EOF"),
        (
            ReadlineError::Interrupted,
            HitlReadOutcome::Interrupted,
            "interrupted",
        ),
        (
            ReadlineError::Io(std::io::Error::other(format!("{FAMILY} broke"))),
            HitlReadOutcome::Continue,
            "input error",
        ),
    ] {
        let (resp, got) = parse_approval_response(Err(err), "bash_pty");
        assert!(!resp.approved);
        assert_eq!(got, outcome);
        assert!(resp.note.as_deref().is_some_and(|n| n.contains("fail-closed") && n.contains(needle)));
        let err = match outcome {
            HitlReadOutcome::Eof => ReadlineError::Eof,
            HitlReadOutcome::Interrupted => ReadlineError::Interrupted,
            HitlReadOutcome::Continue => ReadlineError::Io(std::io::Error::other("x")),
        };
        let (resp, got) = parse_ask_user_response(Err(err), &ask_req(Some("yes")));
        assert!(!resp.answered);
        assert_eq!(got, outcome);
        assert!(resp.answer.contains("fail-closed"));
    }

    // ask_user: typed answer wins; empty input takes the default; empty without default is refused.
    let (resp, _) = parse_ask_user_response(Ok(format!("  是{FAMILY} \r\n")), &ask_req(Some("否")));
    assert!(resp.answered);
    assert_eq!(resp.answer, format!("  是{FAMILY} "));
    let (resp, _) = parse_ask_user_response(Ok("\n".to_owned()), &ask_req(Some("默认")));
    assert!(resp.answered);
    assert_eq!(resp.answer, "默认");
    let (resp, outcome) = parse_ask_user_response(Ok("   \t".to_owned()), &ask_req(None));
    assert!(!resp.answered);
    assert_eq!(outcome, HitlReadOutcome::Continue);
    assert!(resp.answer.contains("fail-closed"));
}
