//! Future-model adaptivity of the output-ceiling manager (`crates/llm/src/output_ceiling`).
//!
//! 100% offline: the real `genai` adapter stack talks to scripted loopback HTTP servers and
//! the learned cache lives in per-test tempdirs. None of the model names below is real on
//! purpose: nothing in the manager may depend on a model-name table.
//!
//! * Case 1 - P3: an unknown model behind an omittable protocol sends no cap at all.
//! * Case 2 - P2/P4: a new model is probed down at zero inference cost, remembered across
//!   provider instances, and never mistaken for a node failure.
//! * Case 3 - a `Length` finish unlocks the next tier; the context headroom clamps the cap.
//! * Case 4 - the manual cap hot-swaps on a live provider without touching the prefix
//!   guard, and a cut-off tool call turns into a structured hint.
//!
//! The `/settings` and `/compact` side of case 4 lives with the CLI
//! (`crates/cli/src/interactive/tests_v071_output_ceiling.rs`), the only crate that knows
//! those commands.

#[path = "future_model_ceiling_tests/support.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{CoreError, FinishReason, LlmProvider, LlmStreamChunk, ReasoningEffort};
use qioqio_llm::{
    CeilingSource, DEFAULT_TTL, EndpointClass, EndpointInfo, FailoverConfig,
    FailoverProviderPool, LEARNED_LIMITS_FILE, LearnedLimitCache,
    MockLlmProvider, OUTPUT_CEILING_ERROR_TAG, OutputCeiling, OutputCeilingPolicy,
    PrefixStabilityGuard,
    TRUNCATED_TOOL_ARG_KEY, estimate_input_tokens, is_output_ceiling_error,
};
use serde_json::json;

use support::*;

fn in_memory() -> OutputCeiling {
    OutputCeiling::isolated(
        OutputCeilingPolicy::default(),
        LearnedLimitCache::in_memory(DEFAULT_TTL),
    )
}

#[test]
fn case1_official_omittable_protocol_sends_no_max_tokens_for_unknown_future_model() {
    // Plan level: the built-in endpoint of an omittable protocol leaves the field out.
    let official = EndpointInfo::new("openai", None);
    assert_eq!(official.classify(&[]), EndpointClass::Omittable);
    let plan = in_memory().plan(&request("gpt-7-omni", "hello"), &official);
    assert_eq!((plan.source, plan.max_tokens), (CeilingSource::Omitted, None));

    // No model-name table: only a handful of long-lived fixed-limit models skip the probe.
    let gateway = EndpointInfo::new("anthropic", Some("https://gw.example.com"));
    let legacy = in_memory().plan(&request("claude-3-5-haiku-latest", "x"), &gateway);
    assert_eq!(
        (legacy.source, legacy.max_tokens, legacy.hard_cap),
        (CeilingSource::Legacy, Some(8_192), Some(8_192))
    );
    let unknown = in_memory().plan(&request("claude-5-future", "x"), &gateway);
    assert_eq!((unknown.source, unknown.max_tokens), (CeilingSource::Tier, Some(32_768)));
}

#[tokio::test]
async fn case1_wire_level_omittable_endpoint_carries_no_cap_while_a_gateway_starts_high() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Wire level: the same protocol against a host explicitly trusted to omit.
    let omitted = spawn_server(vec![ok_openai("released")]).await;
    let mut trusted = policy(dir.path());
    trusted.trusted_omittable_hosts = vec![omitted.host.clone()];
    let prov = provider(&omitted.base_url, "openai", trusted, dir.path());
    let resp = prov
        .complete(request("gpt-7-omni", "hello"))
        .await
        .expect("omitted cap is accepted");
    assert_eq!(resp.content, "released");
    let requests = omitted.requests().await;
    assert_eq!(max_tokens_of(&requests[0]), None, "no artificial cap on the wire");
    assert!(requests[0].body.get("max_tokens").is_none());
    assert!(requests[0].body.get("max_completion_tokens").is_none());

    // Control: the very same gateway without that trust starts high (P4).
    let control = spawn_server(vec![ok_openai("capped")]).await;
    let prov = provider(&control.base_url, "openai", policy(dir.path()), dir.path());
    prov
        .complete(request("gpt-7-omni", "hello"))
        .await
        .expect("control");
    assert_eq!(caps_of(&control.requests().await), vec![Some(32_768)]);
}

#[tokio::test]
async fn case2_new_model_400_probe_is_transparent_and_remembered_across_instances() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        openai_400("max_tokens must be <= 12288"),
        ok_openai("ok after probe"),
        // Third connection: answered to the re-created provider below.
        ok_openai("remembered"),
    ])
    .await;
    let genai = Arc::new(provider(&server.base_url, "openai", policy(dir.path()), dir.path()));
    let backup = Arc::new(MockLlmProvider::new("backup"));
    backup.push_text("backup must stay untouched");
    // Even the most aggressive pool policy must neither cool the node down nor degrade.
    let pool = FailoverProviderPool::from_providers(
        "probe-pool",
        vec![
            genai.clone() as Arc<dyn LlmProvider>,
            backup.clone() as Arc<dyn LlmProvider>,
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(60),
            fail_over_on_all_model_errors: true,
        },
    )
    .expect("pool");

    let resp = pool
        .complete(request("mystery-coder-v9", "hello"))
        .await
        .expect("probe converges on the same node");
    assert_eq!(resp.content, "ok after probe");
    assert!(!pool.is_in_cooldown(0), "a 400 output-limit probe is not a node failure");
    assert_eq!(backup.request_count(), 0, "no cross-model degradation");
    assert_eq!(pool.rate_limit_tracker().total_429(), 0);

    // Persisted immediately, keyed by (endpoint hash, model), never carrying credentials.
    let (key, entry) = only_entry(dir.path());
    assert!(key.ends_with(":mystery-coder-v9"), "{key}");
    assert_eq!(key.split(':').next().map(str::len), Some(32));
    assert_eq!(entry["max_output_tokens"], 12288);
    assert_eq!(entry["hard_cap"], 12288);
    assert_eq!(entry["source"], "http_400_declared");
    assert!(!learned_file(dir.path()).to_string().contains("test-key"));

    // A brand-new provider instance (fresh in-memory table, same cache file) sends the
    // exact limit on its very first packet: zero extra handshakes.
    let reborn = provider_with(
        &server.base_url,
        "openai",
        OutputCeiling::isolated(
            policy(dir.path()),
            LearnedLimitCache::open(dir.path(), DEFAULT_TTL),
        ),
    );
    let resp = reborn
        .complete(request("mystery-coder-v9", "hello"))
        .await
        .expect("remembered limit");
    assert_eq!(resp.content, "remembered");
    let caps = caps_of(&server.requests().await);
    assert_eq!(caps, vec![Some(32_768), Some(12_288), Some(12_288)]);
}

#[tokio::test]
async fn case2b_unnamed_limit_converges_by_halving_and_exhaustion_never_fails_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    // No number in the rejection: halve with a floor.
    let unnamed = "Invalid max_tokens value, please refer to the model documentation";
    let server = spawn_server(vec![
        openai_400(unnamed),
        openai_400(unnamed),
        ok_openai("settled"),
    ])
    .await;
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let resp = prov
        .complete(request("mystery-mini-v1", "hi"))
        .await
        .expect("halving converges");
    assert_eq!(resp.content, "settled");
    assert_eq!(
        caps_of(&server.requests().await),
        vec![Some(32_768), Some(16_384), Some(8_192)]
    );
    let (_, entry) = only_entry(dir.path());
    assert_eq!(entry["max_output_tokens"], 8192);
    assert_eq!(entry["hard_cap"], 16383);
    assert_eq!(entry["source"], "http_400_halve");

    // Even the floor is rejected: at most two probes, then a tagged non-failover error.
    let stubborn_dir = tempfile::tempdir().expect("tempdir");
    let stubborn = spawn_server(vec![
        openai_400("max_tokens too large"),
        openai_400("max_tokens too large"),
        openai_400("max_tokens too large"),
    ])
    .await;
    let genai = Arc::new(provider(
        &stubborn.base_url,
        "openai",
        policy(stubborn_dir.path()),
        stubborn_dir.path(),
    ));
    let backup = Arc::new(MockLlmProvider::new("backup-exhausted"));
    backup.push_text("not used");
    let pool = FailoverProviderPool::from_providers(
        "exhausted-pool",
        vec![
            genai.clone() as Arc<dyn LlmProvider>,
            backup.clone() as Arc<dyn LlmProvider>,
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(60),
            fail_over_on_all_model_errors: true,
        },
    )
    .expect("pool");
    let err = pool
        .complete(request("mystery-stubborn-v1", "hi"))
        .await
        .expect_err("exhausted");
    assert!(is_output_ceiling_error(&err), "{err}");
    assert!(
        matches!(&err, CoreError::Model(m) if m.contains(OUTPUT_CEILING_ERROR_TAG) && m.contains("mystery-stubborn-v1")),
        "{err}"
    );
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(backup.request_count(), 0);
    let requests = stubborn.requests().await;
    assert_eq!(caps_of(&requests), vec![Some(32_768), Some(16_384), Some(8_192)]);
}

#[tokio::test]
async fn case2c_anthropic_protocol_mandatory_cap_is_probed_to_the_declared_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        anthropic_400(
            "max_tokens: 32768 > 8192, which is the maximum allowed number of output tokens",
        ),
        ok_anthropic("probed"),
    ])
    .await;
    let prov = provider(&server.base_url, "anthropic", policy(dir.path()), dir.path());
    let resp = prov
        .complete(request("claude-future-x", "hi"))
        .await
        .expect("mandatory cap converges");
    assert_eq!(resp.content, "probed");
    let requests = server.requests().await;
    assert!(requests[0].path.ends_with("/v1/messages"), "{}", requests[0].path);
    assert_eq!(caps_of(&requests), vec![Some(32_768), Some(8_192)]);
    let (_, entry) = only_entry(dir.path());
    assert_eq!(entry["max_output_tokens"], 8192);
}

#[tokio::test]
async fn case2d_records_older_than_the_ttl_are_ignored_and_relearned() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        openai_400("max_tokens must be <= 12288"),
        ok_openai("fresh"),
    ])
    .await;
    // A 31-day-old record must not pin the cap any more.
    let key = EndpointInfo::new("openai", Some(&server.base_url)).cache_key("mystery-old-v2");
    let month_ago = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        - 31 * 24 * 60 * 60;
    std::fs::write(
        dir.path().join(LEARNED_LIMITS_FILE),
        format!(
            r#"{{"schema_version":1,"entries":{{{:?}:{{"max_output_tokens":2048,"hard_cap":2048,"learned_at":{month_ago},"source":"http_400_declared"}}}}}}"#,
            key
        ),
    )
    .expect("seed stale cache");
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let resp = prov
        .complete(request("mystery-old-v2", "hi"))
        .await
        .expect("relearned");
    assert_eq!(resp.content, "fresh");
    assert_eq!(
        caps_of(&server.requests().await),
        vec![Some(32_768), Some(12_288)],
        "stale 2048 is not reused"
    );
    let (_, entry) = only_entry(dir.path());
    assert!(entry["learned_at"].as_u64().unwrap() > month_ago + 30 * 24 * 60 * 60);
}

#[tokio::test]
async fn case3_length_finish_unlocks_the_next_tier_until_the_server_names_its_wall() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        length_openai("cut"),
        ok_openai("long enough"),
        openai_400("max_tokens must be <= 96000"),
        ok_openai("locked"),
        length_openai("physical top"),
    ])
    .await;
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let mut high = request("future-long-v1", "hi");
    high.reasoning_effort = Some(ReasoningEffort::High);

    // 64_000 (high effort) cut short: 128_000 is unlocked for the following turns.
    let first = prov.complete(high.clone()).await.expect("first");
    assert_eq!(first.finish_reason, FinishReason::Length);
    let (_, entry) = only_entry(dir.path());
    assert_eq!((entry["max_output_tokens"].clone(), entry["source"].clone()), (json!(128000), json!("length_raise")));

    let second = prov.complete(high.clone()).await.expect("second");
    assert_eq!(second.content, "long enough");

    // The server names its real wall: the cache converges exactly there.
    let third = prov.complete(high.clone()).await.expect("third");
    assert_eq!(third.content, "locked");
    let (_, entry) = only_entry(dir.path());
    assert_eq!((entry["max_output_tokens"].clone(), entry["hard_cap"].clone()), (json!(96000), json!(96000)));

    // Length at the confirmed wall is the physical maximum: nothing left to unlock.
    let fourth = prov.complete(high).await.expect("fourth");
    assert_eq!(fourth.finish_reason, FinishReason::Length);
    let (_, entry) = only_entry(dir.path());
    assert_eq!(entry["max_output_tokens"], 96000);

    assert_eq!(
        caps_of(&server.requests().await),
        vec![Some(64_000), Some(128_000), Some(128_000), Some(96_000), Some(96_000)]
    );
}

#[tokio::test]
async fn case3b_headroom_clamps_the_cap_inside_a_200k_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut narrow = policy(dir.path());
    narrow.context_window = Some(200_000);
    let gateway = EndpointInfo::new("openai", Some("https://gw.example.com/v1"));
    let ceiling = OutputCeiling::isolated(narrow.clone(), LearnedLimitCache::in_memory(DEFAULT_TTL));

    // 192k of the 200k window is already taken by input.
    let full = request("future-long-v1", &"x".repeat(192_000 * 4 - 8));
    assert_eq!(estimate_input_tokens(&full), 192_000);
    let plan = ceiling.plan(&full, &gateway);
    assert_eq!(plan.desired, Some(32_768));
    assert!(plan.clamped);
    assert!(plan.max_tokens.is_some_and(|cap| cap <= 7_000), "{:?}", plan.max_tokens);
    assert_eq!(plan.max_tokens, Some(6_976), "200000 - (192000 + 1024)");

    // A manual override is clamped by the very same window.
    let mut manual = full.clone();
    manual.max_tokens = Some(100_000);
    assert_eq!(ceiling.plan(&manual, &gateway).max_tokens, Some(6_976));

    // Unknown window: nothing to clamp against.
    let open = in_memory().plan(&full, &gateway);
    assert_eq!(open.max_tokens, Some(32_768));

    // Wire level: the clamped cap is what actually leaves.
    let server = spawn_server(vec![ok_openai("fits")]).await;
    let prov = provider(&server.base_url, "openai", narrow, dir.path());
    prov.complete(full).await.expect("fits the window");
    assert_eq!(caps_of(&server.requests().await), vec![Some(6_976)]);
}

#[tokio::test]
async fn case3c_context_length_rejection_teaches_the_window_and_retries_clamped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        openai_400(
            "This model's maximum context length is 32768 tokens. However, you requested \
             33792 tokens (1024 in the messages, 32768 in the completion).",
        ),
        ok_openai("fits now"),
        ok_openai("still fits"),
    ])
    .await;
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let resp = prov
        .complete(request("future-ctx-v1", "hi"))
        .await
        .expect("re-sent with a clamped cap on the same node");
    assert_eq!(resp.content, "fits now");
    let (_, entry) = only_entry(dir.path());
    assert_eq!(entry["context_window"], 32768);
    assert_eq!(entry["source"], "context_length_400");

    // From now on the cap is clamped before the request leaves: no rejection round-trip.
    let resp = prov
        .complete(request("future-ctx-v1", "hi"))
        .await
        .expect("pre-clamped");
    assert_eq!(resp.content, "still fits");
    let caps = caps_of(&server.requests().await);
    assert_eq!(caps[0], Some(32_768));
    assert_eq!(caps[1], Some(32768 - 1024 - 1024), "window - (reported input + reserve)");
    let est_input = i64::try_from(estimate_input_tokens(&request("future-ctx-v1", "hi"))).unwrap();
    assert_eq!(caps[2], Some(32768 - est_input - 1024), "window - (estimated input + reserve)");
}

#[tokio::test]
async fn case4_manual_cap_hot_swaps_on_a_live_provider_without_touching_the_prefix_guard() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        ok_openai("a"),
        ok_openai("b"),
        ok_openai("c"),
        ok_openai("d"),
    ])
    .await;
    let ceiling = OutputCeiling::isolated(policy(dir.path()), LearnedLimitCache::open(dir.path(), DEFAULT_TTL));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::new(provider_with(
        &server.base_url,
        "openai",
        ceiling.clone(),
    ))));
    let req = request("future-live-v1", "hi");

    guard.complete(req.clone()).await.expect("adaptive");
    let baseline = guard.baseline_hash().expect("baseline");

    // Hot swap on the very same live provider: no rebuild, no re-issue of the stack.
    ceiling.set_manual_max_tokens(Some(4_321));
    guard.complete(req.clone()).await.expect("manual");
    ceiling.set_manual_max_tokens(Some(0));
    guard.complete(req.clone()).await.expect("auto again");
    let mut zero_on_request = req.clone();
    zero_on_request.max_tokens = Some(0);
    guard.complete(zero_on_request).await.expect("request-level 0 is auto too");

    assert_eq!(
        caps_of(&server.requests().await),
        vec![Some(32_768), Some(4_321), Some(32_768), Some(32_768)]
    );
    assert_eq!(
        guard.baseline_hash().as_deref(),
        Some(baseline.as_str()),
        "the KV-cache prefix baseline survives the hot swap"
    );
    assert_eq!(guard.epoch(), 0, "no guard reset");

    // The library default never touches the filesystem: only the application opts in.
    let bare = qioqio_llm::GenaiLlmProvider::with_default_client().expect("default client");
    assert!(format!("{:?}", bare.output_ceiling()).contains("cache_path: None"));
}

#[tokio::test]
async fn case4b_truncated_tool_call_is_never_executed_and_returns_a_structured_hint() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A single scripted connection: the hint must come back without re-sending anything.
    let server = spawn_server(vec![truncated_tool_call_openai()]).await;
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let resp = prov
        .complete(request("future-cutter-v1", "write one big file"))
        .await
        .expect("hint response instead of a parse error");
    assert_eq!(resp.finish_reason, FinishReason::Length);
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "write");
    assert_eq!(resp.tool_calls[0].call_id.as_str(), "call_cut_1");
    assert_eq!(resp.tool_calls[0].arguments, json!({ TRUNCATED_TOOL_ARG_KEY: true }));
    assert!(resp.content.starts_with("[output_ceiling:truncated]\n"));
    assert!(resp.content.contains("output_limit_tokens=32768"));
    assert!(resp.content.contains("tools=write"));
    assert!(resp.content.contains("raised_to=64000"), "unlocked for later turns");
    assert!(resp.content.contains("Split the work"));
    // Tokens the model did burn before the cut still count against the budget.
    assert_eq!((resp.usage.input_tokens, resp.usage.output_tokens), (120, 32_000));
    assert_eq!(server.requests().await.len(), 1, "no blind re-send at double cost");
    let (_, entry) = only_entry(dir.path());
    assert_eq!(entry["max_output_tokens"], 64000);
}

#[tokio::test]
async fn case4c_stream_handshake_rejection_is_probed_before_the_stream_is_handed_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        openai_400("max_tokens must be <= 4096"),
        sse_openai("streamed"),
    ])
    .await;
    let prov = provider(&server.base_url, "openai", policy(dir.path()), dir.path());
    let mut stream = prov
        .stream(request("future-stream-v1", "hi"))
        .await
        .expect("stream re-opened on the same node");
    let mut text = String::new();
    let mut done = false;
    while let Some(item) = stream.recv().await {
        match item.expect("chunk") {
            LlmStreamChunk::TextDelta(delta) => text.push_str(&delta),
            LlmStreamChunk::Done(_) => done = true,
            LlmStreamChunk::ReasoningDelta(_)
            | LlmStreamChunk::ToolCallDelta { .. }
            | LlmStreamChunk::Reset { .. } => {}
        }
    }
    assert_eq!(text, "streamed");
    assert!(done);
    assert_eq!(caps_of(&server.requests().await), vec![Some(32_768), Some(4_096)]);
}

#[tokio::test]
async fn case1b_gateway_refusing_an_omitted_cap_switches_to_explicit_at_the_named_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = spawn_server(vec![
        openai_400("max_tokens must be <= 4096"),
        ok_openai("explicit"),
    ])
    .await;
    let mut trusted = policy(dir.path());
    trusted.trusted_omittable_hosts = vec![server.host.clone()];
    let prov = provider(&server.base_url, "openai", trusted, dir.path());
    let resp = prov
        .complete(request("gpt-7-omni", "hello"))
        .await
        .expect("converges on the named bound");
    assert_eq!(resp.content, "explicit");
    assert_eq!(caps_of(&server.requests().await), vec![None, Some(4_096)]);
    let (_, entry) = only_entry(dir.path());
    assert_eq!(
        (entry["max_output_tokens"].clone(), entry["hard_cap"].clone()),
        (json!(4096), json!(4096))
    );
}

#[tokio::test]
async fn case3d_omitted_cap_cut_short_by_a_server_default_promotes_to_explicit_probing() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The server applied a small implicit default: a Length finish tells us omission is
    // not enough, so the next request asks for a real tier.
    let server = spawn_server(vec![length_openai("cut at the server default"), ok_openai("explicit")]).await;
    let mut trusted = policy(dir.path());
    trusted.trusted_omittable_hosts = vec![server.host.clone()];
    let prov = provider(&server.base_url, "openai", trusted, dir.path());
    let first = prov
        .complete(request("gpt-7-omni", "hello"))
        .await
        .expect("first");
    assert_eq!(first.finish_reason, FinishReason::Length);
    let second = prov
        .complete(request("gpt-7-omni", "hello"))
        .await
        .expect("second");
    assert_eq!(second.content, "explicit");
    assert_eq!(caps_of(&server.requests().await), vec![None, Some(32_768)]);
    let (_, entry) = only_entry(dir.path());
    assert_eq!((entry["max_output_tokens"].clone(), entry["source"].clone()), (json!(32768), json!("length_promoted")));
}
