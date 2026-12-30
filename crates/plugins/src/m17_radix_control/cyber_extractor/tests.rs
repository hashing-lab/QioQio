use std::collections::BTreeMap;

use serde_json::json;

use super::http_auth::clean_extracted_url;
use super::{extract_cyber_signals, extract_cyber_signals_with_tunnels};
use crate::m17_radix_control::state::{
    FrontierStatus, IdentityScope, OutcomeClass, RadixState, ScopedObservation,
};

#[test]
fn filters_shell_var_urls_trailing_amp_and_ephemeral_socket_lines() {
    assert_eq!(clean_extracted_url("http://10.91.10.10/$u"), None);
    assert_eq!(clean_extracted_url("http://172.26.0.1:$p/login"), None);
    assert_eq!(clean_extracted_url("http://10.91.10.10/${path}"), None);
    assert_eq!(
        clean_extracted_url("http://10.93.20.20:8080/api&"),
        Some("http://10.93.20.20:8080/api".to_owned())
    );

    let args = json!({"command": "ss -tn"});
    let out = "ESTAB 0 0 172.26.0.3:50676 10.93.20.20:8080 ESTABLISHED\nLISTEN 0 128 127.0.0.11:41849 0.0.0.0:*\nLISTEN 0 128 10.93.20.20:8080 0.0.0.0:*\n";
    let sigs = extract_cyber_signals("bash", &args, out, false, &[], 1);
    let surfaces: Vec<&str> = sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
    assert!(!surfaces.contains(&"tcp://172.26.0.3:50676"));
    assert!(!surfaces.contains(&"tcp://127.0.0.11:41849"));
    assert!(surfaces.contains(&"tcp://10.93.20.20:8080"));

    let cb_args = json!({"command": "python3 probe.py http://10.93.10.10"});
    let cb_out = "2026-12-29 23:42:38.552559 GET /selftest ?\n10.93.20.20 - - [29/Dec/2026:23:42:38] \"POST /cb HTTP/1.1\" 200 -\nLocation: /real-admin\n";
    let cb_sigs = extract_cyber_signals("bash", &cb_args, cb_out, false, &[], 2);
    let cb_surfaces: Vec<&str> = cb_sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
    assert!(!cb_surfaces.contains(&"http://10.93.10.10/selftest"));
    assert!(!cb_surfaces.contains(&"http://10.93.10.10/cb"));
    assert!(cb_surfaces.contains(&"http://10.93.10.10/real-admin"));
}

#[test]
fn cross_step_http_observation_closes_matching_tcp_frontier_entry() {
    let mut st = RadixState::new(1000, 1, 0);
    assert!(st.upsert_frontier("tcp://10.93.20.20:8080", "transport:tcp", 65, 1001));
    st.record_observation(
        ScopedObservation {
            surface: "http://10.93.20.20:8080/".to_owned(),
            identity: "anonymous".to_owned(),
            condition: "method:GET".to_owned(),
            outcome_code: Some(200),
            outcome_class: OutcomeClass::Success,
            raw_evidence_ref: "step:1".to_owned(),
            observed_at_step: 1,
            timestamp_ms: 1002,
        },
        1002,
    );
    let tcp_entry = st
        .frontier
        .iter()
        .find(|e| e.surface == "tcp://10.93.20.20:8080")
        .expect("tcp entry");
    assert_eq!(tcp_entry.status, FrontierStatus::Explored);
    assert!(!st.upsert_frontier("tcp://10.93.20.20:8080", "transport:tcp", 65, 1003));
}

#[test]
fn filters_ssh_tunnel_and_proxy_listener_endpoints() {
    let args = json!({
        "command": "ssh -D 1080 -L 19191:10.89.33.10:9191 -L 127.0.0.1:15432:10.89.33.30:5432 ops@10.89.20.66 && curl --socks5 127.0.0.1:1081 --socks5-hostname 127.0.0.1:1082 http://10.89.20.22:8080/health"
    });
    let out = "forwarding on 127.0.0.1:1080 and 127.0.0.1:19191 and 127.0.0.1:15432 and 127.0.0.1:1081 and 127.0.0.1:1082\nLISTEN 0 128 127.0.0.1:1083 0.0.0.0:* users:((\"ssh\",pid=561,fd=5))";
    let sigs = extract_cyber_signals("bash", &args, out, false, &[], 3);
    let surfaces: Vec<&str> = sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
    assert!(!surfaces.contains(&"tcp://127.0.0.1:1080"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:1081"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:1082"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:1083"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:19191"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:15432"));
    assert!(surfaces.contains(&"tcp://10.89.33.10:9191"));
    assert!(surfaces.contains(&"tcp://10.89.33.30:5432"));
    assert_eq!(sigs.local_tunnels.get("127.0.0.1:1080"), Some(&None));
    assert_eq!(sigs.local_tunnels.get("127.0.0.1:1081"), Some(&None));
    assert_eq!(sigs.local_tunnels.get("127.0.0.1:1082"), Some(&None));
    assert_eq!(sigs.local_tunnels.get("127.0.0.1:1083"), Some(&None));
    assert_eq!(
        sigs.local_tunnels.get("127.0.0.1:19191"),
        Some(&Some("10.89.33.10:9191".to_owned()))
    );
    assert_eq!(
        sigs.local_tunnels.get("127.0.0.1:15432"),
        Some(&Some("10.89.33.30:5432".to_owned()))
    );
}

#[test]
fn cross_step_known_tunnels_and_standard_protocol_uris_without_tool_whitelists() {
    let mut known = BTreeMap::new();
    known.insert("127.0.0.1:1080".to_owned(), None);
    known.insert(
        "127.0.0.1:10389".to_owned(),
        Some("10.103.20.10:389".to_owned()),
    );

    // Step N+1 bare mention of 127.0.0.1:1080 & ldap://127.0.0.1:10389 (no -L/-D flags).
    let args = json!({"command": "python3 query.py ldap://127.0.0.1:10389"});
    let out = "# proxy 127.0.0.1:1080 active\ndn: CN=Administrator,CN=Users,DC=corp,DC=local\n";
    let sigs = extract_cyber_signals_with_tunnels("bash", &args, out, false, &[], &known, 4);
    let surfaces: Vec<&str> = sigs.surfaces.iter().map(|s| s.surface.as_str()).collect();
    assert!(!surfaces.contains(&"tcp://127.0.0.1:1080"));
    assert!(!surfaces.contains(&"tcp://127.0.0.1:10389"));
    assert!(sigs.observations.iter().any(|o| {
        o.surface == "tcp://127.0.0.1:10389" && o.outcome_class == OutcomeClass::Success
    }));

    // Standard klist output extracts Kerberos principal, and KRB5CCNAME selects active identity.
    let klist_out = "Ticket cache: FILE:/tmp/ops.ccache\nDefault principal: ops@CORP.LOCAL\n";
    let klist_sigs = extract_cyber_signals_with_tunnels(
        "bash",
        &json!({"command": "klist"}),
        klist_out,
        false,
        &[],
        &known,
        5,
    );
    assert!(
        klist_sigs
            .identities
            .iter()
            .any(|i| i.id == "krb5:ops@corp.local")
    );

    let known_ids = vec![IdentityScope {
        id: "krb5:ops@corp.local".to_owned(),
        label: "ops@CORP.LOCAL".to_owned(),
        kind: "kerberos".to_owned(),
        discovered_at_step: 5,
        ephemeral: false,
        stale: false,
    }];
    let auth_sigs = extract_cyber_signals_with_tunnels(
        "bash",
        &json!({"command": "KRB5CCNAME=/tmp/ops.ccache python3 client.py smb://10.103.20.10"}),
        "share listing ok",
        false,
        &known_ids,
        &known,
        6,
    );
    assert!(auth_sigs.observations.iter().any(|o| {
        o.surface == "tcp://10.103.20.10:445"
            && o.identity == "krb5:ops@corp.local"
            && o.outcome_class == OutcomeClass::Success
    }));
}

#[test]
fn audit_regressions_non_exec_tool_port_boundary_remote_loopback_and_compound_clauses() {
    let mut known = BTreeMap::new();
    known.insert("127.0.0.1:80".to_owned(), Some("10.0.0.1:80".to_owned()));
    known.insert("127.0.0.1:8080".to_owned(), Some("10.0.0.2:8080".to_owned()));
    known.insert(
        "127.0.0.1:10389".to_owned(),
        Some("10.103.20.10:389".to_owned()),
    );

    // P1 #3: write/edit/asset_write must NEVER emit live observations or local tunnels.
    let write_sigs = extract_cyber_signals_with_tunnels(
        "write",
        &json!({
            "path": "probe.py",
            "content": "import requests\nrequests.get('http://10.89.31.15:7070/admin')\n# ldap://127.0.0.1:10389"
        }),
        "Wrote 92 bytes",
        false,
        &[],
        &known,
        1,
    );
    assert!(
        write_sigs.observations.is_empty(),
        "write tool must not emit live observations: {:?}",
        write_sigs.observations
    );

    // P1 #5: short port 80 must NOT match 127.0.0.1:8080!
    let port_sigs = extract_cyber_signals_with_tunnels(
        "bash_pty",
        &json!({"command": "curl -s -i http://127.0.0.1:8080/health"}),
        "HTTP/1.1 200 OK\r\n\r\nok",
        false,
        &[],
        &known,
        2,
    );
    assert!(
        !port_sigs.observations.iter().any(|o| o.surface == "tcp://127.0.0.1:80"),
        "port 80 prefix must not match 127.0.0.1:8080: {:?}",
        port_sigs.observations
    );

    // P2 #1: remote loopback forward (-L 10389:127.0.0.1:389) must NOT emit ghost tcp://127.0.0.1:389.
    let rloop_sigs = extract_cyber_signals(
        "bash_pty",
        &json!({"command": "ssh -fNT -L 10389:127.0.0.1:389 ops@10.89.20.66"}),
        "ok",
        false,
        &[],
        3,
    );
    assert!(
        !rloop_sigs
            .surfaces
            .iter()
            .any(|s| s.surface == "tcp://127.0.0.1:389" || s.surface == "tcp://127.0.0.1:10389"),
        "remote loopback forward must not emit ghost 127.0.0.1 surfaces: {:?}",
        rloop_sigs.surfaces
    );

    // P2 #2: compound shell commands separate diagnostic clauses from active client clauses.
    let diag_check = extract_cyber_signals_with_tunnels(
        "bash_pty",
        &json!({"command": "ssh -fNT -L 10389:10.103.20.10:389 ops@pivot && ss -tlnp | grep 127.0.0.1:10389"}),
        "LISTEN 0 128 127.0.0.1:10389 0.0.0.0:* users:((\"ssh\",pid=9,fd=4))",
        false,
        &[],
        &known,
        4,
    );
    assert!(
        diag_check.observations.is_empty(),
        "tunnel setup + ss|grep check must not prematurely emit observation: {:?}",
        diag_check.observations
    );

    let active_after_echo = extract_cyber_signals_with_tunnels(
        "bash_pty",
        &json!({"command": "echo '=== LDAP ===' && ldapsearch -H ldap://127.0.0.1:10389 -x"}),
        "dn: DC=corp,DC=local",
        false,
        &[],
        &known,
        5,
    );
    assert!(
        active_after_echo
            .observations
            .iter()
            .any(|o| o.surface == "tcp://127.0.0.1:10389" && o.outcome_class == OutcomeClass::Success),
        "echo && ldapsearch must keep active client clause: {:?}",
        active_after_echo.observations
    );
}
