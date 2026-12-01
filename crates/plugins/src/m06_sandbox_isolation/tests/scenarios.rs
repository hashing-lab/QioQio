use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::RwLock as StdRwLock;

use async_trait::async_trait;
use qioqio_core::{
    AgentStartContext, AgentTask, BudgetLimits, CoreError, CoreResult, HarnessEngine,
    HarnessPlugin, HookDecision, LlmProvider, LlmRequest, LlmResponse, PluginContext,
    PluginManager, RunTermination, SandboxKind, ToolCallId, ToolCallSpec, ToolContext,
    ToolOutput, ToolRegistry,
};
use tempfile::TempDir;

use super::super::{SandboxIsolationConfig, SandboxIsolationPlugin};
use super::support::{CallInspectOnceLlm, InspectTool, MockMergeQueue, MockSandbox, base_exec_ctx};


/// Legacy fail-closed tier tests build an explicit strict config: the crate default is now
/// the permissive `workspace_write` posture.
fn strict_cfg() -> SandboxIsolationConfig {
    SandboxIsolationConfig {
        mode: qioqio_sandbox::SandboxMode::StrictUntrusted,
        network_allowed: false,
        require_sandbox: true,
        strict_kind_match: true,
        ..SandboxIsolationConfig::default()
    }
}

#[tokio::test]
async fn m06_fail_closed_when_missing_or_docker_sock_mounted() {
    let dir = TempDir::new().unwrap();
    let plugin = Arc::new(SandboxIsolationPlugin::new(
        strict_cfg(),
        None,
        None,
    ));
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(CallInspectOnceLlm {
            step: AtomicUsize::new(0),
        }),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );
    let ctx = base_exec_ctx(dir.path());
    let task = AgentTask {
        task_id: qioqio_core::TaskId::new(),
        prompt: "go".to_owned(),
        role: "dev".to_owned(),
        static_system_prefix: "SYS".to_owned(),
        model: "m".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };
    let err = engine.run(task, &ctx).await.unwrap_err();
    assert!(matches!(err, CoreError::HookBlocked { .. }));

    // Docker socket mount rejected
    let sb = Arc::new(MockSandbox {
        kind: SandboxKind::Docker,
        work_dir: dir.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let docker_cfg = SandboxIsolationConfig {
        kind: SandboxKind::Docker,
        docker_image: Some("alpine:3.20".to_owned()),
        writable_paths: vec![PathBuf::from("/var/run/docker.sock")],
        ..Default::default()
    };
    let docker_plugin = Arc::new(SandboxIsolationPlugin::new(docker_cfg, Some(sb), None));
    let pm2 = Arc::new(PluginManager::new(2));
    let mut reg2 = ToolRegistry::new();
    pm2.mount(docker_plugin, &mut reg2).unwrap();
    let engine2 = HarnessEngine::with_default_dispatcher(
        Arc::new(CallInspectOnceLlm {
            step: AtomicUsize::new(0),
        }),
        pm2,
        Arc::new(StdRwLock::new(reg2)),
    );
    let err2 = engine2
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "go".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &base_exec_ctx(dir.path()),
        )
        .await
        .unwrap_err();
    assert!(matches!(err2, CoreError::HookBlocked { .. }));
}

#[tokio::test]
async fn m06_worktree_merge_and_conflict_always_teardown() {
    let ws = TempDir::new().unwrap();
    let wt = TempDir::new().unwrap();

    // Happy path: provision -> tool sees worktree work_dir -> merge -> teardown
    let sb_ok = Arc::new(MockSandbox {
        kind: SandboxKind::GitWorktree,
        work_dir: wt.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let mq_ok = Arc::new(MockMergeQueue {
        has_conflicts: false,
        merge_called: AtomicBool::new(false),
    });
    let cfg = SandboxIsolationConfig {
        kind: SandboxKind::GitWorktree,
        ..Default::default()
    };
    let plugin_ok = Arc::new(SandboxIsolationPlugin::new(
        cfg.clone(),
        Some(sb_ok.clone()),
        Some(mq_ok.clone()),
    ));
    let inspect = Arc::new(InspectTool {
        observed_work_dir: Mutex::new(None),
        observed_sandbox_id: Mutex::new(None),
    });
    let mut reg = ToolRegistry::new();
    reg.register_builtin(inspect.clone()).unwrap();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin_ok, &mut reg).unwrap();
    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(CallInspectOnceLlm {
            step: AtomicUsize::new(0),
        }),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );

    let ctx_ok = base_exec_ctx(ws.path());
    let outcome = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "work".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx_ok,
        )
        .await
        .unwrap();
    assert!(outcome.verified);
    assert_eq!(
        ctx_ok.session.status().await,
        qioqio_core::SessionStatus::Completed
    );
    assert_eq!(
        *inspect.observed_work_dir.lock().unwrap(),
        Some(wt.path().to_path_buf())
    );
    assert_eq!(
        *inspect.observed_sandbox_id.lock().unwrap(),
        Some("sb-mock-1".to_owned())
    );
    assert!(mq_ok.merge_called.load(Ordering::SeqCst));
    assert_eq!(sb_ok.teardown_calls.load(Ordering::SeqCst), 1);

    // Conflict path: verified = false, Blocked, session status = Failed, AND teardown still executes
    let sb_conf = Arc::new(MockSandbox {
        kind: SandboxKind::GitWorktree,
        work_dir: wt.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let mq_conf = Arc::new(MockMergeQueue {
        has_conflicts: true,
        merge_called: AtomicBool::new(false),
    });
    let plugin_conf = Arc::new(SandboxIsolationPlugin::new(
        cfg,
        Some(sb_conf.clone()),
        Some(mq_conf.clone()),
    ));
    let mut reg2 = ToolRegistry::new();
    reg2.register_builtin(Arc::new(InspectTool {
        observed_work_dir: Mutex::new(None),
        observed_sandbox_id: Mutex::new(None),
    }))
    .unwrap();
    let pm2 = Arc::new(PluginManager::new(2));
    pm2.mount(plugin_conf, &mut reg2).unwrap();
    let engine2 = HarnessEngine::with_default_dispatcher(
        Arc::new(CallInspectOnceLlm {
            step: AtomicUsize::new(0),
        }),
        pm2,
        Arc::new(StdRwLock::new(reg2)),
    );

    let ctx_conf = base_exec_ctx(ws.path());
    let outcome2 = engine2
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "work".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx_conf,
        )
        .await
        .unwrap();
    assert!(!outcome2.verified);
    assert!(matches!(
        outcome2.termination,
        RunTermination::Blocked { .. }
    ));
    assert_eq!(
        ctx_conf.session.status().await,
        qioqio_core::SessionStatus::Failed
    );
    assert!(!mq_conf.merge_called.load(Ordering::SeqCst));
    assert_eq!(sb_conf.teardown_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn m06_cleanup_session_and_all_active_on_mid_run_error() {
    struct ErroringLlm;
    #[async_trait]
    impl LlmProvider for ErroringLlm {
        fn provider_id(&self) -> &str {
            "err-llm"
        }
        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            Err(CoreError::Model("simulated mid-run failure".to_owned()))
        }
    }

    let ws = TempDir::new().unwrap();
    let sb = Arc::new(MockSandbox {
        kind: SandboxKind::Local,
        work_dir: ws.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let plugin = Arc::new(SandboxIsolationPlugin::new(
        strict_cfg(),
        Some(sb.clone()),
        None,
    ));
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(Arc::clone(&plugin) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(ErroringLlm),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );

    let ctx1 = base_exec_ctx(ws.path());
    let err1 = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "fail".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx1,
        )
        .await
        .unwrap_err();
    assert!(matches!(err1, CoreError::Model(_)));
    // qioqio-core now dispatches after_agent on Err, so engine.run tears down immediately
    assert_eq!(sb.provision_calls.load(Ordering::SeqCst), 1);
    assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 1);
    assert!(!plugin.cleanup_session(&ctx1.session_id).await.unwrap());

    // cleanup_session and cleanup_all_active tear down handles when before_agent ran without after_agent
    let ctx2 = base_exec_ctx(ws.path());
    let ctx3 = base_exec_ctx(ws.path());
    let ctx4 = base_exec_ctx(ws.path());
    for ctx in [&ctx2, &ctx3, &ctx4] {
        let pctx = PluginContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: ws.path().to_path_buf(),
            work_dir: ws.path().to_path_buf(),
            session: Arc::clone(&ctx.session),
            event_log: Arc::clone(&ctx.event_log),
            blackboard: Arc::clone(&ctx.blackboard),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let mut start = AgentStartContext {
            static_system_prefix: "SYS".to_owned(),
            work_dir: ws.path().to_path_buf(),
            env: BTreeMap::new(),
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        assert!(matches!(
            plugin.before_agent(&pctx, &mut start).await.unwrap(),
            HookDecision::Continue
        ));
    }
    assert!(plugin.cleanup_session(&ctx2.session_id).await.unwrap());
    assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 2);
    assert!(!plugin.cleanup_session(&ctx2.session_id).await.unwrap());
    assert_eq!(plugin.cleanup_all_active().await.unwrap(), 2);
    assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 4);
    assert_eq!(plugin.cleanup_all_active().await.unwrap(), 0);

    // Best-effort Drop cleanup spawns teardown when plugin is dropped with an active handle
    let sb_drop = Arc::new(MockSandbox {
        kind: SandboxKind::Local,
        work_dir: ws.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    {
        let drop_plugin = Arc::new(SandboxIsolationPlugin::new(
            SandboxIsolationConfig::default(),
            Some(sb_drop.clone()),
            None,
        ));
        let ctx_drop = base_exec_ctx(ws.path());
        let pctx_drop = PluginContext {
            session_id: ctx_drop.session_id.clone(),
            agent_id: ctx_drop.agent_id.clone(),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: ws.path().to_path_buf(),
            work_dir: ws.path().to_path_buf(),
            session: Arc::clone(&ctx_drop.session),
            event_log: Arc::clone(&ctx_drop.event_log),
            blackboard: Arc::clone(&ctx_drop.blackboard),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let mut start_drop = AgentStartContext {
            static_system_prefix: "SYS".to_owned(),
            work_dir: ws.path().to_path_buf(),
            env: BTreeMap::new(),
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let _ = drop_plugin
            .before_agent(&pctx_drop, &mut start_drop)
            .await
            .unwrap();
    }
    tokio::task::yield_now().await;
    assert_eq!(sb_drop.teardown_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn m06_git_worktree_tears_down_without_merging_on_engine_error() {
    struct ErroringLlm;
    #[async_trait]
    impl LlmProvider for ErroringLlm {
        fn provider_id(&self) -> &str {
            "err-llm"
        }
        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            Err(CoreError::SafetyViolation(
                "simulated tool safety violation".to_owned(),
            ))
        }
    }

    let ws = TempDir::new().unwrap();
    let sb = Arc::new(MockSandbox {
        kind: SandboxKind::GitWorktree,
        work_dir: ws.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let mq = Arc::new(MockMergeQueue {
        has_conflicts: false,
        merge_called: AtomicBool::new(false),
    });
    let plugin = Arc::new(SandboxIsolationPlugin::new(
        SandboxIsolationConfig {
            kind: SandboxKind::GitWorktree,
            auto_merge_on_success: true,
            ..Default::default()
        },
        Some(sb.clone()),
        Some(mq.clone()),
    ));
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(Arc::clone(&plugin) as Arc<dyn HarnessPlugin>, &mut reg)
        .unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(ErroringLlm),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );
    let ctx = base_exec_ctx(ws.path());
    let err = engine
        .run(
            AgentTask {
                task_id: qioqio_core::TaskId::new(),
                prompt: "fail".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "SYS".to_owned(),
                model: "m".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));
    assert!(!mq.merge_called.load(Ordering::SeqCst));
    assert_eq!(sb.teardown_calls.load(Ordering::SeqCst), 1);
    assert!(!plugin.cleanup_session(&ctx.session_id).await.unwrap());
}

#[tokio::test]
async fn m06_read_only_rootfs_with_empty_writable_paths_preserves_empty_and_blocks_mutations() {
    let ws = TempDir::new().unwrap();
    let sb = Arc::new(MockSandbox {
        kind: SandboxKind::Local,
        work_dir: ws.path().to_path_buf(),
        fail_provision: false,
        provision_calls: AtomicUsize::new(0),
        teardown_calls: AtomicUsize::new(0),
    });
    let cfg = SandboxIsolationConfig {
        kind: SandboxKind::Local,
        read_only_rootfs: true,
        writable_paths: Vec::new(),
        mode: qioqio_sandbox::SandboxMode::StrictUntrusted,
        network_allowed: false,
        ..Default::default()
    };
    let plugin = Arc::new(SandboxIsolationPlugin::new(cfg, Some(sb), None));

    let ctx = base_exec_ctx(ws.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: qioqio_core::ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&ctx.session),
        event_log: Arc::clone(&ctx.event_log),
        blackboard: Arc::clone(&ctx.blackboard),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut start = AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: ws.path().to_path_buf(),
        env: BTreeMap::new(),
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let decision = plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(matches!(decision, HookDecision::Continue));
    let handle = start.sandbox_handle.expect("sandbox handle provisioned");
    assert!(
        handle.writable_paths.is_empty(),
        "writable_paths must stay empty when read_only_rootfs=true"
    );

    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let tool_ctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        ws.path().to_path_buf(),
    )
    .with_sandbox_handle(handle);

    for blocked in ["write", "hashline_edit", "apply_patch", "bash_pty"] {
        let call = ToolCallSpec::new(
            ToolCallId::from_string(format!("c-{blocked}")),
            blocked,
            serde_json::json!({"path": "mutated.txt", "command": "touch x"}),
        );
        let err = pm
            .dispatch_tool_call(&pctx, &tool_ctx, call, |_| {
                Box::pin(async { Ok(ToolOutput::ok("should not run")) })
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, CoreError::SafetyViolation(_)),
            "expected SafetyViolation for '{blocked}', got {err:?}"
        );
    }

    let read_call = ToolCallSpec::new(
        ToolCallId::from_string("c-read"),
        "read",
        serde_json::json!({"path": "ok.txt"}),
    );
    let read_out = pm
        .dispatch_tool_call(&pctx, &tool_ctx, read_call, |_| {
            Box::pin(async { Ok(ToolOutput::ok("read-ok")) })
        })
        .await
        .unwrap();
    assert_eq!(read_out.content, "read-ok");
}
