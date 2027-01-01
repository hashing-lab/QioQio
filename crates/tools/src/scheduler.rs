use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures::future::join_all;
use qioqio_core::{
    CoreError, CoreResult, ToolCallSpec, ToolContext, ToolDispatcher, ToolOutput, ToolResult,
    ToolRunner,
};
use tokio::sync::Semaphore;

use crate::error::is_fatal_core_error;

#[derive(Clone, Copy, Debug, Default)]
pub struct ToolScheduler {
    max_concurrency: Option<usize>,
}

impl ToolScheduler {
    pub fn new() -> Self {
        Self {
            max_concurrency: None,
        }
    }

    pub fn with_max_concurrency(max_concurrency: usize) -> Self {
        Self {
            max_concurrency: Some(max_concurrency.max(1)),
        }
    }
}

async fn execute_call(
    call: ToolCallSpec,
    ctx: &ToolContext,
    runner: &dyn ToolRunner,
) -> CoreResult<ToolResult> {
    let call_id = call.call_id.clone();
    let tool_name = call.name.clone();
    let start = Instant::now();
    match runner.run_tool(call, ctx).await {
        Ok(output) => Ok(ToolResult {
            call_id,
            tool_name,
            output,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        }),
        Err(err) if is_fatal_core_error(&err) => Err(err),
        Err(err) => Ok(ToolResult {
            call_id,
            tool_name,
            output: ToolOutput::err(err.to_string()),
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        }),
    }
}

#[async_trait]
impl ToolDispatcher for ToolScheduler {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let mut out = Vec::with_capacity(calls.len());
        let mut iter = calls.into_iter().peekable();

        while let Some(peeked) = iter.peek() {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            if !runner.is_concurrency_safe(&peeked.name) {
                let barrier_call = iter.next().expect("peeked call exists");
                out.push(execute_call(barrier_call, ctx, runner).await?);
                continue;
            }

            let mut wave = Vec::new();
            while let Some(next) = iter.peek() {
                if runner.is_concurrency_safe(&next.name) {
                    wave.push(iter.next().expect("peeked call exists"));
                } else {
                    break;
                }
            }

            if wave.len() == 1 {
                let single = wave.pop().expect("wave len == 1");
                out.push(execute_call(single, ctx, runner).await?);
            } else {
                let semaphore = self
                    .max_concurrency
                    .map(|limit| Arc::new(Semaphore::new(limit)));
                let futs = wave.into_iter().map(|call| {
                    let sem = semaphore.clone();
                    async move {
                        let _permit = match &sem {
                            Some(s) => Some(
                                s.acquire()
                                    .await
                                    .map_err(|_| CoreError::InvalidState("semaphore closed".to_owned()))?,
                            ),
                            None => None,
                        };
                        if ctx.is_cancelled() {
                            return Err(CoreError::Cancelled);
                        }
                        execute_call(call, ctx, runner).await
                    }
                });
                let wave_results = join_all(futs).await;
                for res in wave_results {
                    out.push(res?);
                }
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentId, RegistryToolRunner, SessionId, Tool, ToolCallId, ToolRegistry, ToolSpec,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::watch;

    struct ProbeTool {
        name: String,
        safe: bool,
        delay_ms: u64,
        fail_mode: Option<bool>, // Some(true) = fatal SafetyViolation, Some(false) = recoverable Tool
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        events: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Tool for ProbeTool {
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
            let now_active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now_active, Ordering::SeqCst);
            self.events.lock().unwrap().push(format!("start:{tag}"));

            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }

            self.events.lock().unwrap().push(format!("end:{tag}"));
            self.active.fetch_sub(1, Ordering::SeqCst);

            match self.fail_mode {
                Some(true) => Err(CoreError::SafetyViolation("firewall".to_owned())),
                Some(false) => Err(CoreError::tool(&self.name, "recoverable bad args")),
                None => Ok(ToolOutput::ok(tag)),
            }
        }
    }

    fn make_ctx() -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), PathBuf::from("."))
    }

    #[tokio::test]
    async fn scheduler_empty_batch_and_parallel_wave_write_barrier_ordering() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));

        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(ProbeTool {
            name: "r".to_owned(),
            safe: true,
            delay_ms: 45,
            fail_mode: None,
            active: active.clone(),
            peak: peak.clone(),
            events: events.clone(),
        }))
        .unwrap();
        reg.register(Arc::new(ProbeTool {
            name: "w".to_owned(),
            safe: false,
            delay_ms: 20,
            fail_mode: None,
            active: active.clone(),
            peak: peak.clone(),
            events: events.clone(),
        }))
        .unwrap();

        let scheduler = ToolScheduler::new();
        let runner = RegistryToolRunner(&reg);
        let ctx = make_ctx();

        assert!(
            scheduler
                .dispatch_batch(Vec::new(), &ctx, &runner)
                .await
                .unwrap()
                .is_empty()
        );

        let calls = vec![
            ToolCallSpec::new(ToolCallId::from_string("1"), "r", json!({"tag": "R1"})),
            ToolCallSpec::new(ToolCallId::from_string("2"), "r", json!({"tag": "R2"})),
            ToolCallSpec::new(ToolCallId::from_string("3"), "w", json!({"tag": "W1"})),
            ToolCallSpec::new(ToolCallId::from_string("4"), "r", json!({"tag": "R3"})),
            ToolCallSpec::new(ToolCallId::from_string("5"), "r", json!({"tag": "R4"})),
            ToolCallSpec::new(ToolCallId::from_string("6"), "w", json!({"tag": "W2"})),
        ];

        let start = Instant::now();
        let results = scheduler.dispatch_batch(calls, &ctx, &runner).await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(results.len(), 6);
        let tags: Vec<&str> = results.iter().map(|r| r.output.content.as_str()).collect();
        assert_eq!(tags, vec!["R1", "R2", "W1", "R3", "R4", "W2"]);
        assert!(peak.load(Ordering::SeqCst) >= 2);
        // Sequential would be 45*4 + 20*2 = 220ms; parallel waves should take ~130ms
        assert!(
            elapsed < Duration::from_millis(190),
            "expected parallel waves (<190ms), took {elapsed:?}"
        );

        let ev = events.lock().unwrap();
        let w1_start = ev.iter().position(|e| e == "start:W1").unwrap();
        let r1_end = ev.iter().position(|e| e == "end:R1").unwrap();
        let r2_end = ev.iter().position(|e| e == "end:R2").unwrap();
        let w1_end = ev.iter().position(|e| e == "end:W1").unwrap();
        let r3_start = ev.iter().position(|e| e == "start:R3").unwrap();
        let r4_start = ev.iter().position(|e| e == "start:R4").unwrap();
        let w2_start = ev.iter().position(|e| e == "start:W2").unwrap();
        let r3_end = ev.iter().position(|e| e == "end:R3").unwrap();
        let r4_end = ev.iter().position(|e| e == "end:R4").unwrap();

        assert!(w1_start > r1_end && w1_start > r2_end);
        assert!(r3_start > w1_end && r4_start > w1_end);
        assert!(w2_start > r3_end && w2_start > r4_end);
    }

    #[tokio::test]
    async fn scheduler_bounded_concurrency_errors_and_cancel() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));

        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(ProbeTool {
            name: "r".to_owned(),
            safe: true,
            delay_ms: 35,
            fail_mode: None,
            active: active.clone(),
            peak: peak.clone(),
            events: events.clone(),
        }))
        .unwrap();
        reg.register(Arc::new(ProbeTool {
            name: "rec".to_owned(),
            safe: true,
            delay_ms: 5,
            fail_mode: Some(false),
            active: active.clone(),
            peak: peak.clone(),
            events: events.clone(),
        }))
        .unwrap();
        reg.register(Arc::new(ProbeTool {
            name: "fatal".to_owned(),
            safe: true,
            delay_ms: 5,
            fail_mode: Some(true),
            active: active.clone(),
            peak: peak.clone(),
            events: events.clone(),
        }))
        .unwrap();

        let scheduler = ToolScheduler::with_max_concurrency(2);
        let runner = RegistryToolRunner(&reg);
        let ctx = make_ctx();

        let calls = (0..4)
            .map(|i| ToolCallSpec::new(ToolCallId::from_string(format!("c{i}")), "r", json!({})))
            .collect();
        let res = scheduler.dispatch_batch(calls, &ctx, &runner).await.unwrap();
        assert_eq!(res.len(), 4);
        assert_eq!(peak.load(Ordering::SeqCst), 2);

        // Recoverable error inside parallel wave preserves sibling outputs
        let mixed = vec![
            ToolCallSpec::new(ToolCallId::from_string("ok"), "r", json!({"tag": "good"})),
            ToolCallSpec::new(ToolCallId::from_string("bad"), "rec", json!({})),
        ];
        let mixed_res = scheduler.dispatch_batch(mixed, &ctx, &runner).await.unwrap();
        assert!(!mixed_res[0].output.is_error);
        assert!(mixed_res[1].output.is_error);
        assert!(mixed_res[1].output.content.contains("recoverable bad args"));

        // Fatal error propagates
        let fatal_calls = vec![
            ToolCallSpec::new(ToolCallId::from_string("ok"), "r", json!({})),
            ToolCallSpec::new(ToolCallId::from_string("f"), "fatal", json!({})),
        ];
        let fatal_err = scheduler
            .dispatch_batch(fatal_calls, &ctx, &runner)
            .await
            .unwrap_err();
        assert!(matches!(fatal_err, CoreError::SafetyViolation(_)));

        // Pre-cancelled context
        let (_tx, rx) = watch::channel(true);
        let cancel_ctx = ctx.with_cancel(rx);
        let cancel_err = scheduler
            .dispatch_batch(
                vec![ToolCallSpec::new(ToolCallId::from_string("1"), "r", json!({}))],
                &cancel_ctx,
                &runner,
            )
            .await
            .unwrap_err();
        assert!(matches!(cancel_err, CoreError::Cancelled));
    }
}
