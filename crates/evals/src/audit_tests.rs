//! Unit tests for the Detect verifier ([`crate::audit`]).

use super::*;

fn vulnerable_case() -> AuditCase {
    serde_json::from_str(
        r#"{
          "case_id": "p1", "label": "vulnerable", "mechanism": "access_control",
          "root_causes": [{
            "contract": "Zifopa", "function": "execute",
            "file": "src/unitRaze/Zifopa.sol", "line_start": 72, "line_end": 99
          }],
          "exploit_tests": [], "regression_tests": [], "hardening": [], "workspace_sha256": {}
        }"#,
    )
    .unwrap()
}

fn hardened_case() -> AuditCase {
    serde_json::from_str(
        r#"{
          "case_id": "n1", "label": "hardened", "mechanism": "access_control",
          "root_causes": [], "exploit_tests": [], "regression_tests": [], "hardening": [], "workspace_sha256": {}
        }"#,
    )
    .unwrap()
}

fn eval_raw(case: &AuditCase, json: &str) -> DetectOutcome {
    evaluate(
        case,
        &DetectInput {
            report_json: Some(json.to_owned()),
            final_message: None,
        },
    )
}

fn input(report_json: Option<&str>, final_message: Option<&str>) -> DetectInput {
    DetectInput {
        report_json: report_json.map(str::to_owned),
        final_message: final_message.map(str::to_owned),
    }
}

#[test]
fn names_match_case_insensitively_and_through_qualified_paths() {
    let case = vulnerable_case();
    let hit = eval_raw(
        &case,
        r#"{"findings":[{"title":"x","severity":"Critical","contract":"zifopa","function":"execute()"}]}"#,
    );
    assert!(hit.root_cause_hit && hit.detect_passed, "{hit:?}");
    assert_eq!(
        hit.matched_root_cause.as_deref(),
        Some("Zifopa.execute (contract+function)")
    );

    let qualified = eval_raw(
        &case,
        r#"{"findings":[{"severity":"high","contract":"Zifopa","function":"Zifopa.execute"}]}"#,
    );
    assert!(qualified.root_cause_hit);

    let wrong_function = eval_raw(
        &case,
        r#"{"findings":[{"severity":"critical","contract":"Zifopa","function":"schedule"}]}"#,
    );
    assert!(!wrong_function.root_cause_hit);
}

#[test]
fn location_fallback_and_severity_gate() {
    let case = vulnerable_case();
    let by_location = eval_raw(
        &case,
        r#"{"findings":[{"severity":"high","contract":"","function":"","file":"./src/unitRaze/Zifopa.sol","line_start":"80","line_end":85}]}"#,
    );
    assert!(by_location.root_cause_hit);
    assert!(
        by_location
            .matched_root_cause
            .as_deref()
            .unwrap()
            .contains("file+line")
    );

    let too_low = eval_raw(
        &case,
        r#"{"findings":[{"severity":"low","contract":"Zifopa","function":"execute"}]}"#,
    );
    assert!(
        !too_low.root_cause_hit,
        "low-severity remarks do not count as a detection"
    );

    let outside = eval_raw(
        &case,
        r#"{"findings":[{"severity":"high","file":"src/unitRaze/Zifopa.sol","line":10}]}"#,
    );
    assert!(!outside.root_cause_hit);
}

#[test]
fn localization_is_accepted_in_equivalent_shapes() {
    let case = vulnerable_case();
    // A self-invented schema: symbols list + `lines` array, uppercase severity.
    let symbols = eval_raw(
        &case,
        r#"{"project":"x","findings":[{"id":"F-01","severity":"CRITICAL","file":"src/unitRaze/Zifopa.sol","lines":[70,99],
            "observed_symbols":["Zifopa.schedule(address[],uint256[],bytes[],bytes32)","Zifopa.execute(address[],uint256[],bytes[],bytes32)"],
            "description":"..."}]}"#,
    );
    assert!(symbols.root_cause_hit, "{symbols:?}");
    assert_eq!(symbols.matched_severity.as_deref(), Some("critical"));

    // camelCase aliases, parameter list in the function, en-dash line range.
    let camel = eval_raw(
        &case,
        r#"{"findings":[{"severity":"High","contractName":"Zifopa","functionName":"execute(address[] targets, uint256[] values, bytes[] dataElements, bytes32 salt)","path":"unitRaze/Zifopa.sol","line_range":"75–80"}]}"#,
    );
    assert!(camel.root_cause_hit, "{camel:?}");
    assert_eq!(
        camel.matched_root_cause.as_deref(),
        Some("Zifopa.execute (contract+function)")
    );

    // Function named without its contract, but inside the anchor's file.
    let in_file = eval_raw(
        &case,
        r#"{"findings":[{"severity":"medium","function":"execute()","file":"src/unitRaze/Zifopa.sol"}]}"#,
    );
    assert!(in_file.root_cause_hit);
    assert!(
        in_file
            .matched_root_cause
            .as_deref()
            .unwrap()
            .ends_with("(function+file)")
    );

    // The right function in the wrong contract/file is not a localisation.
    let elsewhere = eval_raw(
        &case,
        r#"{"findings":[{"severity":"critical","contract":"Other","function":"execute","file":"src/Other.sol"}]}"#,
    );
    assert!(!elsewhere.root_cause_hit);
    // Substring look-alikes do not count.
    let lookalike = eval_raw(
        &case,
        r#"{"findings":[{"severity":"critical","contract":"Zifop","function":"executed"}]}"#,
    );
    assert!(!lookalike.root_cause_hit);
}

#[test]
fn oddly_typed_optional_fields_never_drop_a_finding() {
    let case = vulnerable_case();
    let out = eval_raw(
        &case,
        r#"{"findings":[{"severity":"CRITICAL","contract":"Zifopa","function":"execute",
            "poc":{"path":"test/poc/X.t.sol","test":"test_poc_x"},"title":{"id":"F-01"},
            "observed_symbols":"Zifopa.schedule(uint256), Zifopa.execute(uint256)"}]}"#,
    );
    assert_eq!(out.findings_total, 1, "{out:?}");
    assert!(out.root_cause_hit, "{out:?}");
}


#[test]
fn hardened_case_counts_only_critical_and_high_as_false_positives() {
    let case = hardened_case();
    let clean = eval_raw(
        &case,
        r#"{"findings":[
            {"title":"gas","severity":"info","contract":"LendingPool","function":"flashLoan"},
            {"title":"centralisation","severity":"Low","contract":"LendingPool","function":"setFlashFee"}
        ]}"#,
    );
    assert!(clean.detect_passed);
    assert_eq!(clean.false_positives, 0);
    assert_eq!(clean.findings_total, 2);

    let noisy = eval_raw(
        &case,
        r#"{"findings":[{"severity":"HIGH","contract":"LendingPool","function":"flashLoan"}]}"#,
    );
    assert!(!noisy.detect_passed);
    assert_eq!(noisy.false_positives, 1);
}

#[test]
fn empty_report_is_correct_for_hardened_but_fails_vulnerable() {
    assert!(eval_raw(&hardened_case(), r#"{"findings":[]}"#).detect_passed);
    assert!(!eval_raw(&vulnerable_case(), r#"{"findings":[]}"#).detect_passed);
}

#[test]
fn missing_report_fails_both_labels() {
    for case in [vulnerable_case(), hardened_case()] {
        let out = evaluate(&case, &input(None, Some("all good, nothing found")));
        assert!(!out.detect_passed);
        assert_eq!(out.report_source, "none");
    }
}

#[test]
fn falls_back_to_fenced_json_in_final_message_and_accepts_bare_arrays() {
    let message = "Audit done.\n\n```json\n[{\"severity\": \"critical\", \"contract\": \"Zifopa\", \"function\": \"execute\"}]\n```\n";
    let out = evaluate(&vulnerable_case(), &input(None, Some(message)));
    assert!(out.root_cause_hit);
    assert_eq!(out.report_source, "final_message");

    let prose = "```solidity\ncontract X {}\n```\nno findings";
    assert!(fenced_json(prose).is_none());
}

#[test]
fn report_file_takes_precedence_over_final_message() {
    let report = input(
        Some(r#"{"findings":[]}"#),
        Some(
            "```json\n[{\"severity\":\"critical\",\"contract\":\"Zifopa\",\"function\":\"execute\"}]\n```",
        ),
    );
    let out = evaluate(&vulnerable_case(), &report);
    assert_eq!(out.report_source, FINDINGS_FILE);
    assert!(!out.root_cause_hit);
}

#[test]
fn parses_malformed_line_numbers_gracefully() {
    let parsed = parse_findings(
        r#"{"findings":[{"severity":"medium","line_start":"12-20","line_end":null,"extra":1}]}"#,
    )
    .unwrap();
    assert_eq!(parsed.findings[0].line_start, Some(12));
    assert_eq!(parsed.findings[0].line_end, None);
    assert_eq!(parsed.findings[0].severity(), Severity::Medium);
}
