//! Golden fixtures 对照测试：fixtures 与 archive/python-legacy/config/*.json
//! 字节等同（copy 时 diff 验证），本文件断言 Rust 解析后的判定语义与
//! Python 测试（test_endpoints_policy.py / test_adapter_capabilities.py）
//! 逐条一致。

use qioqio_policy::defaults;
use qioqio_policy::endpoints::{EndpointDocument, EndpointRegistry};

const ENDPOINTS_JSON: &str = include_str!("fixtures/endpoints.json");
const POLICY_JSON: &str = include_str!("fixtures/policy.json");
const MODELS_JSON: &str = include_str!("fixtures/models.json");

#[test]
fn fixtures_embedded_equal_files_on_disk() {
    // include_str! 与磁盘文件一致（防止有人改了 fixture 忘了重嵌）。
    let on_disk = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/endpoints.json"
    ))
    .unwrap();
    assert_eq!(ENDPOINTS_JSON, on_disk);
    let on_disk = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/policy.json"
    ))
    .unwrap();
    assert_eq!(POLICY_JSON, on_disk);
    let on_disk = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/models.json"
    ))
    .unwrap();
    assert_eq!(MODELS_JSON, on_disk);
}

#[test]
fn golden_registry_fixture_roundtrips() {
    // 解析 → 序列化 → 再解析，endpoint 判定语义不变。
    let doc: EndpointDocument = serde_json::from_str(ENDPOINTS_JSON).unwrap();
    let registry = EndpointRegistry::from_document(&doc).unwrap();
    let reserialized = serde_json::to_string(&EndpointDocument {
        version: 1,
        endpoints: Some(registry.endpoints().to_vec()),
    })
    .unwrap();
    let doc2: EndpointDocument = serde_json::from_str(&reserialized).unwrap();
    let registry2 = EndpointRegistry::from_document(&doc2).unwrap();
    assert_eq!(registry.endpoints(), registry2.endpoints());
    // 5 个唯一 host（api.openai.com 被两条 endpoint 去重共享；
    // anthropic-messages 与 anthropic-messages-bigmodel 各自独立 host）。
    assert_eq!(registry.known_hosts().len(), 5);
    assert_eq!(registry.known_hosts(), registry2.known_hosts());
}

/* ---------------- endpoint 判定（test_endpoints_policy.py） ---------------- */

#[test]
fn openai_responses_route() {
    let registry = EndpointRegistry::builtin();
    let m = registry
        .match_request("api.openai.com", 443, "POST", "/v1/responses", false)
        .expect("POST /v1/responses must match");
    assert_eq!(m.endpoint_id, "openai-responses");
    assert_eq!(m.adapter, "openai_responses");
    assert!(m.supported_by_gateway());
    assert_eq!(m.provider, "openai");
}

#[test]
fn openai_responses_websocket_get() {
    let registry = EndpointRegistry::builtin();
    let m = registry
        .match_request("api.openai.com", 443, "GET", "/v1/responses", true)
        .unwrap();
    assert!(m.websocket);
    // HTTPS GET 不命中（WS 绝不降级为 HTTP）。
    assert!(
        registry
            .match_request("api.openai.com", 443, "GET", "/v1/responses", false)
            .is_none()
    );
}

#[test]
fn same_host_unknown_path_and_method_do_not_match() {
    let registry = EndpointRegistry::builtin();
    assert!(registry.host_match("api.openai.com", 443).is_some());
    assert!(
        registry
            .match_request("api.openai.com", 443, "POST", "/v1/models", false)
            .is_none()
    );
    assert!(
        registry
            .match_request("api.openai.com", 443, "DELETE", "/v1/responses", false)
            .is_none()
    );
    assert!(
        registry
            .match_request("api.openai.com", 443, "POST", "/v1/chat/completions", false)
            .is_some()
    );
}

#[test]
fn anthropic_and_gemini_routes() {
    let registry = EndpointRegistry::builtin();
    let m = registry
        .match_request("api.anthropic.com", 443, "POST", "/v1/messages", false)
        .unwrap();
    assert_eq!(m.adapter, "anthropic_messages");
    // BigModel 的 Anthropic 兼容端点（2026-11-23 真机：本机 claude 实际走
    // open.bigmodel.cn，原为 unknown_endpoint 透传，用户决定纳入白名单）。
    let bm = registry
        .match_request(
            "open.bigmodel.cn",
            443,
            "POST",
            "/api/anthropic/v1/messages",
            false,
        )
        .expect("POST /api/anthropic/v1/messages must match bigmodel endpoint");
    assert_eq!(bm.endpoint_id, "anthropic-messages-bigmodel");
    assert_eq!(bm.adapter, "anthropic_messages");
    assert!(
        registry
            .match_request("open.bigmodel.cn", 443, "POST", "/v1/messages", false)
            .is_some(),
        "兼容 /v1/messages 直连路径"
    );
    // 同 host 非 POST 不命中（与 anthropic-messages 同语义）。
    assert!(
        registry
            .match_request(
                "open.bigmodel.cn",
                443,
                "GET",
                "/api/anthropic/v1/messages",
                false
            )
            .is_none()
    );
    let gem = registry
        .match_request(
            "generativelanguage.googleapis.com",
            443,
            "POST",
            "/v1beta/models/gemini-2.0-flash:generateContent",
            false,
        )
        .unwrap();
    assert_eq!(gem.adapter, "gemini");
    assert!(!gem.supported_by_gateway());
    // 同 host 的 streamGenerateContent 与 /v1/models/*: 变体同样命中。
    assert!(
        registry
            .match_request(
                "generativelanguage.googleapis.com",
                443,
                "POST",
                "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
                false,
            )
            .is_some()
    );
    assert!(
        registry
            .match_request(
                "generativelanguage.googleapis.com",
                443,
                "POST",
                "/v1/models/gemini-2.0-flash:generateContent",
                false,
            )
            .is_some()
    );
}

#[test]
fn codex_backend_websocket_route() {
    let registry = EndpointRegistry::builtin();
    assert!(
        registry
            .match_request(
                "chatgpt.com",
                443,
                "POST",
                "/backend-api/codex/responses",
                false
            )
            .is_some()
    );
    assert!(
        registry
            .match_request(
                "chatgpt.com",
                443,
                "GET",
                "/backend-api/codex/responses",
                true
            )
            .is_some()
    );
}

#[test]
fn custom_endpoint_disabled_in_fixture() {
    // golden fixture 的 custom-openai-compatible-example enabled=false：
    // 不参与判定（plan：显式禁用必须生效）。
    let registry = EndpointRegistry::builtin();
    assert!(
        registry
            .match_request(
                "api.custom-llm.local",
                443,
                "POST",
                "/v1/chat/completions",
                false
            )
            .is_none()
    );
    assert!(registry.host_match("api.custom-llm.local", 443).is_none());
}

#[test]
fn custom_endpoint_port_must_match() {
    // test_custom_endpoint_disabled_and_enabled：自定义 endpoint 端口敏感。
    let doc: EndpointDocument = serde_json::from_str(
        r#"{"version":1,"endpoints":[
            {"id": "my-custom", "provider": "custom", "hosts": ["llm.internal.example"],
             "ports": [8443], "protocols": ["https"], "adapter": "openai_chat",
             "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}]}
        ]}"#,
    )
    .unwrap();
    let registry = EndpointRegistry::from_document(&doc).unwrap();
    assert!(
        registry
            .match_request(
                "llm.internal.example",
                8443,
                "POST",
                "/v1/chat/completions",
                false
            )
            .is_some()
    );
    assert!(
        registry
            .match_request(
                "llm.internal.example",
                443,
                "POST",
                "/v1/chat/completions",
                false
            )
            .is_none()
    );
}

#[test]
fn explicit_empty_endpoints_list_disables_registry() {
    // 显式 endpoints:[] = 全部禁用；缺省键 = 内置白名单（不静默 fail-open）。
    let disabled: EndpointDocument =
        serde_json::from_str(r#"{"version": 1, "endpoints": []}"#).unwrap();
    let registry = EndpointRegistry::from_document(&disabled).unwrap();
    assert!(registry.endpoints().is_empty());
    assert!(
        registry
            .match_request("api.openai.com", 443, "POST", "/v1/responses", false)
            .is_none()
    );

    let missing: EndpointDocument = serde_json::from_str(r#"{"version": 1}"#).unwrap();
    let registry = EndpointRegistry::from_document(&missing).unwrap();
    assert_eq!(registry.endpoints().len(), 7, "缺省 endpoints 落内置白名单");
}

#[test]
fn canonical_view_marks_builtin_vs_custom() {
    let registry = EndpointRegistry::builtin();
    let canonical = registry.to_contract();
    let by_id: std::collections::BTreeMap<&str, _> =
        canonical.iter().map(|e| (e.id.as_str(), e)).collect();
    assert!(!by_id["openai-responses"].custom);
    assert!(!by_id["custom-openai-compatible-example"].custom);
    // 自定义条目 custom=true。
    let doc: EndpointDocument = serde_json::from_str(
        r#"{"version":1,"endpoints":[
            {"id": "selfhost", "provider": "custom", "hosts": ["llm.selfhost.local"],
             "ports": [443], "protocols": ["https"], "adapter": "openai_chat",
             "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}]}
        ]}"#,
    )
    .unwrap();
    let registry = EndpointRegistry::from_document(&doc).unwrap();
    let canonical = registry.to_contract();
    assert!(canonical[0].custom);
    assert_eq!(canonical[0].adapter, "openai_chat");
}

#[test]
fn golden_policy_fixture_bypass_content() {
    // policy.json 的 global bypass hosts 全部按 fnmatch 生效。
    let cfg = defaults::builtin_bypass();
    for host in ["github.com", "registry.npmjs.org", "pypi.org"] {
        assert!(cfg.global_bypass(host), "{host} must bypass");
    }
    // 通配子域命中。
    for host in [
        "api.github.com",
        "objects.githubusercontent.com",
        "files.npmjs.org",
    ] {
        assert!(cfg.global_bypass(host), "{host} must bypass via wildcard");
    }
    // 不在表内的 host 不 bypass。
    assert!(!cfg.global_bypass("code.jquery.com"));
    assert!(!cfg.global_bypass("api.openai.com"));
    // endpoint bypass：anthropic 元数据路径（policy.json bypass_endpoints）。
    assert!(
        cfg.endpoint_bypass_request("api.anthropic.com", "/v1/models")
            .is_some()
    );
    assert!(
        cfg.endpoint_bypass_request("api.anthropic.com", "/v1/organizations")
            .is_some()
    );
    assert!(
        cfg.endpoint_bypass_request("api.anthropic.com", "/v1/messages")
            .is_none()
    );
}

#[test]
fn golden_models_fixture_semantics() {
    let mut s = defaults::builtin_models();
    // archive models.json：endpoints 覆盖 openai-responses 与 codex backend。
    assert_eq!(
        s.choose(&qioqio_policy::ChooseInput {
            endpoint_id: "openai-responses",
            ..qioqio_policy::ChooseInput::default()
        })
        .model,
        "mock-strong"
    );
    assert_eq!(
        s.choose(&qioqio_policy::ChooseInput {
            endpoint_id: "openai-codex-backend",
            ..qioqio_policy::ChooseInput::default()
        })
        .model,
        "mock-strong"
    );
    // anthropic-messages 未覆盖 → default mock-fast。
    assert_eq!(
        s.choose(&qioqio_policy::ChooseInput {
            endpoint_id: "anthropic-messages",
            ..qioqio_policy::ChooseInput::default()
        })
        .model,
        "mock-fast"
    );
}
