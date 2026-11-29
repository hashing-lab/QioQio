use super::*;

pub fn read_events_jsonl(path: &Path) -> Vec<Value> {
    let content = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!("failed to read events JSONL {}: {e}", path.display())
    });
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(idx, line)| {
            serde_json::from_str(line).unwrap_or_else(|e| {
                panic!("invalid JSON at line {} of {}: {e}\nline={line}", idx + 1, path.display())
            })
        })
        .collect()
}

pub fn read_head_file(log_path: &Path) -> Option<String> {
    let head_path = PathBuf::from(format!("{}.head", log_path.display()));
    let content = fs::read_to_string(&head_path).unwrap_or_else(|e| {
        panic!("failed to read head sidecar {}: {e}", head_path.display())
    });
    let val: Value = serde_json::from_str(&content).expect("parse .head sidecar JSON");
    val.get("head").and_then(Value::as_str).map(str::to_owned)
}

pub fn count_payload_type(events: &[Value], payload_type: &str) -> usize {
    events
        .iter()
        .filter(|ev| {
            ev.get("payload")
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                == Some(payload_type)
        })
        .count()
}

pub fn walk_lineage<'a>(events: &'a [Value], tip_id: &str) -> Vec<&'a Value> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(tip_id.to_owned());
    while let Some(id) = cur {
        assert!(seen.insert(id.clone()), "cycle detected at event id {id}");
        let ev = events
            .iter()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(id.as_str()))
            .unwrap_or_else(|| panic!("missing event id '{id}' in lineage"));
        chain.push(ev);
        cur = ev
            .get("parent_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    chain.reverse();
    chain
}

pub fn assert_prefix_hash_stable(events: &[Value]) {
    let hashes: Vec<&str> = events
        .iter()
        .filter_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("static_prefix_hash")?.as_str()
            } else {
                None
            }
        })
        .collect();
    assert!(
        !hashes.is_empty(),
        "expected at least one model_request event to verify prefix stability"
    );
    let first = hashes[0];
    for h in &hashes {
        assert_eq!(
            *h, first,
            "KV-cache static_prefix_hash mutated from '{first}' to '{h}'"
        );
    }
}
