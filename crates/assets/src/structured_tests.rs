//! Unit tests for upsert deduplication, kind update, attr-filtered pagination, dynamic facets,
//! and generic CSV / JSON / JSONL structured graph import & export.

use std::collections::BTreeMap;

use serde_json::json;

use crate::{
    AssetKind, AssetQuery, AssetScope, AssetSortOrder, AssetStore, EdgeMappingSpec, LinkState,
    NewAssetInput, NodeMappingSpec, Sensitivity, StructuredFormat, StructuredImportSpec,
    UpdateAssetInput, UpsertMatchPolicy, export_records_csv, export_records_jsonl,
    parse_csv_records, parse_json_or_jsonl_records, parse_structured_str,
};

#[test]
fn upsert_deduplicates_merges_attrs_tags_and_preserves_secret_floor() {
    let store = AssetStore::open_in_memory(AssetScope::Project).unwrap();

    let mut first = NewAssetInput::inline(AssetKind::Entity, "node-alpha", "");
    first.summary = "Initial summary".to_owned();
    first
        .attrs_json
        .insert("canonical_key".to_owned(), json!("key-001"));
    first
        .attrs_json
        .insert("type".to_owned(), json!("server"));
    first.attrs_json.insert("region".to_owned(), json!("cn-east"));
    first.tags = vec!["prod".to_owned()];
    first.sensitivity = Sensitivity::Secret;

    let r1 = store
        .upsert(
            first,
            &UpsertMatchPolicy::ByKindAndAttr {
                key: "canonical_key".to_owned(),
            },
        )
        .unwrap();
    assert!(r1.created);
    assert_eq!(r1.record.sensitivity, Sensitivity::Secret);

    // Re-upsert by attr key with Normal sensitivity must keep Secret floor, merge attrs & tags.
    let mut second = NewAssetInput::inline(AssetKind::Entity, "node-alpha-renamed", "");
    second
        .attrs_json
        .insert("canonical_key".to_owned(), json!("KEY-001"));
    second.attrs_json.insert("port".to_owned(), json!(443));
    second.tags = vec!["prod".to_owned(), "edge".to_owned()];
    second.sensitivity = Sensitivity::Normal;

    let r2 = store
        .upsert(
            second,
            &UpsertMatchPolicy::ByKindAndAttr {
                key: "canonical_key".to_owned(),
            },
        )
        .unwrap();
    assert!(!r2.created);
    assert_eq!(r2.record.id, r1.record.id);
    assert_eq!(r2.record.title, "node-alpha-renamed");
    assert_eq!(r2.record.sensitivity, Sensitivity::Secret);
    assert_eq!(r2.record.attrs_json.get("region"), Some(&json!("cn-east")));
    assert_eq!(r2.record.attrs_json.get("port"), Some(&json!(443)));
    assert_eq!(r2.record.tags, vec!["prod", "edge"]);
    assert_eq!(store.count(true).unwrap(), 1);
}

#[test]
fn update_changes_kind_and_query_page_filters_attrs_sorts_and_facets() {
    let store = AssetStore::open_in_memory(AssetScope::Project).unwrap();

    let mut a = NewAssetInput::inline(AssetKind::Note, "B-Item", "short");
    a.attrs_json.insert("type".to_owned(), json!("endpoint"));
    a.attrs_json.insert("tier".to_owned(), json!(1));
    a.tags = vec!["alpha".to_owned()];
    let rec_a = store.put(a).unwrap();

    // Reclassify Note -> Entity via update
    let updated = store
        .update(UpdateAssetInput {
            id: rec_a.id.clone(),
            kind: Some(AssetKind::Entity),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(updated.kind, AssetKind::Entity);

    let mut b = NewAssetInput::inline(AssetKind::Entity, "A-Item", "longer text body");
    b.attrs_json.insert("type".to_owned(), json!("host"));
    b.attrs_json.insert("tier".to_owned(), json!(2));
    b.tags = vec!["alpha".to_owned(), "beta".to_owned()];
    store.put(b).unwrap();

    let mut c = NewAssetInput::inline(AssetKind::Entity, "Z-Archived", "old");
    c.status = Some("archived".to_owned());
    c.attrs_json.insert("type".to_owned(), json!("host"));
    store.put(c).unwrap();

    // Facets excluding archived
    let facets = store.scope_facets(false).unwrap();
    assert_eq!(facets.total_assets, 2);
    assert_eq!(facets.entity_subtype_counts.get("endpoint"), Some(&1));
    assert_eq!(facets.entity_subtype_counts.get("host"), Some(&1));
    assert_eq!(facets.tag_counts.get("alpha"), Some(&2));

    // Paginated attr_filter + TitleAsc sort
    let mut attr_filters = BTreeMap::new();
    attr_filters.insert("tier".to_owned(), "1".to_owned());
    let page = store
        .query_page(&AssetQuery {
            attr_filters,
            exclude_status: vec!["archived".to_owned()],
            sort: AssetSortOrder::TitleAsc,
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.total_count, 1);
    assert_eq!(page.items[0].title, "B-Item");

    // TitleAsc across active items with offset=1
    let page2 = store
        .query_page(&AssetQuery {
            exclude_status: vec!["archived".to_owned()],
            sort: AssetSortOrder::TitleAsc,
            offset: 1,
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page2.total_count, 2);
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].title, "B-Item");
}

#[test]
fn structured_csv_and_jsonl_multi_node_import_is_idempotent_and_exports_safely() {
    let csv_raw = "\u{feff}org,host,port,service,cert\r\n\
\"Acme, Corp\",10.0.0.1,443,nginx,cert-sha-1\r\n\
\"Acme, Corp\",10.0.0.1,80,nginx,\r\n\
\"Acme, Corp\",10.0.0.2,443,envoy,cert-sha-1\r\n";

    let table = parse_csv_records(csv_raw).unwrap();
    assert_eq!(table.columns, vec!["org", "host", "port", "service", "cert"]);
    assert_eq!(table.rows.len(), 3);
    assert_eq!(table.rows[0].get("org").map(String::as_str), Some("Acme, Corp"));

    let spec = StructuredImportSpec {
        name: "hierarchy-graph".to_owned(),
        description: "Multi-tier entity graph".to_owned(),
        nodes: vec![
            NodeMappingSpec {
                alias: "org".to_owned(),
                kind: AssetKind::Entity,
                title_template: "{org}".to_owned(),
                summary_template: String::new(),
                subtype: Some("organization".to_owned()),
                attr_columns: vec!["org".to_owned()],
                tag_columns: Vec::new(),
                static_tags: vec!["batch-1".to_owned()],
                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
            NodeMappingSpec {
                alias: "host".to_owned(),
                kind: AssetKind::Entity,
                title_template: "{host}".to_owned(),
                summary_template: String::new(),
                subtype: Some("host".to_owned()),
                attr_columns: vec!["host".to_owned(), "org".to_owned()],
                tag_columns: Vec::new(),
                static_tags: Vec::new(),
                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
            NodeMappingSpec {
                alias: "svc".to_owned(),
                kind: AssetKind::Entity,
                title_template: "{host}:{port}".to_owned(),
                summary_template: "{service}".to_owned(),
                subtype: Some("service".to_owned()),
                attr_columns: vec!["host".to_owned(), "port".to_owned(), "service".to_owned()],
                tag_columns: Vec::new(),
                static_tags: Vec::new(),
                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
            NodeMappingSpec {
                alias: "cert".to_owned(),
                kind: AssetKind::Entity,
                title_template: "{cert}".to_owned(),
                summary_template: String::new(),
                subtype: Some("certificate".to_owned()),
                attr_columns: vec!["cert".to_owned()],
                tag_columns: Vec::new(),
                static_tags: Vec::new(),
                dedup_policy: UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
        ],
        edges: vec![
            EdgeMappingSpec {
                src_alias: "org".to_owned(),
                rel: "owns".to_owned(),
                dst_alias: "host".to_owned(),
                state: LinkState::Discovered,
                note_template: String::new(),
            },
            EdgeMappingSpec {
                src_alias: "host".to_owned(),
                rel: "exposes".to_owned(),
                dst_alias: "svc".to_owned(),
                state: LinkState::Discovered,
                note_template: "{service}".to_owned(),
            },
            EdgeMappingSpec {
                src_alias: "svc".to_owned(),
                rel: "uses_cert".to_owned(),
                dst_alias: "cert".to_owned(),
                state: LinkState::Verified,
                note_template: String::new(),
            },
        ],
    };

    let store = AssetStore::open_in_memory(AssetScope::Project).unwrap();
    let r1 = store.import_structured_table(&table, &spec).unwrap();
    // 1 org + 2 hosts + 3 services + 1 cert = 7 unique nodes
    assert_eq!(r1.rows_processed, 3);
    assert_eq!(r1.nodes_created, 7);
    assert_eq!(r1.nodes_updated, 0);
    // 2 owns + 3 exposes + 2 uses_cert = 7 unique edges
    assert_eq!(r1.edges_upserted, 7);
    assert_eq!(store.count(true).unwrap(), 7);

    // Second identical import must create 0 new nodes (idempotent upsert).
    let r2 = store.import_structured_table(&table, &spec).unwrap();
    assert_eq!(r2.nodes_created, 0);
    assert_eq!(r2.nodes_updated, 7);
    assert_eq!(store.count(true).unwrap(), 7);

    // Add a secret record and verify CSV/JSONL export excludes it by default.
    let mut secret = NewAssetInput::inline(AssetKind::Note, "private-key", "SECRET");
    secret.sensitivity = Sensitivity::Secret;
    store.put(secret).unwrap();

    let all = store.list(None, None, 50).unwrap();
    let (csv_out, skipped_csv) = export_records_csv(&all, &["type".to_owned(), "port".to_owned()], false);
    assert_eq!(skipped_csv, 1);
    assert!(!csv_out.contains("private-key"));
    assert!(csv_out.contains("Acme, Corp"));

    let (jsonl_out, skipped_jsonl) = export_records_jsonl(&all, false);
    assert_eq!(skipped_jsonl, 1);
    assert_eq!(jsonl_out.lines().count(), 7);

    // JSONL round-trip parse
    let reparsed = parse_json_or_jsonl_records(&jsonl_out).unwrap();
    assert_eq!(reparsed.rows.len(), 7);

    // Auto-detect JSON array wrapper
    let wrapped = parse_structured_str(
        r#"{"results":[{"name":"alpha","score":99}]}"#,
        StructuredFormat::Auto,
    )
    .unwrap();
    assert_eq!(wrapped.rows.len(), 1);
    assert_eq!(wrapped.rows[0].get("score").map(String::as_str), Some("99"));
}
