//! t-takeover-restore ④ 集成测试：启动期 `recover_journal`、
//! `POST /api/proxy/restore`、`POST /api/proxy/retake`、
//! `POST /api/proxy/conflict/resolve`、`GET /api/recovery`。
//!
//! 硬边界（与全部既有 daemon 集成测试一致）：只用内存
//! [`qioqio_platform::FakeSystemProxyBackend`] + FakeClock/FakeProcessInfo/
//! FakeProcessControl 事务上下文 + 临时 QIOQIO_HOME + 临时端口——
//! 绝不触碰真实系统代理设置、Keychain 与其他进程。

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use qioqio_gateway_daemon::supervisor::ServeOptions;
use serde_json::{Value, json};

use support::{cleanup, http_request, temp_home};

/// 测试上下文（同 control_api.rs 的 Running：runtime + 端口 + token + home
/// + 真实主循环句柄）。
struct Running {
    runtime: Arc<qioqio_gateway_daemon::supervisor::DaemonRuntime>,
    ports: support::StartedPorts,
    token: String,
    home: std::path::PathBuf,
    join: tokio::task::JoinHandle<qioqio_gateway_daemon::Result<i32>>,
}

impl Running {
    fn port(&self) -> u16 {
        self.ports.control
    }

    fn token(&self) -> &str {
        &self.token
    }
}

async fn boot_with(home: std::path::PathBuf, options: ServeOptions) -> Running {
    let started = qioqio_gateway_daemon::start_runtime(options)
        .await
        .expect("daemon start");
    let ports = support::StartedPorts {
        control: started.ports.control,
        frontend: started.ports.frontend,
        mitm: started.ports.mitm,
    };
    let runtime = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());
    let token =
        std::fs::read_to_string(home.join("runtime/router/state/control-api-token")).unwrap();
    Running {
        runtime,
        ports,
        token: token.trim().to_string(),
        home,
        join,
    }
}

/// 注入内存 Fake + fake 事务上下文启动（绝不触碰真实系统代理）。
/// `home` 由调用方持有：崩溃现场 journal 必须预置在 daemon 将要读取的
/// 同一路径下。
async fn boot_with_fake_at(
    home: std::path::PathBuf,
    fake: &Arc<qioqio_platform::FakeSystemProxyBackend>,
    ctx: qioqio_platform::SystemContext,
) -> Running {
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(ctx);
    boot_with(home, options).await
}

/// 无预置现场、内部建 home 的便捷启动。
async fn boot_with_fake(
    tag: &str,
    fake: &Arc<qioqio_platform::FakeSystemProxyBackend>,
    ctx: qioqio_platform::SystemContext,
) -> Running {
    boot_with_fake_at(temp_home(tag), fake, ctx).await
}

async fn stop(running: Running) -> i32 {
    running.runtime.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    cleanup(&running.home);
    code
}

/// 事务上下文字面量（FakeClock/FakeProcessInfo/FakeProcessControl；零系统写）。
fn fake_system_context() -> qioqio_platform::SystemContext {
    qioqio_platform::SystemContext {
        clock: Arc::new(qioqio_platform::FakeClock::new(100.0)),
        process: Arc::new(qioqio_platform::FakeProcessInfo::new()),
        control: Arc::new(qioqio_platform::FakeProcessControl::new()),
    }
}

fn journal_path_of(home: &Path) -> std::path::PathBuf {
    home.join("runtime/router/state/recovery.json")
}

fn read_journal(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap())
        .expect("journal file must be valid JSON")
}

/// 用真实事务链在 daemon 外预置一个「崩溃遗留」的 active journal：同一
/// fake backend + fake 事务上下文走 open → begin → apply → activate，事务
/// 对象随即 drop（不做 restore）= owner 死亡、phase=active 留在盘上。
/// 「崩溃前系统代理指向 127.0.0.1:expected_port」。`ctx` 允许与 daemon 侧
/// 共享同一 FakeProcessInfo（活 owner 用例）。
fn preset_crashed_journal(
    journal_path: &Path,
    fake: &Arc<qioqio_platform::FakeSystemProxyBackend>,
    expected_port: u16,
    ctx: qioqio_platform::SystemContext,
) {
    let mut transaction = qioqio_platform::SystemProxyTransaction::open(
        journal_path.to_owned(),
        Arc::clone(fake) as Arc<dyn qioqio_platform::backend::SystemProxyBackend>,
        ctx,
    )
    .expect("open external transaction");
    transaction
        .begin(qioqio_platform::BeginPlan {
            expected: qioqio_platform::ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: expected_port,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into(), "Ethernet".into()],
            upstream: "direct".into(),
            ..qioqio_platform::BeginPlan::default()
        })
        .expect("begin external transaction");
    transaction.apply().expect("apply external transaction");
    transaction.activate(None).expect("activate");
    assert_eq!(transaction.phase(), qioqio_platform::Phase::Active);
    drop(transaction); // 「崩溃」：flock 随对象释放，active journal 留在盘上。
}

/// 预置崩溃现场 + 模拟用户把代理抢走（HTTP 端口改成 7890：effective 与
/// Wi-Fi 持久化 config 双侧），启动 daemon → 启动期恢复应让出所有权
/// （journal external_change、零写入）。返回 daemon 句柄与启动前的调用数。
async fn boot_with_external_change_conflict(
    tag: &str,
    fake: &Arc<qioqio_platform::FakeSystemProxyBackend>,
) -> (Running, usize) {
    let home = temp_home(tag);
    let journal_path = journal_path_of(&home);
    preset_crashed_journal(&journal_path, fake, 18_080, fake_system_context());
    let calls_before = fake.calls().len();
    fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
    fake.set_active("HTTPPort", json!(7890));
    let running = boot_with_fake_at(home, fake, fake_system_context()).await;
    // 启动期恢复已完成让出：journal external_change（终态）、零写入。
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "external_change", "{}", journal);
    assert_eq!(
        fake.calls().len(),
        calls_before,
        "external change recovery must not write: {:?}",
        fake.calls()
    );
    (running, calls_before)
}

/// 验收①：FakeBackend 预置未终态 journal（owner 已死）→ 启动 daemon 后
/// 系统代理被恢复且 journal 进入终态 restored。
#[tokio::test]
async fn startup_recovery_restores_stale_journal_with_dead_owner() {
    let home = temp_home("recrestore");
    let journal_path = journal_path_of(&home);
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    preset_crashed_journal(&journal_path, &fake, 18_080, fake_system_context());
    // 崩溃现场：系统代理指向已死的 18080。
    assert_eq!(fake.active_map()["HTTPPort"], json!(18_080));
    assert_eq!(fake.active_map()["HTTPEnable"], json!(1));
    let calls_before = fake.calls().len();

    let running = boot_with_fake_at(home, &fake, fake_system_context()).await;

    // 启动即恢复：系统代理回到接管前形状（全关，state-off 移除 host/port）。
    let active = fake.active_map();
    assert_eq!(active["HTTPEnable"], json!(0), "{active:?}");
    assert_eq!(active["HTTPSEnable"], json!(0), "{active:?}");
    assert!(
        active.get("HTTPPort").is_none(),
        "state off removes host/port from the effective dict: {active:?}"
    );
    // journal 进入终态 restored。
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "restored", "{}", journal);
    assert_eq!(journal["generation"], 1, "{}", journal);
    // 恢复动词出现在 backend 调用里（真实写回证据）。
    let calls = fake.calls();
    assert!(
        calls.iter().any(|argv| {
            argv.len() > 3
                && (argv[1] == "-setwebproxystate" || argv[1] == "-setsecurewebproxystate")
                && argv[3] == "off"
        }),
        "restore verbs must appear: {:?}",
        calls
    );
    assert!(calls.len() > calls_before, "recovery must invoke verbs");

    // GET /api/recovery：journal 视图 + 启动恢复事件。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["journal"]["phase"], "restored", "{}", response.body);
    let events = body["events"].as_array().expect("events array");
    assert!(
        events.iter().any(|event| {
            event["phase"] == "restored"
                && event["detail"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("startup recovery")
        }),
        "startup recovery event expected: {}",
        response.body
    );
    assert!(
        events[0]["journalPath"]
            .as_str()
            .is_some_and(|path| path.ends_with("recovery.json")),
        "event must carry the journal path: {events:?}"
    );

    // 恢复诊断（Ok/Repair）可达。
    let response = http_request(
        running.port(),
        "GET",
        "/api/diagnostics/events",
        Some(running.token()),
        None,
    )
    .await;
    let diagnostics = response.json();
    let diag_text = serde_json::to_string(&diagnostics).unwrap_or_default();
    assert!(
        diag_text.contains("stale system proxy recovered at startup"),
        "recovery diagnostic expected: {diag_text}"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 验收②前半：external_change 场景启动恢复绝不写任何代理（journal →
/// external_change、用户配置原样保留）。
#[tokio::test]
async fn startup_recovery_yields_to_external_change_without_writing() {
    let home = temp_home("recexternal");
    let journal_path = journal_path_of(&home);
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    preset_crashed_journal(&journal_path, &fake, 18_080, fake_system_context());
    let calls_before = fake.calls().len();
    // 用户把代理抢走（Clash 7890）：effective + service config 双侧。
    fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
    fake.set_active("HTTPPort", json!(7890));

    let running = boot_with_fake_at(home, &fake, fake_system_context()).await;

    assert_eq!(
        fake.calls().len(),
        calls_before,
        "startup recovery must not write a single verb on external change: {:?}",
        fake.calls()
    );
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "external_change", "{}", journal);
    assert!(
        serde_json::to_string(&journal["notes"])
            .unwrap_or_default()
            .contains("Wi-Fi"),
        "external change must be attributed to Wi-Fi in journal notes: {}",
        journal
    );
    assert_eq!(
        fake.active_map()["HTTPPort"],
        json!(7890),
        "user's proxy must stay untouched"
    );
    // GET /api/recovery 反映 external_change。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["journal"]["phase"], "external_change");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 验收②后半（restore 端点，KNOWN-LIMITATIONS §2 #4 场景）：active 接管中
/// 用户改系统代理 → `POST /api/proxy/restore` 返回 409 external_change 信封
/// （detail 归因 Wi-Fi），仍零写入、journal → external_change（终态）。
/// （启动期恢复已把「崩溃 + 外部变更」消费成终态，端点的 external_change
/// 检测走运行中的槽内事务路径。）
#[tokio::test]
async fn proxy_restore_reports_external_change_without_writing() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_with_fake("recrestore409", &fake, fake_system_context()).await;
    let journal_path = journal_path_of(&running.home);

    // 接管 → active。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let calls_after_apply = fake.calls().len();
    assert!(calls_after_apply > 0);

    // 用户把代理抢走（Clash 7890）：effective + Wi-Fi 持久化 config 双侧。
    fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
    fake.set_active("HTTPPort", json!(7890));

    // restore → CAS 检出外部变更：一个字不写，409 + 归因。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 409, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["error"], "external_change", "{}", response.body);
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("Wi-Fi"),
        "409 detail must attribute the changed service: {detail}"
    );
    assert!(
        detail.contains("conflict/resolve"),
        "409 detail must point at the resolve endpoint: {detail}"
    );
    assert_eq!(
        fake.calls().len(),
        calls_after_apply,
        "restore on external change must not write: {:?}",
        fake.calls()
    );
    // 用户配置原样、journal → external_change（终态）。
    assert_eq!(fake.active_map()["HTTPPort"], json!(7890));
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "external_change", "{}", journal);
    // 运行态收账：非 active、systemProxy 非 ok。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    let status = response.json();
    assert_ne!(status["phase"], json!("active"), "{}", status);
    assert_eq!(status["systemProxy"]["state"], "disabled", "{}", status);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 验收③前半（keep_user）：确认外部变更、绝不回写；journal 保持
/// external_change（可重复确认）。
#[tokio::test]
async fn conflict_resolve_keep_user_never_rewrites() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let (running, calls_before) = boot_with_external_change_conflict("reckeepuser", &fake).await;
    let journal_path = journal_path_of(&running.home);

    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"keep_user"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["resolution"], "keep_user", "{}", response.body);
    assert_eq!(body["phase"], "external_change");
    // 零写入；用户配置原样。
    assert_eq!(fake.calls().len(), calls_before, "{:?}", fake.calls());
    assert_eq!(fake.active_map()["HTTPPort"], json!(7890));
    // journal 注记 + 事件。
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "external_change", "{}", journal);
    assert!(
        serde_json::to_string(&journal["notes"])
            .unwrap_or_default()
            .contains("keep_user"),
        "{}",
        journal
    );
    // 重复确认（Python resolve_conflict keep-user 可重复）→ 仍 200。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"keep_user"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(fake.calls().len(), calls_before);
    // recovery 事件含 keep_user。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    let recovery = response.json();
    assert!(
        recovery["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("keep_user")),
        "{}",
        recovery
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 验收③中（retake）：基于当前新设置重跑完整接管事务；fresh snapshot 成为
/// 新备份（generation +1、phase=active、系统指向本 daemon frontend）。
#[tokio::test]
async fn conflict_resolve_retake_reruns_takeover_chain() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let (running, calls_before) = boot_with_external_change_conflict("recretake", &fake).await;
    let journal_path = journal_path_of(&running.home);

    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"retake"}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["systemProxy"]["state"], "ok", "{}", response.body);
    assert_eq!(
        body["systemProxy"]["services"],
        json!(["Wi-Fi", "Ethernet"]),
        "{}",
        response.body
    );
    assert_eq!(body["phase"], "active");
    // 系统代理指向本 daemon 的 frontend（新事务的真实端口）。
    let active = fake.active_map();
    assert_eq!(active["HTTPProxy"], json!("127.0.0.1"));
    assert_eq!(active["HTTPPort"], json!(running.ports.frontend as i64));
    // journal：新 generation（external 遗留 gen=1 → retake gen=2）、phase=active。
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "active", "{}", journal);
    assert_eq!(journal["generation"], 2, "{}", journal);
    // 新备份 = retake 时的 fresh snapshot（Wi-Fi config 带 7890——用户改过的形状）。
    assert_eq!(
        journal["snapshot"]["services"][0]["config"]["HTTPPort"],
        json!(7890),
        "fresh snapshot must record the user's current shape: {}",
        journal
    );
    assert!(fake.calls().len() > calls_before, "retake must write");
    // recovery 事件含 retake。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    let recovery = response.json();
    assert!(
        recovery["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("retake")),
        "{}",
        recovery
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 验收③后（restore_backup）：无 confirm → 400 confirmation_required；
/// confirm 后有意覆盖（无 expected_port 守卫）→ 快照写回、journal → restored。
#[tokio::test]
async fn conflict_resolve_restore_backup_requires_confirm_then_overwrites() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let (running, calls_before) = boot_with_external_change_conflict("recbackup", &fake).await;
    let journal_path = journal_path_of(&running.home);

    // 无 confirm → 400 confirmation_required，零写入。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"restore_backup"}"#),
    )
    .await;
    assert_eq!(response.status, 400, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "confirmation_required", "{}", response.body);
    assert_eq!(fake.calls().len(), calls_before, "{:?}", fake.calls());

    // confirm → 有意覆盖：接管前快照（全关）写回。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"restore_backup","confirm":true}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["restored"], true, "{}", response.body);
    assert_eq!(
        body["network"],
        json!(["Ethernet", "Wi-Fi"]),
        "restore order is applied-reversed: {}",
        response.body
    );
    // 系统代理回到备份形状（全关；用户 7890 被确认覆盖）。
    let active = fake.active_map();
    assert_eq!(active["HTTPEnable"], json!(0), "{active:?}");
    assert_eq!(active["HTTPSEnable"], json!(0), "{active:?}");
    // journal → restored + 回滚报告完整。
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "restored", "{}", journal);
    assert_eq!(journal["rollback"]["complete"], true, "{}", journal);
    // 恢复动词证据。
    let calls = fake.calls();
    assert!(
        calls
            .iter()
            .any(|argv| { argv.len() > 3 && argv[1] == "-setwebproxystate" && argv[3] == "off" }),
        "restore verbs: {calls:?}"
    );
    // 运行态收账 services_only。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    let status = response.json();
    assert_eq!(status["phase"], "services_only", "{}", status);
    assert_eq!(status["systemProxy"]["state"], "disabled");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 无冲突可解（无 journal / phase 非 external_change）→ 409
/// transaction_conflict；未知 action / 缺 body → 400。
#[tokio::test]
async fn conflict_resolve_rejects_without_conflict_or_bad_action() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_with_fake("recnoconflict", &fake, fake_system_context()).await;
    let journal_path = journal_path_of(&running.home);
    assert!(!journal_path.exists(), "fresh daemon has no journal");

    // 无 journal → 409。
    for action in ["keep_user", "retake", "restore_backup"] {
        let response = http_request(
            running.port(),
            "POST",
            "/api/proxy/conflict/resolve",
            Some(running.token()),
            Some(&format!(r#"{{"action":"{action}"}}"#)),
        )
        .await;
        assert_eq!(response.status, 409, "action {action}: {}", response.body);
        let body = response.json();
        assert_eq!(body["error"], "transaction_conflict", "action {action}");
        assert!(
            body["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("no external-change conflict"),
            "action {action}: {}",
            response.body
        );
    }
    // 零副作用。
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!journal_path.exists(), "resolve must not create a journal");

    // 缺 body → 400。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 400, "{}", response.body);
    // 未知 action → 400。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/conflict/resolve",
        Some(running.token()),
        Some(r#"{"action":"nuke"}"#),
    )
    .await;
    assert_eq!(response.status, 400, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "bad_request");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("keep_user"),
        "400 detail must list the valid actions: {}",
        response.body
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 槽内事务 restore：takeover active 后 `POST /api/proxy/restore` → 200
/// `{restored:true}` + 系统全关 + 运行态 services_only；重复调用 → 200
/// `{restored:false}`（终态无可恢复，不伪装成功）。
#[tokio::test]
async fn proxy_restore_restores_slot_transaction_then_noops() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_with_fake("recslot", &fake, fake_system_context()).await;
    let journal_path = journal_path_of(&running.home);

    // 接管 → active。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["phase"], "active");

    // restore → 槽内事务 begin_stop → restore。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["restored"], true, "{}", response.body);
    assert_eq!(
        body["network"],
        json!(["Ethernet", "Wi-Fi"]),
        "{}",
        response.body
    );
    // 系统代理全关、journal 终态 restored。
    let active = fake.active_map();
    assert_eq!(active["HTTPEnable"], json!(0), "{active:?}");
    assert_eq!(active["HTTPSEnable"], json!(0));
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "restored", "{}", journal);
    // 运行态收账。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    let status = response.json();
    assert_eq!(status["phase"], "services_only", "{}", status);
    assert_eq!(status["systemProxy"]["state"], "disabled");

    // 再次 restore：journal 已终态 → 200 {restored:false, network:[]}。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["restored"], false, "{}", response.body);
    assert_eq!(body["network"], json!([]), "{}", response.body);
    // GET /api/recovery 反映终态。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["journal"]["phase"], "restored");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// `POST /api/proxy/retake`：接管 → restore → retake 重跑全链（新 generation、
/// phase=active、系统指向 frontend）。
#[tokio::test]
async fn proxy_retake_retries_takeover_after_restore() {
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_with_fake("recretake2", &fake, fake_system_context()).await;
    let journal_path = journal_path_of(&running.home);

    // 第一次 retake（无 journal，纯新接管）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/retake",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["systemProxy"]["state"], "ok", "{}", response.body);
    assert_eq!(body["phase"], "active");
    assert_eq!(
        fake.active_map()["HTTPPort"],
        json!(running.ports.frontend as i64)
    );

    // restore（终态 restored）→ 第二次 retake（generation +1）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["restored"], true, "{}", response.body);
    assert_eq!(read_journal(&journal_path)["phase"], "restored");

    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/retake",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["phase"], "active", "{}", response.body);
    let journal = read_journal(&journal_path);
    assert_eq!(journal["phase"], "active", "{}", journal);
    assert_eq!(
        journal["generation"], 2,
        "retake after restored must start a fresh generation: {}",
        journal
    );
    assert_eq!(
        fake.active_map()["HTTPPort"],
        json!(running.ports.frontend as i64)
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// journal owner 仍存活（preset 与 daemon 共享同一 FakeProcessInfo，把
/// 本测试进程 pid 标记为存活）→ 启动恢复不动作、`POST /api/proxy/restore`
/// → 409 transaction_conflict（绝不抢活 owner）。
#[tokio::test]
async fn proxy_restore_refuses_to_restore_over_live_owner() {
    let home = temp_home("recliveowner");
    let journal_path = journal_path_of(&home);
    let fake = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    // owner（本测试进程 pid）在共享 fake 进程表里标记存活：preset 事务把它
    // 记进 journal（start_time=1.0），daemon 侧同一张表读到 alive + 匹配。
    let process = Arc::new(qioqio_platform::FakeProcessInfo::new());
    process.alive(std::process::id(), 1.0);
    let shared_ctx = qioqio_platform::SystemContext {
        clock: Arc::new(qioqio_platform::FakeClock::new(100.0)),
        process: Arc::clone(&process) as Arc<dyn qioqio_platform::ProcessInfo>,
        control: Arc::new(qioqio_platform::FakeProcessControl::new()),
    };
    preset_crashed_journal(&journal_path, &fake, 18_080, shared_ctx);
    let daemon_ctx = qioqio_platform::SystemContext {
        clock: Arc::new(qioqio_platform::FakeClock::new(100.0)),
        process,
        control: Arc::new(qioqio_platform::FakeProcessControl::new()),
    };
    let calls_before = fake.calls().len();
    let running = boot_with_fake_at(home, &fake, daemon_ctx).await;

    // 启动恢复让活 owner 优先：journal 原样（active）、零写入。
    assert_eq!(read_journal(&journal_path)["phase"], "active");
    assert_eq!(fake.calls().len(), calls_before, "{:?}", fake.calls());
    assert_eq!(fake.active_map()["HTTPPort"], json!(18_080));

    // restore → 409 transaction_conflict（点名活 owner pid）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 409, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "transaction_conflict", "{}", response.body);
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("still alive"),
        "{}",
        response.body
    );
    assert_eq!(fake.calls().len(), calls_before, "{:?}", fake.calls());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// backend 未接线（生产本阶段形状）：restore/retake/conflict resolve → 501
/// `not_implemented`（绝不伪装成功）；`GET /api/recovery` 是纯 journal 只读
/// 视图 → 200 `{"journal":null,"events":[]}`。
#[tokio::test]
async fn proxy_endpoints_without_backend_are_501_but_recovery_view_works() {
    let home = temp_home("recnobackend");
    let mut options = support::test_options(&home);
    options.test_keychain = false;
    options.disable_system_proxy_backend = true;
    options.system_proxy_backend = None;
    options.system_proxy_context = None;
    let running = boot_with(home, options).await;

    // restore / retake → 501。
    for (method, path, body) in [
        ("POST", "/api/proxy/restore", None),
        ("POST", "/api/proxy/retake", None),
        (
            "POST",
            "/api/proxy/conflict/resolve",
            Some(r#"{"action":"keep_user"}"#),
        ),
    ] {
        let response =
            http_request(running.port(), method, path, Some(running.token()), body).await;
        assert_eq!(response.status, 501, "{method} {path}: {}", response.body);
        let parsed = response.json();
        assert_eq!(parsed["error"], "not_implemented", "{method} {path}");
        assert_eq!(parsed["contractVersion"], 1, "{method} {path}");
        assert!(
            parsed["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("not wired"),
            "{method} {path}: {}",
            response.body
        );
    }

    // recovery 视图照常工作（无 journal → null）。
    let response = http_request(
        running.port(),
        "GET",
        "/api/recovery",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["journal"], Value::Null, "{}", response.body);
    assert_eq!(body["events"], json!([]));

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}
