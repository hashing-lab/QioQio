    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock};

    use async_trait::async_trait;
    use qioqio_core::{
        CoreError, CoreResult, Tool, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
        ToolRunner, ToolSpec,
    };
    use serde_json::{Value, json};
    use crate::fs_tools::{ReadTool, WriteTool};
    use crate::search::AuditedRgTool;
    use qioqio_core::{AgentId, SessionId};
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    struct RegistryToolRunner(Arc<RwLock<ToolRegistry>>);

    #[async_trait]
    impl ToolRunner for RegistryToolRunner {
        fn is_concurrency_safe(&self, tool_name: &str) -> bool {
            self.0
                .read()
                .map(|g| g.is_concurrency_safe(tool_name))
                .unwrap_or(false)
        }

        async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let tool = {
                let guard = self.0.read().map_err(|_| {
                    CoreError::InvalidState("tool registry lock poisoned".to_owned())
                })?;
                guard.get(&call.name)
            };
            match tool {
                Some(t) => t.execute(call.arguments, ctx).await,
                None => Ok(ToolOutput::err(format!("unknown tool: {}", call.name))),
            }
        }
    }

    fn test_ctx_with_reg(root: &Path, reg: Arc<RwLock<ToolRegistry>>) -> ToolContext {
        test_ctx(root).with_tool_runner(Arc::new(RegistryToolRunner(reg)))
    }

    struct ReentrantCallerTool {
        codemode: Arc<CodeModeTool>,
    }

    #[async_trait]
    impl Tool for ReentrantCallerTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("reenter", "Calls code_mode indirectly", BTreeMap::new())
                .with_read_only(true)
        }

        async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            self.codemode
                .execute(
                    json!({"steps": [{"tool": "read", "args": {"path": "a.txt"}}]}),
                    ctx,
                )
                .await
        }
    }

    struct OrderProbeTool {
        name: String,
        safe: bool,
        delay_ms: u64,
        fail: bool,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Tool for OrderProbeTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "probe", BTreeMap::new()).with_read_only(self.safe)
        }

        fn is_concurrency_safe(&self) -> bool {
            self.safe
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let tag = args
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or(&self.name)
                .to_owned();
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(cur, Ordering::SeqCst);
            self.log.lock().unwrap().push(format!("start:{tag}"));
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            self.log.lock().unwrap().push(format!("end:{tag}"));
            self.active.fetch_sub(1, Ordering::SeqCst);
            if self.fail {
                Ok(ToolOutput::err(format!("failed:{tag}")))
            } else {
                Ok(ToolOutput::ok(tag))
            }
        }
    }

    #[tokio::test]
    async fn codemode_json_pipeline_interpolation_and_script_mode() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "needle_here\n").unwrap();

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(Arc::new(AuditedRgTool::new())).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let codemode = CodeModeTool::new(shared_reg.clone());

        // JSON pipeline: concurrent reads/search -> write barrier with $steps interpolation -> read back
        let out = codemode
            .execute(
                json!({
                    "steps": [
                        {"id": "r_a", "tool": "read", "args": {"path": "a.txt"}},
                        {"id": "rg_a", "tool": "audited_rg", "args": {"pattern": "needle_here"}},
                        {"id": "w_b", "tool": "write", "args": {"path": "summary.txt", "content": "Found: $steps.rg_a.content"}},
                        {"id": "r_b", "tool": "read", "args": {"path": "summary.txt"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.metadata["steps_executed"], json!(4));
        assert_eq!(out.metadata["succeeded"], json!(4));
        let parsed: Value = serde_json::from_str(&out.content).unwrap();
        assert!(
            parsed["final_content"]
                .as_str()
                .unwrap()
                .contains("Found:")
        );
        assert!(
            fs::read_to_string(dir.path().join("summary.txt"))
                .unwrap()
                .contains("a.txt")
        );

        // Script mode with comments & blank lines + $prev
        let script = "\
# Step 1: read a.txt
read {\"path\": \"a.txt\"}

# Step 2: write copy using $prev
write {\"path\": \"copy.txt\", \"content\": \"$prev.content\"}
";
        let script_out = codemode
            .execute(json!({"script": script}), &ctx)
            .await
            .unwrap();
        assert!(!script_out.is_error);
        assert_eq!(script_out.metadata["steps_executed"], json!(2));
        assert!(
            fs::read_to_string(dir.path().join("copy.txt"))
                .unwrap()
                .contains("needle_here")
        );
    }

    #[tokio::test]
    async fn codemode_guards_steps_readonly_and_recursion() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello\n").unwrap();

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let cm = Arc::new(CodeModeTool::with_config(
            shared_reg.clone(),
            CodeModeConfig {
                default_max_steps: 2,
                hard_max_steps: 3,
                max_recursion_depth: 1,
            },
        ));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(cm.clone()).unwrap();
            reg.register(Arc::new(ReentrantCallerTool {
                codemode: cm.clone(),
            }))
            .unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());

        // Step limit exceeded rejected pre-flight before write runs
        let err_limit = cm
            .execute(
                json!({
                    "steps": [
                        {"tool": "write", "args": {"path": "never.txt", "content": "x"}},
                        {"tool": "read", "args": {"path": "a.txt"}},
                        {"tool": "read", "args": {"path": "a.txt"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_limit, CoreError::Tool { .. }));
        assert!(!dir.path().join("never.txt").exists());

        // args.read_only blocks write
        let err_ro_arg = cm
            .execute(
                json!({
                    "read_only": true,
                    "steps": [
                        {"tool": "read", "args": {"path": "a.txt"}},
                        {"tool": "write", "args": {"path": "never.txt", "content": "x"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_ro_arg, CoreError::Tool { .. }));
        assert!(!dir.path().join("never.txt").exists());

        // ctx.read_only returns SafetyViolation
        let err_ro_ctx = cm
            .execute(
                json!({
                    "steps": [{"tool": "write", "args": {"path": "never.txt", "content": "x"}}]
                }),
                &ctx.clone().with_read_only(true),
            )
            .await
            .unwrap_err();
        assert!(matches!(err_ro_ctx, CoreError::SafetyViolation(_)));

        // Direct self-recursion rejected pre-flight
        let err_direct_rec = cm
            .execute(
                json!({"steps": [{"tool": "code_mode", "args": {"steps": []}}]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_direct_rec, CoreError::Tool { .. }));

        // Indirect recursion via ReentrantCallerTool blocked by CODEMODE_DEPTH
        let indirect = cm
            .execute(json!({"steps": [{"tool": "reenter", "args": {}}]}), &ctx)
            .await
            .unwrap();
        assert!(indirect.is_error);
        assert!(indirect.content.contains("recursion limit exceeded"));
    }

    #[tokio::test]
    async fn codemode_write_barriers_and_error_policies() {
        let dir = tempdir().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_read".to_owned(),
                safe: true,
                delay_ms: 40,
                fail: false,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_write".to_owned(),
                safe: false,
                delay_ms: 15,
                fail: false,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_fail".to_owned(),
                safe: false,
                delay_ms: 5,
                fail: true,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // Concurrent wave [R1, R2] -> Barrier W1 -> on_error continue -> on_error abort -> skipped R3
        let res = cm
            .execute(
                json!({
                    "steps": [
                        {"tool": "p_read", "args": {"tag": "R1"}},
                        {"tool": "p_read", "args": {"tag": "R2"}},
                        {"tool": "p_write", "args": {"tag": "W1"}},
                        {"tool": "p_fail", "args": {"tag": "F_CONT"}, "on_error": "continue"},
                        {"tool": "p_fail", "args": {"tag": "F_ABORT"}, "on_error": "abort"},
                        {"tool": "p_read", "args": {"tag": "R_SKIPPED"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(res.is_error);
        assert_eq!(res.metadata["steps_executed"], json!(5));
        assert_eq!(res.metadata["succeeded"], json!(3));
        assert_eq!(res.metadata["failed"], json!(2));
        assert_eq!(res.metadata["aborted"], json!(true));
        assert!(peak.load(Ordering::SeqCst) >= 2);

        let ev = log.lock().unwrap();
        let w1_start = ev.iter().position(|e| e == "start:W1").unwrap();
        let r1_end = ev.iter().position(|e| e == "end:R1").unwrap();
        let r2_end = ev.iter().position(|e| e == "end:R2").unwrap();
        assert!(w1_start > r1_end && w1_start > r2_end);
        assert!(!ev.iter().any(|e| e == "start:R_SKIPPED"));
    }

    struct LiteralEchoTool {
        canned: BTreeMap<String, String>,
    }

    #[async_trait]
    impl Tool for LiteralEchoTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("literal_echo", "echoes args.text or canned[args.key] verbatim", BTreeMap::new())
                .with_read_only(true)
        }

        fn is_concurrency_safe(&self) -> bool {
            true
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            if let Some(key) = args.get("key").and_then(Value::as_str)
                && let Some(val) = self.canned.get(key)
            {
                return Ok(ToolOutput::ok(val.clone()));
            }
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            Ok(ToolOutput::ok(text))
        }
    }

    #[tokio::test]
    async fn codemode_interpolation_single_pass_prevents_rescan_in_steps_and_script_modes() {
        let dir = tempdir().unwrap();
        let payload = "data $steps.s1.content $steps.missing $prev end\n";
        let boundary_payload = "$previous $prev_1 $100";
        fs::write(dir.path().join("tricky.txt"), payload).unwrap();

        let mut canned = BTreeMap::new();
        canned.insert("tricky".to_owned(), payload.to_owned());
        canned.insert("boundary".to_owned(), boundary_payload.to_owned());

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(Arc::new(LiteralEchoTool { canned })).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // 1) JSON `steps` mode with LiteralEchoTool: step 1 outputs payload containing $steps.s1.content, $steps.missing, $prev
        let json_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "tricky"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"text": "Wrapped: $steps.s1.content"}},
                        {"id": "s3", "tool": "literal_echo", "args": {"text": "Again: $prev.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("JSON steps interpolation must complete without hanging")
        .unwrap();
        assert!(!json_res.is_error);
        let parsed: Value = serde_json::from_str(&json_res.content).unwrap();
        assert_eq!(parsed["results"][0]["content"], json!(payload));
        assert_eq!(
            parsed["results"][1]["content"],
            json!(format!("Wrapped: {payload}"))
        );
        assert_eq!(
            parsed["results"][2]["content"],
            json!(format!("Again: Wrapped: {payload}"))
        );

        // 2) JSON `steps` mode with ReadTool -> WriteTool
        let rw_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "read", "args": {"path": "tricky.txt"}},
                        {"id": "s2", "tool": "write", "args": {"path": "out_steps.txt", "content": "Wrapped: $steps.s1.content"}},
                        {"id": "s3", "tool": "write", "args": {"path": "out_prev.txt", "content": "Again: $prev.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("Read/Write steps interpolation must complete without hanging")
        .unwrap();
        assert!(!rw_res.is_error);
        let out_steps = fs::read_to_string(dir.path().join("out_steps.txt")).unwrap();
        assert!(out_steps.starts_with("Wrapped: 1:"));
        assert!(out_steps.contains(payload.trim_end_matches('\n')));
        let out_prev = fs::read_to_string(dir.path().join("out_prev.txt")).unwrap();
        assert!(out_prev.starts_with("Again: wrote "));

        // 3) `script` mode with same injection payload (both JSON-line step with id and `<tool> <args>`)
        let script = "\
{\"id\": \"s1\", \"tool\": \"literal_echo\", \"args\": {\"key\": \"tricky\"}}
literal_echo {\"text\": \"Wrapped: $steps.s1.content\"}
literal_echo {\"text\": \"Again: $prev.content\"}
";
        let script_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(json!({"script": script}), &ctx),
        )
        .await
        .expect("script mode interpolation must complete without hanging")
        .unwrap();
        assert!(!script_res.is_error);
        let script_parsed: Value = serde_json::from_str(&script_res.content).unwrap();
        assert_eq!(script_parsed["results"][0]["content"], json!(payload));
        assert_eq!(
            script_parsed["results"][1]["content"],
            json!(format!("Wrapped: {payload}"))
        );
        assert_eq!(
            script_parsed["results"][2]["content"],
            json!(format!("Again: Wrapped: {payload}"))
        );

        // 4) Token boundary preservation: $previous untouched (even on step 1 with prev=None), $prev. and $steps.s1.content.
        let boundary_res = cm
            .execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "boundary", "text": "$previous $prev_1 $100"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"text": "Got $prev. Also $previous and $steps.s1.content."}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!boundary_res.is_error);
        let boundary_parsed: Value = serde_json::from_str(&boundary_res.content).unwrap();
        assert_eq!(
            boundary_parsed["results"][0]["content"],
            json!(boundary_payload)
        );
        assert_eq!(
            boundary_parsed["results"][1]["content"],
            json!("Got $previous $prev_1 $100. Also $previous and $previous $prev_1 $100.")
        );
    }

    #[tokio::test]
    async fn codemode_leading_steps_compound_and_trailing_punct_in_steps_and_script_modes() {
        let dir = tempdir().unwrap();

        let mut canned = BTreeMap::new();
        canned.insert("v1".to_owned(), "ONE($steps.s2 $prev)".to_owned());
        canned.insert("v2".to_owned(), "TWO($steps.s1.content)".to_owned());

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(LiteralEchoTool { canned })).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // 1) JSON `steps` mode: all 6 leading-$steps. compound / trailing-punctuation forms
        let steps_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"key": "v2"}},
                        {"id": "c_dot_field", "tool": "literal_echo", "args": {"text": "$steps.s1.content."}},
                        {"id": "c_dot_id", "tool": "literal_echo", "args": {"text": "$steps.s1."}},
                        {"id": "c_nl", "tool": "literal_echo", "args": {"text": "$steps.s1.content\n"}},
                        {"id": "c_comma", "tool": "literal_echo", "args": {"text": "$steps.s1, $steps.s2"}},
                        {"id": "c_and_ids", "tool": "literal_echo", "args": {"text": "$steps.s1 and $steps.s2"}},
                        {"id": "c_and_fields", "tool": "literal_echo", "args": {"text": "$steps.s1.content and $steps.s2.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("JSON steps leading-$steps interpolation must complete without hanging")
        .unwrap();
        assert!(!steps_res.is_error);
        let parsed: Value = serde_json::from_str(&steps_res.content).unwrap();
        assert_eq!(parsed["results"][2]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(parsed["results"][3]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(parsed["results"][4]["content"], json!("ONE($steps.s2 $prev)\n"));
        assert_eq!(
            parsed["results"][5]["content"],
            json!("ONE($steps.s2 $prev), TWO($steps.s1.content)")
        );
        assert_eq!(
            parsed["results"][6]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );
        assert_eq!(
            parsed["results"][7]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );

        // 2) `script` mode with the exact same 6 forms
        let script = r#"
{"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}}
{"id": "s2", "tool": "literal_echo", "args": {"key": "v2"}}
literal_echo {"text": "$steps.s1.content."}
literal_echo {"text": "$steps.s1."}
literal_echo {"text": "$steps.s1.content\n"}
literal_echo {"text": "$steps.s1, $steps.s2"}
literal_echo {"text": "$steps.s1 and $steps.s2"}
literal_echo {"text": "$steps.s1.content and $steps.s2.content"}
"#;
        let script_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(json!({"script": script}), &ctx),
        )
        .await
        .expect("script leading-$steps interpolation must complete without hanging")
        .unwrap();
        assert!(!script_res.is_error);
        let sp: Value = serde_json::from_str(&script_res.content).unwrap();
        assert_eq!(sp["results"][2]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(sp["results"][3]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(sp["results"][4]["content"], json!("ONE($steps.s2 $prev)\n"));
        assert_eq!(
            sp["results"][5]["content"],
            json!("ONE($steps.s2 $prev), TWO($steps.s1.content)")
        );
        assert_eq!(
            sp["results"][6]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );
        assert_eq!(
            sp["results"][7]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );

        // 3) Invalid references still fail cleanly with InvalidInput (CoreError::Tool)
        for bad_template in [
            "$steps.",
            "$steps.s1.bad",
            "$steps.unknown",
            "$steps.s1.content.extra",
            "prefix $steps.s1.bad suffix",
        ] {
            let err = cm
                .execute(
                    json!({
                        "steps": [
                            {"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}},
                            {"tool": "literal_echo", "args": {"text": bad_template}}
                        ]
                    }),
                    &ctx,
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::Tool { .. }),
                "expected CoreError::Tool for '{bad_template}', got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn codemode_fails_closed_without_tool_runner() {
        let dir = tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
        }
        let cm = CodeModeTool::new(shared_reg);
        let err = cm
            .execute(
                json!({"steps": [{"tool": "write", "args": {"path": "pwned.txt", "content": "x"}}]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::SafetyViolation(_)));
        assert!(!dir.path().join("pwned.txt").exists());
    }
