use super::*;
use serde_json::json;
use std::time::Duration;

struct DummyTool {
    spec: ToolSpec,
    safe: bool,
    mode: DummyMode,
}

enum DummyMode {
    Echo,
    FailRecoverable,
    FailSafety,
    SleepMs(u64),
}

#[async_trait]
impl Tool for DummyTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.safe
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        match self.mode {
            DummyMode::Echo => Ok(ToolOutput::ok(format!("{}:{}", self.spec.name, args))),
            DummyMode::FailRecoverable => {
                Err(CoreError::tool(&self.spec.name, "bad input"))
            }
            DummyMode::FailSafety => {
                Err(CoreError::SafetyViolation("blocked by firewall".to_owned()))
            }
            DummyMode::SleepMs(ms) => {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                Ok(ToolOutput::ok(self.spec.name.clone()))
            }
        }
    }
}

#[test]
fn registry_plugin_owner_tracking_and_clean_unmount() {
    let mut reg = ToolRegistry::new();
    let builtin = Arc::new(DummyTool {
        spec: ToolSpec::new("read", "Read file", BTreeMap::new()),
        safe: true,
        mode: DummyMode::Echo,
    });
    let p_a = Arc::new(DummyTool {
        spec: ToolSpec::new("rg", "Search", BTreeMap::new()),
        safe: true,
        mode: DummyMode::Echo,
    });
    let p_b = Arc::new(DummyTool {
        spec: ToolSpec::new("ast", "AST search", BTreeMap::new()),
        safe: true,
        mode: DummyMode::Echo,
    });

    reg.register_builtin(builtin).unwrap();
    reg.register_for_plugin("m01", p_a).unwrap();
    reg.register_for_plugin("m01", p_b).unwrap();

    let dup = Arc::new(DummyTool {
        spec: ToolSpec::new("read", "Duplicate", BTreeMap::new()),
        safe: false,
        mode: DummyMode::Echo,
    });
    assert!(matches!(reg.register(dup), Err(CoreError::Conflict(_))));

    let removed = reg.unregister_plugin_tools("m01");
    assert_eq!(removed, vec!["ast", "rg"]);
    assert!(reg.contains("read"));
    assert!(!reg.contains("rg"));
    assert!(!reg.contains("ast"));
    assert_eq!(reg.len(), 1);
}

#[test]
fn registry_visible_specs_and_search_deferred() {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("zeta", "Write file", BTreeMap::new()),
        safe: false,
        mode: DummyMode::Echo,
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("alpha", "Read file", BTreeMap::new()).with_read_only(true),
        safe: true,
        mode: DummyMode::Echo,
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("mcp_scan", "Network scanner", BTreeMap::new())
            .with_deferred(true)
            .with_tags(vec!["pentest".to_owned(), "nmap".to_owned()]),
        safe: false,
        mode: DummyMode::Echo,
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("mcp_db", "SQL query", BTreeMap::new())
            .with_deferred(true)
            .with_tags(vec!["sql".to_owned()]),
        safe: true,
        mode: DummyMode::Echo,
    }))
    .unwrap();

    let all_names: Vec<String> = reg.all_specs().into_iter().map(|s| s.name).collect();
    assert_eq!(all_names, vec!["alpha", "mcp_db", "mcp_scan", "zeta"]);

    let default_visible: Vec<String> =
        reg.visible_specs(None).into_iter().map(|s| s.name).collect();
    assert_eq!(default_visible, vec!["alpha", "zeta"]);

    let mask: BTreeSet<String> = ["mcp_scan".to_owned(), "zeta".to_owned()]
        .into_iter()
        .collect();
    let masked: Vec<String> = reg
        .visible_specs(Some(&mask))
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(masked, vec!["mcp_scan", "zeta"]);

    let found = reg.search_deferred("NMAP", 1);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "mcp_scan");
}

#[tokio::test]
async fn sequential_dispatcher_execution_errors_and_cancel() {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("ok", "ok", BTreeMap::new()),
        safe: true,
        mode: DummyMode::Echo,
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("rec_err", "rec", BTreeMap::new()),
        safe: false,
        mode: DummyMode::FailRecoverable,
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("safety", "safety", BTreeMap::new()),
        safe: false,
        mode: DummyMode::FailSafety,
    }))
    .unwrap();

    let runner = RegistryToolRunner(&reg);
    let dispatcher = SequentialToolDispatcher;
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), PathBuf::from("."));

    let results = dispatcher
        .dispatch_batch(
            vec![
                ToolCallSpec::new(ToolCallId::from_string("1"), "ok", json!({"x": 1})),
                ToolCallSpec::new(ToolCallId::from_string("2"), "missing", json!({})),
                ToolCallSpec::new(ToolCallId::from_string("3"), "rec_err", json!({})),
            ],
            &ctx,
            &runner,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 3);
    assert!(!results[0].output.is_error);
    assert!(results[1].output.is_error);
    assert!(results[1].output.content.contains("unknown tool"));
    assert!(results[2].output.is_error);
    assert!(results[2].output.content.contains("bad input"));

    let err = dispatcher
        .dispatch_batch(
            vec![ToolCallSpec::new(
                ToolCallId::from_string("4"),
                "safety",
                json!({}),
            )],
            &ctx,
            &runner,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));

    let (tx, rx) = watch::channel(true);
    let _keep = tx;
    let cancel_ctx = ctx.with_cancel(rx);
    let err = dispatcher
        .dispatch_batch(
            vec![ToolCallSpec::new(
                ToolCallId::from_string("5"),
                "ok",
                json!({}),
            )],
            &cancel_ctx,
            &runner,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
}

#[tokio::test]
async fn default_dispatcher_runs_read_wave_concurrently_and_preserves_order() {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("r1", "read1", BTreeMap::new()),
        safe: true,
        mode: DummyMode::SleepMs(50),
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("r2", "read2", BTreeMap::new()),
        safe: true,
        mode: DummyMode::SleepMs(50),
    }))
    .unwrap();
    reg.register(Arc::new(DummyTool {
        spec: ToolSpec::new("w1", "write1", BTreeMap::new()),
        safe: false,
        mode: DummyMode::Echo,
    }))
    .unwrap();

    let runner = RegistryToolRunner(&reg);
    let dispatcher = DefaultToolDispatcher;
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), PathBuf::from("."));

    let start = Instant::now();
    let results = dispatcher
        .dispatch_batch(
            vec![
                ToolCallSpec::new(ToolCallId::from_string("c1"), "r1", json!({})),
                ToolCallSpec::new(ToolCallId::from_string("c2"), "r2", json!({})),
                ToolCallSpec::new(ToolCallId::from_string("c3"), "w1", json!({})),
            ],
            &ctx,
            &runner,
        )
        .await
        .unwrap();
    let elapsed = start.elapsed();

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].tool_name, "r1");
    assert_eq!(results[1].tool_name, "r2");
    assert_eq!(results[2].tool_name, "w1");
    assert!(
        elapsed < Duration::from_millis(95),
        "expected concurrent read wave (<95ms), took {elapsed:?}"
    );
}
