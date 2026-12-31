//! Pure-Rust offscreen GPU screenshot generator specifically for the `M04 State Blackboard`
//! visualization views (QioQio Cream & Midnight, narrow dock & wide expanded workspace).
//!
//! Run with:
//! ```bash
//! QIOQIO_HEADLESS_SHOT_DIR=/tmp/bb-shots \
//!   cargo test --offline -p qioqio-desktop --test blackboard_screenshots -- --ignored --nocapture
//! ```

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, HeadlessAppContext, Point, Size,
    WindowBounds, WindowOptions, px, size,
};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    ATTEMPT_KEY_PREFIX, AttemptRecord, AttemptStatus, DELIVERABLE_KEY_PREFIX, DeliverableRecord,
    DeliverableStatus, EvidenceGrade, InputScope, SqliteWalStore,
};
use qioqio_plugins::m14_frontier_ledger::{
    AssetLeaseRecord, AssetStatus, FrontierCell, FrontierCellState, FrontierTrust,
    PrefixDampingRecord, asset_lease_storage_key, frontier_cell_key, prefix_damping_storage_key,
};
use serde_json::json;
use tempfile::TempDir;

use qioqio_desktop::domain::{
    ModuleScope, RightDockTab, ThemePreference, TimelineItem, ToolKind, ToolStatus, TurnSegment,
    WorkLogEntry,
};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::{AppState, BlackboardSubTab, DesktopStore, PrimaryMode};
use qioqio_desktop::theme::apply_desktop_theme;
use qioqio_desktop::ui::brand_icons::QioQioAssets;
use qioqio_desktop::ui::shell::{DesktopShell, bind_global_keys};

struct ShotRig {
    cx: HeadlessAppContext,
    handle: AnyWindowHandle,
    _shell: Entity<DesktopShell>,
    app_state: Entity<AppState>,
    _tmp: TempDir,
}

impl ShotRig {
    fn launch(viewport: Size<gpui_kit::Pixels>, theme: ThemePreference) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let cfg_path = tmp.path().join("desktop.toml");
        let db_path = tmp.path().join("desktop.sqlite");
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let logs = TracingRingBuffer::new();
        let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, logs);
        store.config.auto_start_daemon = false;
        store.config.theme_mode = theme;
        store.config.language = LanguagePreference::ZhCn;
        store.disable_auto_acp_probe = true;
        store.primary_mode = PrimaryMode::Workspace;
        store.create_thread(None, Some("安全审计 · API 越权排查".to_owned()));

        let mut cx = HeadlessAppContext::with_platform(
            gpui_kit::platform::current_platform(true).text_system(),
            Arc::new(QioQioAssets),
            gpui_kit::platform::current_headless_renderer,
        );
        cx.allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_desktop_theme(theme, cx);
            bind_global_keys(cx);
        });

        let app_state = cx.update(|cx| cx.new(|_| AppState::new(store)));
        let app_for_win = app_state.clone();
        let open_task = cx.update(|cx| {
            let bounds = Bounds {
                origin: Point::default(),
                size: viewport,
            };
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                move |window, cx| cx.new(|cx| DesktopShell::new(app_for_win, window, cx)),
            )
        });
        cx.run_until_parked();
        let (handle, shell) =
            futures::executor::block_on(open_task).expect("open offscreen window");

        Self {
            cx,
            handle,
            _shell: shell,
            app_state,
            _tmp: tmp,
        }
    }

    fn update_store(&mut self, f: impl FnOnce(&mut DesktopStore)) {
        let app = self.app_state.clone();
        self.cx.update(|cx| {
            app.update(cx, |s, cx| {
                f(&mut s.store);
                cx.notify();
            });
        });
    }

    fn capture(&mut self, out_dir: &std::path::Path, filename: &str) {
        for _ in 0..4 {
            self.cx
                .update_window(self.handle, |_, window, cx| window.render_frame(cx))
                .expect("render frame");
            self.cx.advance_clock(Duration::from_millis(16));
            self.cx.run_until_parked();
        }
        let img = self
            .cx
            .capture_screenshot(self.handle)
            .expect("capture screenshot");
        let path = out_dir.join(filename);
        img.save(&path).expect("save png");
        let (w, h) = img.dimensions();
        println!("CAPTURED {} ({w}x{h})", path.display());
    }
}

fn seed_showcase_data(store: &mut DesktopStore) {
    let tid = store.active_thread_id.clone().expect("active thread");
    store.set_module_override_value(
        ModuleScope::Session,
        None,
        Some(&tid),
        "m04_state_blackboard",
        Some(true),
    );
    let session_dir = store.active_thread_session_dir().expect("session dir");
    std::fs::create_dir_all(&session_dir).expect("mkdir session");

    let db_path = session_dir.join("blackboard.sqlite");
    let bb = SqliteWalStore::open(&db_path).expect("open sqlite bb");
    let now = Utc::now();

    store.runtime.block_on(async {
        bb.write(BlackboardEntry::new(
            "fact/tenant_header_bypass",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!({
                "summary": "POST /api/export 信任客户端 X-Tenant-Id 头且未校验 JWT 租户归属",
                "endpoint": "POST /api/export",
                "severity": "critical",
                "affected_file": "src/handlers/export.rs:142"
            }),
            AgentId::from_string("auditor-1"),
        ))
        .await
        .unwrap();

        bb.write(BlackboardEntry::new(
            "fact/jwt_jwks_cache",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!({
                "summary": "JWKS 公钥缓存 15 分钟，支持 kid 轮换",
                "issuer": "https://auth.internal"
            }),
            AgentId::from_string("recon-agent"),
        ))
        .await
        .unwrap();

        bb.write(BlackboardEntry::new(
            "finding/csv_formula_escape",
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            json!({
                "summary": "导出 CSV 未对 = / + 开头单元格做转义",
                "vector": "csv_injection"
            }),
            AgentId::from_string("auditor-2"),
        ))
        .await
        .unwrap();

        bb.write(BlackboardEntry::new(
            "hint/legacy_v1_route",
            BlackboardLayer::Archive,
            BlackboardEntryKind::Hint,
            json!("已确认 /v1/export 返回 410 Gone，无需继续探测"),
            AgentId::from_string("recon-agent"),
        ))
        .await
        .unwrap();

        bb.claim_intent(IntentClaim::new(
            "src/handlers/export.rs",
            AgentId::from_string("worker-fix"),
            180,
            Some("补充租户隔离校验与单元测试".to_owned()),
        ))
        .await
        .unwrap();

        let attempts = [
            AttemptRecord {
                id: "att-export-idor".to_owned(),
                target: "POST /api/export".to_owned(),
                vector: "auth:role_b".to_owned(),
                input_scope: InputScope::from_items(&["tenant_a", "tenant_b"], "跨租户导出越权"),
                grade: EvidenceGrade::ScopedTried,
                status: AttemptStatus::ReopenCandidate,
                evidence_event_id: "ev-a1b2c3d4".to_owned(),
                command_snapshot: Some("pytest -q tests/poc_export_idor.py".to_owned()),
                exit_code: Some(0),
                from_facts: vec!["fact/tenant_header_bypass".to_owned()],
                note: Some("新发现 X-Tenant-Id 绕过后自动重开".to_owned()),
                reopened_by_fact: Some("fact/tenant_header_bypass".to_owned()),
                author: AgentId::from_string("auditor-2"),
                created_at: now,
                updated_at: now,
            },
            AttemptRecord {
                id: "att-sql-export".to_owned(),
                target: "POST /api/export".to_owned(),
                vector: "injection".to_owned(),
                input_scope: InputScope::from_items(&["filter", "sort"], "参数化查询核验"),
                grade: EvidenceGrade::HardClosed,
                status: AttemptStatus::Active,
                evidence_event_id: "ev-99887766".to_owned(),
                command_snapshot: Some("rg -n 'sqlx::query!' src/handlers/export.rs".to_owned()),
                exit_code: Some(0),
                from_facts: vec!["fact/jwt_jwks_cache".to_owned()],
                note: Some("全路径使用编译期绑定参数，已硬关闭".to_owned()),
                reopened_by_fact: None,
                author: AgentId::from_string("auditor-1"),
                created_at: now,
                updated_at: now,
            },
        ];
        for att in attempts {
            bb.write(BlackboardEntry::new(
                format!("{ATTEMPT_KEY_PREFIX}{}", att.id),
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&att).unwrap(),
                att.author.clone(),
            ))
            .await
            .unwrap();
        }

        let deliverables = [
            DeliverableRecord {
                id: "deliv-idor-poc".to_owned(),
                name: "跨租户导出越权 PoC".to_owned(),
                kind: "poc".to_owned(),
                value: "tests/poc_export_idor.py".to_owned(),
                value_hash: "11223344".to_owned(),
                evidence_event_id: Some("ev-a1b2c3d4".to_owned()),
                from_facts: vec!["fact/tenant_header_bypass".to_owned()],
                status: DeliverableStatus::Verified,
                verifier: Some("pytest".to_owned()),
                verification_detail: Some("1 passed · 0.4s".to_owned()),
                author: AgentId::from_string("auditor-2"),
                recorded_at: now,
                verified_at: Some(now),
            },
            DeliverableRecord {
                id: "deliv-fix-patch".to_owned(),
                name: "Export 租户校验修复补丁".to_owned(),
                kind: "patch".to_owned(),
                value: "src/handlers/export.rs (+24/-3)".to_owned(),
                value_hash: "55667788".to_owned(),
                evidence_event_id: None,
                from_facts: vec![
                    "fact/tenant_header_bypass".to_owned(),
                    "fact/jwt_jwks_cache".to_owned(),
                ],
                status: DeliverableStatus::Pending,
                verifier: Some("cargo test".to_owned()),
                verification_detail: None,
                author: AgentId::from_string("worker-fix"),
                recorded_at: now,
                verified_at: None,
            },
        ];
        for d in deliverables {
            bb.write(BlackboardEntry::new(
                format!("{DELIVERABLE_KEY_PREFIX}{}", d.id),
                BlackboardLayer::Core,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&d).unwrap(),
                d.author.clone(),
            ))
            .await
            .unwrap();
        }

        let matrix = [
            ("POST /api/export", "auth:unauth", FrontierCellState::HardClosed { evidence_event_id: "ev-1".to_owned() }, false),
            ("POST /api/export", "auth:role_b", FrontierCellState::Verified { evidence_event_id: "ev-a1b2c3d4".to_owned() }, false),
            ("POST /api/export", "injection", FrontierCellState::ScopedTried { scopes: ["sql", "csv"].into_iter().map(str::to_owned).collect(), tried_scopes: Vec::new(), expandable: true, attempts: 3, last_event_id: "ev-2".to_owned() }, true),
            ("POST /api/export", "rate_limit", FrontierCellState::Uncovered, false),
            ("GET /api/audit", "auth:unauth", FrontierCellState::HardClosed { evidence_event_id: "ev-3".to_owned() }, false),
            ("GET /api/audit", "auth:role_b", FrontierCellState::ReopenCandidate { reason: "受新事实 tenant_header_bypass 影响".to_owned(), prior_scopes: ["default"].into_iter().map(str::to_owned).collect() }, false),
            ("GET /api/audit", "injection", FrontierCellState::InProgress { claimed_by: Some("worker-2".to_owned()), claimed_at: now }, false),
            ("GET /api/audit", "rate_limit", FrontierCellState::EnvError { retries: 2, last_event_id: Some("ev-4".to_owned()) }, false),
            ("DELETE /api/keys", "auth:unauth", FrontierCellState::HardClosed { evidence_event_id: "ev-5".to_owned() }, false),
            ("DELETE /api/keys", "auth:role_b", FrontierCellState::Verified { evidence_event_id: "ev-6".to_owned() }, false),
            ("DELETE /api/keys", "injection", FrontierCellState::HardClosed { evidence_event_id: "ev-7".to_owned() }, false),
            ("DELETE /api/keys", "rate_limit", FrontierCellState::Uncovered, false),
        ];
        for (surf, dim, state, broken) in matrix {
            let ck = frontier_cell_key(surf, dim);
            let cell = FrontierCell {
                cell_key: ck.clone(),
                surface_key: surf.to_owned(),
                dimension: dim.to_owned(),
                path_prefix: "/api".to_owned(),
                state,
                base_priority: 0.92,
                is_decoy_candidate: false,
                trust: FrontierTrust::Confirmed,
                consecutive_scoped_strikes: if broken { 3 } else { 0 },
                zero_gain_streak: if broken { 3 } else { 0 },
                circuit_broken: broken,
                circuit_break_reason: broken.then(|| "连续 3 次范围尝试未产出新事实，已触发熔断锁止".to_owned()),
                last_fact_version: Some(2),
                evidence_event_id: None,
                meta: None,
                tried_scopes: Vec::new(),
                reopen_reason: None,
                canonical_dimension: None,
                intent_tags: Default::default(),
                sub_anchors: Default::default(),
                linked_evidence_ids: Default::default(),
                wait_condition: Default::default(),
                priority_tier: None,
                active_boosts: Vec::new(),
                created_at_version: 0,
                reopened_at_version: 0,
                reopen_count: 0,
                closure_proof: Default::default(),
                closure_origin: Default::default(),
                closed_at_version: 0,
                last_priority_breakdown: None,
                ledger_version: 0,
                updated_at: now,
            };
            bb.write(BlackboardEntry::new(
                ck,
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&cell).unwrap(),
                AgentId::from_string("orchestrator"),
            ))
            .await
            .unwrap();
        }

        let assets = [
            AssetLeaseRecord {
                id: "jwt-role-b".to_owned(),
                kind: "token".to_owned(),
                lease_kind: None,
                handle: "jwt_role_b_9f2a***".to_owned(),
                target: Some("POST /api/export".to_owned()),
                status: AssetStatus::Active,
                pid: None,
                local_listen_addr: None,
                evidence_event_id: Some("ev-a1b2c3d4".to_owned()),
                superseded_by: None,
                invalidated_reason: None,
                expires_at: None,
                refresh_artifact_id: None,
                verify_cmd: None,
                last_verified_at: None,
                notes: None,
                ledger_version: 0,
                updated_at: now,
            },
            AssetLeaseRecord {
                id: "cookie-legacy".to_owned(),
                kind: "cookie".to_owned(),
                lease_kind: None,
                handle: "sid_admin_old_***".to_owned(),
                target: Some("/api/audit".to_owned()),
                status: AssetStatus::Stale,
                pid: None,
                local_listen_addr: None,
                evidence_event_id: Some("ev-401".to_owned()),
                superseded_by: Some("jwt-role-b".to_owned()),
                invalidated_reason: Some("收到 401 Unauthorized，已自动归档失效".to_owned()),
                expires_at: None,
                refresh_artifact_id: None,
                verify_cmd: None,
                last_verified_at: None,
                notes: None,
                ledger_version: 0,
                updated_at: now,
            },
        ];
        for a in assets {
            bb.write(BlackboardEntry::new(
                asset_lease_storage_key(&a.id),
                if a.status == AssetStatus::Active {
                    BlackboardLayer::Core
                } else {
                    BlackboardLayer::Archive
                },
                BlackboardEntryKind::Fact,
                serde_json::to_value(&a).unwrap(),
                AgentId::from_string("m04"),
            ))
            .await
            .unwrap();
        }

        let damping = PrefixDampingRecord {
            path_prefix: "/static/public".to_owned(),
            last_skeleton_hash: Some("f4a90b12".to_owned()),
            consecutive_identical_count: 7,
            damped: true,
            weight_multiplier: 0.1,
            updated_at: now,
        };
        bb.write(BlackboardEntry::new(
            prefix_damping_storage_key(&damping.path_prefix),
            BlackboardLayer::Working,
            BlackboardEntryKind::Hint,
            serde_json::to_value(&damping).unwrap(),
            AgentId::from_string("m04"),
        ))
        .await
        .unwrap();
    });

    // Add a realistic chat timeline turn featuring a ToolKind::Blackboard step card
    let bb_entry = WorkLogEntry {
        id: "wl-bb-1".to_owned(),
        kind: ToolKind::Blackboard,
        title: "bb_write".to_owned(),
        target: "fact/tenant_header_bypass".to_owned(),
        status: ToolStatus::Success,
        duration_ms: 36,
        summary: "写入 Core 事实 v1".to_owned(),
        detail_output: r#"{"key":"fact/tenant_header_bypass","layer":"core","version":1}"#.to_owned(),
        expanded: true,
        diff_stats: None,
        delegated_agent: None,
    };
    store.timelines.entry(tid).or_default().extend([
        TimelineItem::UserMessage {
            id: "u-1".to_owned(),
            text: "请并行审计导出接口与审计日志接口的租户隔离，并将关键事实与证据写入共享黑板。".to_owned(),
            chips: Vec::new(),
            timestamp: "17:25".to_owned(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::AssistantTurn {
            id: "a-1".to_owned(),
            model_id: "claude-sonnet-4-5".to_owned(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![bb_entry],
            work_log_collapsed: false,
            markdown: "已完成第一轮多智能体协同排查，并在 **共享黑板（SQLite WAL）** 中沉淀了以下高置信结论：\n\n1. `POST /api/export` 存在跨租户越权（`fact/tenant_header_bypass`），`tests/poc_export_idor.py` 已通过 `pytest` 核验。\n2. `worker-fix` 已申领 `src/handlers/export.rs` 租约锁，正在补充租户归属校验。\n3. `GET /api/audit × auth:role_b` 因新事实自动标记为 **待重开（ReopenCandidate）**，可在右侧黑板「矩阵」与「因果」视图中进一步追踪。".to_owned(),
            segments: vec![
                TurnSegment::ToolGroup {
                    id: "grp-bb-demo".to_owned(),
                    entry_ids: vec!["wl-bb-1".to_owned()],
                    collapsed: false,
                },
                TurnSegment::Markdown {
                    id: "md-bb-demo".to_owned(),
                    text: "已完成第一轮多智能体协同排查，并在 **共享黑板（SQLite WAL）** 中沉淀了以下高置信结论：\n\n1. `POST /api/export` 存在跨租户越权（`fact/tenant_header_bypass`），`tests/poc_export_idor.py` 已通过 `pytest` 核验。\n2. `worker-fix` 已申领 `src/handlers/export.rs` 租约锁，正在补充租户归属校验。\n3. `GET /api/audit × auth:role_b` 因新事实自动标记为 **待重开（ReopenCandidate）**，可在右侧黑板「矩阵」与「因果」视图中进一步追踪。".to_owned(),
                },
            ],
            is_streaming: false,
            duration_ms: 2850,
            tokens_in: 4820,
            tokens_out: 640,
            cached_tokens: 1200,
            cost_usd: 0.0,
        },
    ]);
    store.refresh_blackboard_snapshot();
}

#[test]
#[ignore = "offscreen GPU visual verification"]
fn capture_blackboard_visualization_showcase() {
    let out_dir = std::env::var("QIOQIO_HEADLESS_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/qioqio-blackboard-shots"));
    std::fs::create_dir_all(&out_dir).expect("create shot dir");
    let vp = size(px(1440.0), px(900.0));

    // 1. Cream Light — State & Locks + Expanded JSON + Chat ToolKind::Blackboard card
    let mut rig_cream = ShotRig::launch(vp, ThemePreference::QioQioCream);
    rig_cream.update_store(|s| {
        seed_showcase_data(s);
        s.open_blackboard_panel();
        s.blackboard_ui.expanded_key = Some("fact/tenant_header_bypass".to_owned());
        s.blackboard_ui.highlighted_key = Some("fact/tenant_header_bypass".to_owned());
    });
    rig_cream.capture(&out_dir, "01_blackboard_state_cream.png");

    // 2. Cream Light — Evidence Ledger view
    rig_cream.update_store(|s| {
        s.blackboard_ui.sub_tab = BlackboardSubTab::Ledger;
    });
    rig_cream.capture(&out_dir, "03_blackboard_ledger_cream.png");

    // 3. Cream Light — Causal Lineage DAG (Wide Expanded Review Mode)
    rig_cream.update_store(|s| {
        s.blackboard_ui.sub_tab = BlackboardSubTab::Lineage;
        s.blackboard_expanded = true;
        s.blackboard_ui.selected_lineage_node_id = Some("fact/tenant_header_bypass".to_owned());
    });
    rig_cream.capture(&out_dir, "05_blackboard_lineage_expanded_cream.png");

    // 4. Midnight Dark — State & Locks + Inline Composer open
    let mut rig_dark = ShotRig::launch(vp, ThemePreference::QioQioMidnight);
    rig_dark.update_store(|s| {
        seed_showcase_data(s);
        s.open_blackboard_panel();
        s.blackboard_ui.composer_open = true;
    });
    rig_dark.capture(&out_dir, "02_blackboard_state_midnight.png");

    // 5. Midnight Dark — 2-D FrontierMatrix + Governance (Wide Expanded Review Mode)
    rig_dark.update_store(|s| {
        s.blackboard_ui.composer_open = false;
        s.blackboard_ui.sub_tab = BlackboardSubTab::Frontier;
        s.blackboard_expanded = true;
        s.blackboard_ui.selected_frontier_cell =
            Some(("POST /api/export".to_owned(), "injection".to_owned()));
    });
    rig_dark.capture(&out_dir, "04_blackboard_frontier_expanded_midnight.png");

    // 6. Cream Light — Empty state with M04 off CTA hero
    let mut rig_empty = ShotRig::launch(vp, ThemePreference::QioQioCream);
    rig_empty.update_store(|s| {
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::Blackboard;
    });
    rig_empty.capture(&out_dir, "06_blackboard_empty_m04_off_cream.png");
}
