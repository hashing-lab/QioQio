//! Shared QA audit infrastructure for the QioQio UI Quality Lab.
//!
//! Test-only code: appends JSONL result records to `$QIOQIO_QA_OUT/qa-results.jsonl`
//! (default `<workspace>/qa-output`) and provides reusable layout assertions on top of
//! `ui_harness::UiDriver`. Zero production impact.

#![allow(dead_code)]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use gpui_kit::Bounds;
use gpui_kit::Pixels;
use gpui_kit::px;

/// Resolved output directory for QA artifacts.
pub fn qa_out_dir() -> PathBuf {
    std::env::var("QIOQIO_QA_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qa-output")
        })
}

static RESULT_LOCK: Mutex<()> = Mutex::new(());

/// Appends one JSONL result record. Never panics: QA bookkeeping must not break tests.
pub fn record(case: &str, status: &str, detail: &str, duration_ms: u128) {
    let dir = qa_out_dir();
    let _ = std::fs::create_dir_all(&dir);
    let entry = serde_json::json!({
        "case": case,
        "status": status,
        "detail": detail,
        "duration_ms": duration_ms,
        "commit": std::env::var("QIOQIO_QA_COMMIT").unwrap_or_default(),
    });
    let _guard = RESULT_LOCK.lock();
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("qa-results.jsonl"))
    {
        let _ = writeln!(f, "{entry}");
    }
}

/// Auto-recording test case guard: records PASS on `.pass()`, FAIL on panic unwind (Drop).
pub struct QaCase {
    name: String,
    start: Instant,
    done: bool,
}

impl QaCase {
    pub fn start(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            start: Instant::now(),
            done: false,
        }
    }

    /// Explicitly mark PASS and consume the guard.
    pub fn pass(mut self) {
        self.done = true;
        let ms = self.start.elapsed().as_millis();
        record(&self.name, "PASS", "", ms);
    }

    /// Record SKIP (case intentionally not executed; never counts as PASS).
    pub fn skip(name: &str, reason: &str) {
        record(name, "SKIP", reason, 0);
    }

    /// Record BLOCKED (case cannot run in this environment; never counts as PASS).
    pub fn blocked(name: &str, reason: &str) {
        record(name, "BLOCKED", reason, 0);
    }

    /// Record an observation without pass/fail semantics.
    pub fn note(name: &str, detail: &str) {
        record(name, "NOTE", detail, 0);
    }
}

impl Drop for QaCase {
    fn drop(&mut self) {
        if !self.done {
            // Still scoped during panic unwind: record the failure honestly.
            // (Non-panic early `return` without `.pass()` is recorded as NOT_RUN below.)
            let completed = std::thread::panicking();
            let status = if completed { "FAIL" } else { "NOT_RUN" };
            let ms = self.start.elapsed().as_millis();
            record(&self.name, status, "", ms);
        }
    }
}

/// Asserts `id` is visible, non-zero sized, and fully inside the `viewport` rectangle.
/// Returns the element bounds on success; panics with a precise layout message otherwise.
pub fn assert_in_viewport(
    ui: &crate::ui_harness::UiDriver,
    cx: &mut gpui_kit::TestAppContext,
    id: impl Into<gpui_kit::ElementId>,
    viewport: (f32, f32),
    label: &str,
) -> Bounds<Pixels> {
    let id = id.into();
    let snap = ui.find(cx, id.clone());
    assert!(
        snap.visible(),
        "[{label}] element `{id:?}` not visible (culled or hidden)"
    );
    let b = snap.bounds();
    assert!(
        b.size.width > px(0.0) && b.size.height > px(0.0),
        "[{label}] element `{id:?}` has zero size {:?}",
        b.size
    );
    let left = f32::from(b.origin.x);
    let top = f32::from(b.origin.y);
    let right = left + f32::from(b.size.width);
    let bottom = top + f32::from(b.size.height);
    assert!(
        left >= -1.0 && top >= -1.0,
        "[{label}] element `{id:?}` starts outside viewport: origin=({left:.1},{top:.1})"
    );
    assert!(
        right <= viewport.0 + 1.0 && bottom <= viewport.1 + 1.0,
        "[{label}] element `{id:?}` overflows viewport {viewport:?}: rect=({left:.1},{top:.1})..({right:.1},{bottom:.1})"
    );
    b
}

/// Asserts two elements' rects do not intersect (beyond a small shared-border slack).
pub fn assert_no_overlap(
    ui: &crate::ui_harness::UiDriver,
    cx: &mut gpui_kit::TestAppContext,
    a: impl Into<gpui_kit::ElementId>,
    b: impl Into<gpui_kit::ElementId>,
    label: &str,
) {
    let a = a.into();
    let b = b.into();
    let ra = ui.bounds(cx, a.clone());
    let rb = ui.bounds(cx, b.clone());
    let ax = f32::from(ra.origin.x);
    let ay = f32::from(ra.origin.y);
    let bx = f32::from(rb.origin.x);
    let by = f32::from(rb.origin.y);
    let overlap_w =
        (ax + f32::from(ra.size.width)).min(bx + f32::from(rb.size.width)) - ax.max(bx);
    let overlap_h =
        (ay + f32::from(ra.size.height)).min(by + f32::from(rb.size.height)) - ay.max(by);
    assert!(
        overlap_w <= 2.0 || overlap_h <= 2.0,
        "[{label}] elements `{a:?}` and `{b:?}` overlap by {overlap_w:.1}x{overlap_h:.1}px"
    );
}

/// Reads this process's RSS in KiB from `/proc/self/status` (Linux only; None elsewhere).
pub fn rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.trim().trim_end_matches(" kB").trim().parse::<u64>().ok()?;
            return Some(kib);
        }
    }
    None
}

/// Deterministic extreme-string fixtures shared by boundary tests.
pub mod fixtures {
    pub const LONG_EN_NAME: &str = "Performance regression audit of the streaming renderer pipeline with extremely long session naming conventions";
    pub const LONG_ZH_NAME: &str = "长会话标题用于测试侧边栏行高与截断策略的超长中文名称示例持续填充直到超出预期宽度";
    pub const MIXED_NAME: &str = "Refactor auth.rs 认证模块重构 ③ 多字节ω字符";
    pub const EMOJI_NAME: &str = "🚀🔥🐛 fix: session crash 💥✅📝";
    pub const HUGE_NAME: &str = "X:\u{1F680}\u{1F916}";
}
