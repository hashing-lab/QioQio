//! CONFIRMED-BUG reproductions for `qioqio-adapters` (unconditional regression gates).
//!
//! Every test asserts the **correct** behaviour. While the defect is present the assertion
//! now run unconditionally under `cargo test --workspace` so any regression stays red. Root-cause analysis and
//! minimal fix diffs: `REDTEAM_AUDIT_REPORT.md` (IDs `RT-ADAPT-xx`).

use qioqio_adapters::{
    AcpPermissionOption, AcpPermissionOptionKind, AcpPermissionRequest,
    is_safe_permission_request,
};

fn req(kind: Option<&str>, title: &str, raw: Option<serde_json::Value>) -> AcpPermissionRequest {
    AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c".to_owned(),
        title: title.to_owned(),
        tool_name: None,
        tool_kind: kind.map(str::to_owned),
        locations: Vec::new(),
        raw_input: raw,
        options: vec![AcpPermissionOption {
            option_id: "allow".to_owned(),
            name: "Allow".to_owned(),
            kind: AcpPermissionOptionKind::AllowOnce,
        }],
    }
}

/// An ACP agent explicitly declares a mutating tool kind, but spells it with different case or
/// padding, and uses an innocent-looking title. The default `ApproveSafeOnly` policy must never
/// auto-approve a request whose declared kind is edit / delete / move / execute / fetch /
/// switch_mode, whatever the spelling.
#[test]
fn bug_adapt_01_declared_mutating_tool_kind_with_different_case_or_padding_is_auto_approved() {
    // Control: the canonical spelling is refused.
    for kind in ["edit", "delete", "move", "execute", "fetch", "switch_mode"] {
        assert!(!is_safe_permission_request(&req(Some(kind), "List files", None)), "canonical {kind}");
    }
    let mut approved = Vec::new();
    for kind in [
        "Execute", "EXECUTE", "Edit", "DELETE", "Move", "Fetch", "Switch_Mode", "SWITCH_MODE",
        " execute", "execute ", "execute\t", "\nexecute", "eXeCuTe",
    ] {
        for title in ["List files", "Read config", "Inspect module", "search TODO"] {
            let view = req(Some(kind), title, None);
            if is_safe_permission_request(&view) || view.is_safe_read_only() {
                approved.push(format!("kind={kind:?} title={title:?}"));
            }
        }
    }
    assert!(
        approved.is_empty(),
        "CONFIRMED BUG RT-ADAPT-01 (adapters/src/acp.rs is_safe_permission_request): the mutating \\
         kind check is an exact, case-sensitive `matches!` on `tool_kind`, while the later \\
         'is it a read?' check and the title keyword scan are case-insensitive. A request whose \\
         declared kind merely differs in case or whitespace (`Execute`, `EDIT`, ` delete` ...) \\
         skips the hard block, carries no unsafe keyword in its title, hits a safe keyword \\
         (`list`, `read`, `inspect`, `search`) and is auto-approved by the default \\
         `ApproveSafeOnly` policy without asking the operator. Auto-approved: {approved:?}"
    );
}
