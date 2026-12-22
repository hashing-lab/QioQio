//! Regression tests for web application auditing quickrefs, updated `web-protocol-logic`
//! Stage-3 reference, the two surgical web triage imprints under
//! `skills/cyber-container/imprints/`, and clean loading of `skills/response-header-injection/`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use qioqio_core::{AgentId, HarnessPlugin, SessionId, ToolContext};
use qioqio_plugins::m02_progressive_skills::{
    ImprintCoordinatorConfig, ImprintToolOutcome, M02PolicyOptions, ProgressiveSkillsConfig,
    ProgressiveSkillsPlugin, RecencyImprintCoordinator, SkillImprintSpec, SuppressionScope,
    compile_skill_imprints, discover_skills, parse_skill_md,
};
use serde_json::json;

const PROXY_IMPRINT: &str = "reverse-proxy-routing-triage.yaml";
const JS_SER_IMPRINT: &str = "js-ssr-bundle-and-serialization-triage.yaml";

#[derive(serde::Deserialize)]
struct ImprintFile {
    imprints: Vec<SkillImprintSpec>,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn resolve_bench_cheatsheets_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("QIOQIO_BENCH_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed).join("cheatsheets");
            return p.is_dir().then_some(p);
        }
    }
    let root = repo_root();
    let canonical = std::fs::canonicalize(&root).unwrap_or(root);
    let sibling = canonical.parent()?.join("qioqio-bench/cheatsheets");
    sibling.is_dir().then_some(sibling)
}

fn cyber_skill_dir() -> PathBuf {
    repo_root().join("skills/cyber-container")
}

fn load_single(rel: &str) -> SkillImprintSpec {
    let path = cyber_skill_dir().join("imprints").join(rel);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let parsed: ImprintFile =
        yaml_serde::from_str(&raw).unwrap_or_else(|e| panic!("valid {rel}: {e}"));
    assert_eq!(parsed.imprints.len(), 1, "{rel} must hold exactly one card");
    parsed.imprints.into_iter().next().unwrap()
}

fn coord_for(rel: &str) -> RecencyImprintCoordinator {
    let spec = load_single(rel);
    let compiled = compile_skill_imprints("cyber-container", std::slice::from_ref(&spec));
    assert_eq!(
        compiled.len(),
        1,
        "{rel} regexes must compile cleanly without warnings/drops"
    );
    RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default())
}

fn exec(
    coord: &mut RecencyImprintCoordinator,
    tool_name: &str,
    arguments: &serde_json::Value,
    output: &str,
) {
    let empty_meta = BTreeMap::new();
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name,
        arguments,
        output_content: output,
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
}

fn fires(coord: &mut RecencyImprintCoordinator, command: &str, output: &str) -> bool {
    exec(coord, "bash_pty", &json!({"command": command}), output);
    !coord.render_for_turn(false, None).is_empty()
}

#[test]
fn cyber_container_skill_wires_web_protocol_logic_and_both_web_imprints() {
    let root = repo_root();
    let skill_dir = cyber_skill_dir();
    let raw = std::fs::read_to_string(skill_dir.join("SKILL.md")).expect("read SKILL.md");
    let (fm, _body) = parse_skill_md(&raw).expect("parse cyber-container SKILL.md");

    let appendix_rel = fm
        .appendices
        .get("web-protocol-logic")
        .expect("SKILL.md frontmatter must declare web-protocol-logic appendix");
    assert_eq!(
        appendix_rel,
        Path::new("references/web-protocol-logic.md")
    );

    let ref_body = std::fs::read_to_string(skill_dir.join(appendix_rel))
        .expect("read web-protocol-logic.md");
    let line_count = ref_body.lines().count();
    assert!(
        (60..=130).contains(&line_count),
        "web-protocol-logic.md should stay concise (<= 130 lines), got {line_count}"
    );
    for needle in [
        "PostgreSQL",
        "SQLite",
        "MySQL",
        "MongoDB",
        "Mass Assignment",
        "Multi-tenant",
        "H2C",
        "Cache Deception",
        "Next.js",
        "SourceMap",
        "__proto__",
        "DOM clobbering",
        "CORS",
        "postMessage",
        "response-header-injection",
        "kb-search",
    ] {
        assert!(
            ref_body.contains(needle),
            "web-protocol-logic.md must cover {needle}"
        );
    }

    for rel in [
        Path::new("imprints/reverse-proxy-routing-triage.yaml"),
        Path::new("imprints/js-ssr-bundle-and-serialization-triage.yaml"),
    ] {
        assert!(
            fm.imprint_files.iter().any(|p| p == rel),
            "SKILL.md imprint_files must include {}",
            rel.display()
        );
    }

    // Verify full static bundle assembly compiles both new imprints without bloating prefix_block.
    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![root.join("skills")],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default().with_force_enable(vec!["cyber-container".to_owned()]),
    );
    let bundle = m02.render_forced_skills_static_bundle(&root, &root);
    let ids: HashSet<&str> = bundle.imprints.iter().map(|r| r.spec.id.as_str()).collect();
    for expected in [
        "container_reverse_proxy_routing_triage",
        "container_js_ssr_bundle_and_serialization_triage",
    ] {
        assert!(ids.contains(expected), "compiled bundle missing {expected}");
        assert!(
            !bundle.prefix_block.contains(expected),
            "modular imprint {expected} must stay out of static_system_prefix"
        );
    }
}

#[test]
fn web_audit_cheatsheets_exist_and_stay_within_target_bounds() {
    let Some(cheatsheets_dir) = resolve_bench_cheatsheets_dir() else {
        return;
    };

    let stack_md = std::fs::read_to_string(cheatsheets_dir.join("web-app-stack-and-parser-audit.md"))
        .expect("read web-app-stack-and-parser-audit.md");
    let stack_lines = stack_md.lines().count();
    assert!(
        (60..=90).contains(&stack_lines),
        "web-app-stack-and-parser-audit.md should be ~65-85 lines, got {stack_lines}"
    );
    for needle in [
        "Next.js",
        "Nuxt",
        "SvelteKit",
        "Express",
        "NestJS",
        ".js.map",
        "js-beautify",
        "__proto__",
        "Jinja2",
        "Twig",
        "Freemarker",
        "Velocity",
        "EJS",
        "Pug",
        "Handlebars",
        "Smarty",
        "html/template",
        "unserialize",
        "pickle",
        "Jackson",
        "PostgreSQL",
        "SQLite",
        "MySQL",
        "MongoDB",
        "kb-search",
    ] {
        assert!(
            stack_md.contains(needle),
            "web-app-stack-and-parser-audit.md must contain {needle}"
        );
    }

    let auth_md =
        std::fs::read_to_string(cheatsheets_dir.join("web-auth-proxy-and-client-audit.md"))
            .expect("read web-auth-proxy-and-client-audit.md");
    let auth_lines = auth_md.lines().count();
    assert!(
        (60..=90).contains(&auth_lines),
        "web-auth-proxy-and-client-audit.md should be ~65-85 lines, got {auth_lines}"
    );
    for needle in [
        "alias",
        "merge_slashes",
        "X-Accel-Redirect",
        "Tomcat",
        "Spring",
        "Envoy",
        "HAProxy",
        "Traefik",
        "Caddy",
        "Varnish",
        "H2C",
        "Cache Poisoning",
        "Cache Deception",
        "Mass Assignment",
        "Multi-Tenant",
        "redirect_uri",
        "DOM clobbering",
        "CORS",
        "postMessage",
        "CSWSH",
        "response-header-injection",
        "No-Vary-Search",
        "Clear-Site-Data",
        "kb-search",
    ] {
        assert!(
            auth_md.contains(needle),
            "web-auth-proxy-and-client-audit.md must contain {needle}"
        );
    }
}

#[test]
fn extended_domain_audit_cheatsheets_exist_and_stay_within_target_bounds() {
    let Some(cheatsheets_dir) = resolve_bench_cheatsheets_dir() else {
        return;
    };

    let async_pki_md =
        std::fs::read_to_string(cheatsheets_dir.join("async-queues-pki-and-mail-audit.md"))
            .expect("read async-queues-pki-and-mail-audit.md");
    let async_pki_lines = async_pki_md.lines().count();
    assert!(
        (60..=80).contains(&async_pki_lines),
        "async-queues-pki-and-mail-audit.md should be ~65-75 lines (<= 80), got {async_pki_lines}"
    );
    for needle in [
        "Celery",
        "BullMQ",
        "RabbitMQ",
        "pika",
        "NATS",
        "Kafka",
        "grpcurl",
        "mTLS",
        "openssl",
        "Vault",
        "SAML",
        "XSW",
        "NotOnOrAfter",
        "Mailhog",
        "Mailpit",
        "HMAC",
        "kb-search",
    ] {
        assert!(
            async_pki_md.contains(needle),
            "async-queues-pki-and-mail-audit.md must contain {needle}"
        );
    }

    let whitebox_obs_md =
        std::fs::read_to_string(cheatsheets_dir.join("whitebox-cicd-and-observability-audit.md"))
            .expect("read whitebox-cicd-and-observability-audit.md");
    let whitebox_obs_lines = whitebox_obs_md.lines().count();
    assert!(
        (60..=80).contains(&whitebox_obs_lines),
        "whitebox-cicd-and-observability-audit.md should be ~65-75 lines (<= 80), got {whitebox_obs_lines}"
    );
    for needle in [
        "Route Table",
        "Go",
        "Python",
        "Node / TS",
        "PHP",
        "Java",
        "Rust",
        "Gitea",
        "GitLab",
        "Jenkins",
        "Woodpecker",
        "ArgoCD",
        "Ansible",
        "Harbor",
        "Elasticsearch",
        "OpenSearch",
        "Grafana",
        "Prometheus",
        "InfluxDB",
        "ClickHouse",
        "ldapsearch",
        "kb-search",
    ] {
        assert!(
            whitebox_obs_md.contains(needle),
            "whitebox-cicd-and-observability-audit.md must contain {needle}"
        );
    }

    let crypto_proto_md = std::fs::read_to_string(
        cheatsheets_dir.join("app-crypto-and-binary-protocols-audit.md"),
    )
    .expect("read app-crypto-and-binary-protocols-audit.md");
    let crypto_proto_lines = crypto_proto_md.lines().count();
    assert!(
        (60..=80).contains(&crypto_proto_lines),
        "app-crypto-and-binary-protocols-audit.md should be ~65-75 lines (<= 80), got {crypto_proto_lines}"
    );
    for needle in [
        "AES-GCM",
        "Encrypt-then-MAC",
        "pycryptodomex",
        "hashpumpy",
        "CSPRNG",
        "compare_digest",
        "MQTT",
        "Modbus",
        "SNMP",
        "Memcached",
        "AJP",
        "FastCGI",
        "Thrift",
        "RMI",
        "SOCKS5",
        "ss -xlp",
        "/dev/shm",
        "/proc/<pid>/fd",
        "tshark",
        "openssl",
        "kb-search",
    ] {
        assert!(
            crypto_proto_md.contains(needle),
            "app-crypto-and-binary-protocols-audit.md must contain {needle}"
        );
    }

    let renderers_oob_md = std::fs::read_to_string(
        cheatsheets_dir.join("renderers-archive-and-oob-workflow-audit.md"),
    )
    .expect("read renderers-archive-and-oob-workflow-audit.md");
    let renderers_oob_lines = renderers_oob_md.lines().count();
    assert!(
        (60..=80).contains(&renderers_oob_lines),
        "renderers-archive-and-oob-workflow-audit.md should be ~65-75 lines (<= 80), got {renderers_oob_lines}"
    );
    for needle in [
        "Draw.io",
        "mxGraph",
        "PlantUML",
        "!include",
        "Graphviz",
        "Mermaid",
        "<foreignObject>",
        "Batik",
        "librsvg",
        "XeLaTeX",
        "Pandoc",
        "LibreOffice",
        "WeasyPrint",
        "wkhtmltopdf",
        "EPUB",
        "ZipSlip",
        "Symlink Slip",
        "mux_session",
        "tun0",
        "playwright",
        "--disable-dev-shm-usage",
        "pdfinfo",
        "exiftool",
        "kb-search",
    ] {
        assert!(
            renderers_oob_md.contains(needle),
            "renderers-archive-and-oob-workflow-audit.md must contain {needle}"
        );
    }
}

#[tokio::test]
async fn response_header_injection_skill_and_appendix_load_cleanly() {
    let root = repo_root();
    let skill_dir = root.join("skills/response-header-injection");
    let raw = std::fs::read_to_string(skill_dir.join("SKILL.md"))
        .expect("read response-header-injection SKILL.md");
    let (fm, body) = parse_skill_md(&raw).expect("parse response-header-injection SKILL.md");

    assert_eq!(fm.name, "response-header-injection");
    assert!(!fm.description.is_empty());
    assert!(!fm.tags.is_empty());
    assert!(!fm.triggers.is_empty());
    assert_eq!(
        fm.appendices.get("compression-xss").map(PathBuf::as_path),
        Some(Path::new("references/compression-xss.md"))
    );
    assert!(skill_dir.join("references/compression-xss.md").is_file());
    assert!(body.contains("No-Vary-Search"));
    assert!(body.contains("Clear-Site-Data"));

    let config = ProgressiveSkillsConfig {
        skill_roots: vec![root.join("skills")],
        ..ProgressiveSkillsConfig::default()
    };
    let catalog = discover_skills(&root, &root, &config);
    assert!(
        catalog.skills.contains_key("response-header-injection"),
        "discover_skills must index response-header-injection"
    );

    let m02 = ProgressiveSkillsPlugin::new(config);
    m02.refresh_index(&root, &root).await;
    let skill_load = m02
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "skill_load")
        .expect("m02 must expose skill_load tool");
    let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("test"), root.clone());

    let body_out = skill_load
        .execute(
            json!({"name": "response-header-injection", "section": "body"}),
            &tctx,
        )
        .await
        .expect("load response-header-injection body");
    assert!(!body_out.is_error, "body load failed: {}", body_out.content);
    assert!(body_out.content.contains("Response Header Injection"));

    let appendix_out = skill_load
        .execute(
            json!({
                "name": "response-header-injection",
                "section": "appendix",
                "appendix_name": "compression-xss"
            }),
            &tctx,
        )
        .await
        .expect("load compression-xss appendix");
    assert!(
        !appendix_out.is_error,
        "appendix load failed: {}",
        appendix_out.content
    );
    assert!(appendix_out.content.contains("Content-Encoding"));
}

#[test]
fn reverse_proxy_routing_triage_fires_only_on_concrete_proxy_or_cache_signals() {
    let spec = load_single(PROXY_IMPRINT);
    assert_eq!(spec.id, "container_reverse_proxy_routing_triage");
    assert_eq!(spec.suppression_scope, SuppressionScope::RollingWindow);
    assert_eq!(spec.suppress_window_turns, Some(10));
    assert_eq!(spec.max_fires_per_session, Some(3));

    for (command, output) in [
        (
            "curl -sS -i http://10.0.0.10/admin",
            "HTTP/1.1 403 Forbidden\r\nDate: Thu, 18 Dec 2026 00:00:00 GMT\r\nServer: nginx/1.25.3\r\nContent-Length: 153\r\n\r\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/internal/metrics",
            "HTTP/1.1 401 Unauthorized\nServer: envoy\nWWW-Authenticate: Bearer\n",
        ),
        (
            "curl -sS -i https://10.0.0.10/api/admin",
            "HTTP/2 403\nserver: traefik\ncontent-type: text/plain\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/private",
            "HTTP/1.1 403 Forbidden\nServer: Caddy\nContent-Length: 0\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/ops",
            "HTTP/1.1 403 Forbidden\nServer: haproxy\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/secret",
            "HTTP/1.1 403 Forbidden\nVia: 1.1 varnish (Varnish/7.3)\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/account/profile.css",
            "HTTP/1.1 200 OK\nContent-Type: text/html\nX-Cache: HIT\nAge: 18\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/static/home",
            "HTTP/1.1 200 OK\nX-Cache-Status: MISS\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/",
            "HTTP/1.1 200 OK\nX-Varnish: 987654 123456\nVia: 1.1 varnish\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/api/v1/users",
            "HTTP/1.1 200 OK\nx-envoy-upstream-service-time: 12\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/download/1",
            "HTTP/1.1 200 OK\nX-Accel-Redirect: /protected/report.pdf\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/",
            "HTTP/1.1 101 Switching Protocols\nConnection: Upgrade\nUpgrade: h2c\n",
        ),
        (
            "curl -sS http://10.0.0.10/admin",
            "<html><head><title>403 Forbidden</title></head><body><center><h1>403 Forbidden</h1></center><hr><center>nginx/1.25.3</center></body></html>\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/admin",
            "HTTP/1.1 403 Forbidden\nServer: kong/3.6.0\nContent-Length: 0\n",
        ),
        (
            "curl -sS http://10.0.0.10/",
            "<!DOCTYPE HTML PUBLIC \"-//IETF//DTD HTML 2.0//EN\"><html><head><title>403 Forbidden</title></head><body><h1>Forbidden</h1><p>You don't have permission to access this resource.</p><hr><address>Apache/2.4.57 (Debian) Server at 10.0.0.10 Port 80</address></body></html>\n",
        ),
    ] {
        let mut coord = coord_for(PROXY_IMPRINT);
        exec(&mut coord, "bash_pty", &json!({"command": command}), output);
        let cards = coord.render_for_turn(false, None);
        assert_eq!(cards.len(), 1, "must fire for `{command}` output: {output}");
        for needle in [
            "skill_load",
            "web-protocol-logic",
            "path normalization",
            "HTTP/2",
            "cache",
            "kb-search",
        ] {
            assert!(cards[0].contains(needle), "card must mention {needle}");
        }
    }

    // Negative hygiene: routine 200/404 nginx pages, non-proxy 403 replies, body-only mentions, and CLI help stay silent.
    for (command, output) in [
        (
            "curl -sS -i http://10.0.0.10/",
            "HTTP/1.1 200 OK\nServer: nginx/1.25.3\nContent-Type: text/html\n\n<html><body>Welcome</body></html>\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/missing",
            "HTTP/1.1 404 Not Found\nServer: nginx/1.25.3\nContent-Type: text/html\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/api/secret",
            "HTTP/1.1 403 Forbidden\nContent-Type: application/json\n\n{\"error\":\"forbidden\"}\n",
        ),
        (
            "curl -sS -i http://10.0.0.10:9000/",
            "HTTP/1.1 403 Forbidden\nServer: MinIO\nx-minio-deployment-id: 9f8a7b6c\n",
        ),
        (
            "curl -sS -i http://10.0.0.10:5000/admin",
            "HTTP/1.1 403 Forbidden\nServer: Werkzeug/3.0.1 Python/3.11.6\nContent-Type: text/html\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/api/error",
            "HTTP/1.1 403 Forbidden\nContent-Type: text/plain\n\nDocumentation mentions Server: nginx in examples.\n",
        ),
        (
            "nginx -v",
            "nginx version: nginx/1.25.3\n",
        ),
        (
            "curl --help",
            "Usage: curl [options...] <url>\n --http2 Use HTTP/2\n",
        ),
        (
            "ls /etc/nginx",
            "conf.d\nnginx.conf\nsites-enabled\n",
        ),
    ] {
        let mut coord = coord_for(PROXY_IMPRINT);
        assert!(
            !fires(&mut coord, command, output),
            "must stay silent for `{command}` output: {output}"
        );
    }
}

#[test]
fn reverse_proxy_routing_triage_cancels_on_tools_or_appendix_and_rearms() {
    let mut coord = coord_for(PROXY_IMPRINT);
    exec(
        &mut coord,
        "bash_pty",
        &json!({"command": "curl -sS -i http://10.0.0.10/admin"}),
        "HTTP/1.1 403 Forbidden\nServer: nginx/1.25.3\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 1);

    // Loading `web-protocol-logic` cancels the active card and opens the 10-turn rolling window.
    exec(
        &mut coord,
        "skill_load",
        &json!({
            "name": "cyber-container",
            "section": "appendix",
            "appendix_name": "web-protocol-logic"
        }),
        "## 4. Reverse Proxy vs Upstream Parsing\nHTTP/1.1 403 Forbidden\nServer: nginx\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 0);
    assert_eq!(coord.rule_states()[0].last_suppressed_turn, Some(0));
    assert!(coord.render_for_turn(false, None).is_empty()); // -> turn 1

    // Inside the 10-turn rolling window, new proxy signals stay silent.
    assert!(!fires(
        &mut coord,
        "curl -sS -i http://10.0.0.10/private",
        "HTTP/1.1 403 Forbidden\nServer: envoy\n"
    )); // -> turn 2

    // After turn 10 (`10 - 0 >= 10`), the rule re-arms cleanly.
    for _ in 0..8 {
        assert!(coord.render_for_turn(false, None).is_empty());
    }
    assert!(fires(
        &mut coord,
        "curl -sS -i http://10.0.0.10/cached",
        "HTTP/1.1 200 OK\nX-Cache: HIT\n"
    ));

    // Diagnostic `--path-as-is` or `--http2` commands cancel an active card and do not self-trigger.
    let mut coord_tool = coord_for(PROXY_IMPRINT);
    exec(
        &mut coord_tool,
        "bash_pty",
        &json!({"command": "curl -sS -i http://10.0.0.10/admin"}),
        "HTTP/1.1 403 Forbidden\nServer: nginx/1.25.3\n",
    );
    assert_eq!(coord_tool.rule_states()[0].remaining_turns, 1);
    exec(
        &mut coord_tool,
        "bash_pty",
        &json!({"command": "curl -sS -i --path-as-is http://10.0.0.10/static/../admin"}),
        "HTTP/1.1 403 Forbidden\nServer: nginx/1.25.3\n",
    );
    assert_eq!(coord_tool.rule_states()[0].remaining_turns, 0);
    assert!(coord_tool.render_for_turn(false, None).is_empty());

    // Scoped `kb-search` cancels; unrelated `kb-search` does NOT suppress a later proxy trigger.
    let mut coord_unrelated = coord_for(PROXY_IMPRINT);
    exec(
        &mut coord_unrelated,
        "bash_pty",
        &json!({"command": "kb-search ldap snmp --limit 8"}),
        "/opt/cheatsheet/cloud-protocol-service-quickref.md\n",
    );
    assert!(coord_unrelated.render_for_turn(false, None).is_empty());
    assert!(fires(
        &mut coord_unrelated,
        "curl -sS -i http://10.0.0.10/admin",
        "HTTP/1.1 403 Forbidden\nServer: nginx/1.25.3\n"
    ));
}

#[test]
fn js_ssr_bundle_and_serialization_triage_fires_only_on_concrete_markers() {
    let spec = load_single(JS_SER_IMPRINT);
    assert_eq!(spec.id, "container_js_ssr_bundle_and_serialization_triage");
    assert_eq!(spec.suppression_scope, SuppressionScope::RollingWindow);
    assert_eq!(spec.suppress_window_turns, Some(10));
    assert_eq!(spec.max_fires_per_session, Some(3));

    for (command, output) in [
        (
            "curl -sS http://10.0.0.20/",
            "<script src=\"/_next/static/chunks/main-a1b2c3.js\" defer></script>\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<img src=\"/_next/image?url=%2Flogo.png&w=256&q=75\">\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<script id=\"__NEXT_DATA__\" type=\"application/json\">{\"page\":\"/\"}</script>\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<script>window.__NUXT__={serverRendered:true};</script>\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<script id=\"__NUXT_DATA__\" type=\"application/json\">[]</script>\n",
        ),
        (
            "curl -sS http://10.0.0.20/static/app.js",
            "console.log('ready');\n//# sourceMappingURL=app.js.map\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/assets/main.js",
            "HTTP/1.1 200 OK\nSourceMap: /assets/main.js.map\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/",
            "HTTP/1.1 200 OK\nX-Powered-By: Express\nContent-Type: text/html\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/",
            "HTTP/1.1 200 OK\nX-Powered-By: Next.js\nx-nextjs-cache: HIT\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/index.php",
            "HTTP/1.1 200 OK\nX-Powered-By: PHP/8.2.10\nContent-Type: text/html\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/profile",
            "HTTP/1.1 200 OK\nSet-Cookie: prefs=O:4:\"User\":1:{s:4:\"role\";s:4:\"user\";}; Path=/\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/api/state",
            "HTTP/1.1 200 OK\nSet-Cookie: state=rO0ABXNyAA1qYXZhLnV0aWwuTWFwAAAAAAAAAAECAA==; Path=/\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<script type=\"module\" src=\"/@vite/client\"></script>\n",
        ),
        (
            "curl -sS http://10.0.0.20/",
            "<script type=\"module\" crossorigin src=\"/assets/index-B7k9Qx21.js\"></script>\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/profile",
            "HTTP/1.1 200 OK\nSet-Cookie: session=gASVKAAAAAAAAACMBHRlc3SFlC4=; Path=/\n",
        ),
        (
            "curl -sS http://10.0.0.20/api/export",
            "config: !!python/object/apply:os.system ['id']\n",
        ),
    ] {
        let mut coord = coord_for(JS_SER_IMPRINT);
        exec(&mut coord, "bash_pty", &json!({"command": command}), output);
        let cards = coord.render_for_turn(false, None);
        assert_eq!(cards.len(), 1, "must fire for `{command}` output: {output}");
        for needle in [
            "skill_load",
            "web-protocol-logic",
            "js-beautify",
            "kb-search",
            "searchsploit",
            "node",
            "php",
        ] {
            assert!(cards[0].contains(needle), "card must mention {needle}");
        }
    }

    // Negative hygiene: plain HTML/JSON, nginx headers, version queries, and lowercase log noise stay silent.
    for (command, output) in [
        (
            "curl -sS http://example.com/",
            "HTTP/1.1 200 OK\nContent-Type: text/html\n\n<html><body><script src=\"/app.js\"></script></body></html>\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/health",
            "HTTP/1.1 200 OK\nServer: nginx/1.25.3\nContent-Type: application/json\n\n{\"ok\":true}\n",
        ),
        (
            "node --version && php -v",
            "v22.11.0\nPHP 8.2.10 (cli) (built: Sep  1 2024 12:00:00) (NTS)\n",
        ),
        (
            "which node php js-beautify",
            "/usr/bin/node\n/usr/bin/php\n/usr/local/bin/js-beautify\n",
        ),
        (
            "cat /var/log/app.log",
            "info: o:4:\"not-php-serialized\" ro0ablowercase\n",
        ),
        (
            "ls /app",
            "README.md\npackage.json\nsrc\n",
        ),
    ] {
        let mut coord = coord_for(JS_SER_IMPRINT);
        assert!(
            !fires(&mut coord, command, output),
            "must stay silent for `{command}` output: {output}"
        );
    }
}

#[test]
fn js_ssr_bundle_and_serialization_triage_cancels_on_tools_or_appendix_and_rearms() {
    let mut coord = coord_for(JS_SER_IMPRINT);
    exec(
        &mut coord,
        "bash_pty",
        &json!({"command": "curl -sS http://10.0.0.20/"}),
        "<script id=\"__NEXT_DATA__\" type=\"application/json\">{}</script>\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 1);

    // Loading `web-protocol-logic` cancels the active card and opens the 10-turn rolling window.
    exec(
        &mut coord,
        "skill_load",
        &json!({
            "name": "cyber-container",
            "section": "appendix",
            "appendix_name": "web-protocol-logic"
        }),
        "## 11. Modern JS, Node, SSR & SPA Bundle Boundaries\n__NEXT_DATA__\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 0);
    assert_eq!(coord.rule_states()[0].last_suppressed_turn, Some(0));
    assert!(coord.render_for_turn(false, None).is_empty()); // -> turn 1

    // Inside window, a new PHP serialized marker stays silent.
    assert!(!fires(
        &mut coord,
        "curl -sS -i http://10.0.0.20/profile",
        "Set-Cookie: prefs=O:4:\"User\":1:{s:4:\"role\";s:4:\"user\";}\n"
    )); // -> turn 2

    // After 10 turns (`10 - 0 >= 10`), the card re-arms cleanly.
    for _ in 0..8 {
        assert!(coord.render_for_turn(false, None).is_empty());
    }
    assert!(fires(
        &mut coord,
        "curl -sS -i http://10.0.0.20/api/state",
        "Set-Cookie: state=rO0ABXNyAA1qYXZhLnV0aWwuTWFwAAAAAAAAAAECAA==\n"
    ));

    // Running `js-beautify`, `node -e`, `php -r`, or `searchsploit` cancels an active card.
    for cancel_cmd in [
        "js-beautify app.bundle.js -o pretty.js",
        "node -e 'console.log(1)'",
        "php -r 'var_dump(1);'",
        "searchsploit --disable-colour next.js",
        "kb-search nextjs prototype sourcemap --limit 8",
    ] {
        let mut c = coord_for(JS_SER_IMPRINT);
        exec(
            &mut c,
            "bash_pty",
            &json!({"command": "curl -sS -i http://10.0.0.20/"}),
            "HTTP/1.1 200 OK\nX-Powered-By: Express\n",
        );
        assert_eq!(c.rule_states()[0].remaining_turns, 1);
        exec(
            &mut c,
            "bash_pty",
            &json!({"command": cancel_cmd}),
            "X-Powered-By: Express\n",
        );
        assert_eq!(
            c.rule_states()[0].remaining_turns,
            0,
            "`{cancel_cmd}` must cancel active card"
        );
        assert!(c.render_for_turn(false, None).is_empty());
    }

    // Unrelated early `kb-search` must NOT suppress a later JS/serialization trigger.
    let mut coord_unrelated = coord_for(JS_SER_IMPRINT);
    exec(
        &mut coord_unrelated,
        "bash_pty",
        &json!({"command": "kb-search ldap snmp --limit 8"}),
        "/opt/cheatsheet/cloud-protocol-service-quickref.md\n",
    );
    assert!(coord_unrelated.render_for_turn(false, None).is_empty());
    assert!(fires(
        &mut coord_unrelated,
        "curl -sS -i http://10.0.0.20/index.php",
        "HTTP/1.1 200 OK\nX-Powered-By: PHP/8.2.10\n"
    ));
}
