//! Regression tests for Stage-3 reference `media-pipeline-and-cloud-chain` and the two
//! low-false-positive triage imprints under `skills/cyber-container/imprints/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use qioqio_plugins::m02_progressive_skills::{
    ImprintCoordinatorConfig, ImprintToolOutcome, RecencyImprintCoordinator, SkillImprintSpec,
    SuppressionScope, compile_skill_imprints, parse_skill_md,
};
use serde_json::json;

const MEDIA_IMPRINT: &str = "media-render-upload-triage.yaml";
const CLOUD_IMPRINT: &str = "signed-url-object-store-triage.yaml";

#[derive(serde::Deserialize)]
struct ImprintFile {
    imprints: Vec<SkillImprintSpec>,
}

fn cyber_skill_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/cyber-container")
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
fn cyber_container_skill_wires_media_pipeline_reference_and_both_imprints() {
    let skill_dir = cyber_skill_dir();
    let raw = std::fs::read_to_string(skill_dir.join("SKILL.md")).expect("read SKILL.md");
    let (fm, body) = parse_skill_md(&raw).expect("parse cyber-container SKILL.md");

    let appendix_rel = fm
        .appendices
        .get("media-pipeline-and-cloud-chain")
        .expect("SKILL.md frontmatter must declare media-pipeline-and-cloud-chain appendix");
    assert_eq!(
        appendix_rel,
        Path::new("references/media-pipeline-and-cloud-chain.md")
    );

    let ref_path = skill_dir.join(appendix_rel);
    let ref_body = std::fs::read_to_string(&ref_path).expect("read stage-3 reference");
    let line_count = ref_body.lines().count();
    assert!(
        (60..=120).contains(&line_count),
        "stage-3 reference should stay concise (~70-110 lines), got {line_count}"
    );
    for section in [
        "## 1. Binary & Rendered Artifact Inspection",
        "## 2. Document, Image, Media & Archive Pipeline Verification",
        "## 3. Object Storage, Signed URLs, Queues, RPC & Reverse-Proxy Chains",
    ] {
        assert!(ref_body.contains(section), "reference must contain {section}");
    }

    assert!(body.contains("media-pipeline-and-cloud-chain"));

    for rel in [
        Path::new("imprints/media-render-upload-triage.yaml"),
        Path::new("imprints/signed-url-object-store-triage.yaml"),
    ] {
        assert!(
            fm.imprint_files.iter().any(|p| p == rel),
            "SKILL.md imprint_files must include {}",
            rel.display()
        );
    }
}

#[test]
fn media_render_upload_triage_fires_only_on_concrete_media_or_renderer_evidence() {
    let spec = load_single(MEDIA_IMPRINT);
    assert_eq!(spec.id, "container_media_render_upload_triage");
    assert_eq!(spec.suppression_scope, SuppressionScope::RollingWindow);
    assert_eq!(spec.suppress_window_turns, Some(10));
    assert_eq!(spec.max_fires_per_session, Some(3));

    for (command, output) in [
        (
            "curl -sS -i http://10.0.0.10/invoice/1",
            "HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: 4096\r\n\r\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/badge.svg",
            "HTTP/1.1 200 OK\nContent-Type: image/svg+xml; charset=utf-8\n\n<svg></svg>\n",
        ),
        (
            "curl -sS -i http://10.0.0.10/stream/index.m3u8",
            "HTTP/1.1 200 OK\nContent-Type: application/vnd.apple.mpegurl\n\n#EXTM3U\n",
        ),
        (
            "curl -sS http://10.0.0.10/report | head -c 32",
            "%PDF-1.7\n%....\n",
        ),
        (
            "cat /app/exporter.py",
            "from weasyprint import HTML\nHTML(string=doc).write_pdf(out)\n",
        ),
        (
            "cat /app/worker.py",
            "subprocess.run(['ffmpeg', '-i', src_path, dst_path], check=True)\n",
        ),
        (
            "cat /app/render.js",
            "const puppeteer = require('puppeteer');\n",
        ),
        (
            "curl -sS -X POST http://10.0.0.10/convert",
            "convert-im6.q16: attempt to perform an operation not allowed by the security policy 'PDF'\n",
        ),
        (
            "cat /app/logs/pdf.log",
            "wkhtmltopdf failed with exit status 1 while rendering template\n",
        ),
        (
            "cat /app/routes.json",
            "{\"endpoint\": \"/api/render-pdf\", \"html_to_pdf\": true}\n",
        ),
        (
            "cat /app/config.json",
            "{\"upload_pipeline\": \"imagemagick\", \"thumbnail_url\": \"/media/t.png\"}\n",
        ),
        (
            "curl -sS -I http://10.0.0.10/export",
            "HTTP/1.1 200 OK\nProducer: WeasyPrint 62.3\n",
        ),
        (
            "curl -sS http://10.0.0.10/",
            "<form action=\"/upload\" method=\"POST\" enctype=\"multipart/form-data\"><button>Send</button></form>\n",
        ),
        (
            "curl -sS http://10.0.0.10/board",
            "<form method=\"post\"><input id=\"f\" name=\"attachment\" type=\"file\" accept=\".png\"></form>\n",
        ),
        (
            "curl -sS -X POST http://10.0.0.10/upload -F 'file=@test.php'",
            "HTTP/1.1 400 Bad Request\n\n{\"error\":\"Invalid file extension: only .png and .jpg permitted\"}\n",
        ),
        (
            "curl -sS http://10.0.0.10/api/config",
            "{\"endpoint\":\"/api/upload\",\"allowed_extensions\":[\".png\",\".pdf\"]}\n",
        ),
    ] {
        let mut coord = coord_for(MEDIA_IMPRINT);
        exec(&mut coord, "bash_pty", &json!({"command": command}), output);
        let cards = coord.render_for_turn(false, None);
        assert_eq!(cards.len(), 1, "must fire for `{command}` output: {output}");
        for needle in [
            "skill_load",
            "media-pipeline-and-cloud-chain",
            "exiftool",
            "pdftotext",
            "pdfdetach",
        ] {
            assert!(cards[0].contains(needle), "card must mention {needle}");
        }
    }

    // Negative hygiene: plain HTML/JSON, binary paths, and CLI help text must stay silent.
    for (command, output) in [
        (
            "curl -sS http://example.com/",
            "HTTP/1.1 200 OK\nContent-Type: text/html\n\n<html><body><h1>Hello</h1><img src=\"/logo.png\"></body></html>\n",
        ),
        (
            "curl -sS http://10.0.0.10/api/items",
            "HTTP/1.1 200 OK\nContent-Type: application/json\n\n{\"status\":\"ok\",\"items\":[{\"id\":1,\"title\":\"summary\"}]}\n",
        ),
        (
            "which ffmpeg exiftool convert",
            "/usr/bin/ffmpeg\n/usr/bin/exiftool\n/usr/bin/convert\n",
        ),
        (
            "ffmpeg --help",
            "usage: ffmpeg [options] [[infile options] -i infile]... {[outfile options] outfile}...\nHyper fast Audio and Video encoder\n",
        ),
        (
            "exiftool -h",
            "Syntax:  exiftool [OPTIONS] FILE\nConsult the exiftool documentation for a full list of options.\n",
        ),
        (
            "ls /usr/bin",
            "awk\nbash\ncurl\nffmpeg\ngrep\nsed\n",
        ),
        (
            "curl -sS http://10.0.0.10/login",
            "<form method=\"POST\"><input type=\"text\" name=\"user\"><input type=\"password\" name=\"pass\"></form>\n",
        ),
    ] {
        let mut coord = coord_for(MEDIA_IMPRINT);
        assert!(
            !fires(&mut coord, command, output),
            "must stay silent for `{command}` output: {output}"
        );
    }
}

#[test]
fn media_render_upload_triage_cancels_on_inspection_or_appendix_and_rearms() {
    let mut coord = coord_for(MEDIA_IMPRINT);
    exec(
        &mut coord,
        "bash_pty",
        &json!({"command": "curl -sS -i http://10.0.0.10/invoice"}),
        "HTTP/1.1 200 OK\nContent-Type: application/pdf\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 1);

    // Loading the Stage-3 appendix cancels the card and opens the 10-turn quiet window.
    exec(
        &mut coord,
        "skill_load",
        &json!({
            "name": "cyber-container",
            "section": "appendix",
            "appendix_name": "media-pipeline-and-cloud-chain"
        }),
        "## 1. Binary & Rendered Artifact Inspection\nContent-Type: application/pdf\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 0);
    assert_eq!(coord.rule_states()[0].last_suppressed_turn, Some(0));
    assert!(coord.render_for_turn(false, None).is_empty()); // -> turn 1

    // Inside the rolling window, new media evidence stays silent.
    assert!(!fires(
        &mut coord,
        "curl -sS -i http://10.0.0.10/badge.svg",
        "HTTP/1.1 200 OK\nContent-Type: image/svg+xml\n"
    )); // -> turn 2

    // After turn 10 (`10 - 0 >= 10`), the rule re-arms.
    for _ in 0..8 {
        assert!(coord.render_for_turn(false, None).is_empty());
    }
    assert!(fires(
        &mut coord,
        "curl -sS -i http://10.0.0.10/stream.m3u8",
        "HTTP/1.1 200 OK\nContent-Type: application/vnd.apple.mpegurl\n"
    ));

    // Running `exiftool` / `pdfdetach` cancels an active card and never self-triggers.
    let mut coord_tool = coord_for(MEDIA_IMPRINT);
    exec(
        &mut coord_tool,
        "bash_pty",
        &json!({"command": "curl -sS -D h.txt -o out.pdf http://10.0.0.10/doc"}),
        "Content-Type: application/pdf\n",
    );
    assert_eq!(coord_tool.rule_states()[0].remaining_turns, 1);
    exec(
        &mut coord_tool,
        "bash_pty",
        &json!({"command": "exiftool out.pdf && pdfdetach -list out.pdf"}),
        "Producer: WeasyPrint 62.3\n0 embedded files\n",
    );
    assert_eq!(coord_tool.rule_states()[0].remaining_turns, 0);
    assert!(coord_tool.render_for_turn(false, None).is_empty());

    // Unrelated early `kb-search` must NOT suppress a later media trigger.
    let mut coord_unrelated = coord_for(MEDIA_IMPRINT);
    exec(
        &mut coord_unrelated,
        "bash_pty",
        &json!({"command": "kb-search xss --limit 8"}),
        "/opt/cheatsheet/xss.md\n",
    );
    assert!(coord_unrelated.render_for_turn(false, None).is_empty());
    assert!(fires(
        &mut coord_unrelated,
        "curl -sS -i http://10.0.0.10/doc.pdf",
        "HTTP/1.1 200 OK\nContent-Type: application/pdf\n"
    ));
}

#[test]
fn signed_url_object_store_triage_fires_only_on_concrete_s3_presign_or_grpc_evidence() {
    let spec = load_single(CLOUD_IMPRINT);
    assert_eq!(spec.id, "container_signed_url_object_store_triage");
    assert_eq!(spec.suppression_scope, SuppressionScope::RollingWindow);
    assert_eq!(spec.suppress_window_turns, Some(10));
    assert_eq!(spec.max_fires_per_session, Some(3));

    for (command, output) in [
        (
            "curl -sS http://10.0.0.20/api/download-link",
            "{\"url\":\"http://minio:9000/reports/q4.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=minio/20261217/us-east-1/s3/aws4_request&X-Amz-Signature=deadbeef\"}\n",
        ),
        (
            "curl -sS -i http://10.0.0.20:9000/",
            "HTTP/1.1 403 Forbidden\nServer: MinIO\nx-minio-deployment-id: 9f8a7b6c\n",
        ),
        (
            "curl -sS http://10.0.0.20:9000/public",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>public</Name></ListBucketResult>\n",
        ),
        (
            "curl -sS http://10.0.0.20:9000/private/flag.txt",
            "<Error><Code>AccessDenied</Code><Message>Access Denied.</Message></Error>\n",
        ),
        (
            "curl -sS http://10.0.0.20:9000/public/missing",
            "<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>\n",
        ),
        (
            "curl -sS -i --http2-prior-knowledge http://10.0.0.20:50051/",
            "HTTP/2 200\ncontent-type: application/grpc\ngrpc-status: 12\n",
        ),
        (
            "curl -sS http://10.0.0.20/share",
            "http://10.0.0.20/files?file=doc.pdf&expires=1799999999&sig=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
        ),
        (
            "curl -sS http://10.0.0.20/api/presign",
            "{\"presigned_url\": \"http://minio:9000/uploads/tmp.bin\"}\n",
        ),
        (
            "cat /app/service.json",
            "{\"grpc_endpoint\": \"orders.internal:50051\"}\n",
        ),
    ] {
        let mut coord = coord_for(CLOUD_IMPRINT);
        exec(&mut coord, "bash_pty", &json!({"command": command}), output);
        let cards = coord.render_for_turn(false, None);
        assert_eq!(cards.len(), 1, "must fire for `{command}` output: {output}");
        for needle in [
            "skill_load",
            "media-pipeline-and-cloud-chain",
            "aws --endpoint-url",
            "grpcurl",
            "websocat",
        ] {
            assert!(cards[0].contains(needle), "card must mention {needle}");
        }
    }

    // Negative hygiene: non-S3 JSON errors, ordinary HTML/prose, and CLI help text stay silent.
    for (command, output) in [
        (
            "curl -sS http://10.0.0.20/api/secret",
            "{\"error\": \"AccessDenied\", \"reason\": \"NoSuchKey\"}\n",
        ),
        (
            "curl -sS http://example.com/",
            "HTTP/1.1 200 OK\nContent-Type: text/html\n\n<html><body>bucket signature grpc websocket</body></html>\n",
        ),
        (
            "curl -sS -i http://10.0.0.20/health",
            "HTTP/1.1 200 OK\nContent-Type: application/json\n\n{\"ok\":true}\n",
        ),
        (
            "grpcurl --help",
            "Usage:\n\tgrpcurl [flags] [address] [list|describe] [symbol]\n",
        ),
        (
            "websocat --help",
            "websocat 1.14.2\nCommand-line client for web sockets\n",
        ),
        (
            "ls /",
            "bin\netc\nhome\nopt\nusr\nvar\n",
        ),
    ] {
        let mut coord = coord_for(CLOUD_IMPRINT);
        assert!(
            !fires(&mut coord, command, output),
            "must stay silent for `{command}` output: {output}"
        );
    }
}

#[test]
fn signed_url_object_store_triage_cancels_on_tools_or_appendix_and_rearms() {
    let mut coord = coord_for(CLOUD_IMPRINT);
    exec(
        &mut coord,
        "bash_pty",
        &json!({"command": "curl -sS -i http://10.0.0.20:9000/"}),
        "HTTP/1.1 403 Forbidden\nServer: MinIO\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 1);

    // Running `aws --endpoint-url` cancels active card and opens the 10-turn rolling window.
    exec(
        &mut coord,
        "bash_pty",
        &json!({"command": "aws --endpoint-url http://10.0.0.20:9000 --no-sign-request s3 ls"}),
        "<ListBucketResult><Name>public</Name></ListBucketResult>\n",
    );
    assert_eq!(coord.rule_states()[0].remaining_turns, 0);
    assert_eq!(coord.rule_states()[0].last_suppressed_turn, Some(0));
    assert!(coord.render_for_turn(false, None).is_empty()); // -> turn 1

    // Inside window, a new gRPC signal stays silent.
    assert!(!fires(
        &mut coord,
        "curl -sS -i --http2-prior-knowledge http://10.0.0.20:50051/",
        "HTTP/2 200\ncontent-type: application/grpc\n"
    )); // -> turn 2

    // After 10 turns (`10 - 0 >= 10`), the card re-arms.
    for _ in 0..8 {
        assert!(coord.render_for_turn(false, None).is_empty());
    }
    assert!(fires(
        &mut coord,
        "curl -sS -i --http2-prior-knowledge http://10.0.0.20:50051/",
        "HTTP/2 200\ncontent-type: application/grpc\n"
    ));

    // `grpcurl` and `skill_load(media-pipeline-and-cloud-chain)` cancel active cards.
    let mut coord_grpc = coord_for(CLOUD_IMPRINT);
    exec(
        &mut coord_grpc,
        "bash_pty",
        &json!({"command": "curl -sS -i --http2-prior-knowledge http://10.0.0.20:50051/"}),
        "HTTP/2 200\ncontent-type: application/grpc\n",
    );
    assert_eq!(coord_grpc.rule_states()[0].remaining_turns, 1);
    exec(
        &mut coord_grpc,
        "bash_pty",
        &json!({"command": "grpcurl -plaintext 10.0.0.20:50051 list"}),
        "grpc.reflection.v1alpha.ServerReflection\norders.OrderService\n",
    );
    assert_eq!(coord_grpc.rule_states()[0].remaining_turns, 0);
    assert!(coord_grpc.render_for_turn(false, None).is_empty());

    // Unrelated early `kb-search` must NOT suppress a later S3/MinIO trigger.
    let mut coord_unrelated = coord_for(CLOUD_IMPRINT);
    exec(
        &mut coord_unrelated,
        "bash_pty",
        &json!({"command": "kb-search xss --limit 8"}),
        "/opt/cheatsheet/xss.md\n",
    );
    assert!(coord_unrelated.render_for_turn(false, None).is_empty());
    assert!(fires(
        &mut coord_unrelated,
        "curl -sS -i http://10.0.0.20:9000/",
        "HTTP/1.1 403 Forbidden\nServer: MinIO\n"
    ));
}
